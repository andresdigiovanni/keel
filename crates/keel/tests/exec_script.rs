//! Integration tests for the script step executor (env-var inputs, exit
//! mapping, timeout, JSON output, shebang vs `sh`).

mod common;

use common::{TempDir, new_store};
use keel::exec_script::{ScriptOutcome, run_script};
use keel::model::ScriptDef;
use keel::run_store::{Event, RunStore};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(10);

/// A fresh `nodes/node/` folder; the node's `path` is its `NODE.md` so
/// `script:` files resolve inside the folder, as at runtime. `yaml` is the
/// frontmatter without `type:`.
fn node(yaml: &str) -> (TempDir, ScriptDef) {
    let dir = TempDir::new();
    let node_dir = dir.as_ref().join("nodes/node");
    std::fs::create_dir_all(&node_dir).expect("create node dir");
    let mut def: ScriptDef = serde_yaml::from_str(yaml).expect("parse script node");
    def.path = node_dir.join("NODE.md");
    (dir, def)
}

/// A node whose `run.sh` holds `script`, with `extra` frontmatter.
fn sh_node(script: &str, extra: &str) -> (TempDir, ScriptDef) {
    let (dir, def) = node(&format!("script: run.sh\n{extra}"));
    std::fs::write(
        dir.as_ref().join("nodes/node/run.sh"),
        format!("{script}\n"),
    )
    .expect("write run.sh");
    (dir, def)
}

/// Run `def` as step "go", attempt 1, in a fresh workdir; home, store and
/// workdir are handed back for inspection.
fn exec(
    def: &ScriptDef,
    inputs: &Value,
    timeout: Duration,
) -> (TempDir, RunStore, TempDir, ScriptOutcome) {
    let (home, store) = new_store("exec");
    let wd = TempDir::new();
    let outcome =
        run_script(&store, "go", 0, 1, def, inputs, wd.as_ref(), timeout).expect("run_script");
    (home, store, wd, outcome)
}

// 1. Inputs reach the script as environment variables, not as command text.
#[test]
fn script_receives_inputs_as_env_vars() {
    let (_node, def) = sh_node("echo $KEEL_INPUT_MSG", "");
    let (_, _, _, out) = exec(&def, &json!({"msg": "hi"}), TIMEOUT);
    assert_eq!(out.exit, "done");
    assert!(out.output["stdout"].as_str().unwrap().contains("hi"));
}

