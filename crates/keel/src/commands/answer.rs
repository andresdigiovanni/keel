//! `keel answer <run> [<step>] (-m <text> | --option <n>)`: answer a
//! question an agent asked (spec 2026-12-14-keel-ask), then continue the
//! run in the foreground, as `keel resume` would.

use super::Format;
use super::resume::load_frozen;
use super::run::execute;
use crate::run_store::{Event, RunStore};
use anyhow::{Context, Result, bail};
use std::path::Path;

/// Record the person's answer on one waiting question and continue the
/// run. The run is locked first, and nothing is written when another
/// process holds it, the run is not parked on `waiting_input`, the step
/// is not asking, or the answer is invalid (an option the question did
/// not offer, `--option` on a question without options). `-m <text>` is
/// the answer verbatim; `--option <n>` picks the n-th option the question
/// offered (from 1). A run this leaves `succeeded` continues the parent
/// that waits on it. Returns the exit code of the outermost run that
/// advanced, as `run`, `resume` and `approve` (`execute`): 0 succeeded, 2
/// waiting — or a parent that could not be continued — 1 otherwise. With
/// `Format::Json` it prints only the run summary, the parent's nested as
/// `parent`.
pub fn cmd_answer(
    home: &Path,
    run_id: &str,
    step: Option<String>,
    message: Option<String>,
    option: Option<usize>,
    pi_bin: Option<&Path>,
    format: Format,
) -> Result<i32> {
    let run = RunStore::open(home, run_id)?;
    let _guard = run.try_lock()?;
    if run.read_state()?["status"] != "waiting_input" {
        bail!("run is not waiting for input");
    }
    let waiting = waiting_questions(&run.events()?);
    let target = match (step, waiting.as_slice()) {
        (Some(name), _) => waiting
            .iter()
            .find(|q| q.step == name)
            .with_context(|| format!("step '{name}' is not waiting for an answer"))?,
        (None, [one]) => one,
        (None, []) => bail!("run '{run_id}' has no questions waiting for an answer"),
        (None, many) => bail!(
            "multiple questions waiting: {} — specify one",
            many.iter()
                .map(|q| q.step.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let answer = match (message, option) {
        (Some(text), _) => text,
        (None, Some(_)) if target.options.is_empty() => {
            bail!(
                "step '{}' asked without options; answer with -m",
                target.step
            )
        }
        (None, Some(n)) => target
            .options
            .get(n.wrapping_sub(1))
            .cloned()
            .with_context(|| {
                format!(
                    "option {n} is out of range: step '{}' offers {} options",
                    target.step,
                    target.options.len()
                )
            })?,
        (None, None) => bail!("answer with -m <text> or --option <n>"),
    };
    let (lw, launch_dir) = load_frozen(&run)?;
    run.append(&Event::StepAnswered {
        step: target.step.clone(),
        iteration: target.iteration,
        answer,
    })?;
    run.snapshot_state()?;
    if format == Format::Text {
        eprintln!("step '{}' answered", target.step);
    }
    let result = execute(
        &lw,
        &run,
        &launch_dir,
        lw.def.limits.cost_usd,
        home,
        pi_bin,
        format,
    )?;
    Ok(result.code)
}

/// A question a run parked on `waiting_input` is waiting for.
pub(crate) struct WaitingQuestion {
    pub step: String,
    pub iteration: u32,
    pub question: String,
    pub options: Vec<String>,
}

/// Questions waiting for an answer, in first-asked order: a `StepQuestion`
/// is waiting when no `StepAnswered`, `StepFinished` or `StepInvalidated`
/// of the same step came after it. A re-asked question (a later
/// `StepQuestion` of the same step after an answer) replaces the earlier
/// one and moves to the end of the order.
pub(crate) fn waiting_questions(events: &[Event]) -> Vec<WaitingQuestion> {
    let mut waiting: Vec<WaitingQuestion> = Vec::new();
    for ev in events {
        match ev {
            Event::StepQuestion {
                step,
                iteration,
                question,
                options,
                ..
            } => {
                waiting.retain(|q| &q.step != step);
                waiting.push(WaitingQuestion {
                    step: step.clone(),
                    iteration: *iteration,
                    question: question.clone(),
                    options: options.clone(),
                });
            }
            Event::StepAnswered { step, .. }
            | Event::StepFinished { step, .. }
            | Event::StepInvalidated { step } => {
                waiting.retain(|q| &q.step != step);
            }
            _ => {}
        }
    }
    waiting
}
