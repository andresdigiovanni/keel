//! The child process of a step attempt (a script or pi): its capture files,
//! and the spawn/wait that records the pid and enforces the timeout.

use crate::run_store::{Event, RunStore};
use anyhow::{Context, Result};
use std::fs::File;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Create (or truncate) a file the child writes its output into.
pub(crate) fn capture_file(path: &Path) -> Result<File> {
    File::create(path).with_context(|| format!("failed to create {}", path.display()))
}

/// Spawn `command` for `step`, record `ProcStarted`/`ProcExited` around it,
/// and wait at most `timeout`. Returns `None` when the timeout killed it.
/// `what` names the child in errors ("script", "pi").
///
/// The child reads nothing from keel's stdin (`/dev/null`): a script or
/// a tool that asks for input gets EOF at once instead of waiting until
/// the timeout, and never takes the line a person types for a prompt of
/// keel's.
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
    // ProcStarted carries the pid, which std only hands out after spawn.
    let mut child = command
        .stdin(Stdio::null())
        .spawn()
        .with_context(|| format!("failed to spawn {what} for step '{step}'"))?;
    let pid = child.id();
    run.append(&Event::ProcStarted {
        step: step.to_string(),
        pid,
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
