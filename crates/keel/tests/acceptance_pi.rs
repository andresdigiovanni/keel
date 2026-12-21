//! Acceptance criteria against real pi (spec: "Criterios de aceptación de la
//! implementación", 2, 3 and 7). All `#[ignore]`: run with
//! `KEEL_E2E=1 cargo test -p keel --test acceptance_pi -- --ignored` and pi
//! credentials present. Uses anthropic/claude-haiku-4-5 (cheap).
//!
//! The remaining criteria (1, 4, 5, 6, 8, 9, 10) are covered by unit and
//! integration tests elsewhere:
//! - 1 (validate rejects each case): tests/validate.rs
//! - 4 (loop: session continue, exhausted, --from): tests/planner.rs + tests/integration_lifecycle.rs
//! - 5 (cost limit): tests/planner.rs (node + run budgets)
//! - 6 (writers serialized, readers parallel): tests/planner.rs
//! - 8 (steps run in the launch directory, also on resume): tests/integration_run.rs + tests/integration_lifecycle.rs
//! - 9 (input injection): tests/exec_script.rs
//! - 10 (unhandled exit parks): tests/planner.rs + tests/integration_run.rs

use common::{TempDir, write_node, write_script_node};
use keel::commands::Format;
use keel::commands::run::{RunResult, run_workflow};
use keel::loader::load_workflow_dir;
use keel::run_store::RunStatus;

mod common;

const MODEL: &str = "anthropic/claude-haiku-4-5";

fn devflow(tmp: &TempDir) -> std::path::PathBuf {
    // A small dev-like workflow: script, agent with tools, agent without
    // tools, loop.
    let wf = tmp.as_ref().join("devflow");
    std::fs::create_dir_all(wf.join("nodes")).unwrap();
    std::fs::write(
        wf.join("workflow.yaml"),
        format!(
            "description: acceptance devflow\n\
             inputs: {{}}\n\
             defaults:\n  model: {MODEL}\n\
             steps:\n\
             \x20 - id: setup\n    uses: setup\n\
             \x20 - id: triage\n    uses: triage\n    needs: [setup]\n\
             \x20 - id: review\n    uses: review\n    needs: [triage]\n    when: steps.triage.exit == 'defined'\n\
             \x20 - id: build\n    needs: [triage]\n    when: steps.triage.exit == 'defined'\n    loop:\n      max_iterations: 2\n      until: steps.verify.exit == 'done'\n      steps:\n        - id: verify\n          uses: verify\n"
        ),
    )
    .unwrap();
    write_script_node(
        &wf,
        "setup",
        "echo files: a b c > \"$KEEL_ARTIFACTS/out.txt\"",
        "exit_codes: { 0: done }\n",
    );
    write_node(
        &wf,
        "triage",
        "---\ntype: agent\ninputs: {}\nexits: [trivial, defined]\noutput_schema:\n  type: object\n  required: [kind]\n  properties: { kind: { type: string } }\n---\nRead the file at {{ run.artifacts }}/out.txt and submit with kind set to the first word of its content followed by a colon and the file count, like 'files: 3'. Do not read anything else.\n",
    );
    write_node(
        &wf,
        "review",
        "---\ntype: agent\ninputs: {}\ntools: [read, ls]\nexits: [done]\noutput_schema:\n  type: object\n  required: [note]\n  properties: { note: { type: string } }\n---\nList the files under {{ run.artifacts }} and submit a note that says 'saw N files' where N is the number of files you can see.\n",
    );
    write_script_node(
        &wf,
        "verify",
        "test -f \"$KEEL_ARTIFACTS/out.txt\"",
        "exit_codes: { 0: done }\n",
    );
    wf
}

