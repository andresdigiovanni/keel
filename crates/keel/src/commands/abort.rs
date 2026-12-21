use crate::child::{freeze_tree, is_alive, signal};
use crate::keel_home::keel_home;
use crate::run_store::{Event, RunStatus, RunStore};
use anyhow::Result;
use std::path::Path;

/// `keel abort <run>`: abort the run and every child run it created that
/// has not ended, then report how many processes were killed in total.
pub fn cmd_abort(run_id: &str) -> Result<i32> {
    let home = keel_home()?;
    let killed = abort_run(&home, run_id)?;
    println!("run {run_id} aborted ({killed} processes killed)");
    Ok(0)
}

/// Kill the run's live processes (PIDs with ProcStarted and no ProcExited)
/// and every process below them, and mark the run aborted — first doing the
/// same, recursively, to every
/// child the run created that has not ended (`succeeded` or `aborted`):
/// the one of a finished or replaced step too. A child whose state cannot
/// be read is skipped. Returns the step processes killed in total (not the
/// processes below them).
pub fn abort_run(home: &Path, run_id: &str) -> Result<usize> {
    let store = RunStore::open(home, run_id)?;
    // The mark before anything else: the keel advancing the run (another
    // process) stops launching and recording, and kills whatever it starts
    // after this — so a process this abort does not see in the log below
    // cannot outlive it.
    store.mark_aborted()?;

    let mut killed = 0;
    for (_step, child) in store.children()? {
        match store.sibling(&child).status() {
            None | Some(RunStatus::Succeeded | RunStatus::Aborted) => {}
            Some(_) => killed += abort_run(home, &child)?,
        }
    }

    let events = store.events()?;

    // Live PIDs: last ProcStarted per step without a later ProcExited.
    let mut alive: Vec<u32> = Vec::new();
    for ev in &events {
        match ev {
            Event::ProcStarted { pid, .. } => {
                alive.retain(|p| p != pid);
                alive.push(*pid);
            }
            Event::ProcExited { pid, .. } => alive.retain(|p| p != pid),
            _ => {}
        }
    }

    killed += alive.len();
    // The whole trees, frozen and taken before the first signal re-parents
    // them; TERM is delivered once they are continued.
    let mut tree: Vec<u32> = alive.iter().flat_map(|&pid| freeze_tree(pid)).collect();
    signal(&tree, "TERM");
    signal(&tree, "CONT");
    // Give them up to 5 seconds, then SIGKILL what is left and anything a
    // survivor started meanwhile.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline && !tree.is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(100));
        tree.retain(|&pid| is_alive(pid));
    }
    let rest: Vec<u32> = tree.iter().flat_map(|&pid| freeze_tree(pid)).collect();
    signal(&rest, "KILL");

    let cost = store
        .read_state()
        .ok()
        .and_then(|s| s["cost_usd"].as_f64())
        .unwrap_or(0.0);
    store.append(&Event::RunFinished {
        status: RunStatus::Aborted,
        cost_usd: cost,
    })?;
    store.snapshot_state()?;
    Ok(killed)
}
