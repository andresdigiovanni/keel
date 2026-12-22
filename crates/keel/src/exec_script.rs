//! Script step executor (spec, "Nodo script").
//!
//! Runs a script node's `script:` file in the run's working
//! directory, passes inputs as environment variables (`KEEL_INPUT_<NAME>`,
//! never as command text — no templates, so an input value with `;` or `$(…)`
//! cannot execute), captures stdout/stderr into the step directory, maps the
//! exit code against the node's `exit_codes`, enforces a timeout and, for
//! `output_format: json`, validates stdout against `output_schema`.

use crate::child::{capture_file, run_child};
use crate::model::{OutputFormat, ScriptDef};
use crate::run_store::RunStore;
use anyhow::{Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The result of [`run_script`].
#[derive(Debug)]
pub struct ScriptOutcome {
    /// The exit mapped from `exit_codes`; `"exhausted"` on timeout,
    /// `"failed"` for an unmapped code or invalid output.
    pub exit: String,
    /// `{ stdout, stderr }` for text output, or the validated JSON (plus
    /// `stdout`/`stderr`/`error` keys) for `output_format: json`.
    pub output: Value,
}

/// Run one attempt of a script node and record it in the run store.
///
/// `timeout` is the step's resolved limit. Only keel's own failures (spawn,
/// store I/O) return `Err`; a failed, timed-out or invalid-output script is a
/// normal outcome, never an error.
#[allow(clippy::too_many_arguments)]
pub fn run_script(
    run: &RunStore,
    step: &str,
    iteration: u32,
    attempt: u32,
    node: &ScriptDef,
    inputs: &Value,
    workdir: &Path,
    timeout: Duration,
) -> Result<ScriptOutcome> {
    let mut command = command_for(node, workdir)?;

    command
        .envs(input_envs(inputs))
        .env("KEEL_RUN_ID", run.run_id())
        .env("KEEL_ARTIFACTS", run.artifacts())
        .env("KEEL_WORKDIR", workdir);

    let dir = run.steps_dir(step, iteration);
    let stdout_path = dir.join(format!("attempt-{attempt}.out"));
    let stderr_path = dir.join(format!("attempt-{attempt}.err"));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(capture_file(&stdout_path)?))
        .stderr(Stdio::from(capture_file(&stderr_path)?));

    let status = match run_child(run, step, "script", &mut command, timeout) {
        // The system refuses the environment: running the step again never
        // helps, so it is the step's failure and not keel's.
        Err(e) if is_too_long(&e) => {
            return Ok(failed_value(
                String::new(),
                String::new(),
                too_long_message(inputs),
            ));
        }
        status => status?,
    };

    let stdout = read_capture(&stdout_path)?;
    let stderr = read_capture(&stderr_path)?;
    let code = status.and_then(|s| s.code());

    let outcome = match status {
        None => ScriptOutcome {
            exit: "exhausted".to_string(),
            output: serde_json::json!({ "stdout": stdout, "stderr": stderr }),
        },
        Some(_) => outcome_for_code(node, code, stdout.clone(), stderr.clone()),
    };

    let mut record = serde_json::json!({
        "exit_code": code,
        "exit": outcome.exit,
        "stdout": stdout,
        "stderr": stderr,
    });
    if node.output_format == OutputFormat::Json {
        record["output"] = outcome.output.clone();
    }
    let path = dir.join("output.json");
    std::fs::write(&path, serde_json::to_string_pretty(&record)?)
        .with_context(|| format!("failed to write {}", path.display()))?;

    Ok(outcome)
}

/// Whether a spawn failed because its arguments and environment are too big.
fn is_too_long(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::ArgumentListTooLong)
}

fn too_long_message(inputs: &Value) -> String {
    let largest = input_envs(inputs)
        .into_iter()
        .max_by_key(|(_, value)| value.len())
        .map(|(name, value)| format!(" ({name} is the largest, {} KiB)", value.len() / 1024))
        .unwrap_or_default();
    format!(
        "the inputs are too big for environment variables{largest}: write the text to a file under run.artifacts and pass its path"
    )
}

