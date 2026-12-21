use std::path::{Path, PathBuf};

mod common;

use keel::model::*;
use serde_json::json;

const WORKFLOW_YAML: &str = r#"
description: Ticket -> spec -> implementation
inputs:
  ticket: { type: string }
defaults:
  model: anthropic/claude-sonnet-4-5
  thinking: medium
  limits: { timeout_min: 30, max_attempts: 2 }
limits:
  cost_usd: 30
  concurrency: 4
steps:
  - id: triage
    uses: triage
    with: { ticket: "{{ inputs.ticket }}" }
  - id: spec
    uses: write-spec
    needs: [triage]
    when: steps.triage.exit == 'defined'
    with: { ticket: "{{ inputs.ticket }}" }
  - id: build
    needs: [triage, spec]
    loop:
      until: steps.verify.exit == 'done'
      steps:
        - id: implement
          uses: implement
          session: continue
          model: anthropic/claude-opus-4-5
          with:
            spec_path: "spec.md"
        - id: verify
          uses: cargo-test
          needs: [implement]
"#;

#[test]
fn workflow_def_parses_from_spec_example_yaml() {
    let wf: WorkflowDef = serde_yaml::from_str(WORKFLOW_YAML).expect("workflow yaml parses");

    assert_eq!(
        wf.description.as_deref(),
        Some("Ticket -> spec -> implementation")
    );
    assert_eq!(wf.inputs["ticket"].schema, json!({ "type": "string" }));
    assert_eq!(
        wf.defaults.model.as_deref(),
        Some("anthropic/claude-sonnet-4-5")
    );
    assert_eq!(wf.defaults.thinking.as_deref(), Some("medium"));
    assert_eq!(wf.defaults.limits.as_ref().unwrap().timeout_min, 30);
    assert_eq!(wf.limits.cost_usd, 30.0);
    assert_eq!(wf.limits.concurrency, 4);
    assert_eq!(wf.steps.len(), 3);

    let spec = &wf.steps[1];
    assert_eq!(spec.id, "spec");
    assert_eq!(spec.uses, "write-spec");
    assert_eq!(spec.needs, vec!["triage".to_string()]);
    assert_eq!(spec.when.as_deref(), Some("steps.triage.exit == 'defined'"));

    let build = &wf.steps[2];
    let loop_ = build.loop_.as_ref().expect("build has a loop");
    assert_eq!(loop_.max_iterations, 3);
    assert_eq!(loop_.until, "steps.verify.exit == 'done'");
    assert_eq!(loop_.steps.len(), 2);

    let implement = &loop_.steps[0];
    assert_eq!(implement.id, "implement");
    assert_eq!(implement.session, Some(SessionPolicy::Continue));
    assert_eq!(
        implement.overrides.model.as_deref(),
        Some("anthropic/claude-opus-4-5")
    );
}

#[test]
fn defaults_match_the_plan() {
    let run_limits = RunLimits::default();
    assert_eq!(run_limits.cost_usd, 30.0);
    assert_eq!(run_limits.concurrency, 4);

    let limits = Limits::default();
    assert_eq!(limits.timeout_min, 30);
    assert_eq!(limits.max_attempts, 2);
    assert!(limits.cost_usd.is_none());
}

#[test]
fn agent_def_frontmatter_defaults() {
    let agent: AgentDef =
        serde_yaml::from_str("description: minimal").expect("minimal agent frontmatter parses");
    assert_eq!(agent.tools, None);
    assert!(agent.context_files);
    assert_eq!(agent.exits, vec!["done".to_string()]);
    assert_eq!(agent.output_schema, json!({ "type": "object" }));
    assert!(agent.skills.is_empty());
    assert!(agent.mcp.is_empty());
    assert!(agent.body.is_empty());

    let node = NodeDef::Agent(AgentDef {
        path: PathBuf::from("nodes/minimal.md"),
        ..agent
    });
    assert_eq!(node.kind(), NodeKind::Agent);
    assert_eq!(node.path(), Path::new("nodes/minimal.md"));
}

#[test]
fn deny_unknown_fields_reports_the_field_name() {
    let approval: Result<ApprovalDef, _> = serde_yaml::from_str("tools: [read]");
    let err = approval.expect_err("approval must reject tools:");
    assert!(
        err.to_string().contains("tools"),
        "error should mention the unknown field: {err}"
    );

    let step: Result<StepDef, _> = serde_yaml::from_str("id: a\nuses: b\nloopx: 3");
    let err = step.expect_err("step must reject loopx:");
    assert!(
        err.to_string().contains("loopx"),
        "error should mention the unknown field: {err}"
    );
}

