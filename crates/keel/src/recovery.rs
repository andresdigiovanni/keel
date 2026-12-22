//! What an interrupted keel left behind — processes still running and agent
//! cost nobody recorded — put in order before its run advances again.

use crate::child::{kill_trees, still_running, unfinished_processes};
use crate::exec_pi::parse_attempt;
use crate::run_store::{Event, RunStore};
use anyhow::Result;
use std::collections::BTreeSet;

/// Stop the processes an earlier keel left running in `run` and in the runs
/// its steps called, and charge what their agents spent. The caller holds
/// the run's lock: no keel is advancing it, so whatever still runs is an
/// orphan, and running its step again would put two copies to work.
pub fn recover(run: &RunStore) -> Result<()> {
    for (_, child) in run.children()? {
        let child = run.sibling(&child);
        // One another keel holds is being advanced there: not ours to touch.
        if child.root.is_dir()
            && let Ok(Some(_guard)) = child.lock_if_free()
        {
            recover(&child)?;
        }
    }
    let left = unfinished_processes(&run.events()?);
    if !left.is_empty() {
        let alive = still_running(&left);
        kill_trees(&alive);
        for (step, pid, _) in left {
            run.append(&Event::ProcExited { step, pid })?;
        }
        run.snapshot_state()?;
    }
    charge_interrupted(run)
}

/// Record, as `StepInterrupted`, the cost and tokens of each agent execution
/// that started and never ended, read from its transcripts. Once recorded an
/// execution is not charged again.
pub(crate) fn charge_interrupted(run: &RunStore) -> Result<()> {
    let mut open: BTreeSet<(String, u32)> = BTreeSet::new();
    for ev in run.events()? {
        match ev {
            Event::StepStarted {
                step,
                iteration,
                session: Some(_),
                ..
            } => {
                open.insert((step, iteration));
            }
            Event::StepFinished {
                step, iteration, ..
            }
            | Event::StepQuestion {
                step, iteration, ..
            }
            | Event::StepInterrupted {
                step, iteration, ..
            } => {
                open.remove(&(step, iteration));
            }
            _ => {}
        }
    }
    let mut charged = false;
    for (step, iteration) in open {
        let (mut cost_usd, mut tokens) = (0.0, 0.0);
        for entry in std::fs::read_dir(run.steps_dir(&step, iteration))?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("attempt-") && name.ends_with(".jsonl") {
                let (cost, usage) = parse_attempt(&entry.path())?;
                cost_usd += cost;
                tokens += usage["totalTokens"].as_f64().unwrap_or(0.0);
            }
        }
        if cost_usd > 0.0 || tokens > 0.0 {
            run.append(&Event::StepInterrupted {
                step,
                iteration,
                cost_usd,
                usage: serde_json::json!({ "totalTokens": tokens }),
            })?;
            charged = true;
        }
    }
    if charged {
        run.snapshot_state()?;
    }
    Ok(())
}