// Input names are uppercased with non-alphanumerics mapped to `_`; non-string
// values arrive as compact JSON.
#[test]
fn input_names_are_uppercased_and_values_json_serialized() {
    let (_node, def) = sh_node(r#"echo "$KEEL_INPUT_SPEC_PATH|$KEEL_INPUT_COUNT""#, "");
    let (_, _, _, out) = exec(&def, &json!({"spec path": "a b", "count": 2}), TIMEOUT);
    assert_eq!(out.exit, "done");
    assert_eq!(out.output["stdout"].as_str().unwrap().trim(), "a b|2");
}

// 2. Criterion 9: input values with `;` and `$(…)` never execute in the shell.
#[test]
fn input_values_never_execute_as_shell_syntax() {
    let (_node, def) = sh_node("echo $KEEL_INPUT_MSG", "");
    let (_, _, wd, out) = exec(
        &def,
        &json!({"msg": "a; touch pwned $(touch pwned2)"}),
        TIMEOUT,
    );
    assert_eq!(out.exit, "done");
    assert!(
        out.output["stdout"]
            .as_str()
            .unwrap()
            .contains("a; touch pwned $(touch pwned2)"),
        "the value arrives as data, printed verbatim by echo"
    );
    assert!(!wd.as_ref().join("pwned").exists(), "no injection via `;`");
    assert!(
        !wd.as_ref().join("pwned2").exists(),
        "no injection via `$(…)`"
    );
}

// 3. Mapped exit codes win.
#[test]
fn mapped_exit_codes_win() {
    let (_node, def) = sh_node("exit 101", "exit_codes: {0: done, 101: tests_failed}");
    let (_, _, _, out) = exec(&def, &json!({}), TIMEOUT);
    assert_eq!(out.exit, "tests_failed");
}

// 4. A code outside the map is `failed`.
#[test]
fn unmapped_exit_code_is_failed() {
    let (_node, def) = sh_node("exit 2", "exit_codes: {0: done}");
    let (_, _, _, out) = exec(&def, &json!({}), TIMEOUT);
    assert_eq!(out.exit, "failed");
}

// 5. Timeout kills the process and the exit is `exhausted`, promptly.
#[test]
fn timeout_kills_the_process_and_exhausts() {
    let (_node, def) = sh_node("sleep 5", "");
    let started = Instant::now();
    let (_, _, _, out) = exec(&def, &json!({}), Duration::from_secs(1));
    let elapsed = started.elapsed();
    assert_eq!(out.exit, "exhausted");
    assert!(
        elapsed < Duration::from_secs(3),
        "run_script must return right after the timeout, took {elapsed:?}"
    );
}

/// Whether `pid` still names a live process, given up to 2 s to die.
fn still_alive(pid: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let alive = std::process::Command::new("kill")
            .args(["-0", pid])
            .output()
            .is_ok_and(|o| o.status.success());
        if !alive || Instant::now() >= deadline {
            return alive;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// A timeout kills what the script started too, however deep: a subshell
// and the sleep inside it would otherwise outlive the step.
#[test]
fn timeout_kills_the_processes_the_script_started() {
    let (_node, def) = sh_node(
        "(sleep 30 & echo $! > deep.pid; wait) & echo $! > mid.pid; sleep 30",
        "",
    );
    let (_, _, wd, out) = exec(&def, &json!({}), Duration::from_secs(1));
    assert_eq!(out.exit, "exhausted");
    for file in ["mid.pid", "deep.pid"] {
        let pid = std::fs::read_to_string(wd.as_ref().join(file)).expect(file);
        assert!(
            !still_alive(pid.trim()),
            "{file} ({}) outlived the step",
            pid.trim()
        );
    }
}

// 6. output_format: json — validated against output_schema.
#[test]
fn json_output_validated_against_the_schema() {
    let schema = "output_format: json\noutput_schema:\n  type: object\n  required: [a]";
    let (_node, ok) = sh_node(r#"echo '{"a":1}'"#, schema);
    let (_, _, _, out) = exec(&ok, &json!({}), TIMEOUT);
    assert_eq!(out.exit, "done");
    assert_eq!(out.output, json!({"a": 1}));

    let (_node, wrong) = sh_node(r#"echo '{"b":1}'"#, schema);
    let (_, _, _, out) = exec(&wrong, &json!({}), TIMEOUT);
    assert_eq!(out.exit, "failed");
    let error = out.output["error"].as_str().expect("error in output");
    assert!(
        error.contains("required"),
        "error mentions the schema: {error}"
    );

    let (_node, invalid) = sh_node("echo 'not json'", schema);
    let (_, _, _, out) = exec(&invalid, &json!({}), TIMEOUT);
    assert_eq!(out.exit, "failed");
    assert!(
        out.output["error"]
            .as_str()
            .unwrap()
            .contains("invalid JSON"),
        "error mentions the parse failure"
    );
}

// 7. `script:` with a shebang runs directly; without one, with `sh`.
#[test]
fn script_file_with_shebang_runs_directly() {
    let (dir, def) = node("script: convert.sh");
    let script = dir.as_ref().join("nodes/node/convert.sh");
    std::fs::write(&script, "#!/bin/sh\necho scripted\n").expect("write script");
    let (_, _, _, out) = exec(&def, &json!({}), TIMEOUT);
    assert_eq!(out.exit, "done");
    assert_eq!(out.output["stdout"].as_str().unwrap().trim(), "scripted");
}

#[test]
fn script_file_without_shebang_runs_with_sh() {
    let (dir, def) = node("script: plain.sh");
    std::fs::write(dir.as_ref().join("nodes/node/plain.sh"), "echo plain\n").expect("write script");
    let (_, _, _, out) = exec(&def, &json!({}), TIMEOUT);
    assert_eq!(out.exit, "done");
    assert_eq!(out.output["stdout"].as_str().unwrap().trim(), "plain");
}

// 8. KEEL_RUN_ID / KEEL_ARTIFACTS / KEEL_WORKDIR are exported to the script.
#[test]
fn keel_run_env_vars_are_exported() {
    let (_node, def) = sh_node(
        r#"test -n "$KEEL_WORKDIR" -a -n "$KEEL_RUN_ID" -a -n "$KEEL_ARTIFACTS""#,
        "",
    );
    let (_, _, _, out) = exec(&def, &json!({}), TIMEOUT);
    assert_eq!(out.exit, "done");

    let (_node, id) = sh_node("echo $KEEL_RUN_ID", "");
    let (_, _, _, out) = exec(&id, &json!({}), TIMEOUT);
    assert_eq!(out.output["stdout"].as_str().unwrap().trim(), "exec");

    let (_node, art) = sh_node("echo \"$KEEL_ARTIFACTS\"", "");
    let (_, store, _, out) = exec(&art, &json!({}), TIMEOUT);
    assert_eq!(
        out.output["stdout"].as_str().unwrap().trim(),
        store.artifacts().to_string_lossy()
    );
}

// 9. ProcStarted/ProcExited events with the same pid for that step.
#[test]
fn proc_events_are_emitted_for_the_step() {
    let (_node, def) = sh_node("echo hi", "");
    let (home, store, _, out) = exec(&def, &json!({}), TIMEOUT);
    let _ = home;
    assert_eq!(out.exit, "done");

    let events = store.events().expect("read events");
    let started: Vec<u32> = events
        .iter()
        .filter_map(|ev| match ev {
            Event::ProcStarted { step, pid, .. } if step == "go" => Some(*pid),
            _ => None,
        })
        .collect();
    assert_eq!(started.len(), 1, "exactly one proc_started for step 'go'");
    assert!(
        events.iter().any(|ev| {
            let Event::ProcExited { step, pid } = ev else {
                return false;
            };
            step == "go" && *pid == started[0]
        }),
        "proc_exited with the same pid must follow"
    );
}

// 10. attempt-<n>.out/.err and output.json land in the step dir.
#[test]
fn attempt_files_and_output_json_are_written() {
    let (_node, def) = sh_node("echo hi", "");
    let (_, store) = new_store("files");
    let wd = TempDir::new();
    run_script(&store, "go", 0, 1, &def, &json!({}), wd.as_ref(), TIMEOUT).expect("attempt 1");
    run_script(&store, "go", 0, 2, &def, &json!({}), wd.as_ref(), TIMEOUT).expect("attempt 2");

    let dir = store.steps_dir("go", 0);
    assert_eq!(
        std::fs::read_to_string(dir.join("attempt-1.out")).expect("attempt-1.out"),
        "hi\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("attempt-2.out")).expect("attempt-2.out"),
        "hi\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("attempt-1.err")).expect("attempt-1.err"),
        ""
    );
    let record: Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("output.json")).expect("output.json"),
    )
    .expect("parse output.json");
    assert_eq!(record["exit_code"], json!(0));
    assert_eq!(record["exit"], "done");
    assert_eq!(record["stdout"], "hi\n");
    assert_eq!(record["stderr"], "");
}
