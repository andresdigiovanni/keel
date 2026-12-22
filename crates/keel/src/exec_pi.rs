//! pi agent runner (spec, "Invocación de pi por intento").
//!
//! One `pi --mode json` process per attempt: the keel extension gives the
//! agent `keel_submit`, the process's JSONL events go to
//! `attempt-<n>.jsonl`, and the submitted result is re-validated in Rust —
//! pi may coerce argument types laxly, so keel's validation is the one that
//! counts. A failed attempt (no submission, invalid result, non-zero exit
//! without a result) continues the same pi session with a retry prompt;
//! `max_attempts` or a per-attempt timeout ends in `exhausted`.

use crate::child::{capture_file, run_child};
use crate::keel_home::ensure_extension;
use crate::model::{AgentDef, Resolved};
use crate::run_store::{Event, RunStore};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// A question the agent asked the person with `keel_ask` (spec,
/// "Herramienta `keel_ask`"): what the extension wrote to
/// `$KEEL_QUESTION`, without `options` when the question offers none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

/// The result of [`run_agent`].
#[derive(Debug)]
pub struct PiOutcome {
    /// The exit the agent submitted, or `"exhausted"` when the attempts ran
    /// out or the last attempt timed out.
    pub exit: String,
    /// The validated `output` of `keel_submit`; `None` on exhausted.
    pub output: Option<Value>,
    /// The question the agent asked when the attempt ended with `keel_ask`
    /// (then `exit` is empty and `output` is `None`).
    pub question: Option<Question>,
    /// Sum of `usage.cost.total` over the assistant `message_end` events of
    /// every attempt.
    pub cost_usd: f64,
    /// The usage of every attempt, summed (for `StepFinished`).
    pub usage: Value,
    /// Attempts launched (>= 1).
    pub attempts: u32,
}

