//! The tool gate in the real pi extension (`src/extension.js`), run under
//! `node` with a stub `pi`: which tool names a node's spec lets through and
//! what a blocked call is told. Skipped when `node` is not on PATH.

mod common;

use common::TempDir;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::process::Command;

/// Loads the extension with a stub `pi` that records `on('tool_call', h)`
/// and every registered tool. Mode "gate": asks every handler about each
/// name given on the command line, printing
/// `{ tools, decisions: { name: result | null } }`. Mode "run": takes
/// `name params` (params as a JSON string) and prints what executing that
/// registered tool returns.
const HARNESS: &str = r#"
import { pathToFileURL } from "url";
const [extPath, mode, ...names] = process.argv.slice(2);
const handlers = [];
const tools = [];
const pi = {
  on: (event, h) => { if (event === "tool_call") handlers.push(h); },
  registerTool: (tool) => tools.push(tool),
};
const { default: ext } = await import(pathToFileURL(extPath).href);
ext(pi);
const askGate = async (toolName) => {
  const results = [];
  for (const h of handlers) results.push(await h({ type: "tool_call", toolCallId: "c1", toolName, input: {} }));
  return results.find((r) => r) ?? null;
};
if (mode === "run") {
  const t = tools.find((t) => t.name === names[0]);
  console.log(JSON.stringify(await t.execute("c1", JSON.parse(names[1]))));
} else if (mode === "script") {
  // steps: [{ tool, params } | { gate: name }], in order.
  const results = [];
  const decisions = {};
  for (const step of JSON.parse(names[0])) {
    if (step.gate) {
      decisions[step.gate] = await askGate(step.gate);
    } else {
      const t = tools.find((t) => t.name === step.tool);
      results.push(await t.execute("c1", step.params ?? {}));
    }
  }
  console.log(JSON.stringify({ results, decisions }));
} else {
  const decisions = {};
  for (const toolName of names) decisions[toolName] = await askGate(toolName);
  console.log(JSON.stringify({ tools: tools.map((t) => t.name), decisions }));
}
"#;

struct Gate {
    tools: Vec<String>,
    decisions: BTreeMap<String, Value>,
}

impl Gate {
    fn assert_allowed(&self, name: &str) {
        assert_eq!(
            self.decisions[name],
            Value::Null,
            "{name} must be allowed: {:?}",
            self.decisions
        );
    }

    fn assert_blocked(&self, name: &str) {
        assert_eq!(
            self.decisions[name],
            json!({ "block": true, "reason": format!("keel: tool '{name}' is not allowed in this node") }),
            "{name} must be blocked with keel's reason"
        );
    }
}

/// The spec keel writes for an MCP node with the default tools.
fn mcp_spec(mcp: Value) -> Value {
    json!({
        "exits": ["done"],
        "output_schema": { "type": "object" },
        "mcp": mcp,
        "tools": ["read", "grep", "find", "ls", "codemode", "tool_search"],
    })
}

/// Run the real extension (as `ensure_extension` installs it) under the
/// harness with `spec` and the mode's extra arguments. Returns the temp
/// dir (kept alive: any file the harness wrote lives under it) and the
/// harness's stdout as JSON; `None` when `node` is unavailable.
fn run_extension(spec: &Value, mode: &str, args: &[&str]) -> Option<(TempDir, Value)> {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("node not on PATH; skipping");
        return None;
    }
    let tmp = TempDir::new();
    let ext = keel::keel_home::ensure_extension(tmp.as_ref()).expect("install extension");
    // The extension is an ES module; pi loads it as one.
    std::fs::write(ext.with_file_name("package.json"), r#"{"type":"module"}"#).unwrap();
    let harness = tmp.as_ref().join("harness.mjs");
    std::fs::write(&harness, HARNESS).unwrap();
    let spec_path = tmp.as_ref().join("spec.json");
    std::fs::write(&spec_path, spec.to_string()).unwrap();

    let out = Command::new("node")
        .arg(&harness)
        .arg(&ext)
        .arg(mode)
        .args(args)
        .env("KEEL_SPEC", &spec_path)
        .env("KEEL_RESULT", tmp.as_ref().join("result.json"))
        .env("KEEL_QUESTION", tmp.as_ref().join("question.json"))
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "harness failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).expect("harness prints JSON");
    Some((tmp, v))
}