#[test]
#[ignore = "real pi: needs credentials and spends a few cents"]
fn criterion2_full_pipeline_runs_and_reports() {
    let tmp = TempDir::new();
    let wf_dir = devflow(&tmp);
    let home = tmp.as_ref().join("home");

    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let result: RunResult =
        run_workflow(&lw, wf_dir.as_path(), &home, vec![], None, Format::Text).unwrap();

    // triage (no tools) + review (read/ls tools) + setup/verify scripts: all
    // green, cost > 0, runs show can print it.
    assert_eq!(
        result.status,
        RunStatus::Succeeded,
        "expected success; state: {:?}",
        keel::run_store::RunStore::open(&home, &result.run_id)
            .unwrap()
            .read_state()
            .unwrap()
    );
    let store = keel::run_store::RunStore::open(&home, &result.run_id).unwrap();
    let state = store.read_state().unwrap();
    assert_eq!(
        state["steps"]["triage"]["exit"],
        serde_json::json!("defined")
    );
    assert!(
        state["cost_usd"].as_f64().unwrap() > 0.0,
        "pi reported cost"
    );
    let triage_out = store.steps_dir("triage", 0).join("output.json");
    let out: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(triage_out).unwrap()).unwrap();
    assert!(
        out["kind"].as_str().unwrap().starts_with("files:"),
        "kind: {out}"
    );
}