/// Run an agent node's attempts until a valid `keel_submit` or exhaustion.
///
/// `session` is the pi session id keel assigned the step: every attempt
/// runs in it (`--session-id`, which pi creates on first use), so a retry,
/// a relaunch after keel stopped and `session: continue` all continue one
/// conversation.
///
/// `timeout` is per attempt (`resolved.limits.timeout_min`); `pi_bin`
/// overrides the `"pi"` binary on PATH (the test harness and Task 11 inject
/// a fake pi through it). Only keel's own failures (spawn, store or file
/// I/O) return `Err`; model failures and validation failures are attempts,
/// never errors.
#[allow(clippy::too_many_arguments)]
pub fn run_agent(
    home: &Path,
    run: &RunStore,
    step: &str,
    iteration: u32,
    node: &AgentDef,
    resolved: &Resolved,
    prompt: String,
    session: &str,
    workdir: &Path,
    timeout: Duration,
    pi_bin: Option<&Path>,
) -> Result<PiOutcome> {
    let bin = pi_bin.unwrap_or(Path::new("pi"));
    let ext = ensure_extension(home)?;
    let dir = run.steps_dir(step, iteration);
    // Sessions live at the STEP level, not per iteration: `session:
    // continue` resumes in iteration 2 the session stored by iteration 1
    // (spec: the planner passes that session id here), and pi's
    // --session-dir "overrides storage and lookup" — a per-iteration dir
    // would not find the id.
    let sessions_dir = run.steps_dir(step, 0).join("sessions");
    std::fs::create_dir_all(&sessions_dir)
        .with_context(|| format!("failed to create {}", sessions_dir.display()))?;
    let spec_path = dir.join("spec.json");
    let result_path = dir.join("result.json");
    let question_path = dir.join("question.json");

    let spec = serde_json::json!({
        "exits": node.exits,
        "output_schema": node.output_schema,
        "mcp": node.mcp,
        "tools": allowed_tools(node),
        "ask": resolved.ask,
    });
    std::fs::write(&spec_path, serde_json::to_string_pretty(&spec)?)
        .with_context(|| format!("failed to write {}", spec_path.display()))?;

    let max_attempts = resolved.limits.max_attempts.max(1);
    let mut prompt = prompt;
    let mut cost_usd = 0.0f64;
    let mut usage = Value::Null;
    let mut used = serde_json::Map::new();

    for attempt in 1..=max_attempts {
        // An aborted run starts no attempt: the planner records nothing
        // of this step, which reruns if the run is ever resumed.
        if run.is_aborted() {
            return Ok(PiOutcome {
                exit: "exhausted".to_string(),
                output: None,
                question: None,
                cost_usd,
                usage,
                attempts: attempt.saturating_sub(1).max(1),
            });
        }
        let _ = std::fs::remove_file(&result_path);
        let _ = std::fs::remove_file(&question_path);

        let jsonl_path = dir.join(format!("attempt-{attempt}.jsonl"));
        let err_path = dir.join(format!("attempt-{attempt}.err"));
        let jsonl_file = capture_file(&jsonl_path)?;
        let err_file = capture_file(&err_path)?;

        let mut command = Command::new(bin);
        command
            .current_dir(workdir)
            .arg("--mode")
            .arg("json")
            .arg("--model")
            .arg(&resolved.model)
            .arg("--no-extensions")
            .arg("-e")
            .arg(&ext);
        if let Some(thinking) = &resolved.thinking {
            command.arg("--thinking").arg(thinking);
        }
        if !node.mcp.is_empty() {
            command
                .arg("-e")
                .arg("builtin:mcp")
                .arg("-e")
                .arg("builtin:codemode")
                .arg("-e")
                .arg("builtin:tool-search");
        }
        command.arg("--tools").arg(tools_arg(node, resolved.ask));
        command.arg("--no-skills");
        for skill in &node.skills {
            command.arg("--skill").arg(resolve_skill(
                &node.path,
                skill,
                std::env::var_os("HOME").as_deref().map(Path::new),
            ));
        }
        command.arg("--no-approve").arg("--no-prompt-templates");
        if !node.context_files {
            command.arg("--no-context-files");
        }
        command
            .arg("--session-dir")
            .arg(&sessions_dir)
            .arg("--session-id")
            .arg(session)
            .env("KEEL_SPEC", &spec_path)
            .env("KEEL_RESULT", &result_path)
            .stdout(Stdio::from(jsonl_file))
            .stderr(Stdio::from(err_file));
        // Only a node that may ask gets the variable. This only removes
        // the easy path: pi's bash tool inherits the environment, and a
        // shell command can still write question.json next to
        // $KEEL_SPEC. What keeps a non-asking node from parking on a
        // question is that keel reads the file only for a node that may
        // ask (below).
        if resolved.ask {
            command.env("KEEL_QUESTION", &question_path);
        }
        // The prompt goes in on stdin, which pi reads as its message: an
        // argument is limited to 128 KiB on Linux (a test log easily passes
        // it), and pi takes one starting with `-` or `@` for an option or a
        // file.
        let prompt_path = dir.join("prompt.md");
        std::fs::write(&prompt_path, &prompt)
            .with_context(|| format!("failed to write {}", prompt_path.display()))?;
        let stdin = std::fs::File::open(&prompt_path)
            .with_context(|| format!("failed to open {}", prompt_path.display()))?;
        command.stdin(Stdio::from(stdin));

        let status = run_child(run, step, "pi", &mut command, timeout)?;

        let (attempt_cost, attempt_usage) = parse_attempt(&jsonl_path)?;
        cost_usd += attempt_cost;
        if !attempt_usage.is_null() {
            accumulate_usage(&mut used, &attempt_usage);
            usage = merged_usage(&used, attempt_usage);
        }

        let Some(status) = status else {
            // pi can keep the attempt alive past the timeout after a
            // submit or a question (calls it rejects before the gate, like
            // an unknown tool or invalid arguments, do not end the batch).
            // As on exit, a valid submit wins over a question.
            if let Some((exit, output)) = read_result(&result_path)
                && validate_result(node, &exit, &output).is_ok()
            {
                return Ok(PiOutcome {
                    exit,
                    output: Some(output),
                    question: None,
                    cost_usd,
                    usage,
                    attempts: attempt,
                });
            }
            // Otherwise a written question ends the attempt here, read
            // only for a node that may ask.
            if resolved.ask
                && let Some(question) = read_question(&question_path)
            {
                return Ok(PiOutcome {
                    exit: String::new(),
                    output: None,
                    question: Some(question),
                    cost_usd,
                    usage,
                    attempts: attempt,
                });
            }
            // Binding decision: a timeout consumes all remaining attempts
            // at once — the retry prompt would make no sense because the
            // task stayed alive; there is nothing to continue.
            return Ok(PiOutcome {
                exit: "exhausted".to_string(),
                output: None,
                question: None,
                cost_usd,
                usage,
                attempts: attempt,
            });
        };

        match read_result(&result_path) {
            Some((exit, output)) => match validate_result(node, &exit, &output) {
                Ok(()) => {
                    return Ok(PiOutcome {
                        exit,
                        output: Some(output),
                        question: None,
                        cost_usd,
                        usage,
                        attempts: attempt,
                    });
                }
                Err(errors) => {
                    let reason_text = format!("the submitted result did not validate: {errors}");
                    prompt = retry_prompt(&reason_text);
                    if attempt < max_attempts {
                        let _ = run.append(&Event::StepRetry {
                            step: step.to_string(),
                            iteration,
                            attempt: attempt + 1,
                            reason: reason_text.clone(),
                        });
                    }
                }
            },
            None => {
                // The run ended without keel_submit — or pi exited non-zero
                // before writing one. A question written on the way (the
                // agent called keel_ask, which also terminates pi) ends the
                // attempt here: not a failure, no retry. Read only for a
                // node that may ask: this is what keeps a non-asking node
                // from parking on a question, since a shell command can
                // write question.json next to $KEEL_SPEC without
                // $KEEL_QUESTION.
                if resolved.ask
                    && let Some(question) = read_question(&question_path)
                {
                    return Ok(PiOutcome {
                        exit: String::new(),
                        output: None,
                        question: Some(question),
                        cost_usd,
                        usage,
                        attempts: attempt,
                    });
                }
                let reason = match status.code() {
                    Some(code) if code != 0 => format!("pi exited with code {code}"),
                    _ => "the run ended without calling keel_submit".to_string(),
                };
                prompt = retry_prompt(&reason);
                if attempt < max_attempts {
                    let _ = run.append(&Event::StepRetry {
                        step: step.to_string(),
                        iteration,
                        attempt: attempt + 1,
                        reason: reason.clone(),
                    });
                }
            }
        }
    }

    Ok(PiOutcome {
        exit: "exhausted".to_string(),
        output: None,
        question: None,
        cost_usd,
        usage,
        attempts: max_attempts,
    })
}

