//! Integration tests for `keel validate`: every check of acceptance
//! criterion 1 (spec) plus the node-contract checks, each on a copy of the
//! committed `minimal` fixture with one mutation.

use common::{TempDir, edit_file, fixture, fixture_src};
use keel::loader::{WorkflowSource, load_workflow_dir};
use keel::validate::{sample_from, validate_dir, validate_wf};
use std::path::Path;

mod common;

/// Rewrite `workflow.yaml` through `edit`.
fn edit_wf(wf_dir: &Path, edit: impl FnOnce(String) -> String) {
    edit_file(wf_dir, "workflow.yaml", edit);
}

/// Rewrite a node's `NODE.md` through `edit`.
fn edit_node(wf_dir: &Path, node: &str, edit: impl FnOnce(String) -> String) {
    edit_file(wf_dir, &format!("nodes/{node}/NODE.md"), edit);
}

/// Issues of a mutated fixture, without the pi model list or MCP config.
fn issues_of(wf_dir: &Path) -> Vec<keel::validate::ValidationIssue> {
    validate_dir(wf_dir, None, None, &WorkflowSource::none())
}
/// Issues of a `workflow.yaml` text with its nodes, each `(name, NODE.md)`,
/// in a fresh temp dir, as `keel validate` prints them:
/// `<file>:<field>: <message>`.
fn issues_for(workflow_yaml: &str, nodes: &[(&str, &str)]) -> Vec<String> {
    let tmp = TempDir::new();
    let wf_dir = tmp.as_ref().join("wf");
    std::fs::create_dir_all(&wf_dir).expect("create workflow dir");
    std::fs::write(wf_dir.join("workflow.yaml"), workflow_yaml).expect("write workflow.yaml");
    for (name, node_md) in nodes {
        common::write_node(&wf_dir, name, node_md);
    }
    validate_dir(&wf_dir, None, None, &WorkflowSource::none())
        .into_iter()
        .map(|i| i.to_string())
        .collect()
}

#[test]
fn intact_fixture_is_valid() {
    let (_tmp, wf_dir) = fixture("minimal");
    assert!(
        issues_of(&wf_dir).is_empty(),
        "issues: {:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn validate_wf_on_loaded_fixture_is_empty() {
    let (_tmp, wf_dir) = fixture("minimal");
    let lw = load_workflow_dir(&wf_dir, None).expect("load fixture");
    assert!(validate_wf(&lw, None, None, &WorkflowSource::none()).is_empty());
}

#[test]
fn needs_cycle_is_reported_with_the_cycle_ids() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "    needs: [go]",
            "    needs: [go]\n  - id: a\n    uses: hello\n    needs: [b]\n    with: { ticket: \"{{ inputs.ticket }}\" }\n  - id: b\n    uses: hello\n    needs: [a]\n    with: { ticket: \"{{ inputs.ticket }}\" }",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.message == "cycle in needs: 'a' -> 'b' -> 'a'"),
        "issues: {issues:?}"
    );
}

#[test]
fn needs_to_a_missing_id_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| b.replace("needs: [go]", "needs: [nope]"));
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.message.contains("nope")),
        "issues: {issues:?}"
    );
}

#[test]
fn duplicate_step_ids_are_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| b.replace("- id: wrap", "- id: go"));
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("duplicate") && i.message.contains("'go'")),
        "issues: {issues:?}"
    );
}

#[test]
fn ghost_uses_is_reported_with_the_step_field() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| b.replace("uses: hello", "uses: ghost"));
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("ghost") && i.field == "steps.go.uses"),
        "issues: {issues:?}"
    );
}

#[test]
fn empty_uses_without_loop_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace("- id: wrap\n    uses: shout", "- id: wrap\n    uses: \"\"")
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i
            .message
            .contains("exactly one of uses, loop, foreach or workflow")),
        "issues: {issues:?}"
    );
}

#[test]
fn uses_inside_a_loop_step_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout\n    needs: [go]",
            "- id: wrap\n    uses: hello\n    needs: [go]\n    with: { ticket: \"{{ inputs.ticket }}\" }\n    loop:\n      until: steps.go.exit == 'done'\n      steps:\n        - id: inner\n          uses: hello\n          with: { ticket: \"{{ inputs.ticket }}\" }",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.field == "steps.wrap.uses" && i.message.contains("loop")),
        "issues: {issues:?}"
    );
}

/// The minimal fixture with `workdir:` set from step `go`'s output.
fn with_workdir(body: String, template: &str) -> String {
    body.replacen("steps:\n", &format!("workdir: \"{template}\"\nsteps:\n"), 1)
}

#[test]
fn workdir_with_every_step_depending_on_its_producer_is_valid() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        format!(
            "{}  - id: late\n    uses: check\n    needs: [wrap]\n",
            with_workdir(b, "{{ steps.go.output.word }}")
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(issues.is_empty(), "issues: {issues:?}");
}

#[test]
fn step_that_can_start_before_the_workdir_producer_is_reported_where_the_chain_starts() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        format!(
            "{}  - id: early\n    uses: check\n  - id: later\n    uses: check\n    needs: [early]\n",
            with_workdir(b, "{{ steps.go.output.word }}")
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.field == "steps.early.needs"
            && i.message.contains("'go'")
            && i.message.contains("workdir")),
        "issues: {issues:?}"
    );
    // `later` is fixed by fixing `early`: one issue, not one per step.
    assert!(
        !issues.iter().any(|i| i.field == "steps.later.needs"),
        "issues: {issues:?}"
    );
}

#[test]
fn workdir_reading_an_unknown_output_field_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| with_workdir(b, "{{ steps.go.output.nope }}"));
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.field == "workdir"),
        "issues: {issues:?}"
    );
}

#[test]
fn workdir_naming_a_loop_body_step_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        format!(
            "{}  - id: build\n    needs: [wrap]\n    loop:\n      until: steps.inner.exit == 'done'\n      steps:\n        - id: inner\n          uses: check\n",
            with_workdir(b, "{{ steps.inner.output.stdout }}")
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.field == "workdir"
            && i.message.contains("'inner'")
            && i.message.contains("top-level")),
        "issues: {issues:?}"
    );
}

#[test]
fn script_node_without_script_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "check", |b| b.replace("script: run.sh\n", ""));
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.field == "script" && i.message == "script is required"),
        "issues: {issues:?}"
    );
}

#[test]
fn script_file_missing_from_the_node_folder_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "check", |b| {
        b.replace("script: run.sh\n", "script: gone.sh\n")
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.field == "script"
            && i.file.ends_with("check/NODE.md")
            && i.message.contains("check/gone.sh")),
        "issues: {issues:?}"
    );
}

#[test]
fn script_outside_the_node_folder_is_reported() {
    for outside in ["../hello/NODE.md", "/bin/sh"] {
        let (_tmp, wf_dir) = fixture("minimal");
        edit_node(&wf_dir, "check", |b| {
            b.replace("script: run.sh\n", &format!("script: {outside}\n"))
        });
        let issues = issues_of(&wf_dir);
        assert!(
            issues.iter().any(|i| i.field == "script"
                && i.file.ends_with("check/NODE.md")
                && i.message.contains("inside the node folder")),
            "script: {outside} — issues: {issues:?}"
        );
    }
}

#[test]
fn script_in_a_subfolder_of_the_node_is_valid() {
    let (_tmp, wf_dir) = fixture("minimal");
    let node = wf_dir.join("nodes/check");
    std::fs::create_dir_all(node.join("bin")).expect("create bin");
    std::fs::rename(node.join("run.sh"), node.join("bin/run.sh")).expect("move run.sh");
    edit_node(&wf_dir, "check", |b| {
        b.replace("script: run.sh\n", "script: bin/run.sh\n")
    });
    let issues = issues_of(&wf_dir);
    assert!(issues.is_empty(), "issues: {issues:?}");
}

#[test]
fn script_json_output_without_schema_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "check", |b| {
        b.replace("type: script\n", "type: script\noutput_format: json\n")
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.message.contains("output_schema")),
        "issues: {issues:?}"
    );
}

#[test]
fn invalid_thinking_level_in_the_defaults_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace("steps:\n", "defaults:\n  thinking: banana\nsteps:\n")
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.field == "defaults.thinking" && i.message.contains("banana")),
        "issues: {issues:?}"
    );
}

#[test]
fn invalid_thinking_level_on_a_step_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace("uses: hello\n", "uses: hello\n    thinking: banana\n")
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.field == "steps.go.thinking" && i.message.contains("banana")),
        "issues: {issues:?}"
    );
}

#[test]
fn valid_thinking_levels_in_the_workflow_are_accepted() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace("steps:\n", "defaults:\n  thinking: low\nsteps:\n")
            .replace("uses: hello\n", "uses: hello\n    thinking: xhigh\n")
    });
    let issues = issues_of(&wf_dir);
    assert!(issues.is_empty(), "issues: {issues:?}");
}

#[test]
fn keel_submit_in_tools_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "hello", |b| {
        b.replace("type: agent\n", "type: agent\ntools: [read, keel_submit]\n")
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.message.contains("keel_submit")),
        "issues: {issues:?}"
    );
}

#[test]
fn session_continue_on_a_script_step_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout\n    needs: [go]",
            "- id: wrap\n    uses: shout\n    needs: [go]\n  - id: sc\n    uses: check\n    session: continue",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.field == "steps.sc.session"),
        "issues: {issues:?}"
    );
}

#[test]
fn session_continue_on_an_agent_outside_a_loop_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: go\n    uses: hello",
            "- id: go\n    uses: hello\n    session: continue",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.field == "steps.go.session"),
        "issues: {issues:?}"
    );
}

