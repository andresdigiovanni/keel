use crate::child::{kill_trees, still_running, unfinished_processes};
use crate::keel_home::keel_home;
use crate::run_store::{Event, RunStatus, RunStore};
use anyhow::Result;
use std::path::Path;

/// `keel abort <run>`: abort the run and every child run it created that
/// has not ended, then report how many processes were killed in total.
pub fn cmd_abort(run_id: &str) -> Result<i32> {
    let home = keel_home()?;
    let killed = abort_run(&home, run_id)?;
    let noun = if killed == 1 { "process" } else { "processes" };
    super::print_out(&format!("run {run_id} aborted ({killed} {noun} killed)\n"))?;
    Ok(0)
}

/// Kill the run's live processes (ProcStarted without ProcExited, and still
/// the process that was started: never another one given its pid since) and every process below them, and mark the run aborted — first doing the
/// same, recursively, to every
/// child the run created that has not ended (`succeeded` or `aborted`):
/// the one of a finished or replaced step too. A child whose state cannot
/// be read is skipped. Returns the step processes killed in total (not the
/// processes below them).
pub fn abort_run(home: &Path, run_id: &str) -> Result<usize> {
    let store = RunStore::open(home, run_id)?;
    // A run that succeeded stays so, unless a keel is advancing it again (a
    // `resume --from`): then its lock is taken.
    if store.status() == Some(RunStatus::Succeeded) && store.lock_if_free()?.is_some() {
        anyhow::bail!("run '{run_id}' already succeeded; there is nothing to abort");
    }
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

    let alive = still_running(&unfinished_processes(&store.events()?));
    killed += alive.len();
    kill_trees(&alive);
    // What the agents just killed had spent.
    crate::recovery::charge_interrupted(&store)?;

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
