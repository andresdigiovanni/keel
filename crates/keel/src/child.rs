//! The child process of a step attempt (a script or pi): its capture files,
//! and the spawn/wait that records the pid and enforces the timeout.

use crate::run_store::{Event, RunStore};
use anyhow::{Context, Result};
use std::fs::File;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::sync::{Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

/// Create (or truncate) a file the child writes its output into.
pub(crate) fn capture_file(path: &Path) -> Result<File> {
    File::create(path).with_context(|| format!("failed to create {}", path.display()))
}

/// Spawn `command` for `step`, record `ProcStarted`/`ProcExited` around it,
/// and wait at most `timeout`. Returns `None` when the timeout killed it.
/// `what` names the child in errors ("script", "pi").
///
/// The caller sets the child's stdin, never keel's own (`/dev/null` for a
/// script, the prompt's file for pi): whatever asks for input gets EOF
/// instead of waiting until the timeout, and never takes the line a person
/// types for a prompt of keel's.
///
/// The wait polls `try_wait` every 10 ms; past the deadline the child and
/// every process below it are killed, and the child reaped. So is a
/// child of a run `keel abort` marked: one that started after the abort
/// read the run's processes would escape its kill otherwise. Chosen over a
/// watchdog thread + channel because it
/// needs no shared ownership of the `Child` and no extra crate; 10 ms is
/// well below the step timeouts the planner passes (minutes by default).
pub(crate) fn run_child(
    run: &RunStore,
    step: &str,
    what: &str,
    command: &mut Command,
    timeout: Duration,
) -> Result<Option<ExitStatus>> {
    // Spawned and registered under one lock, so a SIGTERM either sees the
    // child or keeps it from starting.
    let (mut child, _registered) = {
        let mut children = lock_children();
        if children.terminating {
            drop(children);
            wait_for_exit();
        }
        let child = command
            .spawn()
            .with_context(|| format!("failed to spawn {what} for step '{step}'"))?;
        children.pids.push(child.id());
        let registered = Registered(child.id());
        (child, registered)
    };
    // ProcStarted carries the pid, which std only hands out after spawn.
    let pid = child.id();
    run.append(&Event::ProcStarted {
        step: step.to_string(),
        pid,
        // Not reaped yet: the pid is still this child's.
        started: process_identity(pid),
    })?;

    let deadline = Instant::now() + timeout;
    let mut polls: u32 = 0;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .with_context(|| format!("failed to poll {what} of step '{step}'"))?
        {
            break Some(status);
        }
        // The abort mark first thing, then every 100 ms: the ProcStarted
        // above lands before this read, so an abort that missed it in
        // the log has already left its mark here.
        let aborted = polls.is_multiple_of(10) && run.is_aborted();
        polls = polls.wrapping_add(1);
        if aborted || Instant::now() >= deadline {
            let tree = freeze_tree(pid);
            signal(&tree[1..], "KILL");
            child
                .kill()
                .with_context(|| format!("failed to kill timed-out {what} of step '{step}'"))?;
            child
                .wait()
                .with_context(|| format!("failed to wait for {what} of step '{step}'"))?;
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    // Killed because keel itself is being terminated: that is not how the
    // step ended, so nothing of it is recorded and a resume runs it again.
    if lock_children().terminating {
        wait_for_exit();
    }

    run.append(&Event::ProcExited {
        step: step.to_string(),
        pid,
    })?;
    Ok(status)
}

/// `pid` followed by every process below it, each parent before its
/// children, walked with `pgrep -P`; each is stopped (`SIGSTOP`) before its
/// children are listed, so none starts another while the tree is taken.
/// Take it before killing anything: a process whose parent dies is
/// re-parented and no longer found under it. The child keeps the terminal's
/// process group (a Ctrl-C reaches it with keel), so a group kill is not an
/// option.
/// Without `pgrep`, only `pid`.
pub(crate) fn freeze_tree(pid: u32) -> Vec<u32> {
    let mut tree = vec![pid];
    let mut next = 0;
    while next < tree.len() {
        signal(&tree[next..=next], "STOP");
        let parent = tree[next].to_string();
        next += 1;
        let Ok(found) = Command::new("pgrep").args(["-P", &parent]).output() else {
            continue;
        };
        tree.extend(
            String::from_utf8_lossy(&found.stdout)
                .split_whitespace()
                .filter_map(|p| p.parse::<u32>().ok()),
        );
    }
    tree
}

/// Send `signal` (`TERM`, `KILL`, …) to `pids` with the `kill` command: no
/// libc dependency. A process already gone is no error.
pub(crate) fn signal(pids: &[u32], signal: &str) {
    if pids.is_empty() {
        return;
    }
    let _ = Command::new("kill")
        .arg(format!("-{signal}"))
        .args(pids.iter().map(u32::to_string))
        .output();
}

/// Whether `pid` names a live process (`kill -0`).
pub(crate) fn is_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The children running now, and whether keel is being terminated.
struct Children {
    terminating: bool,
    pids: Vec<u32>,
}

static CHILDREN: Mutex<Children> = Mutex::new(Children {
    terminating: false,
    pids: Vec::new(),
});

fn lock_children() -> MutexGuard<'static, Children> {
    CHILDREN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Takes its pid off [`CHILDREN`] when the wait for it ends, however it does.
struct Registered(u32);

impl Drop for Registered {
    fn drop(&mut self) {
        lock_children().pids.retain(|pid| *pid != self.0);
    }
}

/// The process is about to exit: hold this thread until it does.
fn wait_for_exit() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// From now on, a SIGTERM to keel (a `timeout`, a supervisor, another agent)
/// stops the steps' processes before keel dies of it; they would otherwise go
/// on working, and spending, with nobody recording them. A Ctrl-C needs none
/// of this: the terminal sends it to the children too.
pub fn stop_children_on_sigterm() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let Ok(mut signals) = signal_hook::iterator::Signals::new([signal_hook::consts::SIGTERM])
        else {
            return;
        };
        std::thread::spawn(move || {
            if signals.forever().next().is_some() {
                let pids = {
                    let mut children = lock_children();
                    children.terminating = true;
                    children.pids.clone()
                };
                kill_trees(&pids);
                let _ =
                    signal_hook::low_level::emulate_default_handler(signal_hook::consts::SIGTERM);
            }
        });
    });
}