#[test]
fn session_continue_on_an_agent_inside_a_loop_is_valid() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout\n    needs: [go]",
            "- id: wrap\n    needs: [go]\n    loop:\n      until: steps.inner.exit == 'done'\n      steps:\n        - id: inner\n          uses: hello\n          session: continue\n          with: { ticket: \"{{ inputs.ticket }}\" }",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(issues.is_empty(), "issues: {issues:?}");
}

#[test]
fn model_override_on_a_non_agent_step_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout",
            "- id: wrap\n    uses: shout\n    model: x/y",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.message.contains("model")),
        "issues: {issues:?}"
    );
}

#[test]
fn broken_with_template_is_reported_with_field_and_step() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "with: { ticket: \"{{ inputs.ticket }}\" }",
            "with: { ticket: \"{{ steps.ghost.output.x }}\" }",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("ghost") && i.field == "steps.go.with.ticket"),
        "issues: {issues:?}"
    );
}

#[test]
fn broken_md_body_is_reported_with_the_node_file() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "hello", |b| {
        b.replace(
            "Say something about {{ inputs.ticket }} and submit.",
            "{{ steps.ghost.output.x }}",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("ghost") && i.file.ends_with("hello/NODE.md")),
        "issues: {issues:?}"
    );
}

#[test]
fn md_body_reading_a_workflow_input_the_node_does_not_declare_is_reported() {
    // At run time a node body sees only its own inputs.
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "shout", |_| {
        "---\ntype: approval\ninputs: {}\n---\nApprove {{ inputs.ticket }}?".to_string()
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.file.ends_with("shout/NODE.md") && i.field == "body"),
        "issues: {issues:?}"
    );
}

#[test]
fn undeclared_exit_literal_in_when_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout\n    needs: [go]",
            "- id: wrap\n    uses: shout\n    needs: [go]\n    when: steps.go.exit == 'banana'",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.message.contains("banana")),
        "issues: {issues:?}"
    );
}

#[test]
fn declared_exit_literal_in_when_is_valid() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout\n    needs: [go]",
            "- id: wrap\n    uses: shout\n    needs: [go]\n    when: steps.go.exit == 'needs_decision'",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(issues.is_empty(), "issues: {issues:?}");
}

#[test]
fn reserved_exit_literals_in_when_are_valid() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout\n    needs: [go]",
            "- id: wrap\n    uses: shout\n    needs: [go]\n    when: steps.go.exit != 'failed' and steps.go.exit != 'skipped'",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(issues.is_empty(), "issues: {issues:?}");
}

#[test]
fn unknown_with_key_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "with: { ticket: \"{{ inputs.ticket }}\" }",
            "with: { nope: 1 }",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("unknown input") && i.message.contains("nope")),
        "issues: {issues:?}"
    );
}

#[test]
fn missing_required_with_key_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace("    with: { ticket: \"{{ inputs.ticket }}\" }\n", "\n")
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("missing input") && i.message.contains("ticket")),
        "issues: {issues:?}"
    );
}

#[test]
fn unknown_model_is_reported_against_pi_models() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace("uses: hello\n", "uses: hello\n    model: zzz/nope\n")
    });
    let lw = load_workflow_dir(&wf_dir, None).expect("load");
    let issues = validate_wf(
        &lw,
        Some(&["anthropic/claude-haiku-4-5".to_string()]),
        None,
        &WorkflowSource::none(),
    );
    assert!(
        issues.iter().any(|i| i.message.contains("zzz/nope")),
        "issues: {issues:?}"
    );

    // Without the pi list the model check is skipped entirely.
    let issues = validate_wf(&lw, None, None, &WorkflowSource::none());
    assert!(
        !issues.iter().any(|i| i.message.contains("zzz/nope")),
        "issues: {issues:?}"
    );
}

#[test]
fn known_model_is_valid() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "uses: hello\n",
            "uses: hello\n    model: anthropic/claude-haiku-4-5\n",
        )
    });
    let lw = load_workflow_dir(&wf_dir, None).expect("load");
    let issues = validate_wf(
        &lw,
        Some(&["anthropic/claude-haiku-4-5".to_string()]),
        None,
        &WorkflowSource::none(),
    );
    assert!(issues.is_empty(), "issues: {issues:?}");
}

#[test]
fn broken_node_becomes_a_load_issue() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "hello", |b| {
        b.replace("type: agent\n", "type: tool\n")
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.field == "load" && i.message.contains("hello/NODE.md")),
        "issues: {issues:?}"
    );
}

#[test]
fn inverted_exit_literal_comparison_is_reported() {
    // "'banana' == steps.go.exit" — the literal on the LEFT of the operator
    // must be checked too, not only `steps.go.exit == 'banana'`.
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "  - id: go\n    uses: hello",
            "  - id: go\n    uses: hello\n    when: \"'banana' == steps.go.exit\"",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("'banana' is not a declared exit")),
        "issues: {issues:?}"
    );
}

#[test]
fn body_referencing_steps_is_reported() {
    // The spec's context table: a node body sees only `inputs` (and `run`);
    // `steps` is workflow-level. A body reading steps.* must fail validation
    // instead of passing here and failing (or worse, silently working) at
    // runtime.
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "hello", |b| {
        b.replace(
            "Say something about {{ inputs.ticket }} and submit.",
            "Ticket kind: {{ steps.go.output.kind }}",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.field == "body" && i.message.contains("steps")),
        "issues: {issues:?}"
    );
}

#[test]
fn workflow_inputs_with_bad_type_are_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace("  ticket: { type: string }", "  ticket: { type: weird }")
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.field == "inputs.ticket"),
        "issues: {issues:?}"
    );
}

#[test]
fn broken_until_expression_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout\n    needs: [go]",
            "- id: wrap\n    needs: [go]\n    loop:\n      until: steps.ghost.exit == 'done'\n      steps:\n        - id: inner\n          uses: hello\n          with: { ticket: \"{{ inputs.ticket }}\" }",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.message.contains("ghost")),
        "issues: {issues:?}"
    );
}

#[test]
fn until_with_undeclared_exit_literal_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout\n    needs: [go]",
            "- id: wrap\n    needs: [go]\n    loop:\n      until: steps.inner.exit == 'banana'\n      steps:\n        - id: inner\n          uses: hello\n          with: { ticket: \"{{ inputs.ticket }}\" }",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.message.contains("banana")),
        "issues: {issues:?}"
    );
}

#[test]
fn loop_previous_in_body_is_valid() {
    // A body step referencing `loop.previous.<id>` renders in iteration 2:
    // the canonical validation context provides a sample previous
    // iteration (every body step with exit "done" and sample output).
    let (_tmp, wf_dir) = fixture("minimal");
    common::write_node(
        &wf_dir,
        "iterate",
        "---\ntype: agent\ninputs: {}\nexits: [done]\noutput_schema: { type: object }\n---\n{% if loop.previous.inner.exit != 'done' %}again{% else %}{{ loop.previous.inner.output.word }}{% endif %}\n",
    );
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout\n    needs: [go]",
            "- id: wrap\n    needs: [go]\n    loop:\n      until: steps.inner.exit == 'done'\n      steps:\n        - id: inner\n          uses: hello\n          with: { ticket: \"{{ inputs.ticket }}\" }\n        - id: iter\n          uses: iterate\n          needs: [inner]",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(issues.is_empty(), "issues: {issues:?}");
}

#[test]
fn sample_from_follows_the_fixed_policy() {
    use serde_json::json;
    assert_eq!(sample_from(&json!({ "type": "string" })), json!(""));
    assert_eq!(sample_from(&json!({ "type": "integer" })), json!(0));
    assert_eq!(sample_from(&json!({ "type": "number" })), json!(0));
    assert_eq!(sample_from(&json!({ "type": "boolean" })), json!(false));
    assert_eq!(sample_from(&json!({ "type": "array" })), json!([""]));
    assert_eq!(
        sample_from(&json!({ "type": "array", "items": { "type": "number" } })),
        json!([0])
    );
    assert_eq!(sample_from(&json!({ "type": "object" })), json!({}));
    assert_eq!(
        sample_from(
            &json!({ "type": "object", "properties": { "a": { "type": "string" }, "b": { "type": "array" } } })
        ),
        json!({ "a": "", "b": [""] })
    );
    assert_eq!(sample_from(&json!({ "no": "type" })), json!(""));
}

#[test]
fn undeclared_exit_literal_with_bracketed_step_id_is_reported() {
    // `steps['go'].exit == 'banana'`: the spec's own example workflow
    // uses bracketed ids, so the exit-literal scan must see them too.
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout\n    needs: [go]",
            "- id: wrap\n    uses: shout\n    needs: [go]\n    when: steps['go'].exit == 'banana'",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.message.contains("banana")),
        "issues: {issues:?}"
    );
}

#[test]
fn validate_all_checks_local_and_global_workflows() {
    use keel::commands::validate::validate_all;
    let home = TempDir::new();
    common::copy_dir(
        &fixture_src("minimal"),
        &home.as_ref().join("workflows/good"),
    );

    // A second global workflow with one broken step: its issues are
    // collected under its own name.
    let bad = home.as_ref().join("workflows/bad");
    common::copy_dir(&fixture_src("minimal"), &bad);
    let yaml = bad.join("workflow.yaml");
    let body = std::fs::read_to_string(&yaml).expect("read yaml");
    std::fs::write(&yaml, body.replace("uses: hello", "uses: ghost")).expect("write yaml");

    let project = TempDir::new();
    let root = project.as_ref().join(".keel");
    common::copy_dir(&fixture_src("minimal"), &root.join("workflows/local1"));

    let issues = validate_all(Some(&root), home.as_ref(), None, None, None).expect("validate all");
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("ghost") && i.field == "steps.go.uses"),
        "issues: {issues:?}"
    );
    assert!(
        issues.len() == 1,
        "only the broken workflow reports: {issues:?}"
    );
}

