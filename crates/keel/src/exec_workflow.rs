//! Workflow-step executor (spec, "Paso workflow"): the workflow a
//! `workflow:` step calls runs as a run of its own, linked both ways with
//! the parent, and the step takes the exit and output of its `result`
//! step.

use crate::calls;
use crate::commands::run::{advance_run, new_run_id, resolve_inputs, run_tokens, status_word};
use crate::loader::{LoadedWorkflow, WorkflowSource, load_workflow_dir};
use crate::model::StepDef;
use crate::planner::{Pending, StepResult, WorkflowCall};
use crate::run_store::{Event, RunStatus, RunStore};
use anyhow::Result;
use serde_json::{Value, json};
use std::path::Path;

/// Run the workflow a step calls as a run of its own, or continue the run
/// the step already created, and map where that run stands to the step's
/// result.
pub fn run_called_workflow(
    home: &Path,
    parent: &RunStore,
    step: &StepDef,
    call: &WorkflowCall,
    pi_bin: Option<&Path>,
    interactive: bool,
) -> Result<StepResult> {
    // The run the step already created (a parked child relaunched by a
    // resumed parent), or a fresh one.
    let (id, child, lw, launch_dir) = match parent.child_run(&step.id, call.iteration)? {
        Some(id) => {
            let child = parent.sibling(&id);
            let lw = load_workflow_dir(&child.root.join("workflow"), Some(&call.name))?;
            let launch_dir = child.launch_dir()?;
            (id, child, lw, launch_dir)
        }
        None => match prepare_child(parent, call) {
            Ok((lw, inputs, closure)) => {
                spawn_child(home, parent, step, call, lw, inputs, closure)?
            }
            Err(output) => return Ok(StepResult::failed(Some(output))),
        },
    };
    let state = child.read_state()?;
    // Only a run still to advance is locked: one that already ended keeps
    // whatever lock its own command still holds (a parent continued by
    // that command must not collide with it). One whose lock another
    // process holds is in progress there: the step waits on it.
    let _guard = if matches!(status_of(&state), RunStatus::Succeeded | RunStatus::Aborted) {
        None
    } else {
        let Some(guard) = child.lock_if_free()? else {
            return Ok(waiting(
                &id,
                state["cost_usd"].as_f64().unwrap_or(0.0),
                RunStatus::Running,
                call.may_wait,
            ));
        };
        advance_run(
            &lw,
            &child,
            &launch_dir,
            child_budget(lw.def.limits.cost_usd, call.cost_cap),
            home,
            pi_bin,
            interactive,
        )?;
        Some(guard)
    };
    child_result(&child, &id, &lw, call.may_wait)
}

/// What a step without a child run needs to create one: the called
/// workflow loaded from the parent's frozen copies, the child's resolved
/// inputs and its own call closure. A workflow or inputs error fails the
/// step instead — no run is created — with `{ "error": <message> }`.
fn prepare_child(
    parent: &RunStore,
    call: &WorkflowCall,
) -> std::result::Result<
    (
        LoadedWorkflow,
        Value,
        std::collections::BTreeMap<String, LoadedWorkflow>,
    ),
    Value,
> {
    let outcome = (|| {
        let lw = WorkflowSource::frozen(&parent.root)
            .load(&call.name)
            .map_err(|e| format!("{e:#}"))?;
        let inputs = resolve_inputs(&lw, map_of(&call.inputs)).map_err(|e| format!("{e:#}"))?;
        let closure = calls::called(&lw, &WorkflowSource::frozen(&parent.root)).workflows;
        Ok((lw, inputs, closure))
    })();
    outcome.map_err(|error: String| json!({ "error": error }))
}

/// Create the child run and link it both ways: `ChildOf` in the child,
/// `StepChild` in the parent. I/O errors here are errors of the run, not
/// exits of the step, and propagate.
#[allow(clippy::too_many_arguments)]
fn spawn_child(
    home: &Path,
    parent: &RunStore,
    step: &StepDef,
    call: &WorkflowCall,
    lw: LoadedWorkflow,
    inputs: Value,
    closure: std::collections::BTreeMap<String, LoadedWorkflow>,
) -> Result<(String, RunStore, LoadedWorkflow, std::path::PathBuf)> {
    let mut id = new_run_id(&call.name);
    while home.join("history").join(&id).exists() {
        id = new_run_id(&call.name);
    }
    let launch_dir = call.workdir.clone();
    let child = RunStore::create_calling(
        home,
        &id,
        &call.name,
        &lw.base_dir,
        &closure,
        &launch_dir,
        &inputs,
    )?;
    child.append(&Event::ChildOf {
        run: parent.run_id(),
        step: step.id.clone(),
        iteration: call.iteration,
    })?;
    child.snapshot_state()?;
    parent.append(&Event::StepChild {
        step: step.id.clone(),
        iteration: call.iteration,
        run: id.clone(),
    })?;
    Ok((id, child, lw, launch_dir))
}