/// Build the command for the node: `script:` relative to the node file's
/// directory (executed directly with a shebang, with `sh` without one),
/// with no rendering: the executor never interpolates anything.
fn command_for(node: &ScriptDef, workdir: &Path) -> Result<Command> {
    let script_path = node.script_path().context("script node has no script")?;
    let bytes = std::fs::read(&script_path)
        .with_context(|| format!("failed to read script {}", script_path.display()))?;
    let mut command = if bytes.starts_with(b"#!") {
        // The node ships the shebang, but nothing guarantees the executable
        // bit (the run store copies the workflow as-is); set it so the
        // direct spawn does not fail with EACCES.
        make_executable(&script_path)?;
        Command::new(&script_path)
    } else {
        let mut sh = Command::new("sh");
        sh.arg(&script_path);
        sh
    };
    command.current_dir(workdir);
    Ok(command)
}

/// `KEEL_INPUT_<NAME>` entries for every input; string values as-is, others
/// as compact JSON. The process environment of keel is inherited on top.
fn input_envs(inputs: &Value) -> Vec<(String, String)> {
    let Some(map) = inputs.as_object() else {
        return Vec::new();
    };
    map.iter()
        .map(|(name, value)| {
            let value = match value {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            (input_env_name(name), value)
        })
        .collect()
}

/// The variable an input reaches a script as: `KEEL_INPUT_` plus the name
/// uppercased, with every non-alphanumeric character replaced by `_`.
pub(crate) fn input_env_name(name: &str) -> String {
    let key: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("KEEL_INPUT_{key}")
}

/// The mapped outcome for an exit code; the JSON format parses and validates
/// stdout around the mapping, failing with `output.error` on bad output.
fn outcome_for_code(
    node: &ScriptDef,
    code: Option<i32>,
    stdout: String,
    stderr: String,
) -> ScriptOutcome {
    let Some(code) = code else {
        // Killed by a signal keel did not order (the watchdog's own kill maps
        // to `exhausted` before reaching here): treat as failed.
        return failed_value(stdout, stderr, "terminated by signal".to_string());
    };
    let exit = node
        .exit_codes
        .get(&code)
        .cloned()
        .unwrap_or_else(|| "failed".to_string());
    if node.output_format == OutputFormat::Json && exit != "failed" {
        let parsed: Value = match serde_json::from_str(&stdout) {
            Ok(v) => v,
            Err(err) => {
                return failed_value(stdout, stderr, format!("invalid JSON: {err}"));
            }
        };
        if let Some(schema) = &node.output_schema
            && let Err(errors) = jsonschema::validate(schema, &parsed)
        {
            return failed_value(stdout, stderr, errors.to_string());
        }
        return ScriptOutcome {
            exit,
            output: parsed,
        };
    }
    ScriptOutcome {
        exit,
        output: serde_json::json!({ "stdout": stdout, "stderr": stderr }),
    }
}

/// A `failed` outcome carrying `{ stdout, stderr, error }`.
fn failed_value(stdout: String, stderr: String, error: String) -> ScriptOutcome {
    ScriptOutcome {
        exit: "failed".to_string(),
        output: serde_json::json!({ "stdout": stdout, "stderr": stderr, "error": error }),
    }
}

/// Read a capture file back, lossily (non-UTF-8 output is kept as replacement
/// characters rather than failing the step).
fn read_capture(path: &PathBuf) -> Result<String> {
    let bytes =
        std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Set the executable bit on `path` (a shebang script runs directly).
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)
        .with_context(|| format!("failed to stat {}", path.display()))?
        .permissions();
    perms.set_mode(perms.mode() | 0o111);
    std::fs::set_permissions(path, perms)
        .with_context(|| format!("failed to chmod {}", path.display()))?;
    Ok(())
}