#[test]
fn node_inputs_overlay_validates_bodies_fed_from_step_outputs() {
    // The spec's canonical trigger: an approval node whose body uses
    // `inputs.spec_path`, fed by a step with
    // `with: { spec_path: "{{ steps.spec.output.path }}" }`. The node's
    // canonical inputs are the step's `with` overlaid on the workflow's.
    let (_tmp, wf_dir) = fixture("minimal");
    common::write_node(
        &wf_dir,
        "approve",
        "---\ntype: approval\ninputs:\n  spec_path: { type: string }\n---\nRevisa la spec en {{ inputs.spec_path }}.\n",
    );
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout\n    needs: [go]",
            "- id: wrap\n    uses: approve\n    needs: [go]\n    with: { spec_path: \"{{ steps.go.output.word }}\" }",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(issues.is_empty(), "issues: {issues:?}");
}

#[test]
fn exit_scan_does_not_panic_on_multibyte_char_after_steps() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout\n    needs: [go]",
            "- id: wrap\n    uses: shout\n    needs: [go]\n    when: inputs.ticket != 'steps→'",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(issues.is_empty(), "issues: {issues:?}");
}

#[test]
fn exit_scan_sees_double_quoted_literals() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replace(
            "- id: wrap\n    uses: shout\n    needs: [go]",
            "- id: wrap\n    uses: shout\n    needs: [go]\n    when: steps.go.exit == \"banana\"",
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.message.contains("banana")),
        "issues: {issues:?}"
    );
}

#[test]
fn validate_all_maps_load_errors_per_workflow_and_continues() {
    use keel::commands::validate::validate_all;
    let home = TempDir::new();

    // aaa: a real validation issue (ghost uses); zzz: broken at load
    // (unknown node type). Both must surface, one issue each.
    let aaa = home.as_ref().join("workflows/aaa");
    common::copy_dir(&fixture_src("minimal"), &aaa);
    let yaml = aaa.join("workflow.yaml");
    let body = std::fs::read_to_string(&yaml).expect("read yaml");
    std::fs::write(&yaml, body.replace("uses: hello", "uses: ghost")).expect("write yaml");

    let zzz = home.as_ref().join("workflows/zzz");
    common::copy_dir(&fixture_src("minimal"), &zzz);
    common::write_node(&zzz, "hello", "---\ntype: tool\n---\n");

    let issues = validate_all(None, home.as_ref(), None, None, None).expect("validate all");
    assert_eq!(issues.len(), 2, "issues: {issues:?}");
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("ghost") && i.field == "steps.go.uses"),
        "issues: {issues:?}"
    );
    assert!(
        issues.iter().any(|i| i.field == "load"),
        "issues: {issues:?}"
    );
}

#[test]
fn a_name_not_found_is_not_blamed_on_a_folder_that_differs_only_in_case() {
    use keel::commands::validate::validate_all;
    let home = TempDir::new();
    let project = TempDir::new();
    let keel = project.as_ref().join(".keel");
    std::fs::create_dir_all(keel.join("workflows/review")).unwrap();
    std::fs::write(keel.join("workflows/review/workflow.yaml"), "steps: []\n").unwrap();

    let issues =
        validate_all(Some(&keel), home.as_ref(), None, None, Some("Review")).expect("validate");
    assert_eq!(issues.len(), 1, "issues: {issues:?}");
    assert_eq!(issues[0].field, "load");
    assert_eq!(issues[0].message, "workflow 'Review' not found");
    assert_eq!(
        issues[0].file,
        home.as_ref().join("workflows/Review").display().to_string()
    );
}

#[test]
fn a_broken_workflow_yaml_is_named_once_in_its_load_issue() {
    use keel::commands::validate::validate_all;
    let home = TempDir::new();
    let wf = home.as_ref().join("workflows/broken");
    std::fs::create_dir_all(&wf).unwrap();
    std::fs::write(wf.join("workflow.yaml"), "steps: [\n").unwrap();

    let issues =
        validate_all(None, home.as_ref(), None, None, Some("broken")).expect("validate named");

    let yaml = wf.join("workflow.yaml");
    assert!(
        issues[0]
            .message
            .starts_with(&format!("{}: did not find", yaml.display())),
        "issues: {issues:?}"
    );
}

#[test]
fn named_validate_maps_load_errors_like_the_batch() {
    use keel::commands::validate::validate_all;
    let home = TempDir::new();
    let wf = home.as_ref().join("workflows/broken");
    common::copy_dir(&fixture_src("minimal"), &wf);
    common::write_node(&wf, "hello", "---\ntype: tool\n---\n");

    let issues =
        validate_all(None, home.as_ref(), None, None, Some("broken")).expect("validate named");
    assert_eq!(issues.len(), 1, "issues: {issues:?}");
    assert_eq!(issues[0].field, "load", "issues: {issues:?}");
}
/// Issues of workflow `name` of `home`, its calls resolved in `home`,
/// as `keel validate` prints them.
fn call_issues(home: &Path, name: &str) -> Vec<String> {
    let source = WorkflowSource::live(None, home);
    validate_dir(&home.join("workflows").join(name), None, None, &source)
        .into_iter()
        .map(|i| i.to_string())
        .collect()
}

#[test]
fn workdir_on_a_workflow_step_is_valid() {
    let home = TempDir::new();
    common::leaf_workflow(home.as_ref());
    common::write_workflow(
        home.as_ref(),
        "top",
        "steps:\n  - id: call\n    workflow: leaf\n    workdir: \"/tmp\"\n    with: { n: x }\n",
    );
    assert_eq!(call_issues(home.as_ref(), "top"), Vec::<String>::new());
}

fn caller(target: &str) -> String {
    format!("steps:\n  - id: call\n    workflow: {target}\n    with: {{ n: x }}\n")
}

#[test]
fn a_step_calling_a_workflow_with_a_result_is_valid() {
    let home = TempDir::new();
    common::leaf_workflow(home.as_ref());
    common::write_workflow(home.as_ref(), "top", &caller("leaf"));
    assert_eq!(call_issues(home.as_ref(), "top"), Vec::<String>::new());
}

#[test]
fn the_roots_result_may_name_a_workflow_step() {
    let home = TempDir::new();
    common::leaf_workflow(home.as_ref());
    common::write_workflow(
        home.as_ref(),
        "mid",
        &format!("result: call\n{}", caller("leaf")),
    );
    assert_eq!(call_issues(home.as_ref(), "mid"), Vec::<String>::new());
}

#[test]
fn a_called_workflow_that_does_not_exist_is_reported() {
    let home = TempDir::new();
    common::write_workflow(home.as_ref(), "top", &caller("ghost"));
    let issues = call_issues(home.as_ref(), "top");
    assert_eq!(issues.len(), 1, "issues: {issues:?}");
    assert!(
        issues[0].ends_with("top/workflow.yaml:steps.call.workflow: workflow 'ghost' not found"),
        "{issues:?}"
    );
}

#[test]
fn a_called_workflow_that_fails_to_load_is_reported_with_the_loaders_error() {
    let home = TempDir::new();
    common::write_workflow(home.as_ref(), "broken", "steps: [\n");
    // No `with:` on the call: nothing else may add an issue, so the
    // loader's error is the one finding.
    common::write_workflow(
        home.as_ref(),
        "top",
        "steps:\n  - id: call\n    workflow: broken\n",
    );
    let issues = call_issues(home.as_ref(), "top");
    assert_eq!(issues.len(), 1, "issues: {issues:?}");
    assert!(
        issues[0].contains(":steps.call.workflow: workflow 'broken' failed to load: "),
        "{issues:?}"
    );
}

#[test]
fn a_call_cycle_is_reported_once_at_the_step_that_starts_it() {
    let home = TempDir::new();
    common::write_workflow(
        home.as_ref(),
        "a",
        &format!("result: call\n{}", caller("b")),
    );
    common::write_workflow(
        home.as_ref(),
        "b",
        &format!("result: call\n{}", caller("a")),
    );
    let issues = call_issues(home.as_ref(), "a");
    assert_eq!(
        issues
            .iter()
            .filter(|i| i.contains("workflow call cycle"))
            .count(),
        1,
        "{issues:?}"
    );
    assert!(
        issues.iter().any(|i| i.ends_with(
            "a/workflow.yaml:steps.call.workflow: workflow call cycle: 'a' -> 'b' -> 'a'"
        )),
        "{issues:?}"
    );
}

#[test]
fn a_cycle_is_reported_once_whichever_step_of_the_root_starts_it() {
    let home = TempDir::new();
    common::leaf_workflow(home.as_ref());
    common::write_workflow(
        home.as_ref(),
        "a",
        "result: first\nsteps:\n  - id: first\n    workflow: leaf\n    with: { n: x }\n  - id: second\n    workflow: b\n    with: { n: x }\n  - id: third\n    workflow: b\n    with: { n: x }\n  - id: fourth\n    needs: [second]\n    workflow: leaf\n    with: { n: x }\n    when: steps.second.exit == 'nope'\n",
    );
    common::write_workflow(
        home.as_ref(),
        "b",
        &format!("result: call\n{}", caller("a")),
    );
    let issues = call_issues(home.as_ref(), "a");
    assert_eq!(
        issues
            .iter()
            .filter(|i| i.contains("workflow call cycle"))
            .count(),
        1,
        "{issues:?}"
    );
    assert!(
        issues.iter().any(|i| i.ends_with(
            "a/workflow.yaml:steps.second.workflow: workflow call cycle: 'a' -> 'b' -> 'a'"
        )),
        "{issues:?}"
    );
    assert!(
        !issues.iter().any(|i| i.contains("steps.first.workflow")),
        "{issues:?}"
    );
    assert!(
        !issues.iter().any(|i| i.contains("steps.third.workflow")),
        "{issues:?}"
    );
    // A child on the call cycle whose `result` resolves still has its
    // exits checked: `second` calls `b`, whose `result` follows `b` -> `a`
    // -> `first` -> `leaf`, so its contract is leaf's `done, changes`;
    // `fourth` reads that exit.
    assert!(
        issues.iter().any(|i| i.ends_with(
            ":steps.fourth.when: 'nope' is not a declared exit of step 'second' (declared: done, changes)"
        )),
        "{issues:?}"
    );
}