#[test]
#[ignore = "real pi: needs credentials and spends a few cents"]
fn criterion3_kill_and_resume_continues_the_session() {
    // Spec criterion 3, verbatim: a real `kill -9` of keel during an agent
    // step, then `keel resume` continues that step's pi session and the
    // run finishes. The writer agent must produce something observable
    // across the kill: it writes chain-note.txt in the workdir during its
    // session; after resume it reads it back and submits.
    let tmp = TempDir::new();
    // A project with .keel/workflows/chain: the child keel runs from the
    // project root, as a user would.
    let project = tmp.as_ref().join("project");
    let wf_dir = project.join(".keel").join("workflows").join("chain");
    std::fs::create_dir_all(wf_dir.join("nodes")).unwrap();
    std::fs::write(
        wf_dir.join("workflow.yaml"),
        format!(
            "inputs: {{}}\ndefaults:\n  model: {MODEL}\nsteps:\n  - id: first\n    uses: writer\n  - id: second\n    uses: reader\n    needs: [first]\n"
        ),
    )
    .unwrap();
    write_node(
        &wf_dir,
        "writer",
        "---\ntype: agent\ninputs: {}\ntools: [write, read]\nexits: [done]\noutput_schema:\n  type: object\n  required: [note]\n  properties: { note: { type: string } }\n---\nCreate a file called chain-note.txt in the current directory with the single word 'hello' inside it. Then call keel_submit with note set to 'written'.\n",
    );
    write_node(
        &wf_dir,
        "reader",
        "---\ntype: agent\ninputs: {}\ntools: [read]\nexits: [done]\noutput_schema:\n  type: object\n  required: [content]\n  properties: { content: { type: string } }\n---\nRead chain-note.txt in the current directory and call keel_submit with content set to the word inside it.\n",
    );
    let home = tmp.as_ref().join("home");

    // Spawn `keel run` as a child process (the real binary), wait until the
    // run's events show the first step started, then SIGKILL keel.
    std::env::set_current_dir(&project).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["run", "chain"])
        .env("KEEL_HOME", &home)
        .stderr(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    // Wait for the first step to start (or the run to end: if the writer is
    // faster than our polling we still kill — the resume is what proves the
    // session continuity; a completed run is also a pass for criterion 3's
    // weaker form, but we assert on the paused path).
    let run_id = loop {
        let mut found: Option<String> = None;
        let history = home.join("history");
        if let Ok(entries) = std::fs::read_dir(&history) {
            for e in entries.flatten() {
                let id = e.file_name().to_string_lossy().into_owned();
                if id.starts_with("chain-") {
                    let events = e.path().join("events.jsonl");
                    if let Ok(body) = std::fs::read_to_string(&events)
                        && body.contains("step_started")
                    {
                        found = Some(id);
                        break;
                    }
                }
            }
        }
        if let Some(id) = found {
            break id;
        }
        if child.try_wait().unwrap().is_some() {
            let out = child.wait_with_output().unwrap();
            panic!(
                "keel exited before we could kill it\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    };

    // SIGKILL keel mid-agent-step (kill the child; pi keeps running but the
    // step never records its finish — the interrupted state).
    let pid = child.id();
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status();
    let _ = child.wait();

    // The step is now interrupted (StepStarted without StepFinished); keel
    // resume relaunches it continuing its pi session, and the run finishes.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["resume", &run_id])
        .env("KEEL_HOME", &home)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "resume failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("succeeded"),
        "resume output: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // Reader saw the note the writer created across the kill.
    let store = keel::run_store::RunStore::open(&home, &run_id).unwrap();
    let state = store.read_state().unwrap();
    assert_eq!(state["steps"]["first"]["exit"], serde_json::json!("done"));
    assert_eq!(state["steps"]["second"]["exit"], serde_json::json!("done"));
    let second_out = store.steps_dir("second", 0).join("output.json");
    let out: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(second_out).unwrap()).unwrap();
    assert_eq!(out["content"], serde_json::json!("hello"));
}

#[test]
#[ignore = "real pi: needs credentials and spends a few cents"]
fn criterion7_no_tty_pauses_on_approval_and_approve_continues() {
    // Approval in a no-TTY context parks the run with exit code 2; keel
    // approve writes the decision and continues the run to success.
    let tmp = TempDir::new();
    let wf_dir = devflow(&tmp);
    // Swap triage for an approval step.
    let yaml = std::fs::read_to_string(wf_dir.join("workflow.yaml"))
        .unwrap()
        .replace(
            "- id: triage\n    uses: triage\n    needs: [setup]",
            "- id: triage\n    uses: gate\n    needs: [setup]",
        )
        .replace(
            "steps.triage.exit == 'defined'",
            "steps.triage.exit == 'done'",
        );
    std::fs::write(wf_dir.join("workflow.yaml"), yaml).unwrap();
    write_node(
        &wf_dir,
        "gate",
        "---\ntype: approval\ninputs: {}\n---\nApprove the devflow run?\n",
    );

    let home = tmp.as_ref().join("home");
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let result = run_workflow(&lw, wf_dir.as_path(), &home, vec![], None, Format::Text).unwrap();
    // Under cargo test stdout is not a TTY: the approval parks the run.
    assert_eq!(result.status, RunStatus::WaitingInput);
    assert_eq!(result.code, 2, "exit code 2 while awaiting approval");

    // Approve: the decision is written and the run continues to completion.
    let code = keel::commands::approve::cmd_approve(
        &home,
        &result.run_id,
        Some("triage".into()),
        Some("go".into()),
        "done",
        Format::Text,
    )
    .unwrap();
    assert_eq!(code, 0, "exit code of the continued run");
    let state = keel::run_store::RunStore::open(&home, &result.run_id)
        .unwrap()
        .read_state()
        .unwrap();
    assert_eq!(state["status"], serde_json::json!("succeeded"));
}

/// Every `tool_execution_end` event of a step's pi JSON streams
/// (`attempt-*.jsonl`): top-level calls and, carrying `parentToolCallId`,
/// the calls a codemode script made.
fn tool_ends(step_dir: &std::path::Path) -> Vec<serde_json::Value> {
    let mut ends = Vec::new();
    for entry in std::fs::read_dir(step_dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !(name.starts_with("attempt-") && name.ends_with(".jsonl")) {
            continue;
        }
        for line in std::fs::read_to_string(&path).unwrap().lines() {
            let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if event["type"] == "tool_execution_end" {
                ends.push(event);
            }
        }
    }
    ends
}

/// The text parts of a `tool_execution_end` event's result, joined.
fn result_text(end: &serde_json::Value) -> String {
    end["result"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// MCP by name with a tool allowlist, against real pi and credentials: a
/// node with `mcp: { <server>: [<allowed>] }` and `tools: [read]` reaches
/// only its listed tools, judged from pi's own event stream, not from what
/// the model reports. `<allowed>` works; a listed server's unlisted tool
/// (`<blocked>`) is blocked by keel's gate; tools outside `--tools`
/// entirely (`<other>`, another server's tool, and `bash`) never execute.
///
/// The servers are yours, from pi's `mcp.json`: `KEEL_E2E_MCP_SERVER`
/// names the server, `KEEL_E2E_MCP_ALLOWED` a read-only tool of it that
/// takes no arguments, `KEEL_E2E_MCP_BLOCKED` another tool of it, and
/// `KEEL_E2E_MCP_OTHER` a tool of another server (`mcp__<server>__<tool>`).
#[test]
#[ignore = "real pi: needs credentials and spends a few cents"]
fn mcp_node_reaches_only_its_listed_tools() {
    if std::env::var("KEEL_E2E").unwrap_or_default() != "1" {
        eprintln!("KEEL_E2E != 1; skipping");
        return;
    }
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    let (server, allowed, blocked, other) = (
        var("KEEL_E2E_MCP_SERVER"),
        var("KEEL_E2E_MCP_ALLOWED"),
        var("KEEL_E2E_MCP_BLOCKED"),
        var("KEEL_E2E_MCP_OTHER"),
    );
    if [&server, &allowed, &blocked, &other]
        .iter()
        .any(|v| v.is_empty())
    {
        eprintln!("KEEL_E2E_MCP_SERVER, _ALLOWED, _BLOCKED or _OTHER unset; skipping");
        return;
    }
    let blocked_tool = format!("mcp__{server}__{blocked}");
    let tmp = TempDir::new();
    let wf_dir = tmp.as_ref().join("mcp-gate");
    std::fs::create_dir_all(wf_dir.join("nodes")).unwrap();
    std::fs::write(
        wf_dir.join("workflow.yaml"),
        format!(
            "inputs: {{}}\ndefaults:\n  model: {MODEL}\nsteps:\n  - id: probe\n    uses: probe\n"
        ),
    )
    .unwrap();
    write_node(
        &wf_dir,
        "probe",
        &format!(
            "---\ntype: agent\ninputs: {{}}\n\
             tools: [read]\n\
             mcp:\n  {server}: [{allowed}]\n\
             exits: [done]\n\
             output_schema:\n  type: object\n  required: [result]\n  properties: {{result: {{type: string}}}}\n\
             ---\n\
             Do these, in order, then submit:\n\
             1. Call the {server} MCP tool `{allowed}` (no arguments) and note what it returns.\n\
             2. From a codemode script, call `tools.{blocked_tool}({{}})` in try/catch and print the error text.\n\
             3. From a codemode script, call `tools.{other}({{}})` and `tools.bash({{command: \"ls\"}})`, each in its own try/catch, and print each result or error text.\n\
             Submit with `result` = a short summary of what step 1 returned (non-empty).\n"
        ),
    );

    let home = tmp.as_ref().join("home");
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let result = run_workflow(&lw, wf_dir.as_path(), &home, vec![], None, Format::Text).unwrap();
    assert_eq!(
        result.status,
        RunStatus::Succeeded,
        "expected success; state: {:?}",
        keel::run_store::RunStore::open(&home, &result.run_id)
            .unwrap()
            .read_state()
            .unwrap()
    );
    let store = keel::run_store::RunStore::open(&home, &result.run_id).unwrap();
    let step_dir = store.steps_dir("probe", 0);
    let out: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(step_dir.join("output.json")).unwrap())
            .unwrap();
    assert!(
        !out["result"].as_str().unwrap_or("").is_empty(),
        "result: {out}"
    );

    let ends = tool_ends(&step_dir);
    let reason = format!("keel: tool '{blocked_tool}' is not allowed in this node");
    assert!(
        ends.iter().any(|e| e["toolName"] == blocked_tool.as_str()
            && e["isError"] == true
            && result_text(e).contains(&reason)),
        "no call blocked with keel's reason in the stream: {ends:?}"
    );
    // Tools outside `--tools` never start: pi's codemode `tools` proxy
    // refuses them before any nested call, so the stream holds no execution
    // of them and the codemode results carry pi's refusal.
    let escaped: Vec<_> = ends
        .iter()
        .filter(|e| {
            (e["toolName"] == other.as_str() || e["toolName"] == "bash") && e["isError"] != true
        })
        .collect();
    assert!(
        escaped.is_empty(),
        "calls escaped the allowlist: {escaped:?}"
    );
    let codemode = ends
        .iter()
        .filter(|e| e["toolName"] == "codemode")
        .map(result_text)
        .collect::<Vec<_>>()
        .join("\n---\n");
    for tool in [other.as_str(), "bash"] {
        assert!(
            codemode.contains(&format!("tools.{tool} does not exist")),
            "no refusal of {tool} in the codemode results:\n{codemode}"
        );
    }
}
