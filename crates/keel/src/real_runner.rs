use crate::exec_approval::{ApprovalOutcome, wait_approval};
use crate::exec_pi::{Question, run_agent};
use crate::exec_script::{ScriptOutcome, run_script};
use crate::exec_workflow::run_called_workflow;
use crate::model::{NodeDef, NodeKind, Resolved, StepDef};
use crate::planner::WorkflowCall;
use crate::planner::{Pending, StepResult, StepRunner};
use crate::run_store::RunStore;
use anyhow::{Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The StepRunner the CLI uses: composes the executors by node kind.
/// `run_root` is `history/<run>`; executors need a RunStore for their
/// events and step dirs, and it is reconstructed from that root.
/// `interactive`: approvals may prompt on the terminal (else they park).
pub struct RealRunner {
    pub home: PathBuf,
    pub run_root: PathBuf,
    pub pi_bin: Option<PathBuf>,
    pub interactive: bool,
}

impl StepRunner for RealRunner {
    /// Interactive keel answers in the moment on the terminal; a
    /// non-interactive one (or no TTY) parks waiting for `keel answer`.
    fn ask(&self, _step: &str, question: &Question) -> Result<Option<String>> {
        if self.interactive {
            let run = RunStore {
                root: self.run_root.clone(),
            };
            crate::exec_ask::prompt_answer_until(question, &|| run.is_aborted())
        } else {
            Ok(None)
        }
    }

    /// A workflow step runs the called workflow as a run of its own, or
    /// continues the run the step already created.
    fn run_workflow(&self, step: &StepDef, call: WorkflowCall) -> Result<StepResult> {
        run_called_workflow(
            &self.home,
            &RunStore {
                root: self.run_root.clone(),
            },
            step,
            &call,
            self.pi_bin.as_deref(),
            self.interactive,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        step: &StepDef,
        node: &NodeDef,
        resolved: &Resolved,
        inputs: Value,
        prompt: Option<String>,
        session: Option<String>,
        step_dir: PathBuf,
        workdir: PathBuf,
    ) -> Result<StepResult> {
        let store = RunStore {
            root: self.run_root.clone(),
        };
        // Iteration from the step dir name: `step.N` (loop bodies) or
        // `step` (top-level, iteration 0).
        let iteration = iteration_of(&step_dir, &step.id);
        let timeout = Duration::from_secs((resolved.limits.timeout_min as u64) * 60);

        match node.kind() {
            NodeKind::Agent => {
                let agent = match node {
                    NodeDef::Agent(a) => a,
                    _ => unreachable!("kind() said Agent"),
                };
                let prompt = prompt.unwrap_or_default();
                let session = session.context("agent step launched without a session id")?;
                let outcome = run_agent(
                    &self.home,
                    &store,
                    &step.id,
                    iteration,
                    agent,
                    resolved,
                    prompt,
                    &session,
                    &workdir,
                    timeout,
                    self.pi_bin.as_deref(),
                )?;
                let pending = outcome.question.map(Pending::Question);
                Ok(StepResult {
                    exit: outcome.exit,
                    output: outcome.output,
                    cost_usd: outcome.cost_usd,
                    usage: outcome.usage,
                    attempts: outcome.attempts,
                    pending,
                })
            }
            NodeKind::Script => {
                let script = match node {
                    NodeDef::Script(s) => s,
                    _ => unreachable!("kind() said Script"),
                };
                let outcome = run_script(
                    &store, &step.id, iteration,
                    1, // attempt: scripts run once per step invocation
                    script, &inputs, &workdir, timeout,
                )?;
                Ok(ScriptResult(outcome).into())
            }
            NodeKind::Approval => {
                let interactive = self.interactive;
                let message = prompt.unwrap_or_default();
                let exits = match node {
                    NodeDef::Approval(a) => a.exits.as_slice(),
                    _ => &[],
                };
                let outcome =
                    wait_approval(&store, &step.id, &message, exits, interactive, iteration)?;
                Ok(match outcome {
                    ApprovalOutcome {
                        exit: Some(exit),
                        output,
                    } => StepResult {
                        exit,
                        output: Some(output),
                        cost_usd: 0.0,
                        usage: Value::Null,
                        attempts: 1,
                        pending: None,
                    },
                    ApprovalOutcome { exit: None, output } => StepResult {
                        exit: String::new(),
                        output: Some(output.clone()),
                        cost_usd: 0.0,
                        usage: Value::Null,
                        attempts: 1,
                        pending: Some(Pending::Approval { output }),
                    },
                })
            }
        }
    }
}

/// Extract the loop iteration from a step dir name: `steps/<id>.N` → N,
/// `steps/<id>` → 0.
fn iteration_of(step_dir: &Path, id: &str) -> u32 {
    let name = step_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    name.strip_prefix(id)
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// Adapter so exec_script's ScriptOutcome maps onto StepResult without
/// repeating the struct.
struct ScriptResult(ScriptOutcome);

impl From<ScriptResult> for StepResult {
    fn from(s: ScriptResult) -> StepResult {
        StepResult {
            exit: s.0.exit,
            output: Some(s.0.output),
            cost_usd: 0.0,
            usage: Value::Null,
            attempts: 1,
            pending: None,
        }
    }
}
