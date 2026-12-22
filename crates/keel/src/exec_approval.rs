//! Approval step executor (spec, "Nodo approval"; exits: 2026-12-10 spec).
//!
//! The node body is the message for the person. In an interactive keel
//! (stdin and stderr both TTYs) the message is shown and one line is read.
//! With the default exits (`done`, `rejected`) the prompt is a yes/no: an
//! approving answer finishes the step with `done`, anything else —
//! including an empty line — rejects it. With exits of its own the node
//! offers them numbered and asks again until one is picked. The TTY prompt
//! never asks for a comment: its decision output is `{ "comment": null }`
//! (the `-m` flag of `keel approve`/`keel reject` is for the
//! non-interactive case). Otherwise the run is parked: the rendered
//! message goes out as a `StepMessage`, a `RunPaused { WaitingInput }`
//! parks the run and the planner marks the step waiting. `keel approve`/
//! `keel reject` (commands/approve.rs) later record the decision.

use crate::run_store::{Event, RunStatus, RunStore};
use anyhow::Result;
use serde_json::Value;
use std::io::{IsTerminal, Write};

/// The result of [`wait_approval`].
#[derive(Debug)]
pub struct ApprovalOutcome {
    /// The exit picked after a decision; `None` when the run was parked
    /// waiting for approval.
    pub exit: Option<String>,
    /// The node's output contract: `{ "comment": string | null }`.
    pub output: Value,
}

/// The answer read from the interactive prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Done,
    Rejected,
}

/// Interpret one answer line. Anything that is not an explicit yes — the
/// empty line included — rejects: an approval is never the default.
pub fn parse_decision(line: &str) -> Decision {
    match line.trim() {
        "y" | "Y" | "yes" | "YES" => Decision::Done,
        _ => Decision::Rejected,
    }
}

/// Interpret one answer to the exit prompt: a number from 1 to the number
/// of exits, or an exit's exact name, surrounding whitespace ignored.
/// Anything else — the empty line included — picks nothing.
pub fn parse_choice(line: &str, exits: &[String]) -> Option<String> {
    let answer = line.trim();
    if let Ok(n) = answer.parse::<usize>() {
        return n.checked_sub(1).and_then(|i| exits.get(i)).cloned();
    }
    exits.iter().find(|e| *e == answer).cloned()
}

/// `choose an exit: 1) done  2) rework > `
pub fn choice_prompt(exits: &[String]) -> String {
    let options: Vec<String> = exits
        .iter()
        .enumerate()
        .map(|(i, e)| format!("{}) {e}", i + 1))
        .collect();
    format!("choose an exit: {} > ", options.join("  "))
}

/// Run one approval step; `message` is the node body the planner rendered,
/// `exits` the node's declared exits and `iteration` the loop iteration or
/// foreach item the step runs for (0 at the top level) — the key of the
/// live row the question pauses.
///
/// `interactive` should be `stdin.is_terminal() && stderr.is_terminal()` —
/// both are needed for a usable prompt; it is re-checked here before
/// reading so a mistaken `true` (or a TTY lost between the check and the
/// read, i.e. EOF) parks the run instead of hanging or deciding.
///
/// `StepFinished` is never written here: in the TTY path the planner
/// finishes the step from the returned outcome; in the paused path
/// `keel approve`/`keel reject` write it.
pub fn wait_approval(
    run: &RunStore,
    step: &str,
    message: &str,
    exits: &[String],
    interactive: bool,
    iteration: u32,
) -> Result<ApprovalOutcome> {
    if !(interactive && std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        return park(run, step, message);
    }
    // The message is the frame's own row (the progress observer's
    // `ask_row`): a raw write below the frame would leave rows the
    // renderer never recorded, and the next redraw lands displaced.
    // Its lock ordering — the terminal's first — is the one here too.
    crate::commands::progress::ask_row(&run.root, step, iteration, message);
    let _terminal = crate::exec_ask::prompt_terminal();
    let mut out = std::io::stderr();
    let yes_no = exits == ["done", "rejected"];
    loop {
        if yes_no {
            write!(out, "approve? [y/N] > ")?;
        } else {
            write!(out, "{}", choice_prompt(exits))?;
        }
        out.flush()?;
        let prompt = if yes_no {
            "approve? [y/N] > ".to_string()
        } else {
            choice_prompt(exits)
        };
        let (line, ended) = match crate::exec_ask::read_line(&|| run.is_aborted())? {
            crate::exec_ask::Read::Line(line) => (line, false),
            crate::exec_ask::Read::End => (String::new(), true),
            crate::exec_ask::Read::Aborted => {
                // `keel abort` while the person had not decided: nothing is
                // decided and nothing parks (a pause would overwrite the
                // abort); the planner records nothing of an aborted run.
                writeln!(out, "aborted")?;
                crate::commands::progress::note_row(format!("{prompt}aborted"));
                return Ok(ApprovalOutcome {
                    exit: None,
                    output: comment_value(None),
                });
            }
        };
        // The prompt row now holds its answer's echo — the frame
        // records it, so the next redraw starts from where the cursor
        // really is: one row below the prompt's.
        crate::commands::progress::note_row(format!("{prompt}{}", line.trim_end()));
        if ended {
            // EOF: the TTY went away between the check and the read —
            // park the run rather than reading the silence as a
            // decision. The lock goes first: parking appends events,
            // and the progress observer draws them under the terminal's
            // own lock — a second take of this one would deadlock.
            drop(_terminal);
            return park(run, step, message);
        }
        let exit = if yes_no {
            Some(match parse_decision(&line) {
                Decision::Done => "done".to_string(),
                Decision::Rejected => "rejected".to_string(),
            })
        } else {
            parse_choice(&line, exits)
        };
        if let Some(exit) = exit {
            return Ok(ApprovalOutcome {
                exit: Some(exit),
                output: comment_value(None),
            });
        }
        // An invalid answer asks again on the row the echo left the
        // cursor on — the loop's next prompt writes it.
    }
}

/// Emit the approval's `StepMessage` + `RunPaused` and snapshot the state.
/// The planner marks the step waiting; the decision (`StepFinished`) is
/// written by `keel approve`/`keel reject` when it comes.
fn park(run: &RunStore, step: &str, message: &str) -> Result<ApprovalOutcome> {
    run.append(&Event::StepMessage {
        step: step.to_string(),
        text: message.to_string(),
    })?;
    run.append(&Event::RunPaused {
        reason: RunStatus::WaitingInput,
        stop: None,
    })?;
    run.snapshot_state()?;
    Ok(ApprovalOutcome {
        exit: None,
        output: comment_value(None),
    })
}

/// The approval output: `{ "comment": <message or null> }`.
fn comment_value(message: Option<&str>) -> Value {
    serde_json::json!({ "comment": message })
}