#[test]
fn a_workflow_calling_itself_is_a_cycle() {
    let home = TempDir::new();
    common::write_workflow(
        home.as_ref(),
        "me",
        &format!("result: call\n{}", caller("me")),
    );
    let issues = call_issues(home.as_ref(), "me");
    assert!(
        issues
            .iter()
            .any(|i| i.ends_with(":steps.call.workflow: workflow call cycle: 'me' -> 'me'")),
        "{issues:?}"
    );
}

#[test]
fn a_called_workflow_without_a_result_cannot_be_called() {
    let home = TempDir::new();
    common::write_workflow(home.as_ref(), "plain", "steps: []\n");
    common::write_workflow(home.as_ref(), "top", &caller("plain"));
    let issues = call_issues(home.as_ref(), "top");
    assert!(
        issues.iter().any(|i| i.ends_with(
            ":steps.call.workflow: workflow 'plain' declares no result step; it cannot be called"
        )),
        "{issues:?}"
    );
}

#[test]
fn a_workflow_step_takes_no_uses_loop_model_thinking_limits_or_session() {
    let home = TempDir::new();
    common::leaf_workflow(home.as_ref());
    common::write_workflow(
        home.as_ref(),
        "top",
        "steps:\n  - id: call\n    workflow: leaf\n    uses: x\n    model: a/b\n    thinking: low\n    session: continue\n    limits: { timeout_min: 1 }\n    with: { n: x }\n",
    );
    let issues = call_issues(home.as_ref(), "top");
    for expected in [
        ":steps.call.workflow: step 'call' must have exactly one of uses, loop, foreach or workflow",
        ":steps.call.model: model override 'a/b' has no effect on a workflow step",
        ":steps.call.thinking: thinking override has no effect on a workflow step",
        ":steps.call.limits: limits have no effect on a workflow step",
        ":steps.call.session: session: continue is only valid on agent steps",
    ] {
        assert!(
            issues.iter().any(|i| i.ends_with(expected)),
            "missing {expected}: {issues:?}"
        );
    }
}

#[test]
fn a_workflow_name_that_is_not_a_plain_folder_name_is_reported_as_such() {
    let home = TempDir::new();
    common::write_workflow(
        home.as_ref(),
        "top",
        "steps:\n  - id: call\n    workflow: ../leaf\n",
    );
    let issues = call_issues(home.as_ref(), "top");
    assert_eq!(issues.len(), 1, "issues: {issues:?}");
    assert!(
        issues[0].ends_with(
            ":steps.call.workflow: workflow name '../leaf' must use only letters, digits, '-' and '_'"
        ),
        "{issues:?}"
    );
}
/// `top` calls `leaf` and routes on its result; `after` is a text script.
fn routed(home: &Path, when: &str, read: &str) {
    common::leaf_workflow(home);
    let top = common::write_workflow(
        home,
        "top",
        &format!(
            "steps:\n  - id: call\n    workflow: leaf\n    with: {{ n: x }}\n  - id: after\n    uses: after\n    needs: [call]\n    when: {when}\n    with: {{ v: \"{read}\" }}\n"
        ),
    );
    common::write_script_node(&top, "after", "true", "inputs:\n  v: { type: string }\n");
}

#[test]
fn a_parent_routes_on_the_childs_exits_and_reads_its_output() {
    let home = TempDir::new();
    routed(
        home.as_ref(),
        "steps.call.exit == 'changes'",
        "{{ steps.call.output.v }}",
    );
    assert_eq!(call_issues(home.as_ref(), "top"), Vec::<String>::new());
}

#[test]
fn an_exit_the_childs_result_does_not_declare_is_reported() {
    let home = TempDir::new();
    routed(
        home.as_ref(),
        "steps.call.exit == 'nope'",
        "{{ steps.call.output.v }}",
    );
    let issues = call_issues(home.as_ref(), "top");
    assert!(
        issues.iter().any(|i| i.ends_with(
            ":steps.after.when: 'nope' is not a declared exit of step 'call' (declared: done, changes)"
        )),
        "{issues:?}"
    );
}

#[test]
fn a_field_the_childs_result_does_not_output_is_reported() {
    let home = TempDir::new();
    routed(
        home.as_ref(),
        "steps.call.exit == 'done'",
        "{{ steps.call.output.missing }}",
    );
    let issues = call_issues(home.as_ref(), "top");
    assert!(
        issues.iter().any(|i| i.contains(":steps.after.with.v: ")),
        "{issues:?}"
    );
}
#[test]
fn a_reserved_exit_is_allowed_on_a_workflow_step() {
    let home = TempDir::new();
    routed(
        home.as_ref(),
        "steps.call.exit == 'failed'",
        "{{ steps.call.output.v }}",
    );
    assert_eq!(call_issues(home.as_ref(), "top"), Vec::<String>::new());
}

#[test]
fn an_input_the_child_defaults_may_be_left_out_of_with() {
    let home = TempDir::new();
    let child = common::write_workflow(
        home.as_ref(),
        "child",
        "inputs:\n  n: { type: string }\n  opt: { type: string, default: d }\nresult: out\nsteps:\n  - id: out\n    uses: out\n    with: { n: \"{{ inputs.n }}\" }\n",
    );
    common::write_script_node(
        &child,
        "out",
        "true",
        "inputs:\n  n: { type: string }\nexit_codes: { 0: done }\n",
    );
    common::write_workflow(
        home.as_ref(),
        "top",
        "steps:\n  - id: call\n    workflow: child\n    with: { n: x }\n",
    );
    assert_eq!(call_issues(home.as_ref(), "top"), Vec::<String>::new());
}

#[test]
fn with_is_checked_against_the_childs_inputs() {
    let home = TempDir::new();
    common::leaf_workflow(home.as_ref());
    common::write_workflow(
        home.as_ref(),
        "top",
        "steps:\n  - id: call\n    workflow: leaf\n    with: { m: x }\n",
    );
    let issues = call_issues(home.as_ref(), "top");
    assert!(
        issues
            .iter()
            .any(|i| i.ends_with(":steps.call.with.m: unknown input 'm' for workflow leaf")),
        "{issues:?}"
    );
    assert!(
        issues
            .iter()
            .any(|i| i.ends_with(":steps.call.with: missing input 'n' for workflow leaf")),
        "{issues:?}"
    );
}

#[test]
fn a_foreach_may_call_a_workflow_whose_only_approval_is_used_by_no_step() {
    let home = TempDir::new();
    common::leaf_workflow(home.as_ref());
    // `shelf` is `leaf` plus an approval node no step of it runs: it can
    // never wait, so a foreach may call it.
    let shelf = common::write_workflow(
        home.as_ref(),
        "shelf",
        "inputs:\n  n: { type: string }\nresult: out\nsteps:\n  - id: out\n    uses: out\n    with: { n: \"{{ inputs.n }}\" }\n",
    );
    common::write_script_node(
        &shelf,
        "out",
        "true",
        "inputs:\n  n: { type: string }\nexit_codes: { 0: done, 3: changes }\noutput_format: json\noutput_schema: { type: object, properties: { v: { type: string } } }\n",
    );
    common::write_node(&shelf, "gate", "---\ntype: approval\n---\nOk?\n");
    common::write_workflow(
        home.as_ref(),
        "top",
        "steps:\n  - id: f\n    foreach:\n      items: \"[1]\"\n      steps:\n        - id: call\n          workflow: shelf\n          with: { n: x }\n",
    );
    assert_eq!(call_issues(home.as_ref(), "top"), Vec::<String>::new());
}

#[test]
fn a_workflow_that_may_wait_on_a_person_cannot_run_inside_a_foreach() {
    let home = TempDir::new();
    common::leaf_workflow(home.as_ref());
    let gated = common::write_workflow(
        home.as_ref(),
        "gated",
        "result: g\nsteps:\n  - id: g\n    uses: g\n",
    );
    common::write_node(&gated, "g", "---\ntype: approval\n---\nOk?\n");
    let each = |target: &str, with: &str| {
        format!(
            "inputs:\n  list: {{ type: array, default: [a] }}\nsteps:\n  - id: f\n    foreach:\n      items: inputs.list\n      steps:\n        - id: call\n          workflow: {target}\n{with}"
        )
    };
    common::write_workflow(home.as_ref(), "waits", &each("gated", ""));
    common::write_workflow(
        home.as_ref(),
        "fine",
        &each("leaf", "          with: { n: x }\n"),
    );

    let issues = call_issues(home.as_ref(), "waits");
    assert!(
        issues.iter().any(|i| i.ends_with(
            ":steps.call.workflow: workflow 'gated' may wait on a person (approval or ask: true); it cannot run inside a foreach"
        )),
        "{issues:?}"
    );
    assert_eq!(call_issues(home.as_ref(), "fine"), Vec::<String>::new());
}

/// `top`'s `call` step calls `target`, and `l` reads `call`'s exit in a
/// `when` and a loop `until`: the exit issue may appear only when the
/// child resolves to a contract.
fn exit_issue_is_absent_when_the_child_cannot_resolve(issues: &[String]) {
    assert!(
        !issues.iter().any(|i| i.contains("not a declared exit")),
        "{issues:?}"
    );
}