/// End `pids` and every process below them: SIGTERM, then SIGKILL for what
/// is left after 5 seconds.
pub(crate) fn kill_trees(pids: &[u32]) {
    // The whole trees, frozen and taken before the first signal re-parents
    // them; TERM is delivered once they are continued.
    let mut tree: Vec<u32> = pids.iter().flat_map(|&pid| freeze_tree(pid)).collect();
    signal(&tree, "TERM");
    signal(&tree, "CONT");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !tree.is_empty() {
        std::thread::sleep(Duration::from_millis(100));
        tree.retain(|&pid| is_alive(pid));
    }
    // And anything a survivor started meanwhile.
    let rest: Vec<u32> = tree.iter().flat_map(|&pid| freeze_tree(pid)).collect();
    signal(&rest, "KILL");
}

/// What tells the process `pid` from any other that had or will have the same
/// pid: when it started, with the boot it started in on Linux. `None` when
/// there is no such process.
pub fn process_identity(pid: u32) -> Option<String> {
    if cfg!(target_os = "linux") {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The command name, in parentheses, may hold spaces and parentheses:
        // fields count from the last one. `starttime` is field 22, and the
        // first after the name is field 3.
        let start = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?;
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        return Some(format!("{}:{start}", boot.trim()));
    }
    let out = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .ok()?;
    let start = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!start.is_empty()).then_some(start)
}

/// The processes `events` records as started and not exited, whether or not
/// they still run, each with its identity.
pub(crate) fn unfinished_processes(events: &[Event]) -> Vec<(String, u32, Option<String>)> {
    let mut open: Vec<(String, u32, Option<String>)> = Vec::new();
    for ev in events {
        match ev {
            Event::ProcStarted { step, pid, started } => {
                open.retain(|(_, p, _)| p != pid);
                open.push((step.clone(), *pid, started.clone()));
            }
            Event::ProcExited { pid, .. } => open.retain(|(_, p, _)| p != pid),
            _ => {}
        }
    }
    open
}

/// The pids of `processes` that are still the process recorded: a pid the
/// system gave to another one since (after a reboot, say) is left out, and so
/// is one recorded without an identity.
pub(crate) fn still_running(processes: &[(String, u32, Option<String>)]) -> Vec<u32> {
    processes
        .iter()
        .filter(|(_, pid, started)| started.is_some() && process_identity(*pid) == *started)
        .map(|(_, pid, _)| *pid)
        .collect()
}
