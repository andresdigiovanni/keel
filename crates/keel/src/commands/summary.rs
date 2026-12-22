//! The `--format json` documents: one run's summary (`run`, `resume`,
//! `approve`, `reject`, `answer`, `runs-show`) and the list of runs
//! (`runs`), built only from what the run store holds.

use super::answer::waiting_questions;
use super::approve::awaiting_steps;
use crate::loader::LoadedWorkflow;
use crate::model::NodeDef;
use crate::run_store::{Event, RunStore};
use anyhow::Result;
use serde_json::{Map, Value, json};
use std::path::Path;

/// The summary of one run: status, cost, where it lives, each step's
/// exit and output (its last recorded iteration) and, while it waits for
/// approval, the steps awaiting a decision with their message and exits,
/// and — parked on a human or an input — the child run of each open
/// step, with its status (`null` when it cannot be read); `stopped` is what
/// parked it on a human (`{step, exit, cost_limit_usd}`), else `null`. `lw` is the
/// run's workflow, for the exits of its approval nodes.
pub fn run_summary(store: &RunStore, lw: &LoadedWorkflow) -> Result<Value> {
    let mut state = store.read_state()?;
    if let Ok(status) = serde_json::from_value(state["status"].clone()) {
        state["status"] = json!(store.shown_status(status));
    }
    let mut steps = Map::new();
    if let Some(recorded) = state["steps"].as_object() {
        for (id, st) in recorded {
            let iteration = st["iteration"].as_u64().unwrap_or(0);
            // `steps/<id>` or `steps/<id>.<n>` (RunStore::steps_dir's
            // convention), read without creating it: a summary writes nothing.
            let dir = if iteration == 0 {
                id.clone()
            } else {
                format!("{id}.{iteration}")
            };
            let output = std::fs::read(store.root.join("steps").join(dir).join("output.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or(Value::Null);
            steps.insert(
                id.clone(),
                json!({
                    "exit": st["exit"],
                    "iteration": iteration,
                    "attempts": st["attempts"],
                    "cost_usd": st["cost_usd"],
                    "output": output,
                }),
            );
        }
    }

    let mut awaiting = Vec::new();
    if state["status"] == "waiting_input" {
        let events = store.events()?;
        for step in awaiting_steps(&events)? {
            let message = events.iter().rev().find_map(|ev| match ev {
                Event::StepMessage { step: s, text } if *s == step => Some(text.clone()),
                _ => None,
            });
            let exits = match lw.def.find_step(&step).and_then(|s| lw.nodes.get(&s.uses)) {
                Some(NodeDef::Approval(a)) => a.exits.clone(),
                _ => Vec::new(),
            };
            awaiting.push(json!({
                "step": step,
                "kind": "approval",
                "message": message,
                "exits": exits
            }));
        }
        // Approvals first, then questions, each in first-asked order
        // (the spec's order of the `awaiting[]` groups).
        for q in waiting_questions(&events) {
            awaiting.push(json!({
                "step": q.step,
                "kind": "question",
                "question": q.question,
                "options": q.options
            }));
        }
    }
    if state["status"] == "waiting_input" || state["status"] == "waiting_human" {
        // The child runs of open steps, in event order, whatever their
        // status: resuming this run is what moves on one that is not
        // waiting.
        for (step, run, status) in store.open_children_status()? {
            awaiting.push(json!({
                "step": step,
                "kind": "workflow",
                "run_id": run,
                "status": status
            }));
        }
    }

    let stopped = match state["status"].as_str() {
        Some("waiting_human") => super::stop::last_stop(store.events()?.iter()),
        _ => None,
    };

    Ok(json!({
        "run_id": store.run_id(),
        "workflow": state["workflow"],
        "status": state["status"],
        "cost_usd": state["cost_usd"],
        "run_dir": store.root.display().to_string(),
        "artifacts": store.artifacts().display().to_string(),
        "steps": steps,
        "awaiting": awaiting,
        "stopped": stopped,
    }))
}

/// Every run under `home` (folder None) or only the runs launched from
/// `folder`, newest first: `[{run_id, workflow, status, started_at,
/// cost_usd, launch_dir, duration_ms}]`.
pub fn runs_list(home: &Path, folder: Option<&Path>) -> Result<Value> {
    let runs: Vec<Value> = RunStore::list_in(home, folder)?
        .into_iter()
        .map(|m| {
            json!({
                "run_id": m.id,
                "workflow": m.workflow,
                "status": m.status,
                "started_at": m.started_at.to_rfc3339(),
                "cost_usd": m.cost_usd,
                "launch_dir": m.launch_dir,
                "duration_ms": m.finished_at
                    .map(|f| (f - m.started_at).num_milliseconds()),
            })
        })
        .collect();
    Ok(Value::Array(runs))
}

/// Print `value` as the command's one JSON document.
pub(crate) fn print_json(value: &Value) -> Result<()> {
    super::print_out(&format!("{}\n", serde_json::to_string_pretty(value)?))
}