#[test]
fn a_broken_child_adds_no_exit_issue() {
    let home = TempDir::new();
    let when_and_until = "  - id: l\n    needs: [call]\n    when: steps.call.exit == 'whatever'\n    loop:\n      until: steps.call.exit == 'done'\n      steps: []\n";
    common::write_workflow(
        home.as_ref(),
        "top",
        &format!("steps:\n  - id: call\n    workflow: ghost\n{when_and_until}"),
    );
    let issues = call_issues(home.as_ref(), "top");
    // The call itself is reported: the child is a ghost.
    assert!(
        issues
            .iter()
            .any(|i| i.ends_with(":steps.call.workflow: workflow 'ghost' not found")),
        "missing the ghost issue: {issues:?}"
    );
    exit_issue_is_absent_when_the_child_cannot_resolve(&issues);

    // A child that loads but declares no `result` has no contract either.
    common::write_workflow(home.as_ref(), "plain", "steps: []\n");
    common::write_workflow(
        home.as_ref(),
        "top",
        &format!("steps:\n  - id: call\n    workflow: plain\n{when_and_until}"),
    );
    exit_issue_is_absent_when_the_child_cannot_resolve(&call_issues(home.as_ref(), "top"));

    // Two workflows whose `result` chain loops: `x`'s `result` is `go`,
    // which calls `y`; `y`'s is `go`, which calls `x` — never a node.
    common::write_workflow(
        home.as_ref(),
        "x",
        "result: go\nsteps:\n  - id: go\n    workflow: y\n",
    );
    common::write_workflow(
        home.as_ref(),
        "y",
        "result: go\nsteps:\n  - id: go\n    workflow: x\n",
    );
    common::write_workflow(
        home.as_ref(),
        "top",
        &format!("steps:\n  - id: call\n    workflow: x\n{when_and_until}"),
    );
    exit_issue_is_absent_when_the_child_cannot_resolve(&call_issues(home.as_ref(), "top"));
}

#[test]
fn result_must_name_a_top_level_step_with_uses_or_workflow() {
    let node = ("n", "---\ntype: approval\n---\nOk?\n");
    let unknown = issues_for("result: nope\nsteps:\n  - id: a\n    uses: n\n", &[node]);
    assert!(
        unknown
            .iter()
            .any(|i| i.ends_with(":result: result references unknown step 'nope'")),
        "{unknown:?}"
    );

    let inner = issues_for(
        "result: b\nsteps:\n  - id: l\n    loop:\n      until: steps.b.exit == 'done'\n      steps:\n        - id: b\n          uses: n\n",
        &[node],
    );
    assert!(
        inner.iter().any(|i| i.ends_with(
            ":result: result must name a top-level step; 'b' is inside a loop or foreach"
        )),
        "{inner:?}"
    );

    let container = issues_for(
        "result: l\nsteps:\n  - id: l\n    loop:\n      until: steps.b.exit == 'done'\n      steps:\n        - id: b\n          uses: n\n",
        &[node],
    );
    assert!(
        container.iter().any(|i| i.ends_with(
            ":result: result must name a step with uses or workflow; 'l' is a loop or foreach"
        )),
        "{container:?}"
    );

    let ok = issues_for("result: a\nsteps:\n  - id: a\n    uses: n\n", &[node]);
    assert_eq!(ok, Vec::<String>::new());

    let agent = ("ag", "---\ntype: agent\n---\nDo.\n");
    let each = issues_for(
        "result: f\nsteps:\n  - id: f\n    foreach:\n      items: \"[1]\"\n      steps:\n        - id: b\n          uses: ag\n",
        &[agent],
    );
    assert!(
        each.iter().any(|i| i.ends_with(
            ":result: result must name a step with uses or workflow; 'f' is a loop or foreach"
        )),
        "{each:?}"
    );
}

#[test]
fn validate_called_reports_the_issues_of_what_a_workflow_calls() {
    let home = TempDir::new();
    common::write_workflow(home.as_ref(), "bad", "result: nope\nsteps: []\n");
    common::write_workflow(home.as_ref(), "top", &caller("bad"));
    let source = WorkflowSource::live(None, home.as_ref());
    let top = source.load("top").unwrap();
    let issues: Vec<String> = keel::validate::validate_called(&top, None, None, &source)
        .into_iter()
        .map(|i| i.to_string())
        .collect();
    assert!(
        issues
            .iter()
            .any(|i| i.ends_with("bad/workflow.yaml:result: result references unknown step 'nope'")),
        "{issues:?}"
    );
}

#[test]
fn validate_all_of_one_name_includes_what_it_calls() {
    let home = TempDir::new();
    common::write_workflow(home.as_ref(), "bad", "result: nope\nsteps: []\n");
    common::write_workflow(home.as_ref(), "top", &caller("bad"));
    let issues =
        keel::commands::validate::validate_all(None, home.as_ref(), None, None, Some("top"))
            .unwrap();
    assert!(
        issues
            .iter()
            .any(|i| i.field == "result" && i.file.ends_with("bad/workflow.yaml")),
        "{issues:?}"
    );
}
#[test]
fn the_batch_path_validates_the_calls_of_every_workflow() {
    let home = TempDir::new();
    common::leaf_workflow(home.as_ref());
    common::write_workflow(home.as_ref(), "top", &caller("leaf"));
    common::write_workflow(home.as_ref(), "bad", &caller("ghost"));
    let issues =
        keel::commands::validate::validate_all(None, home.as_ref(), None, None, None).unwrap();
    assert_eq!(issues.len(), 1, "issues: {issues:?}");
    assert_eq!(issues[0].field, "steps.call.workflow", "issues: {issues:?}");
    assert!(
        issues[0].file.ends_with("bad/workflow.yaml"),
        "issues: {issues:?}"
    );
}
#[test]
fn validating_one_workflow_of_a_cycle_reports_the_cycle_once() {
    let home = TempDir::new();
    common::write_workflow(
        home.as_ref(),
        "a",
        &format!("result: call\n{}", caller("b")),
    );
    common::write_workflow(
        home.as_ref(),
        "b",
        &format!("result: call\n{}", caller("a")),
    );
    common::write_workflow(
        home.as_ref(),
        "me",
        &format!("result: call\n{}", caller("me")),
    );
    let a =
        keel::commands::validate::validate_all(None, home.as_ref(), None, None, Some("a")).unwrap();
    assert_eq!(
        a.iter()
            .filter(|i| i.message.contains("workflow call cycle: 'a' -> 'b' -> 'a'"))
            .count(),
        1,
        "issues: {a:?}"
    );
    let me = keel::commands::validate::validate_all(None, home.as_ref(), None, None, Some("me"))
        .unwrap();
    assert_eq!(
        me.iter()
            .filter(|i| i.message.contains("workflow call cycle: 'me' -> 'me'"))
            .count(),
        1,
        "issues: {me:?}"
    );
}

#[test]
fn a_workflow_step_with_a_spurious_uses_reports_only_the_workflow_step_issues() {
    let home = TempDir::new();
    common::leaf_workflow(home.as_ref());
    let top = home.as_ref().join("workflows").join("top");
    std::fs::create_dir_all(&top).unwrap();
    // The spurious `uses` names a real agent node, so a missing guard
    // would resolve it: its exits would judge `when` literals and its
    // kind the model override.
    common::write_node(
        &top,
        "sc",
        "---\ntype: agent\nexits: [done, needs_decision]\n---\nDo.\n",
    );
    common::write_node(&top, "gate", "---\ntype: approval\n---\nOk?\n");
    std::fs::write(
        top.join("workflow.yaml"),
        "steps:\n  - id: s\n    workflow: leaf\n    uses: sc\n    model: a/b\n    with: { n: x, zzz: y }\n  - id: each\n    foreach:\n      items: \"[1]\"\n      steps:\n        - id: g\n          workflow: leaf\n          uses: gate\n          with: { n: x }\n  - id: watch\n    uses: gate\n    when: steps.s.exit == 'whatever'\n",
    )
    .unwrap();
    let issues = call_issues(home.as_ref(), "top");
    for (id, _) in [("s", ()), ("g", ())] {
        assert!(
            issues.iter().any(|i| i.ends_with(&format!(
                ":steps.{id}.workflow: step '{id}' must have exactly one of uses, loop, foreach or workflow"
            ))),
            "missing shape issue for '{id}': {issues:?}"
        );
    }
    assert_eq!(
        issues
            .iter()
            .filter(|i| i
                .ends_with(":steps.s.model: model override 'a/b' has no effect on a workflow step"))
            .count(),
        1,
        "issues: {issues:?}"
    );
    assert_eq!(
        issues
            .iter()
            .filter(|i| i.contains("steps.s.model"))
            .count(),
        1,
        "issues: {issues:?}"
    );
    assert!(
        !issues.iter().any(|i| i.contains("for node")),
        "issues: {issues:?}"
    );
    assert!(
        !issues.iter().any(|i| i.contains("on a script step")),
        "issues: {issues:?}"
    );
    assert!(
        !issues
            .iter()
            .any(|i| i.contains("approval steps cannot run inside a foreach")),
        "issues: {issues:?}"
    );

    // With a model list that does not hold a/b, the spurious agent node
    // must stay invisible to the exit-literal and model checks: the exit
    // issue, judged against the called workflow's contract, names leaf's
    // exits — never sc's `needs_decision` — and no model issue appears.
    let source = WorkflowSource::live(None, home.as_ref());
    let with_models = validate_dir(&top, Some(&["x/y".to_string()]), None, &source);
    assert!(
        with_models.iter().any(|i| i
            .message
            .contains("'whatever' is not a declared exit of step 's' (declared: done, changes)")),
        "issues: {with_models:?}"
    );
    assert!(
        !with_models
            .iter()
            .any(|i| i.message.contains("needs_decision")),
        "issues: {with_models:?}"
    );
    assert!(
        !with_models
            .iter()
            .any(|i| i.message.contains("unknown model")),
        "issues: {with_models:?}"
    );
}