/// Set aside the transcripts an earlier execution of the step left in `dir`
/// (an interrupted one, the segment before a question, one `resume --from`
/// replaced): `attempt-<k>.*` becomes `earlier-<n>-attempt-<k>.*`, `n`
/// counting the executions from 1. The next one starts at attempt 1 again and
/// would overwrite them.
pub(crate) fn keep_earlier_attempts(dir: &Path) -> Result<()> {
    let names: Vec<String> = std::fs::read_dir(dir)
        .with_context(|| format!("failed to read {}", dir.display()))?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    let n = names
        .iter()
        .filter_map(|name| {
            name.strip_prefix("earlier-")?
                .split('-')
                .next()?
                .parse()
                .ok()
        })
        .max()
        .unwrap_or(0u32)
        + 1;
    for name in names.iter().filter(|name| name.starts_with("attempt-")) {
        let from = dir.join(name);
        std::fs::rename(&from, dir.join(format!("earlier-{n}-{name}")))
            .with_context(|| format!("failed to rename {}", from.display()))?;
    }
    Ok(())
}

/// The `--tools` argument: `keel_submit` first, then `keel_ask` when the
/// node may ask, then the node's allowed tools ([`allowed_tools`]), then
/// `mcp__<normalized server>__*` per declared MCP server.
fn tools_arg(node: &AgentDef, ask: bool) -> String {
    let mut tools = vec!["keel_submit".to_string()];
    if ask {
        tools.push("keel_ask".to_string());
    }
    tools.extend(allowed_tools(node));
    for server in node.mcp.keys() {
        tools.push(format!("mcp__{}__*", mcp_name(server)));
    }
    tools.join(",")
}

/// The tools a node may call other than `keel_submit` and its MCP servers':
/// the node's `tools` (`Some(list)` → the list, `None` → the read-only
/// default, `Some([])` → none), plus `codemode` and `tool_search` when the
/// node declares MCP servers (those builtins are loaded only then).
fn allowed_tools(node: &AgentDef) -> Vec<String> {
    let mut tools = match &node.tools {
        Some(list) => list.clone(),
        None => ["read", "grep", "find", "ls"]
            .into_iter()
            .map(str::to_string)
            .collect(),
    };
    if !node.mcp.is_empty() {
        tools.push("codemode".to_string());
        tools.push("tool_search".to_string());
    }
    tools
}

