//! Integration tests for the pi agent runner: attempts, session resume,
//! keel-side validation of `keel_submit` results, timeout and cost tracking
//! (spec, "Invocación de pi por intento", "Intento fallido", "Timeout").
//!
//! All tests run against a fake `pi` shell script passed via `pi_bin`; the
//! one `#[ignore]` test at the bottom runs against the real pi and is gated
//! by `KEEL_E2E=1` (the coordinator runs it with credentials).

mod common;

use common::{TempDir, make_executable, new_store};
use keel::exec_pi::{Question, answer_prompt, run_agent};
use keel::model::{AgentDef, Limits, Resolved};
use keel::run_store::{Event, RunStore};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(10);
/// The per-attempt timeout of a test whose fake writes a question or a
/// result and then hangs until the timeout kills it. Starting a `sh` and
/// writing a file took up to 636 ms on a loaded machine (load average 38,
/// 200 runs; median 36 ms); a timeout that fires before the write turns
/// these tests into tests of a fake that never wrote.
const TIMEOUT_AFTER_WRITE: Duration = Duration::from_secs(5);

/// What a fake pi does on its first invocation: submit the result (`None`),
/// end without submitting, or write `$KEEL_QUESTION` (well-formed or not).
#[derive(Clone, Copy)]
enum FirstCall {
    NoSubmit,
    /// Write this text to `$KEEL_QUESTION` instead of submitting. The
    /// write is guarded: only a node that may ask is given the variable.
    Ask(&'static str),
    /// Write this text to `$KEEL_QUESTION`, then hang until the timeout
    /// kills the process (pi never exits on its own after the question).
    AskThenHang(&'static str),
    /// Write this text to `$KEEL_QUESTION` and the valid `result_json` in
    /// one call (a batch calling both keel_ask and keel_submit).
    AskAndSubmit(&'static str),
    /// Write this text to `$KEEL_QUESTION` and the valid `result_json` in
    /// one call, then hang until the timeout kills the process (the batch
    /// also held a call pi rejects before the gate, so pi does not exit).
    AskAndSubmitThenHang(&'static str),
    /// Write this text to `question.json` next to `$KEEL_SPEC` (the path
    /// a shell command can reach without `$KEEL_QUESTION`) instead of
    /// submitting, and log `kq=<$KEEL_QUESTION or unset>`.
    AskBesideSpec(&'static str),
}

/// Create a fake pi script in a fresh temp dir, with the scenario baked in:
/// - `result_json`: what a submitting run writes to $KEEL_RESULT.
/// - `first`: what the first invocation does (marker file, like
///   `no_submit_first` before).
/// - `sleep`: hang for 30s before doing anything (for the timeout test).
///
/// Returns the script's directory (it doubles as $KEEL_HOME for the call)
/// and the path to the invocation log.
fn fake_pi(result_json: &str, first: Option<FirstCall>, sleep: bool) -> (TempDir, PathBuf) {
    let dir = TempDir::new();
    let script = dir.as_ref().join("pi");
    let log = dir.as_ref().join("invocations.log");
    let marker = dir.as_ref().join("first-call-done");
    let sleep_line = if sleep { "sleep 30" } else { ":" };
    let no_submit = match first {
        Some(FirstCall::NoSubmit) => format!(
            "if [ ! -f {marker} ]; then\n  touch {marker}\n  echo '{{\"type\":\"agent_settled\",\"aborted\":false}}'\n  exit 0\nfi\n",
            marker = shell_quote(&marker),
        ),
        Some(FirstCall::Ask(question)) => format!(
            "if [ ! -f {marker} ]; then\n  touch {marker}\n  [ -n \"$KEEL_QUESTION\" ] && printf '%s' '{question}' > \"$KEEL_QUESTION\"\n  echo '{{\"type\":\"agent_settled\",\"aborted\":false}}'\n  exit 0\nfi\n",
            marker = shell_quote(&marker),
        ),
        Some(FirstCall::AskThenHang(question)) => format!(
            "if [ ! -f {marker} ]; then\n  touch {marker}\n  [ -n \"$KEEL_QUESTION\" ] && printf '%s' '{question}' > \"$KEEL_QUESTION\"\n  sleep 30\nfi\n",
            marker = shell_quote(&marker),
        ),
        Some(FirstCall::AskAndSubmit(question)) => format!(
            "if [ ! -f {marker} ]; then\n  touch {marker}\n  [ -n \"$KEEL_QUESTION\" ] && printf '%s' '{question}' > \"$KEEL_QUESTION\"\n  echo '{{\"type\":\"agent_settled\",\"aborted\":false}}'\n  printf '%s' '{result_json}' > \"$KEEL_RESULT\"\n  exit 0\nfi\n",
            marker = shell_quote(&marker),
            result_json = result_json.replace('\'', r#"'\''"#),
        ),
        Some(FirstCall::AskAndSubmitThenHang(question)) => format!(
            "if [ ! -f {marker} ]; then\n  touch {marker}\n  [ -n \"$KEEL_QUESTION\" ] && printf '%s' '{question}' > \"$KEEL_QUESTION\"\n  printf '%s' '{result_json}' > \"$KEEL_RESULT\"\n  sleep 30\nfi\n",
            marker = shell_quote(&marker),
            result_json = result_json.replace('\'', r#"'\''"#),
        ),
        Some(FirstCall::AskBesideSpec(question)) => format!(
            "if [ ! -f {marker} ]; then\n  touch {marker}\n  echo \"kq=${{KEEL_QUESTION:-unset}}\" >> {log}\n  printf '%s' '{question}' > \"$(dirname \"$KEEL_SPEC\")/question.json\"\n  echo '{{\"type\":\"agent_settled\",\"aborted\":false}}'\n  exit 0\nfi\n",
            marker = shell_quote(&marker),
            log = shell_quote(&log),
        ),
        None => String::new(),
    };
    std::fs::write(
        &script,
        format!(
            r#"#!/bin/sh
echo "$* $(cat) [cwd: $(pwd)]" >> {log}
{sleep_line}
echo '{{"type":"session","version":3,"id":"sess-1"}}'
{no_submit}echo '{{"type":"message_update","usage":{{"cost":{{"total":0.01}}}}}}'
echo '{{"type":"message_end","message":{{"role":"assistant","usage":{{"cost":{{"total":0.01}}}}}}}}'
echo '{{"type":"agent_settled","aborted":false}}'
printf '%s' '{result_json}' > "$KEEL_RESULT"
exit 0
"#,
            log = shell_quote(&log),
            sleep_line = sleep_line,
            no_submit = no_submit,
            result_json = result_json.replace('\'', r#"'\''"#),
        ),
    )
    .expect("write fake pi");
    make_executable(&script);
    (dir, log)
}

/// Single-quote a path for the shell.
fn shell_quote(p: &Path) -> String {
    format!("'{}'", p.display())
}

/// A minimal agent node built in code (no YAML).
fn agent(exits: &[&str], output_schema: Value) -> AgentDef {
    AgentDef {
        path: PathBuf::from("/tmp/keel-test/nodes/node.md"),
        description: None,
        inputs: Default::default(),
        tools: None,
        ask: None,
        skills: Vec::new(),
        mcp: Default::default(),
        context_files: true,
        exits: exits.iter().map(|s| s.to_string()).collect(),
        output_schema,
        limits: None,
        body: String::new(),
    }
}

fn resolved(max_attempts: u32) -> Resolved {
    Resolved {
        model: "anthropic/claude-haiku-4-5".to_string(),
        thinking: None,
        ask: false,
        // Built via Deserialize: Limits keeps private presence markers, so
        // a struct literal outside the crate is not possible.
        limits: serde_yaml::from_str(&format!("max_attempts: {max_attempts}"))
            .expect("parse limits"),
    }
}

/// Run `run_agent` as step "go" with a fake pi for the given scenario.
/// Returns the run home (keep it alive: the store's files live under it),
/// the store, the outcome and the fake pi's invocation log.
fn run_with_fake(
    result_json: &str,
    first: Option<FirstCall>,
    sleep: bool,
    node: &AgentDef,
    res: &Resolved,
    session: &str,
    timeout: Duration,
) -> (TempDir, RunStore, keel::exec_pi::PiOutcome, String) {
    let (pi_dir, log) = fake_pi(result_json, first, sleep);
    let (home, store) = new_store("exec-pi");
    let wd = TempDir::new();
    let outcome = run_agent(
        pi_dir.as_ref(),
        &store,
        "go",
        0,
        node,
        res,
        "Do the thing.".to_string(),
        session,
        wd.as_ref(),
        timeout,
        Some(&pi_dir.as_ref().join("pi")),
    )
    .expect("run_agent");
    // A fake killed by the timeout before its first line leaves no log.
    let log_text = std::fs::read_to_string(&log).unwrap_or_default();
    (home, store, outcome, log_text)
}

/// 1. Valid submission on the first attempt.
#[test]
fn valid_submission_on_first_attempt() {
    let node = agent(&["done"], json!({"type": "object"}));
    let res = resolved(2);
    let (_home, _st, outcome, log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        None,
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    assert_eq!(outcome.exit, "done");
    assert_eq!(outcome.output, Some(json!({"word": "hi"})));
    assert_eq!(outcome.attempts, 1);
    assert!(
        (outcome.cost_usd - 0.01).abs() < 1e-9,
        "cost {}",
        outcome.cost_usd
    );
    assert_eq!(log.lines().count(), 1, "one pi invocation");
}

/// 2. No keel_submit on attempt 1, valid on attempt 2: the retry continues
///    the session and the retry prompt names the failure.
#[test]
fn retry_after_missing_submit_continues_session() {
    let node = agent(&["done"], json!({"type": "object"}));
    let res = resolved(2);
    let (_home, _st, outcome, log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        Some(FirstCall::NoSubmit),
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    assert_eq!(outcome.exit, "done");
    assert_eq!(outcome.attempts, 2);
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(
        lines[1].contains("--session-id go-sess"),
        "second invocation continues the session: {}",
        lines[1]
    );
    assert!(
        lines[1].contains("without a valid keel_submit"),
        "retry prompt explains the failure: {}",
        lines[1]
    );
}

/// 3. keel's validation (not pi's): an exit outside the node's `exits` is
///    rejected on every attempt; the retry reason says the result did not
///    validate.
#[test]
fn keel_validates_the_result_not_pi() {
    let node = agent(&["done"], json!({"type": "object"}));
    let res = resolved(2);
    let (_home, _st, outcome, log) = run_with_fake(
        r#"{"exit":"banana","output":{"word":"hi"}}"#,
        None,
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    assert_eq!(outcome.exit, "exhausted");
    assert_eq!(outcome.output, None);
    assert_eq!(outcome.attempts, 2);
    let second = log.lines().nth(1).expect("second invocation");
    assert!(
        second.contains("did not validate"),
        "retry reason names validation: {}",
        second
    );
    assert!(
        second.contains("--session-id go-sess"),
        "retry continues the session: {}",
        second
    );
}

/// 4. Cost accumulates across attempts (0.01 per assistant message_end).
#[test]
fn cost_accumulates_across_attempts() {
    let node = agent(&["done"], json!({"type": "object"}));
    let res = resolved(2);
    let (_home, _st, outcome, _log) = run_with_fake(
        r#"{"exit":"banana","output":{}}"#,
        None,
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    assert_eq!(outcome.attempts, 2);
    assert!(
        (outcome.cost_usd - 0.02).abs() < 1e-9,
        "cost {}",
        outcome.cost_usd
    );
}

/// 4b. A retry is recorded before the next attempt, with the retry reason.
#[test]
fn a_retry_is_recorded_with_its_attempt_and_reason() {
    let node = agent(&["done"], json!({"type": "object"}));
    let res = resolved(2);
    let (_home, store, outcome, _log) = run_with_fake(
        r#"{"exit":"banana","output":{}}"#,
        None,
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    assert_eq!(outcome.attempts, 2);
    let retries: Vec<(u32, String)> = store
        .events()
        .unwrap()
        .into_iter()
        .filter_map(|ev| match ev {
            keel::run_store::Event::StepRetry {
                step,
                attempt,
                reason,
                ..
            } if step == "go" => Some((attempt, reason)),
            _ => None,
        })
        .collect();
    assert_eq!(retries.len(), 1, "{retries:?}");
    assert_eq!(retries[0].0, 2);
    assert!(
        retries[0]
            .1
            .starts_with("the submitted result did not validate: "),
        "{retries:?}"
    );
}

/// 4c. The no-submit retry branch records its own reason: attempt 1 ends
///     without calling keel_submit (exit 0, no result), attempt 2 submits.
#[test]
fn a_no_submit_retry_records_the_run_ended_without_submitting() {
    let node = agent(&["done"], json!({"type": "object"}));
    let res = resolved(2);
    let (_home, store, outcome, _log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        Some(FirstCall::NoSubmit),
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    assert_eq!(outcome.exit, "done");
    assert_eq!(outcome.attempts, 2);
    let retries: Vec<(u32, String)> = store
        .events()
        .unwrap()
        .into_iter()
        .filter_map(|ev| match ev {
            keel::run_store::Event::StepRetry {
                step,
                attempt,
                reason,
                ..
            } if step == "go" => Some((attempt, reason)),
            _ => None,
        })
        .collect();
    assert_eq!(retries.len(), 1, "{retries:?}");
    assert_eq!(
        retries[0],
        (2, "the run ended without calling keel_submit".to_string()),
        "{retries:?}"
    );
}

/// 5. Timeout: a hanging pi is killed promptly. Binding decision: the
///    timeout consumes all remaining attempts at once (no retry after a
///    timeout — the retry prompt would make no sense because the task stayed
///    alive), so the outcome is exhausted after a single attempt.
#[test]
fn timeout_exhausts_without_retrying() {
    let node = agent(&["done"], json!({"type": "object"}));
    let res = resolved(2);
    let start = Instant::now();
    let (_home, store, outcome, _log) = run_with_fake(
        "{}",
        None,
        true,
        &node,
        &res,
        "go-sess",
        Duration::from_millis(500),
    );
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "returned promptly"
    );
    assert_eq!(outcome.exit, "exhausted");
    assert_eq!(outcome.output, None);
    assert_eq!(outcome.attempts, 1);
    // One spawn: counted from keel's own events, since the fake may be
    // killed before it logs anything.
    let spawns = store
        .events()
        .expect("read events")
        .iter()
        .filter(|e| matches!(e, Event::ProcStarted { step, .. } if step == "go"))
        .count();
    assert_eq!(spawns, 1, "timeout does not retry");
}

/// 6. ProcStarted+ProcExited per attempt (2 pairs with 2 attempts).
#[test]
fn proc_events_are_emitted_per_attempt() {
    let node = agent(&["done"], json!({"type": "object"}));
    let res = resolved(2);
    let (_home, store, _outcome, _log) = run_with_fake(
        r#"{"exit":"banana","output":{}}"#,
        None,
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    let events = store.events().expect("read events");
    let started = events
        .iter()
        .filter(|e| matches!(e, Event::ProcStarted { step, .. } if step == "go"))
        .count();
    let exited = events
        .iter()
        .filter(|e| matches!(e, Event::ProcExited { step, .. } if step == "go"))
        .count();
    assert_eq!(started, 2);
    assert_eq!(exited, 2);
}

/// 7. attempt-1.jsonl, attempt-2.jsonl, spec.json and result.json land in
///    the step dir with plausible content.
#[test]
fn attempt_files_are_written() {
    let node = agent(&["done"], json!({"type": "object"}));
    let res = resolved(2);
    let (_home, store, _outcome, _log) = run_with_fake(
        r#"{"exit":"banana","output":{}}"#,
        None,
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    let dir = store.steps_dir("go", 0);
    let a1 = std::fs::read_to_string(dir.join("attempt-1.jsonl")).expect("attempt-1.jsonl");
    let a2 = std::fs::read_to_string(dir.join("attempt-2.jsonl")).expect("attempt-2.jsonl");
    let spec = std::fs::read_to_string(dir.join("spec.json")).expect("spec.json");
    let result = std::fs::read_to_string(dir.join("result.json")).expect("result.json");
    assert!(a1.contains("sess-1"));
    assert!(a1.contains("agent_settled"));
    assert!(a2.contains("sess-1"));
    assert!(!spec.is_empty());
    assert!(result.contains("banana"));
}

/// 8. Flag building: `-e builtin:mcp` and `mcp__<srv>__*` only with mcp,
///    `--tools keel_submit` alone for `tools: []`, `--no-context-files` when
///    declared, `--skill` with the resolved path.
#[test]
fn flags_follow_the_node_declaration() {
    let res = resolved(2);
    let good = r#"{"exit":"done","output":{"word":"hi"}}"#;

    // With mcp: the mcp, codemode and tool-search builtins, and the
    // normalized server tool.
    let mut node = agent(&["done"], json!({"type": "object"}));
    node.mcp
        .insert("wiki".to_string(), vec!["get*".to_string()]);
    let (_h, _st, o, log) = run_with_fake(good, None, false, &node, &res, "go-sess", TIMEOUT);
    assert_eq!(o.exit, "done");
    assert!(
        log.contains("-e builtin:mcp -e builtin:codemode -e builtin:tool-search"),
        "log: {log}"
    );
    assert!(log.contains("mcp__wiki__*"), "log: {log}");

    // Without mcp: no builtin:mcp.
    let node = agent(&["done"], json!({"type": "object"}));
    let (_h, _st, _o, log) = run_with_fake(good, None, false, &node, &res, "go-sess", TIMEOUT);
    assert!(!log.contains("builtin:mcp"), "log: {log}");

    // tools: [] → only keel_submit.
    let mut node = agent(&["done"], json!({"type": "object"}));
    node.tools = Some(Vec::new());
    let (_h, _st, _o, log) = run_with_fake(good, None, false, &node, &res, "go-sess", TIMEOUT);
    assert!(
        log.contains(" --tools keel_submit "),
        "tools keel_submit only: {log}"
    );

    // context_files: false → --no-context-files.
    let mut node = agent(&["done"], json!({"type": "object"}));
    node.context_files = false;
    let (_h, _st, _o, log) = run_with_fake(good, None, false, &node, &res, "go-sess", TIMEOUT);
    assert!(log.contains("--no-context-files"), "log: {log}");

    // skills → --skill <resolved path>.
    let mut node = agent(&["done"], json!({"type": "object"}));
    node.skills = vec!["skills/rust".to_string()];
    let (_h, _st, _o, log) = run_with_fake(good, None, false, &node, &res, "go-sess", TIMEOUT);
    assert!(
        log.contains("--skill /tmp/keel-test/nodes/skills/rust"),
        "skill path resolved against the node file: {log}"
    );
}

/// Run `run_agent` once as step "go" with a submitting fake pi; returns the
/// store (its files live in the home temp dir, which stays alive) and the
/// step dir holding `spec.json`.
fn run_once(
    pi_dir: &TempDir,
    log: &Path,
    node: &AgentDef,
) -> (TempDir, RunStore, std::path::PathBuf, String) {
    let res = resolved(2);
    let (home, store) = new_store("exec-pi-mcp");
    let wd = TempDir::new();
    let outcome = run_agent(
        pi_dir.as_ref(),
        &store,
        "go",
        0,
        node,
        &res,
        "Do the thing.".to_string(),
        "go-sess",
        wd.as_ref(),
        TIMEOUT,
        Some(&pi_dir.as_ref().join("pi")),
    )
    .expect("run_agent");
    assert_eq!(outcome.exit, "done");
    let argv = std::fs::read_to_string(log).unwrap();
    let step_dir = store.steps_dir("go", 0);
    (home, store, step_dir, argv)
}

/// 8b. A node with `mcp:` loads the mcp, codemode and tool-search builtins,
/// lists the normalized server tools, and the spec carries the allowlist
/// the extension gates on.
#[test]
fn a_node_with_mcp_loads_codemode_and_tool_search_and_declares_its_servers() {
    let (dir, log) = fake_pi(r#"{"exit":"done","output":{}}"#, None, false);
    let mut node = agent(&["done"], json!({ "type": "object" }));
    node.mcp
        .insert("my-srv".to_string(), vec!["get*".to_string()]);
    let (_home, _store, step_dir, argv) = run_once(&dir, &log, &node);
    assert!(
        argv.contains("-e builtin:mcp -e builtin:codemode -e builtin:tool-search"),
        "{argv}"
    );
    assert!(
        argv.contains("--tools keel_submit,read,grep,find,ls,codemode,tool_search,mcp__my_srv__*"),
        "{argv}"
    );
    let spec: Value =
        serde_json::from_str(&std::fs::read_to_string(step_dir.join("spec.json")).unwrap())
            .unwrap();
    assert_eq!(spec["mcp"], json!({ "my-srv": ["get*"] }));
    assert_eq!(
        spec["tools"],
        json!(["read", "grep", "find", "ls", "codemode", "tool_search"])
    );
}

/// 8c. A node without `mcp:` loads no mcp builtins and keeps the default
/// tool list.
#[test]
fn a_node_without_mcp_loads_no_mcp_builtins() {
    let (dir, log) = fake_pi(r#"{"exit":"done","output":{}}"#, None, false);
    let node = agent(&["done"], json!({ "type": "object" }));
    let (_home, _store, _step_dir, argv) = run_once(&dir, &log, &node);
    assert!(!argv.contains("builtin:"), "{argv}");
    assert!(
        argv.contains("--tools keel_submit,read,grep,find,ls "),
        "{argv}"
    );
}

/// 8c'. A prompt that starts with `-` reaches pi as a message, not as an
/// option: the fake pi parses its arguments as pi does, failing on an
/// unknown option and taking everything after `--` as messages.
#[test]
fn a_prompt_starting_with_a_dash_reaches_pi_as_a_message() {
    let dir = TempDir::new();
    let script = dir.as_ref().join("pi");
    std::fs::write(
        &script,
        r#"#!/bin/sh
# Flags keel passes that take a value; everything else starting with '-' is a
# bare flag pi knows, except a lone unknown one, which pi rejects.
while [ $# -gt 0 ]; do
  case "$1" in
    --) shift; break ;;
    --mode|--model|-e|--tools|--skill|--session-dir|--session-id|--thinking) shift 2 ;;
    --no-extensions|--no-skills|--no-approve|--no-prompt-templates|--no-context-files) shift ;;
    -*) echo "Error: Unknown option: $1" >&2; exit 1 ;;
    *) shift ;;
  esac
done
echo '{"type":"session","version":3,"id":"sess-1"}'
echo '{"type":"agent_settled","aborted":false}'
printf '%s' '{"exit":"done","output":{}}' > "$KEEL_RESULT"
"#,
    )
    .unwrap();
    make_executable(&script);
    let node = agent(&["done"], json!({ "type": "object" }));
    let (_home, store) = new_store("exec-pi-dash");
    let wd = TempDir::new();
    let outcome = run_agent(
        dir.as_ref(),
        &store,
        "go",
        0,
        &node,
        &resolved(1),
        "- read the rules first".to_string(),
        "go-sess",
        wd.as_ref(),
        TIMEOUT,
        Some(&script),
    )
    .expect("run_agent");
    assert_eq!(outcome.exit, "done");
}

/// 8d. `~/` entries resolve against $HOME, absolute entries are used as
///     written, anything else stays relative to the node's file.
#[test]
fn a_skill_entry_starting_with_tilde_resolves_against_home() {
    let p = keel::exec_pi::resolve_skill(
        Path::new("/wf/nodes/a/NODE.md"),
        "~/.agents/skills/dev-testing",
        Some(Path::new("/Users/me")),
    );
    assert_eq!(p, PathBuf::from("/Users/me/.agents/skills/dev-testing"));
}

#[test]
fn an_absolute_skill_entry_is_used_as_written() {
    let p = keel::exec_pi::resolve_skill(
        Path::new("/wf/nodes/a/NODE.md"),
        "/opt/skills/x",
        Some(Path::new("/Users/me")),
    );
    assert_eq!(p, PathBuf::from("/opt/skills/x"));
}

#[test]
fn a_relative_skill_entry_stays_relative_to_the_node_file() {
    let p = keel::exec_pi::resolve_skill(
        Path::new("/wf/nodes/a/NODE.md"),
        "skills/rust",
        Some(Path::new("/Users/me")),
    );
    assert_eq!(p, PathBuf::from("/wf/nodes/a/skills/rust"));
}

/// 8e. A `~/` skill entry reaches pi as `--skill $HOME/<rest>` (the real
///     $HOME of this process; no environment mutation).
#[test]
fn a_tilde_skill_entry_reaches_pi_against_the_real_home() {
    let home = std::env::var_os("HOME").expect("HOME is set for the test");
    let mut node = agent(&["done"], json!({"type": "object"}));
    node.skills = vec!["~/.agents/skills/dev-testing".to_string()];
    let res = resolved(2);
    let (_h, _st, _o, log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        None,
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    let expected = format!(
        "--skill {}",
        Path::new(&home)
            .join(".agents/skills/dev-testing")
            .display()
    );
    assert!(log.contains(&expected), "expected {expected} in log: {log}");
}

/// 9. A session passed in (resume / session: continue) is used on the very
///    first invocation.
#[test]
fn provided_session_is_used_on_first_invocation() {
    let node = agent(&["done"], json!({"type": "object"}));
    let res = resolved(2);
    let (_home, _st, _outcome, log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        None,
        false,
        &node,
        &res,
        "prev-sess",
        TIMEOUT,
    );
    let first = log.lines().next().expect("first invocation");
    assert!(
        first.contains("--session-id prev-sess"),
        "first invocation continues the session: {first}"
    );
}

/// 10. The spec.json the extension reads carries exits, output_schema and
///     mcp.
#[test]
fn spec_json_carries_the_node_contract() {
    let mut node = agent(
        &["done"],
        json!({"type": "object", "properties": {"word": {"type": "string"}}, "required": ["word"]}),
    );
    node.mcp
        .insert("wiki".to_string(), vec!["get*".to_string()]);
    let res = resolved(2);
    let (_home, store, _outcome, _log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        None,
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    let dir = store.steps_dir("go", 0);
    let spec: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("spec.json")).expect("spec.json"))
            .expect("parse spec.json");
    assert_eq!(spec["exits"], json!(["done"]));
    assert_eq!(spec["mcp"]["wiki"], json!(["get*"]));
    assert_eq!(spec["output_schema"]["required"], json!(["word"]));
}

/// 11. An attempt that ends by writing `$KEEL_QUESTION` returns the
///     question: no exit, no output, and it is not a failed attempt.
#[test]
fn an_attempt_ending_in_keel_ask_returns_the_question() {
    let node = agent(&["done"], json!({"type": "object"}));
    let mut res = resolved(2);
    res.ask = true;
    let (_home, _st, outcome, log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        Some(FirstCall::Ask(
            r#"{"question":"Which db?","options":["pg","sqlite"]}"#,
        )),
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    assert_eq!(
        outcome.question,
        Some(Question {
            question: "Which db?".to_string(),
            options: vec!["pg".to_string(), "sqlite".to_string()],
        })
    );
    assert_eq!(outcome.exit, "");
    assert_eq!(outcome.output, None);
    assert_eq!(outcome.attempts, 1, "a question is not a failed attempt");
    assert_eq!(log.lines().count(), 1);
    assert!(log.contains("--tools keel_submit,keel_ask,"), "{log}");
}

/// 11b. A question without options deserializes with an empty `options`.
#[test]
fn a_question_without_options_reads_with_empty_options() {
    let node = agent(&["done"], json!({"type": "object"}));
    let mut res = resolved(2);
    res.ask = true;
    let (_home, _st, outcome, _log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        Some(FirstCall::Ask(r#"{"question":"Which db?"}"#)),
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    assert_eq!(
        outcome.question,
        Some(Question {
            question: "Which db?".to_string(),
            options: Vec::new(),
        })
    );
}

/// 11c. A node that may not ask cannot park on a question: a question
///      file is not read for it (a shell command can write one next to
///      `$KEEL_SPEC`), so the attempt without a submit fails and retries;
///      and it is not given `$KEEL_QUESTION`, the easy path to one.
#[test]
fn a_node_that_may_not_ask_cannot_park_on_a_question() {
    let node = agent(&["done"], json!({"type": "object"}));
    let res = resolved(2); // ask: false
    let (_home, _st, outcome, log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        Some(FirstCall::AskBesideSpec(r#"{"question":"x"}"#)),
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    assert_eq!(outcome.question, None);
    assert_eq!(outcome.exit, "done");
    assert_eq!(outcome.attempts, 2);
    assert!(
        log.contains("kq=unset"),
        "a non-asking node must not get KEEL_QUESTION: {log}"
    );
}

/// 11d. A question written before the per-attempt timeout is not lost:
///      pi can keep the attempt alive past the timeout after the question
///      (calls it rejects before the gate do not end the batch), so the
///      timeout ends in the question, not in `exhausted`.
#[test]
fn a_question_written_before_the_timeout_is_returned_not_lost() {
    let node = agent(&["done"], json!({"type": "object"}));
    let mut res = resolved(2);
    res.ask = true;
    let start = Instant::now();
    let (_home, _st, outcome, _log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        Some(FirstCall::AskThenHang(r#"{"question":"Which db?"}"#)),
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT_AFTER_WRITE,
    );
    assert!(
        start.elapsed() < TIMEOUT_AFTER_WRITE + Duration::from_secs(5),
        "returned at the timeout, not after the fake's 30 s hang"
    );
    assert_eq!(
        outcome.question,
        Some(Question {
            question: "Which db?".to_string(),
            options: Vec::new(),
        })
    );
    assert_eq!(outcome.exit, "");
    assert_eq!(outcome.output, None);
    assert_eq!(outcome.attempts, 1);
}

/// 11e. A valid submit wins over a question written in the same attempt:
///      the result is checked first, so a batch calling both keel_ask and
///      keel_submit ends done, not parked.
#[test]
fn a_valid_submit_wins_over_a_question_written_in_the_same_attempt() {
    let node = agent(&["done"], json!({"type": "object"}));
    let mut res = resolved(2);
    res.ask = true;
    let (_home, _st, outcome, _log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        Some(FirstCall::AskAndSubmit(r#"{"question":"Which db?"}"#)),
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    assert_eq!(outcome.exit, "done");
    assert_eq!(outcome.question, None);
    assert_eq!(outcome.attempts, 1);
}

/// 11g. A valid submit wins over a question on a timeout too: a batch
///      calling keel_ask and keel_submit can keep the attempt alive past
///      the timeout, and the submitted result is the step's outcome.
#[test]
fn a_valid_submit_wins_over_a_question_when_the_attempt_times_out() {
    let node = agent(&["done"], json!({"type": "object"}));
    let mut res = resolved(2);
    res.ask = true;
    let (_home, _st, outcome, _log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        Some(FirstCall::AskAndSubmitThenHang(
            r#"{"question":"Which db?"}"#,
        )),
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT_AFTER_WRITE,
    );
    assert_eq!(outcome.exit, "done");
    assert_eq!(outcome.question, None);
    assert_eq!(outcome.output, Some(json!({"word": "hi"})));
    assert_eq!(outcome.attempts, 1);
}

/// 11f. A `question.json` left in the step dir by an earlier attempt (or
///      run) is cleared before each attempt, so it cannot park a new
///      attempt that never asked.
#[test]
fn a_leftover_question_file_is_cleared_before_each_attempt() {
    let node = agent(&["done"], json!({"type": "object"}));
    let mut res = resolved(2);
    res.ask = true;
    let (pi_dir, _log) = fake_pi(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        Some(FirstCall::NoSubmit),
        false,
    );
    let (_home, store) = new_store("exec-pi");
    let dir = store.steps_dir("go", 0);
    std::fs::write(dir.join("question.json"), r#"{"question":"leftover"}"#).unwrap();
    let wd = TempDir::new();
    let outcome = run_agent(
        pi_dir.as_ref(),
        &store,
        "go",
        0,
        &node,
        &res,
        "Do the thing.".to_string(),
        "go-sess",
        wd.as_ref(),
        TIMEOUT,
        Some(&pi_dir.as_ref().join("pi")),
    )
    .expect("run_agent");
    assert_eq!(outcome.question, None);
    assert_eq!(outcome.exit, "done");
    assert_eq!(outcome.attempts, 2);
}

/// 12. A `$KEEL_QUESTION` that does not parse falls back to the retry
///     path: the attempt counts as failed, like a submit that does not
///     validate.
#[test]
fn an_unreadable_question_is_a_failed_attempt() {
    let node = agent(&["done"], json!({"type": "object"}));
    let mut res = resolved(2);
    res.ask = true;
    let (_home, _st, outcome, log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        Some(FirstCall::Ask("not json")),
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    assert_eq!(outcome.exit, "done");
    assert_eq!(outcome.question, None);
    assert_eq!(outcome.attempts, 2);
    let second = log.lines().nth(1).expect("second invocation");
    assert!(
        second.contains("without a valid keel_submit"),
        "retry reason names the missing submit: {second}"
    );
}

/// 13. The spec a node that may ask gets carries `ask: true`, and its
///     `--tools` starts with `keel_submit,keel_ask`.
#[test]
fn a_node_that_may_ask_carries_ask_in_its_spec_and_tools() {
    let node = agent(&["done"], json!({"type": "object"}));
    let mut res = resolved(2);
    res.ask = true;
    let (_home, store, _outcome, _log) = run_with_fake(
        r#"{"exit":"done","output":{"word":"hi"}}"#,
        None,
        false,
        &node,
        &res,
        "go-sess",
        TIMEOUT,
    );
    let spec: Value = serde_json::from_str(
        &std::fs::read_to_string(store.steps_dir("go", 0).join("spec.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(spec["ask"], json!(true));
}

/// 14. The relaunch prompt after an answer, exactly as the spec fixes it.
#[test]
fn the_relaunch_prompt_carries_the_answer() {
    assert_eq!(
        answer_prompt("use pg"),
        "The person answered your question:\n\nuse pg\n\nContinue the task."
    );
}

/// Real pi end-to-end (coordinator runs with credentials): a cheap model
/// lists files and submits their names.
#[test]
#[ignore = "requires real pi and credentials; run with KEEL_E2E=1"]
fn real_pi_submits_file_list() {
    if std::env::var("KEEL_E2E").unwrap_or_default() != "1" {
        eprintln!("KEEL_E2E != 1; skipping");
        return;
    }
    let (home, store) = new_store("exec-pi-e2e");
    let wd = TempDir::new();
    std::fs::write(wd.as_ref().join("a.txt"), "a").unwrap();
    std::fs::write(wd.as_ref().join("b.txt"), "b").unwrap();
    let node = agent(
        &["done"],
        json!({
            "type": "object",
            "properties": {"files": {"type": "array", "items": {"type": "string"}}},
            "required": ["files"]
        }),
    );
    let res = Resolved {
        model: "anthropic/claude-haiku-4-5".to_string(),
        thinking: None,
        ask: false,
        limits: Limits::default(),
    };
    let outcome = run_agent(
        home.as_ref(),
        &store,
        "go",
        0,
        &node,
        &res,
        "List the files in the current directory and submit their names.".to_string(),
        "go-sess",
        wd.as_ref(),
        Duration::from_secs(120),
        None,
    )
    .expect("run_agent");
    assert_eq!(outcome.exit, "done");
    let output = outcome.output.expect("output");
    let files = output["files"].as_array().expect("files array");
    assert!(!files.is_empty(), "files: {output}");
}