#[test]
fn an_agent_node_cannot_choose_its_model_or_thinking() {
    for field in ["model: anthropic/claude-haiku-4-5", "thinking: high"] {
        let agent: Result<AgentDef, _> = serde_yaml::from_str(field);
        let err = agent.expect_err("model and thinking live in workflow.yaml");
        let name = field.split(':').next().unwrap();
        assert!(
            err.to_string().contains(&format!("unknown field `{name}`")),
            "error should name the field: {err}"
        );
    }
}

fn agent(limits_yaml: Option<&str>) -> NodeDef {
    let mut yaml = String::new();
    if let Some(l) = limits_yaml {
        yaml.push_str(&format!("limits:\n  {l}\n"));
    }
    if yaml.is_empty() {
        yaml.push_str("description: x\n");
    }
    let agent: AgentDef = serde_yaml::from_str(&yaml).expect("agent frontmatter parses");
    NodeDef::Agent(agent)
}

fn script(limits_yaml: Option<&str>) -> NodeDef {
    let mut yaml = String::from("script: run.sh\n");
    if let Some(l) = limits_yaml {
        yaml.push_str(&format!("limits:\n  {l}\n"));
    }
    let script: ScriptDef = serde_yaml::from_str(&yaml).expect("script yaml parses");
    NodeDef::Script(script)
}

fn approval() -> NodeDef {
    let approval: ApprovalDef =
        serde_yaml::from_str("description: ready to ship?").expect("approval yaml parses");
    NodeDef::Approval(approval)
}

fn limits_from(yaml: Option<&str>) -> Option<Limits> {
    yaml.map(|y| serde_yaml::from_str(y).expect("limits yaml parses"))
}

fn step_overrides(model: Option<&str>, limits_yaml: Option<&str>) -> StepOverrides {
    StepOverrides {
        model: model.map(str::to_string),
        thinking: None,
        limits: limits_from(limits_yaml),
    }
}

fn step_thinking(thinking: Option<&str>) -> StepOverrides {
    StepOverrides {
        thinking: thinking.map(str::to_string),
        ..step_overrides(None, None)
    }
}

fn wf_thinking(thinking: Option<&str>) -> Defaults {
    Defaults {
        thinking: thinking.map(str::to_string),
        ..wf_defaults(Some("m"), None)
    }
}

fn wf_defaults(model: Option<&str>, limits_yaml: Option<&str>) -> Defaults {
    Defaults {
        model: model.map(str::to_string),
        thinking: None,
        ask: None,
        limits: limits_from(limits_yaml),
    }
}

#[test]
fn a_step_model_beats_the_workflow_default() {
    let resolved = resolve_step(
        &agent(None),
        &step_overrides(Some("step-model"), None),
        &wf_defaults(Some("wf-model"), None),
    )
    .expect("resolution succeeds");
    assert_eq!(resolved.model, "step-model");
}

#[test]
fn a_step_without_model_takes_the_workflow_default() {
    let resolved = resolve_step(
        &agent(None),
        &step_overrides(None, None),
        &wf_defaults(Some("wf-model"), None),
    )
    .expect("resolution succeeds");
    assert_eq!(resolved.model, "wf-model");
}

#[test]
fn a_step_thinking_beats_the_workflow_default() {
    let resolved = resolve_step(
        &agent(None),
        &step_thinking(Some("high")),
        &wf_thinking(Some("low")),
    )
    .expect("resolution succeeds");
    assert_eq!(resolved.thinking.as_deref(), Some("high"));
}

#[test]
fn thinking_falls_back_to_the_workflow_default_then_to_none() {
    let resolved = resolve_step(
        &agent(None),
        &step_thinking(None),
        &wf_thinking(Some("low")),
    )
    .expect("resolution succeeds");
    assert_eq!(resolved.thinking.as_deref(), Some("low"));

    let resolved = resolve_step(&agent(None), &step_thinking(None), &wf_thinking(None))
        .expect("resolution succeeds");
    assert_eq!(resolved.thinking, None);
}

#[test]
fn resolve_step_errors_when_no_model_anywhere() {
    let node = agent(None);
    let err = resolve_step(&node, &step_overrides(None, None), &wf_defaults(None, None))
        .expect_err("no model must fail");
    assert!(
        err.to_string().contains("no model resolved"),
        "error should explain the missing model: {err}"
    );
}