/// Append a foreach step `each` (after `go`, over `[1, 2]`) whose body is `body`.
fn foreach_wf(wf_dir: &Path, body: &str) {
    edit_wf(wf_dir, |b| {
        format!(
            "{b}  - id: each\n    needs: [go]\n    foreach:\n      items: \"[1, 2]\"\n      steps:\n{body}"
        )
    });
}

/// Whether an issue has a field ending in `field_end` and exactly `message`.
fn has(wf_dir: &Path, field_end: &str, message: &str) -> bool {
    issues_of(wf_dir)
        .iter()
        .any(|i| i.field.ends_with(field_end) && i.message == message)
}

#[test]
fn a_valid_foreach_has_no_issues() {
    let (_tmp, wf_dir) = fixture("minimal");
    foreach_wf(
        &wf_dir,
        "        - id: per\n          uses: hello\n          with: { ticket: \"{{ foreach.item }}-{{ foreach.index }}\" }\n",
    );
    assert!(issues_of(&wf_dir).is_empty(), "{:?}", issues_of(&wf_dir));
}

#[test]
fn foreach_with_uses_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        format!("{b}  - id: each\n    uses: check\n    foreach: {{ items: \"[1]\", steps: [] }}\n")
    });
    assert!(
        has(
            &wf_dir,
            "steps.each.uses",
            "foreach step must not declare uses; its subgraph lives in foreach.steps"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
}
#[test]
fn foreach_concurrency_zero_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        format!(
            "{b}  - id: each\n    needs: [go]\n    foreach: {{ items: \"[1, 2]\", concurrency: 0, steps: [] }}\n"
        )
    });
    assert!(
        has(
            &wf_dir,
            "steps.each.foreach.concurrency",
            "must be at least 1"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn loop_and_foreach_together_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        format!(
            "{b}  - id: both\n    foreach: {{ items: \"[1]\", steps: [] }}\n    loop: {{ until: \"true\", steps: [] }}\n"
        )
    });
    assert!(
        has(
            &wf_dir,
            "steps.both.uses",
            "step 'both' must have exactly one of uses, loop, foreach or workflow"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn nesting_is_reported_both_ways() {
    let (_tmp, wf_dir) = fixture("minimal");
    foreach_wf(
        &wf_dir,
        "        - id: inner\n          foreach: { items: \"[1]\", steps: [] }\n        - id: lp\n          loop: { until: \"true\", steps: [] }\n",
    );
    assert!(
        has(
            &wf_dir,
            "steps.inner.foreach",
            "foreach cannot be nested inside a loop or another foreach"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
    assert!(
        has(
            &wf_dir,
            "steps.lp.loop",
            "loop cannot be nested inside a foreach"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn a_foreach_inside_a_loop_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        format!(
            "{b}  - id: lp\n    loop:\n      until: \"true\"\n      steps:\n        - id: inner\n          foreach: {{ items: \"[1]\", steps: [] }}\n"
        )
    });
    assert!(
        has(
            &wf_dir,
            "steps.inner.foreach",
            "foreach cannot be nested inside a loop or another foreach"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn a_loop_inside_a_loop_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        format!(
            "{b}  - id: lp\n    loop:\n      until: \"true\"\n      steps:\n        - id: inner\n          loop: {{ until: \"true\", steps: [] }}\n"
        )
    });
    assert!(
        has(
            &wf_dir,
            "steps.inner.loop",
            "loop cannot be nested inside another loop"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn approval_inside_foreach_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    common::write_node(&wf_dir, "gate", "---\ntype: approval\n---\nOk?\n");
    foreach_wf(&wf_dir, "        - { id: g, uses: gate }\n");
    assert!(
        has(
            &wf_dir,
            "steps.g.uses",
            "approval steps cannot run inside a foreach"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn an_agent_that_may_ask_cannot_run_inside_a_foreach() {
    for (node_ask, defaults) in [("ask: true\n", ""), ("", "defaults:\n  ask: true\n")] {
        let issues = issues_for(
            &format!(
                "{defaults}steps:\n  - id: each\n    foreach:\n      items: \"['a']\"\n      steps:\n        - id: work\n          uses: asker\n"
            ),
            &[(
                "asker",
                &format!("---\ntype: agent\ninputs: {{}}\n{node_ask}---\nGo.\n"),
            )],
        );
        assert!(
            issues.iter().any(|i| i.ends_with(
                "steps.work.uses: agents that may ask (ask: true) cannot run inside a foreach"
            )),
            "{issues:?}"
        );
    }
}

#[test]
fn a_node_with_ask_false_may_run_inside_a_foreach_whatever_the_defaults() {
    let issues = issues_for(
        "defaults:\n  ask: true\nsteps:\n  - id: each\n    foreach:\n      items: \"['a']\"\n      steps:\n        - id: work\n          uses: quiet\n",
        &[(
            "quiet",
            "---\ntype: agent\ninputs: {}\nask: false\n---\nGo.\n",
        )],
    );
    assert!(!issues.iter().any(|i| i.contains("may ask")), "{issues:?}");
}

#[test]
fn defaults_ask_leaves_script_nodes_inside_a_foreach_alone() {
    let issues = issues_for(
        "defaults:\n  ask: true\nsteps:\n  - id: each\n    foreach:\n      items: \"['a']\"\n      steps:\n        - id: work\n          uses: runner\n",
        &[(
            "runner",
            "---\ntype: script\nscript: run.sh\nexit_codes: { 0: done }\n---\n",
        )],
    );
    assert!(
        !issues.iter().any(|i| i.contains("may ask")),
        "script nodes are not agents: {issues:?}"
    );
}

#[test]
fn items_that_are_not_a_list_are_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        format!("{b}  - id: each\n    foreach: {{ items: \"inputs.ticket\", steps: [] }}\n")
    });
    assert!(
        has(
            &wf_dir,
            "steps.each.foreach.items",
            "foreach.items must evaluate to a list"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn items_that_do_not_evaluate_are_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        format!("{b}  - id: each\n    foreach: {{ items: \"steps.nope.output\", steps: [] }}\n")
    });
    assert!(
        issues_of(&wf_dir)
            .iter()
            .any(|i| i.field == "steps.each.foreach.items"),
        "{:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn a_body_step_read_from_outside_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    foreach_wf(
        &wf_dir,
        "        - id: per\n          uses: hello\n          with: { ticket: x }\n",
    );
    edit_wf(&wf_dir, |b| {
        format!(
            "{b}  - id: after\n    uses: hello\n    needs: [each]\n    with: {{ ticket: \"{{{{ steps.per.exit }}}}\" }}\n"
        )
    });
    assert!(
        has(
            &wf_dir,
            "steps.after.with.ticket",
            "step 'per' runs inside foreach 'each': read it through steps.each.output"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn the_foreach_output_validates_by_item_and_body_step() {
    let (_tmp, wf_dir) = fixture("minimal");
    foreach_wf(
        &wf_dir,
        "        - id: per\n          uses: hello\n          with: { ticket: x }\n",
    );
    edit_wf(&wf_dir, |b| {
        format!(
            "{b}  - id: after\n    uses: hello\n    needs: [each]\n    with: {{ ticket: \"{{{{ steps.each.output[0].steps.per.exit }}}}\" }}\n"
        )
    });
    assert!(issues_of(&wf_dir).is_empty(), "{:?}", issues_of(&wf_dir));
}

#[test]
fn session_continue_inside_foreach_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    foreach_wf(
        &wf_dir,
        "        - id: per\n          uses: hello\n          session: continue\n          with: { ticket: x }\n",
    );
    assert!(
        has(
            &wf_dir,
            "steps.per.session",
            "session: continue is only valid inside a loop"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn workdir_naming_a_foreach_body_step_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    foreach_wf(
        &wf_dir,
        "        - id: per\n          uses: hello\n          with: { ticket: x }\n",
    );
    edit_wf(&wf_dir, |b| {
        b.replacen(
            "steps:\n",
            "workdir: \"{{ steps.per.output.word }}\"\nsteps:\n",
            1,
        )
    });
    assert!(
        has(
            &wf_dir,
            "workdir",
            "workdir must reference top-level steps; 'per' is inside a loop or foreach"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn approval_exits_are_checked() {
    for (exits, message) in [
        ("[]", "exits must not be empty"),
        ("[done, done]", "duplicate exit 'done'"),
        ("[done, failed]", "'failed' is reserved by the runtime"),
    ] {
        let (_tmp, wf_dir) = fixture("minimal");
        common::write_node(
            &wf_dir,
            "gate",
            &format!("---\ntype: approval\nexits: {exits}\n---\nOk?\n"),
        );
        let issues = issues_of(&wf_dir);
        assert!(
            issues
                .iter()
                .any(|i| i.field == "exits" && i.message == message),
            "{exits}: {issues:?}"
        );
    }
}

#[test]
fn when_literals_are_checked_against_declared_approval_exits() {
    let (_tmp, wf_dir) = fixture("minimal");
    common::write_node(
        &wf_dir,
        "gate",
        "---\ntype: approval\nexits: [done, rework]\n---\nOk?\n",
    );
    edit_wf(&wf_dir, |b| {
        format!(
            "{b}  - {{ id: g, uses: gate }}\n  - id: r\n    uses: check\n    needs: [g]\n    when: steps.g.exit == 'rejected'\n"
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.message
            == "'rejected' is not a declared exit of step 'g' (declared: done, rework)"),
        "{issues:?}"
    );
}

#[test]
fn a_script_exit_that_several_codes_share_is_declared_once() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "check", |b| {
        b.replace(
            "exit_codes: { 0: done, 1: failed }",
            "exit_codes: { 0: done, 1: failed, 2: retry, 3: failed }",
        )
    });
    edit_wf(&wf_dir, |b| {
        format!(
            "{b}  - {{ id: c, uses: check }}\n  - id: r\n    uses: check\n    needs: [c]\n    when: steps.c.exit == 'oops'\n"
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.message
            == "'oops' is not a declared exit of step 'c' (declared: done, failed, retry)"),
        "{issues:?}"
    );
}

#[test]
fn a_bare_reference_to_a_hyphenated_id_names_the_step_before_the_dash() {
    // `steps.approve-spec.exit` is `steps.approve - spec.exit` to the
    // expression engine: validate must not check it as step `approve-spec`.
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        format!(
            "{b}  - {{ id: approve-spec, uses: shout }}\n  - id: r\n    uses: check\n    needs: [approve-spec]\n    when: steps.approve-spec.exit == 'bogus'\n"
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.field == "steps.r.when"
            && i.message == "step 'approve' is not a step of this workflow"),
        "{issues:?}"
    );
    assert!(
        !issues.iter().any(|i| i
            .message
            .contains("is not a declared exit of step 'approve-spec'")),
        "{issues:?}"
    );
}

#[test]
fn a_loop_with_max_iterations_zero_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b + "  - id: lp\n    loop:\n      max_iterations: 0\n      until: steps.inner.exit == 'done'\n      steps:\n        - id: inner\n          uses: check\n"
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.field == "steps.lp.loop.max_iterations"
                && i.message == "max_iterations must be at least 1"),
        "issues: {issues:?}"
    );
}

#[test]
fn a_step_id_outside_letters_digits_dash_and_underscore_is_reported() {
    for bad in ["../../x", "a.b", "a/b", "a b", ""] {
        let (_tmp, wf_dir) = fixture("minimal");
        edit_wf(&wf_dir, |b| {
            b + &format!("  - id: \"{bad}\"\n    uses: check\n")
        });
        let issues = issues_of(&wf_dir);
        assert!(
            issues.iter().any(|i| i.field == "steps"
                && i.message
                    == format!("step id '{bad}' must use only letters, digits, '-' and '_'")),
            "id {bad:?}, issues: {issues:?}"
        );
    }
}

#[test]
fn two_script_inputs_that_share_an_environment_variable_are_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "check", |b| {
        b.replace("script: run.sh\n", "script: run.sh\ninputs:\n  a-b: { type: string, default: x }\n  a_b: { type: string, default: y }\n")
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.file.ends_with("check/NODE.md")
            && i.field == "inputs"
            && i.message == "inputs 'a-b' and 'a_b' both reach the script as KEEL_INPUT_A_B"),
        "issues: {issues:?}"
    );
}

#[test]
fn a_reference_to_an_unknown_step_is_reported_even_behind_a_short_circuit() {
    for when in [
        "steps.go.exit == 'needs_decision' and steps.zzz.exit == 'done'",
        "steps.go.exit == 'done' or steps['zzz'].exit == 'done'",
    ] {
        let (_tmp, wf_dir) = fixture("minimal");
        edit_wf(&wf_dir, |b| {
            b.replace(
                "    needs: [go]",
                &format!("    needs: [go]\n    when: \"{when}\""),
            )
        });
        let issues = issues_of(&wf_dir);
        assert!(
            issues.iter().any(|i| i.field == "steps.wrap.when"
                && i.message == "step 'zzz' is not a step of this workflow"),
            "when {when:?}, issues: {issues:?}"
        );
    }
}

/// A pi MCP config in a temp dir listing `servers`, with a dummy entry per
/// server.
fn pi_mcp_with(servers: &[&str]) -> (TempDir, keel::keel_home::PiMcp) {
    let dir = TempDir::new();
    let path = dir.as_ref().join("mcp.json");
    let map: serde_json::Map<String, serde_json::Value> = servers
        .iter()
        .map(|s| (s.to_string(), serde_json::json!({ "url": "https://x" })))
        .collect();
    std::fs::write(&path, serde_json::json!({ "mcpServers": map }).to_string()).unwrap();
    let mcp = keel::keel_home::pi_mcp_at(&path);
    (dir, mcp)
}

#[test]
fn an_mcp_server_missing_from_pi_config_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "hello", |b| {
        b.replacen("---\n", "---\nmcp:\n  wiki: [\"*\"]\n", 1)
    });
    let (_cfg, mcp) = pi_mcp_with(&["tracker"]);
    let issues = validate_dir(&wf_dir, None, Some(&mcp), &WorkflowSource::none());
    assert!(
        issues.iter().any(|i| i.field == "mcp"
            && i.message
                .starts_with("server 'wiki' is not in pi's MCP config (")),
        "{issues:?}"
    );
}

#[test]
fn an_mcp_server_in_pi_config_is_accepted() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "hello", |b| {
        b.replacen("---\n", "---\nmcp:\n  tracker: [getIssue]\n", 1)
    });
    let (_cfg, mcp) = pi_mcp_with(&["tracker"]);
    assert!(validate_dir(&wf_dir, None, Some(&mcp), &WorkflowSource::none()).is_empty());
}

#[test]
fn an_mcp_server_listing_no_tools_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "hello", |b| {
        b.replacen("---\n", "---\nmcp:\n  tracker: []\n", 1)
    });
    let issues = validate_dir(&wf_dir, None, None, &WorkflowSource::none());
    assert!(
        issues
            .iter()
            .any(|i| i.field == "mcp" && i.message == "server 'tracker' lists no tools"),
        "{issues:?}"
    );
}

#[test]
fn an_unparseable_pi_mcp_config_is_reported_on_nodes_using_mcp() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "hello", |b| {
        b.replacen("---\n", "---\nmcp:\n  tracker: [\"*\"]\n", 1)
    });
    let cfg = TempDir::new();
    let path = cfg.as_ref().join("mcp.json");
    std::fs::write(&path, "{ not json").unwrap();
    let issues = validate_dir(
        &wf_dir,
        None,
        Some(&keel::keel_home::pi_mcp_at(&path)),
        &WorkflowSource::none(),
    );
    assert!(
        issues
            .iter()
            .any(|i| i.field == "mcp" && i.message.starts_with(&path.display().to_string())),
        "{issues:?}"
    );
}