/// Which tools the spec registers and what the tool-call handlers say
/// about `names`.
fn gate(spec: &Value, names: &[&str]) -> Option<Gate> {
    let (_tmp, v) = run_extension(spec, "gate", names)?;
    Some(Gate {
        tools: serde_json::from_value(v["tools"].clone()).unwrap(),
        decisions: serde_json::from_value(v["decisions"].clone()).unwrap(),
    })
}

/// What executing the registered tool `name` with `params` returns, and
/// the `$KEEL_QUESTION` it wrote (`null` when it wrote none).
fn run_tool(spec: &Value, name: &str, params: &Value) -> Option<ToolRun> {
    let params = params.to_string();
    let (tmp, result) = run_extension(spec, "run", &[name, params.as_str()])?;
    let question = std::fs::read(tmp.as_ref().join("question.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    Some(ToolRun { result, question })
}

/// A tool executed under the harness: its return value and the question
/// file it wrote.
struct ToolRun {
    result: Value,
    question: Value,
}

/// A scripted extension run: execute tools and ask the gate in one
/// extension instance, in order (`steps` is a JSON array of
/// `{ tool, params }` and `{ gate: name }`). Holds each executed tool's
/// result, what the gate said about each asked name, and the question
/// file's content.
struct ScriptRun {
    results: Vec<Value>,
    decisions: BTreeMap<String, Value>,
    question: Value,
}

fn run_script(spec: &Value, steps: &Value) -> Option<ScriptRun> {
    let steps = steps.to_string();
    let (tmp, v) = run_extension(spec, "script", &[steps.as_str()])?;
    let question = std::fs::read(tmp.as_ref().join("question.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    Some(ScriptRun {
        results: serde_json::from_value(v["results"].clone()).unwrap(),
        decisions: serde_json::from_value(v["decisions"].clone()).unwrap(),
        question,
    })
}

#[test]
fn the_extension_registers_keel_submit() {
    let Some(g) = gate(&mcp_spec(json!({})), &[]) else {
        return;
    };
    assert_eq!(g.tools, vec!["keel_submit"]);
}

#[test]
fn keel_submit_and_the_specs_tools_are_allowed_and_nothing_else() {
    let names = [
        "keel_submit",
        "read",
        "grep",
        "find",
        "ls",
        "codemode",
        "tool_search",
        "bash",
        "write",
    ];
    let Some(g) = gate(&mcp_spec(json!({ "tracker": ["get*"] })), &names) else {
        return;
    };
    for name in &names[..7] {
        g.assert_allowed(name);
    }
    g.assert_blocked("bash");
    g.assert_blocked("write");
}

#[test]
fn an_mcp_pattern_must_match_the_whole_tool_name() {
    let names = [
        "mcp__tracker__getIssue",
        "mcp__tracker__deleteX_get",
        "mcp__tracker__deleteXget",
        "mcp__tracker__deleteIssue",
    ];
    let Some(g) = gate(&mcp_spec(json!({ "tracker": ["get*"] })), &names) else {
        return;
    };
    g.assert_allowed("mcp__tracker__getIssue");
    g.assert_blocked("mcp__tracker__deleteX_get");
    g.assert_blocked("mcp__tracker__deleteXget");
    g.assert_blocked("mcp__tracker__deleteIssue");
}

#[test]
fn a_server_name_is_normalized_like_pi_names_its_tools() {
    let names = ["mcp__my_srv__listIssues", "mcp__my-srv__listIssues"];
    let Some(g) = gate(&mcp_spec(json!({ "my-srv": ["listIssues"] })), &names) else {
        return;
    };
    g.assert_allowed("mcp__my_srv__listIssues");
    g.assert_blocked("mcp__my-srv__listIssues");
}

#[test]
fn a_star_in_the_middle_of_a_pattern_matches_any_run_of_characters() {
    let names = [
        "mcp__tracker__searchWikiPages",
        "mcp__tracker__searchPages",
        "mcp__tracker__searchPagesX",
        "mcp__tracker__xsearchPages",
    ];
    let Some(g) = gate(&mcp_spec(json!({ "tracker": ["search*Pages"] })), &names) else {
        return;
    };
    g.assert_allowed("mcp__tracker__searchWikiPages");
    g.assert_allowed("mcp__tracker__searchPages");
    g.assert_blocked("mcp__tracker__searchPagesX");
    g.assert_blocked("mcp__tracker__xsearchPages");
}

#[test]
fn a_tool_of_an_unlisted_server_is_blocked() {
    let names = ["mcp__vlt__search", "mcp__tracker__getIssue"];
    let Some(g) = gate(&mcp_spec(json!({ "tracker": ["*"] })), &names) else {
        return;
    };
    g.assert_blocked("mcp__vlt__search");
    g.assert_allowed("mcp__tracker__getIssue");
}

/// The spec keel writes for a node that may (or may not) ask.
fn ask_spec(ask: bool) -> Value {
    json!({ "exits": ["done"], "output_schema": { "type": "object" }, "mcp": {}, "tools": ["read"], "ask": ask })
}

#[test]
fn keel_ask_exists_only_when_the_node_may_ask() {
    let Some(g) = gate(&ask_spec(true), &["keel_ask"]) else {
        return;
    };
    assert_eq!(g.tools, vec!["keel_submit", "keel_ask"]);
    g.assert_allowed("keel_ask");
    let Some(g) = gate(&ask_spec(false), &["keel_ask"]) else {
        return;
    };
    assert_eq!(g.tools, vec!["keel_submit"]);
    g.assert_blocked("keel_ask");
}

#[test]
fn keel_ask_writes_the_question_and_ends_the_run() {
    let Some(out) = run_tool(
        &ask_spec(true),
        "keel_ask",
        &json!({ "question": "Which db?", "options": ["pg", "sqlite"] }),
    ) else {
        return;
    };
    assert_eq!(out.result["terminate"], json!(true));
    assert_eq!(
        out.question,
        json!({ "question": "Which db?", "options": ["pg", "sqlite"] })
    );
}

#[test]
fn a_second_keel_ask_in_the_same_attempt_is_not_sent() {
    let steps = json!([
        { "tool": "keel_ask", "params": { "question": "Which db?", "options": ["pg", "sqlite"] } },
        { "tool": "keel_ask", "params": { "question": "Which ORM?" } },
    ]);
    let Some(out) = run_script(&ask_spec(true), &steps) else {
        return;
    };
    // The first question is the one that waits; the second never writes.
    assert_eq!(
        out.question,
        json!({ "question": "Which db?", "options": ["pg", "sqlite"] })
    );
    assert_eq!(out.results.len(), 2);
    assert_eq!(out.results[0]["terminate"], json!(true));
    assert_eq!(
        out.results[0]["content"][0]["text"],
        json!("Question sent; the answer arrives as your next message.")
    );
    assert_eq!(out.results[1]["terminate"], json!(true));
    assert_eq!(
        out.results[1]["content"][0]["text"],
        json!(
            "Only one question can wait at a time; this one was not sent. Ask it after the answer to the first."
        )
    );
}

#[test]
fn after_a_question_the_gate_blocks_every_tool_call() {
    let steps = json!([
        { "tool": "keel_ask", "params": { "question": "Which db?" } },
        { "gate": "read" },
        { "gate": "keel_submit" },
    ]);
    let Some(out) = run_script(&ask_spec(true), &steps) else {
        return;
    };
    for name in ["read", "keel_submit"] {
        assert_eq!(
            out.decisions[name],
            json!({
                "block": true,
                "reason": "keel: a question is waiting for the person; end your turn",
                "terminate": true
            }),
            "{name} must be blocked while a question waits"
        );
    }
}