#[test]
fn resolve_step_merges_limits_by_precedence() {
    let node = agent(Some("timeout_min: 10"));
    let resolved = resolve_step(
        &node,
        &step_overrides(None, None),
        &wf_defaults(Some("m"), Some("max_attempts: 1")),
    )
    .expect("resolution succeeds");
    assert_eq!(resolved.limits.timeout_min, 10, "node wins");
    assert_eq!(resolved.limits.max_attempts, 1, "wf fills what node lacks");
    assert_eq!(resolved.limits.cost_usd, None, "unset stays unset");
}

#[test]
fn resolve_step_cost_usd_first_some_wins() {
    let node = agent(Some("cost_usd: 5"));
    let resolved = resolve_step(
        &node,
        &step_overrides(None, Some("timeout_min: 30")),
        &wf_defaults(Some("m"), None),
    )
    .expect("resolution succeeds");
    assert_eq!(resolved.limits.cost_usd, Some(5.0));
}

#[test]
fn resolve_step_ignores_model_overrides_for_scripts() {
    let node = script(None);
    assert_eq!(node.kind(), NodeKind::Script);
    let resolved = resolve_step(
        &node,
        &step_overrides(Some("nope"), None),
        &wf_defaults(Some("nope"), None),
    )
    .expect("resolution succeeds");
    assert_eq!(resolved.model, "");
    assert_eq!(resolved.thinking, None);
}

#[test]
fn resolve_step_keeps_script_node_limits() {
    let node = script(Some("timeout_min: 10"));
    let resolved = resolve_step(
        &node,
        &step_overrides(None, Some("timeout_min: 60")),
        &wf_defaults(Some("m"), Some("timeout_min: 45")),
    )
    .expect("resolution succeeds");
    assert_eq!(resolved.model, "");
    assert_eq!(resolved.limits.timeout_min, 10, "script node limits win");
}

#[test]
fn resolve_step_explicit_value_equal_to_plan_default_still_wins() {
    let node = agent(Some("max_attempts: 2"));
    let resolved = resolve_step(
        &node,
        &step_overrides(None, Some("max_attempts: 5")),
        &wf_defaults(Some("m"), None),
    )
    .expect("resolution succeeds");
    assert_eq!(
        resolved.limits.max_attempts, 2,
        "explicit node value equal to the plan default beats the step override"
    );

    let node = agent(Some("timeout_min: 30"));
    let resolved = resolve_step(
        &node,
        &step_overrides(None, None),
        &wf_defaults(Some("m"), Some("timeout_min: 45")),
    )
    .expect("resolution succeeds");
    assert_eq!(
        resolved.limits.timeout_min, 30,
        "explicit node value equal to the plan default beats the wf default"
    );
}

#[test]
fn resolve_step_absent_limits_fall_back_to_plan_defaults() {
    let node = agent(None);
    let resolved = resolve_step(
        &node,
        &step_overrides(None, None),
        &wf_defaults(Some("m"), None),
    )
    .expect("resolution succeeds");
    assert_eq!(resolved.limits.timeout_min, 30);
    assert_eq!(resolved.limits.max_attempts, 2);
    assert_eq!(resolved.limits.cost_usd, None);
}

#[test]
fn resolve_step_approval_without_limits_resolves_plan_defaults() {
    let node = approval();
    assert_eq!(node.kind(), NodeKind::Approval);
    let resolved = resolve_step(&node, &step_overrides(None, None), &wf_defaults(None, None))
        .expect("resolution succeeds");
    assert_eq!(resolved.model, "");
    assert_eq!(resolved.thinking, None);
    assert_eq!(resolved.limits.timeout_min, 30);
    assert_eq!(resolved.limits.max_attempts, 2);
    assert_eq!(resolved.limits.cost_usd, None);
}

#[test]
fn ask_comes_from_the_node_then_the_workflow_defaults() {
    let agent = |ask: &str| -> NodeDef {
        NodeDef::Agent(serde_yaml::from_str(&format!("{ask}inputs: {{}}\n")).unwrap())
    };
    let defaults = |yaml: &str| -> Defaults { serde_yaml::from_str(yaml).unwrap() };
    let none = step_overrides(Some("m"), None);
    assert!(
        !resolve_step(&agent(""), &none, &defaults("{}"))
            .unwrap()
            .ask
    );
    assert!(
        resolve_step(&agent(""), &none, &defaults("ask: true"))
            .unwrap()
            .ask
    );
    assert!(
        !resolve_step(&agent("ask: false\n"), &none, &defaults("ask: true"))
            .unwrap()
            .ask
    );
    assert!(
        resolve_step(&agent("ask: true\n"), &none, &defaults("{}"))
            .unwrap()
            .ask
    );
}