#[test]
fn keel_validate_checks_mcp_servers_against_the_pi_config_it_finds() {
    let home = TempDir::new();
    let wf_dir = home.as_ref().join("workflows").join("minimal");
    common::copy_dir(&fixture_src("minimal"), &wf_dir);
    edit_node(&wf_dir, "hello", |b| {
        b.replacen("---\n", "---\nmcp:\n  wiki: [\"*\"]\n", 1)
    });
    let agent_dir = TempDir::new();
    std::fs::write(
        agent_dir.as_ref().join("mcp.json"),
        r#"{ "mcpServers": { "tracker": { "url": "https://x" } } }"#,
    )
    .unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["validate", "minimal"])
        .current_dir(home.as_ref())
        .env("KEEL_HOME", home.as_ref())
        .env("PI_CODING_AGENT_DIR", agent_dir.as_ref())
        .output()
        .expect("run keel");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "stdout: {stdout}");
    assert!(
        stdout.contains(":mcp: server 'wiki' is not in pi's MCP config ("),
        "stdout: {stdout}"
    );
}

#[test]
fn keel_resume_checks_mcp_servers_against_the_pi_config_it_finds() {
    // The workflow runs an approval first, so a resume that wrongly skips
    // the check parks (exit 2) instead of spawning a real pi agent.
    let home = TempDir::new();
    let wf_dir = home.as_ref().join("workflows").join("minimal");
    common::copy_dir(&fixture_src("minimal"), &wf_dir);
    edit_wf(&wf_dir, |_| {
        "description: minimal fixture\ninputs:\n  ticket: { type: string }\nsteps:\n  - id: gate\n    uses: shout\n  - id: go\n    uses: hello\n    needs: [gate]\n    with: { ticket: \"{{ inputs.ticket }}\" }\n".to_string()
    });
    edit_node(&wf_dir, "hello", |b| {
        b.replacen("---\n", "---\nmcp:\n  wiki: [\"*\"]\n", 1)
    });
    // A run frozen from that workflow (resume validates the frozen copy).
    let store = keel::run_store::RunStore::create(
        home.as_ref(),
        "resmcp-1",
        "minimal",
        &wf_dir,
        &wf_dir,
        &serde_json::json!({ "ticket": "KEEL-1" }),
    )
    .unwrap();
    drop(store);
    let agent_dir = TempDir::new();
    std::fs::write(
        agent_dir.as_ref().join("mcp.json"),
        r#"{ "mcpServers": { "tracker": { "url": "https://x" } } }"#,
    )
    .unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["resume", "resmcp-1"])
        .current_dir(home.as_ref())
        .env("KEEL_HOME", home.as_ref())
        .env("PI_CODING_AGENT_DIR", agent_dir.as_ref())
        .output()
        .expect("run keel");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains(":mcp: server 'wiki' is not in pi's MCP config ("),
        "stderr: {stderr}"
    );
}

#[test]
fn a_body_including_a_missing_file_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_node(&wf_dir, "hello", |b| {
        format!("{b}\n{{% include \"shared/none.md\" %}}")
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues
            .iter()
            .any(|i| i.field == "body" && i.message.contains("template not found")),
        "{issues:?}"
    );
}

#[test]
fn a_body_including_an_existing_file_is_valid() {
    let (_tmp, wf_dir) = fixture("minimal");
    std::fs::create_dir_all(wf_dir.join("shared")).unwrap();
    std::fs::write(wf_dir.join("shared/rules.md"), "Rules.").unwrap();
    edit_node(&wf_dir, "hello", |b| {
        format!("{b}\n{{% include \"shared/rules.md\" %}}")
    });
    assert!(issues_of(&wf_dir).is_empty(), "{:?}", issues_of(&wf_dir));
}

