//! `keel approve <run> [<step>] [-m <message>]` and `keel reject <run> …`:
//! record a decision for a step parked on `waiting_input`, then continue
//! the run in the foreground, as `keel resume` would.
//!
//! Steps awaiting approval are found from the events alone: while the run
//! is parked on `waiting_input`, a step is awaiting when its approval
//! `StepMessage` is live — no `StepFinished` for that step after the
//! message, and no `RunFinished` past it. The pause itself does not
//! consume messages: `wait_approval` emits the `StepMessage` just before
//! the `RunPaused`. The planner emits approval `StepMessage`s only when
//! parking, so this reading is exact.

use super::Format;
use super::resume::load_frozen;
use super::run::execute;
use crate::model::NodeDef;
use crate::run_store::{Event, RunStatus, RunStore};
use anyhow::{Context, Result, bail};
use std::path::Path;

/// Record the decision on one awaiting step and continue the run.
///
/// `exit` is the exit to write (`done` for `keel approve`, `rejected` for
/// `keel reject`, or the one `--exit` names); it must be declared by the
/// step's approval node. `message` becomes the approval output's
/// `comment` (null when `None`). The run is locked first, and nothing is
/// written when another process holds it, the step is not awaiting, the
/// exit is not declared, or the run cannot be continued (missing launch
/// directory, invalid workflow copy). A run this leaves `succeeded`
/// continues the parent that waits on it. Returns the exit code of the
/// outermost run that advanced, as `run` and `resume` (`execute`): 0
/// succeeded, 2 waiting — or a parent that could not be continued — 1
/// otherwise. With `Format::Json` it prints only the run summary, the
/// parent's nested as `parent`.
pub fn cmd_approve(
    home: &Path,
    run_id: &str,
    step: Option<String>,
    message: Option<String>,
    exit: &str,
    format: Format,
) -> Result<i32> {
    let run = RunStore::open(home, run_id)?;
    let _guard = run.try_lock()?;
    let awaiting = awaiting_steps(&run.events()?)?;

    let target = match (step, awaiting.as_slice()) {
        (Some(name), _) => {
            if !awaiting.contains(&name) {
                bail!("step '{name}' is not awaiting approval");
            }
            name.clone()
        }
        (None, [one]) => one.clone(),
        (None, []) => bail!("run '{run_id}' has no steps awaiting approval"),
        (None, many) => bail!(
            "multiple steps awaiting approval: {} — specify one",
            many.join(", ")
        ),
    };

    let (lw, launch_dir) = load_frozen(&run)?;
    let declared = match lw
        .def
        .find_step(&target)
        .and_then(|s| lw.nodes.get(&s.uses))
    {
        Some(NodeDef::Approval(a)) => &a.exits,
        _ => bail!("step '{target}' is not an approval step"),
    };
    if !declared.iter().any(|e| e == exit) {
        bail!(
            "exit '{exit}' is not declared by step '{target}' (declared: {})",
            declared.join(", ")
        );
    }
    write_decision(&run, &target, exit, message.as_deref())?;
    if format == Format::Text {
        eprintln!("step '{target}' decided: {exit}");
    }
    let result = execute(
        &lw,
        &run,
        &launch_dir,
        lw.def.limits.cost_usd,
        home,
        None,
        format,
    )?;
    Ok(result.code)
}

/// Steps awaiting a decision, in first-message order.
///
/// The run must be parked on `waiting_input`: a `RunPaused {
/// WaitingInput }` is the last pause and no `RunFinished` follows. A
/// step is awaiting when its approval `StepMessage` is live — no
/// `StepFinished` for it after the message, and the message is not older
/// than the last `RunFinished`. `StepMessage`s may precede their
/// `RunPaused` (that is `wait_approval`'s order of emission), so messages
/// are collected regardless of the pause's position; the pause is only
/// checked to decide whether the run is currently parked. Contract with
/// Task 10: the planner only emits approval `StepMessage`s when parking,
/// so this reading stays exact once it lands.
pub(crate) fn awaiting_steps(events: &[Event]) -> Result<Vec<String>> {
    let mut paused = false;
    let mut order: Vec<String> = Vec::new();
    for ev in events {
        match ev {
            Event::RunPaused {
                reason: RunStatus::WaitingInput,
                ..
            } => {
                paused = true;
            }
            Event::RunFinished { .. } => {
                paused = false;
                order.clear();
            }
            Event::StepMessage { step, .. } => {
                if !order.contains(step) {
                    order.push(step.clone());
                }
            }
            Event::StepFinished { step, .. } => order.retain(|s| s != step),
            _ => {}
        }
    }
    if !paused {
        bail!("run is not waiting for input");
    }
    Ok(order)
}

/// Append the `StepFinished` carrying the decision's `exit`, write the
/// approval output the planner reads (`steps/<step>/output.json`) and
/// re-snapshot.
///
/// The iteration comes from the step's last `StepStarted` — the events are
/// the source of truth, so the planner will read this `StepFinished`
/// instead of re-running the step.
fn write_decision(run: &RunStore, step: &str, exit: &str, message: Option<&str>) -> Result<()> {
    let events = run.events()?;
    let iteration = events
        .iter()
        .rev()
        .find_map(|ev| match ev {
            Event::StepStarted {
                step: s, iteration, ..
            } if s == step => Some(*iteration),
            _ => None,
        })
        .unwrap_or(0);

    run.append(&Event::StepFinished {
        step: step.to_string(),
        iteration,
        exit: exit.to_string(),
        cost_usd: 0.0,
        usage: serde_json::Value::Null,
    })?;

    let output = serde_json::json!({ "comment": message });
    let dir = run.steps_dir(step, iteration);
    let path = dir.join("output.json");
    std::fs::write(&path, serde_json::to_string_pretty(&output)?)
        .with_context(|| format!("failed to write {}", path.display()))?;

    run.snapshot_state()
}