#[test]
fn foreach_step_parses_items_and_body() {
    let def: WorkflowDef = serde_yaml::from_str(
        "steps:\n  - id: tasks\n    foreach:\n      items: steps.plan.output.tasks\n      steps:\n        - { id: implement, uses: implement }\n",
    )
    .expect("parse");
    let f = def.steps[0].foreach.as_ref().expect("foreach");
    assert_eq!(f.items, "steps.plan.output.tasks");
    assert_eq!(def.steps[0].body().unwrap()[0].id, "implement");
    assert_eq!(def.find_step("implement").unwrap().uses, "implement");
}

#[test]
fn foreach_rejects_unknown_keys() {
    let err = serde_yaml::from_str::<WorkflowDef>(
        "steps:\n  - id: t\n    foreach: { items: x, steps: [], over: y }\n",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("over"), "{err}");
}

/// Parse a `NODE.md` agent (frontmatter between `---` fences, `type:` line
/// stripped as the loader does) into an AgentDef, like the `agent` helper
/// above parses frontmatter text.
fn parse_agent(node_md: &str) -> AgentDef {
    let fm = strip_type(node_md);
    serde_yaml::from_str(&fm).expect("agent frontmatter parses")
}

/// The frontmatter between the `---` fences without its `type:` line.
fn strip_type(node_md: &str) -> String {
    let fm = node_md
        .strip_prefix("---\n")
        .and_then(|rest| rest.split("\n---\n").next())
        .expect("frontmatter between --- fences");
    fm.lines()
        .filter(|l| !l.starts_with("type:"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

#[test]
fn mcp_maps_each_server_to_its_allowed_tool_patterns() {
    let node = parse_agent("---\ntype: agent\nmcp:\n  tracker: [getIssue, \"get*\"]\n---\nx");
    assert_eq!(
        node.mcp["tracker"],
        vec!["getIssue".to_string(), "get*".to_string()]
    );
}

#[test]
fn an_inline_mcp_server_config_no_longer_loads() {
    let (_tmp, wf_dir) = common::fixture("minimal");
    common::write_node(
        &wf_dir,
        "inline-mcp",
        "---\ntype: agent\nmcp:\n  wiki: { url: \"https://x\" }\n---\nx\n",
    );
    let err = keel::loader::load_workflow_dir(&wf_dir, None)
        .expect_err("an inline server config must not load");
    let msg = format!("{err:#}");
    assert!(msg.contains("inline-mcp/NODE.md"), "{msg}");
    assert!(
        msg.contains("frontmatter: invalid type: map, expected a sequence"),
        "{msg}"
    );
}

#[test]
fn a_step_parses_a_workflow_call_and_the_root_its_result() {
    let wf: WorkflowDef = serde_yaml::from_str(
        "result: settle\nsteps:\n  - id: review\n    workflow: review\n    with: { branch: main }\n  - id: settle\n    uses: settle\n    needs: [review]\n",
    )
    .expect("parses");
    assert_eq!(wf.result.as_deref(), Some("settle"));
    assert_eq!(wf.steps[0].workflow.as_deref(), Some("review"));
    assert_eq!(wf.steps[0].uses, "");
    assert_eq!(wf.steps[1].workflow, None);
}

#[test]
fn calls_lists_every_workflow_step_with_bodies_in_declaration_order() {
    let wf: WorkflowDef = serde_yaml::from_str(
        "steps:\n  - id: a\n    workflow: one\n  - id: l\n    loop:\n      until: steps.b.exit == 'done'\n      steps:\n        - id: b\n          workflow: two\n  - id: f\n    foreach:\n      items: inputs.list\n      steps:\n        - id: c\n          workflow: one\n  - id: d\n    workflow: three\n",
    )
    .expect("parses");
    assert_eq!(
        wf.calls(),
        vec![("a", "one"), ("b", "two"), ("c", "one"), ("d", "three")]
    );
}

#[test]
fn a_workflow_without_calls_has_no_result_and_no_calls() {
    let wf: WorkflowDef = serde_yaml::from_str(WORKFLOW_YAML).expect("parses");
    assert_eq!(wf.result, None);
    assert!(wf.calls().is_empty());
}