/// `call.inputs` as a map: an object as-is (the rendered `with:`), any
/// other shape an empty one.
fn map_of(inputs: &Value) -> serde_json::Map<String, Value> {
    inputs.as_object().cloned().unwrap_or_default()
}

/// Map where the child run stands onto the step's result: the exit and
/// output of its `result` step, a pending child that parked, or a failure
/// naming where it ended. An ended child's cost and tokens become the
/// step's.
fn child_result(
    child: &RunStore,
    id: &str,
    lw: &LoadedWorkflow,
    may_wait: bool,
) -> Result<StepResult> {
    let state = child.read_state()?;
    let status = status_of(&state);
    let cost = state["cost_usd"].as_f64().unwrap_or(0.0);
    let mut result = match status {
        RunStatus::Succeeded => {
            let result = lw.def.result.as_deref().unwrap_or_default();
            let exit = state["steps"][result]["exit"].as_str();
            match exit {
                Some(exit) if exit != "skipped" => {
                    let output =
                        std::fs::read_to_string(child.steps_dir(result, 0).join("output.json"))
                            .ok()
                            .and_then(|body| serde_json::from_str(&body).ok())
                            .unwrap_or(Value::Null);
                    StepResult {
                        exit: exit.to_string(),
                        output: Some(output),
                        cost_usd: cost,
                        usage: Value::Null,
                        attempts: 1,
                        pending: None,
                    }
                }
                _ => failed(
                    id,
                    cost,
                    format!("run {id}: result step '{result}' did not run"),
                ),
            }
        }
        RunStatus::WaitingInput | RunStatus::WaitingHuman => waiting(id, cost, status, may_wait),
        _ => failed(id, cost, format!("run {id} ended {}", status_word(status))),
    };
    if result.pending.is_none() {
        let tokens = run_tokens(&state);
        if tokens > 0 {
            result.usage = json!({ "totalTokens": tokens });
        }
    }
    Ok(result)
}

/// A child that has not ended, standing in `status`: the step parks on it
/// (on a human when the child waits on one) or, where it may not wait,
/// fails naming where the child stands.
fn waiting(id: &str, cost: f64, status: RunStatus, may_wait: bool) -> StepResult {
    if !may_wait {
        return failed(
            id,
            cost,
            format!(
                "run {id} stopped in {}; a workflow step inside a foreach cannot wait",
                status_word(status)
            ),
        );
    }
    StepResult {
        exit: String::new(),
        output: None,
        cost_usd: 0.0,
        usage: Value::Null,
        attempts: 1,
        pending: Some(Pending::Child {
            human: status == RunStatus::WaitingHuman,
        }),
    }
}

/// A child that ended somewhere the step cannot take an exit from: a
/// failed step recording where the run ended and its cost.
fn failed(id: &str, cost: f64, error: String) -> StepResult {
    let mut r = StepResult::failed(Some(json!({ "error": error, "run_id": id })));
    r.cost_usd = cost;
    r
}

/// The child's status, as `state.json` writes it (a missing status is
/// `running`).
fn status_of(state: &Value) -> RunStatus {
    serde_json::from_value(state["status"].clone()).unwrap_or(RunStatus::Running)
}

/// The child's cost limit: its own limit, or the headroom the parent has
/// left when that is less (spec, "Ejecución — Coste (S7)").
fn child_budget(own: f64, cap: Option<f64>) -> f64 {
    cap.map_or(own, |cap| own.min(cap))
}

#[cfg(test)]
mod tests {
    use super::{child_budget, waiting};
    use crate::run_store::RunStatus;
    use serde_json::json;

    #[test]
    fn the_child_runs_on_its_own_limit_or_the_parents_headroom_whichever_is_less() {
        assert_eq!(child_budget(30.0, None), 30.0);
        assert_eq!(child_budget(30.0, Some(10.0)), 10.0);
        assert_eq!(child_budget(5.0, Some(10.0)), 5.0);
        assert_eq!(child_budget(30.0, Some(0.0)), 0.0);
    }

    #[test]
    fn a_child_in_progress_elsewhere_fails_a_step_that_may_not_wait() {
        let result = waiting("gated-1", 1.5, RunStatus::Running, false);
        assert_eq!(result.exit, "failed");
        assert_eq!(
            result.output,
            Some(json!({
                "error": "run gated-1 stopped in running; a workflow step inside a foreach cannot wait",
                "run_id": "gated-1",
            }))
        );
        assert_eq!(result.cost_usd, 1.5);
        assert!(result.pending.is_none(), "the step does not park");
    }
}