#[test]
fn workdir_on_a_loop_step_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replacen(
            "steps:\n",
            "steps:\n  - id: looper\n    loop:\n      until: steps.inner.exit == 'done'\n      steps:\n        - id: inner\n          uses: check\n    workdir: \"/tmp\"\n",
            1,
        )
    });
    assert!(
        has(
            &wf_dir,
            "steps.looper.workdir",
            "workdir is only valid on steps with uses or workflow"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn workdir_on_a_foreach_step_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    foreach_wf(&wf_dir, "        - id: per\n          uses: check\n");
    edit_wf(&wf_dir, |b| {
        b.replacen("  - id: each\n", "  - id: each\n    workdir: \"/tmp\"\n", 1)
    });
    assert!(
        has(
            &wf_dir,
            "steps.each.workdir",
            "workdir is only valid on steps with uses or workflow"
        ),
        "{:?}",
        issues_of(&wf_dir)
    );
}

#[test]
fn a_step_workdir_naming_an_unknown_step_is_reported() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        b.replacen(
            "steps:\n",
            "steps:\n  - id: quick\n    uses: check\n    workdir: \"{{ steps.nope.output.dir }}\"\n",
            1,
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        issues.iter().any(|i| i.field == "steps.quick.workdir"
            && i.message == "step 'nope' is not a step of this workflow"),
        "issues: {issues:?}"
    );
}

#[test]
fn a_step_with_its_own_workdir_may_start_before_the_workflow_workdirs_producer() {
    let (_tmp, wf_dir) = fixture("minimal");
    edit_wf(&wf_dir, |b| {
        format!(
            "{}  - id: solo\n    uses: check\n    workdir: \"/tmp\"\n",
            with_workdir(b, "{{ steps.go.output.word }}")
        )
    });
    let issues = issues_of(&wf_dir);
    assert!(
        !issues
            .iter()
            .any(|i| i.field == "steps.solo.needs" && i.message.contains("workdir")),
        "issues: {issues:?}"
    );
}

const AGENT: &str = "---\ntype: agent\n---\nWork.\n";
const DEFAULTS: &str = "defaults: { model: anthropic/m }\n";

/// The one issue of `steps` (over the nodes `a` and `b`, agents; `b` takes
/// `x`), without its file; `None` when valid.
fn ref_issue(steps: &str) -> Option<String> {
    let b = "---\ntype: agent\ninputs: { x: { type: string, default: \"\" } }\n---\nWork.\n";
    let issues = issues_for(
        &format!("{DEFAULTS}steps:\n{steps}"),
        &[("a", AGENT), ("b", b)],
    );
    assert!(issues.len() <= 1, "{issues:?}");
    issues
        .into_iter()
        .next()
        .map(|i| i.split_once("workflow.yaml:").unwrap().1.to_string())
}

#[test]
fn reading_a_step_that_may_not_have_ended_is_reported_with_the_missing_need() {
    let read = "with: { x: \"{{ steps.a.exit }}\" }";
    let cases = [
        (
            format!("  - {{ id: a, uses: a }}\n  - {{ id: b, uses: b, {read} }}\n"),
            "steps.b.with.x: step 'a' may not have ended when 'b' starts: add 'a' to the needs of 'b'",
        ),
        // Read from a loop's body: the loop is what must wait.
        (
            format!(
                "  - {{ id: a, uses: a }}\n  - id: l\n    loop:\n      until: steps.b.exit == 'done'\n      steps:\n        - {{ id: b, uses: b, {read} }}\n"
            ),
            "steps.b.with.x: step 'a' may not have ended when 'b' starts: add 'a' to the needs of 'l'",
        ),
        // Read into a loop's body from outside: the loop is what to wait for.
        (
            format!(
                "  - id: l\n    loop:\n      until: steps.a.exit == 'done'\n      steps:\n        - {{ id: a, uses: a }}\n  - {{ id: b, uses: b, {read} }}\n"
            ),
            "steps.b.with.x: step 'a' may not have ended when 'b' starts: add 'l' to the needs of 'b'",
        ),
        (
            "  - { id: b, uses: b, with: { x: \"{{ steps.b.exit }}\" } }\n".to_string(),
            "steps.b.with.x: step 'b' may not have ended when 'b' starts: a step cannot read itself or the loop or foreach it is in",
        ),
    ];
    for (steps, expected) in cases {
        assert_eq!(ref_issue(&steps).as_deref(), Some(expected), "{steps}");
    }
}

#[test]
fn reading_a_step_that_has_ended_is_valid_however_the_step_got_after_it() {
    let read = "with: { x: \"{{ steps.a.exit }}\" }";
    for steps in [
        // Through another step's needs.
        format!(
            "  - {{ id: a, uses: a }}\n  - {{ id: m, uses: a, needs: [a] }}\n  - {{ id: b, uses: b, needs: [m], {read} }}\n"
        ),
        // Through the needs of the loop around it.
        format!(
            "  - {{ id: a, uses: a }}\n  - id: l\n    needs: [a]\n    loop:\n      until: steps.b.exit == 'done'\n      steps:\n        - {{ id: b, uses: b, {read} }}\n"
        ),
        // The body of a loop it needs.
        format!(
            "  - id: l\n    loop:\n      until: steps.a.exit == 'done'\n      steps:\n        - {{ id: a, uses: a }}\n  - {{ id: b, uses: b, needs: [l], {read} }}\n"
        ),
        // Its `when` waits for it.
        format!(
            "  - {{ id: a, uses: a }}\n  - {{ id: b, uses: b, when: steps.a.exit == 'done', {read} }}\n"
        ),
    ] {
        assert_eq!(ref_issue(&steps), None, "{steps}");
    }
}

/// The issues of one agent node with `frontmatter`, without their file.
fn agent_issues(frontmatter: &str) -> Vec<String> {
    issues_for(
        &format!("{DEFAULTS}steps:\n  - {{ id: a, uses: a }}\n"),
        &[(
            "a",
            &format!("---\ntype: agent\n{frontmatter}\n---\nWork.\n"),
        )],
    )
    .into_iter()
    .map(|i| i.split_once("NODE.md:").unwrap().1.to_string())
    .collect()
}

#[test]
fn what_an_agent_could_never_run_with_is_reported() {
    for (frontmatter, expected) in [
        ("exits: []", "exits: exits must not be empty"),
        ("exits: [ok, ok]", "exits: duplicate exit 'ok'"),
        (
            "output_schema: { type: objct }",
            "output_schema: invalid JSON Schema at /type: ",
        ),
        (
            "inputs: { n: { type: integer, default: x } }",
            "inputs.n: the default does not match the schema: ",
        ),
        (
            "tools: [Read]",
            "tools: unknown tool 'Read' (expected read, ",
        ),
        (
            "tools: [keel_ask]",
            "tools: unknown tool 'keel_ask' (set ask: true",
        ),
        (
            "tools: [mcp__s__t]",
            "tools: unknown tool 'mcp__s__t' (list MCP tools under mcp:",
        ),
        ("skills: [nope]", "skills: skill not found: "),
        (
            "skills: [../../../s]",
            "skills: skill '../../../s' is outside the workflow folder",
        ),
        (
            "limits: { timeout_min: 0 }",
            "limits.timeout_min: must be at least 1",
        ),
        (
            "limits: { max_attempts: 0 }",
            "limits.max_attempts: must be at least 1",
        ),
        (
            "limits: { cost_usd: -1 }",
            "limits.cost_usd: must be 0 or more",
        ),
        (
            "limits: { cost_usd: .nan }",
            "limits.cost_usd: must be 0 or more",
        ),
    ] {
        let issues = agent_issues(frontmatter);
        assert!(
            issues.len() == 1 && issues[0].starts_with(expected),
            "{frontmatter}: {issues:?}"
        );
    }
}

#[test]
fn the_limits_of_the_run_and_of_defaults_are_checked() {
    let issues = issues_for(
        "defaults: { model: anthropic/m, limits: { timeout_min: 0 } }\nlimits: { cost_usd: -5, concurrency: 0 }\nsteps:\n  - { id: a, uses: a, limits: { max_attempts: 0 } }\n",
        &[("a", AGENT)],
    );
    for field in [
        "limits.cost_usd",
        "limits.concurrency",
        "defaults.limits.timeout_min",
        "steps.a.limits.max_attempts",
    ] {
        let at = format!("workflow.yaml:{field}: must be");
        assert!(
            issues.iter().any(|i| i.contains(&at)),
            "{field}: {issues:?}"
        );
    }
    assert_eq!(issues.len(), 4, "{issues:?}");
}

#[test]
fn with_literals_are_checked_against_the_inputs_schema() {
    let node = "---\ntype: agent\ninputs: { n: { type: integer }, l: { type: array, default: [] } }\n---\nWork.\n";
    let check = |with: &str| {
        issues_for(
            &format!("{DEFAULTS}steps:\n  - {{ id: a, uses: a, with: {with} }}\n"),
            &[("a", node)],
        )
    };
    // Text for an integer is read as JSON, as `-i` values are.
    assert!(check("{ n: \"5\" }").is_empty());
    assert!(check("{ n: 5, l: [\"{{ run.id }}\"] }").is_empty());
    let issues = check("{ n: five }");
    assert!(
        issues.len() == 1
            && issues[0].contains("steps.a.with.n: ")
            && issues[0].contains("(input 'n' of node a)"),
        "{issues:?}"
    );
    // A template inside a list is one, and is checked as such.
    let issues = check("{ n: 5, l: [\"{{ inputs.nope }}\"] }");
    assert!(
        issues.len() == 1 && issues[0].contains("steps.a.with.l: "),
        "{issues:?}"
    );
}

#[test]
fn the_example_workflows_are_valid() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    for name in ["implement", "review", "pbt", "mutation"] {
        assert!(examples.join("workflows").join(name).is_dir(), "{name}");
    }
    // Laid out as a keel home: `<home>/workflows/<name>/`.
    let issues = keel::commands::validate::validate_all(None, &examples, None, None, None).unwrap();
    assert!(issues.is_empty(), "{issues:?}");
}