/// pi's server-name normalization: every character other than ASCII letters,
/// digits and `_` becomes `_` (pi `docs/mcp.md`).
pub fn mcp_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// A `skills:` entry resolves against the node's context: `~/` against
/// `home`, an absolute entry as written, anything else against the node
/// file's parent directory.
pub fn resolve_skill(node_file: &Path, entry: &str, home: Option<&Path>) -> PathBuf {
    if let Some(rest) = entry.strip_prefix("~/") {
        if let Some(home) = home {
            return home.join(rest);
        }
    } else if Path::new(entry).is_absolute() {
        return PathBuf::from(entry);
    }
    node_file
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default()
        .join(entry)
}

/// Read `attempt-<n>.jsonl` back after the process exits and pull out, line
/// by line: the accumulated cost (every assistant `message_end`'s
/// `usage.cost.total`), and the last usage seen. pi reports per-response
/// usage on each event, so the attempt's usage totals are computed here by
/// summing across the stream.
pub(crate) fn parse_attempt(path: &Path) -> Result<(f64, Value)> {
    let bytes =
        std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let mut cost = 0.0f64;
    let mut usage = Value::Null;
    let mut totals = serde_json::Map::new();
    for line in text.lines() {
        let Ok(ev) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match ev["type"].as_str() {
            Some("message_end") => {
                if ev["message"]["role"] == "assistant"
                    && let Some(total) = ev["message"]["usage"]["cost"]["total"].as_f64()
                {
                    cost += total;
                }
                if !ev["message"]["usage"].is_null() {
                    usage = ev["message"]["usage"].clone();
                }
                accumulate_usage(&mut totals, &ev["message"]["usage"]);
            }
            Some("message_update") if !ev["usage"].is_null() => {
                usage = ev["usage"].clone();
                // Do NOT accumulate here: message_update usage is the
                // per-response running total, and summing every delta would
                // count each response N+1 times. Totals come from the
                // message_end events below.
            }
            _ => {}
        }
    }
    Ok((cost, merged_usage(&totals, usage)))
}

/// Sum numeric usage fields (tokens, cost components) seen across the
/// stream; `message_update` and `message_end` each carry their own
/// response's usage, so the attempt's totals are the sum.
fn accumulate_usage(totals: &mut serde_json::Map<String, Value>, usage: &Value) {
    let Some(obj) = usage.as_object() else { return };
    for (k, v) in obj {
        if let Some(n) = v.as_f64() {
            let entry = totals.entry(k.clone()).or_insert(Value::from(0.0));
            if let Some(prev) = entry.as_f64() {
                *entry = Value::from(prev + n);
            }
        }
    }
}

/// The accumulated totals, falling back to the last raw usage object when
/// nothing was accumulated (pi always reports usage per message).
fn merged_usage(totals: &serde_json::Map<String, Value>, last: Value) -> Value {
    if totals.is_empty() {
        return last;
    }
    Value::Object(totals.clone())
}

/// The `KEEL_RESULT` written by the keel extension: `{ exit, output }`.
/// `None` when the file is missing or does not parse (the run ended
/// without a valid keel_submit).
fn read_result(path: &Path) -> Option<(String, Value)> {
    let bytes = std::fs::read(path).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let exit = value["exit"].as_str()?.to_string();
    let output = value.get("output").cloned()?;
    Some((exit, output))
}

/// The `KEEL_QUESTION` written by `keel_ask`: the asked question. `None`
/// when the file is missing or does not parse — an unreadable question
/// falls back to the normal retry, like an invalid keel_submit.
fn read_question(path: &Path) -> Option<Question> {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

/// The relaunch prompt after an answer (spec, "Relanzamiento"): exactly
/// this text with the person's answer in it.
pub fn answer_prompt(answer: &str) -> String {
    format!("The person answered your question:\n\n{answer}\n\nContinue the task.")
}

/// keel-side validation, the one that counts: `exit` must be in the node's
/// `exits` and `output` must satisfy `output_schema`.
fn validate_result(node: &AgentDef, exit: &str, output: &Value) -> std::result::Result<(), String> {
    if !node.exits.iter().any(|e| e == exit) {
        return Err(format!("exit {exit:?} is not in the node's exits"));
    }
    if let Err(errors) = jsonschema::validate(&node.output_schema, output) {
        return Err(errors.to_string());
    }
    Ok(())
}

/// The retry prompt sent on the next attempt, continuing the session.
fn retry_prompt(reason: &str) -> String {
    format!(
        "Your previous run ended without a valid keel_submit: {reason}. Finish the task now by calling keel_submit."
    )
}
