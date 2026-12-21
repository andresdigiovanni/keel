use common::TempDir;
use keel::template::{
    Ctx, ForeachCtx, LoopCtx, RunCtx, eval_expr, eval_value, referenced_previous_steps,
    referenced_steps, render_body, render_strict,
};
use serde_json::json;
use std::path::PathBuf;

mod common;

/// A context with every field populated, for tests that override one field.
fn base_ctx() -> Ctx {
    Ctx {
        inputs: json!({ "ticket": "KEEL-1" }),
        run: RunCtx {
            id: "run-42".to_string(),
            artifacts: PathBuf::from("/tmp/artifacts"),
            workdir: PathBuf::from("/tmp/workdir"),
        },
        steps: json!({}),
        loop_: None,
        foreach_: None,
    }
}

#[test]
fn renders_step_output_from_context() {
    let mut ctx = base_ctx();
    ctx.steps = json!({ "spec": { "exit": "done", "output": { "path": "/tmp/x.md" } } });
    assert_eq!(
        render_strict("{{ steps.spec.output.path }}", &ctx).unwrap(),
        "/tmp/x.md"
    );
}

#[test]
fn undefined_step_id_is_an_error_naming_it() {
    let mut ctx = base_ctx();
    ctx.steps = json!({ "triage": { "exit": "done", "output": {} } });
    let err = render_strict("{{ steps.spec.output.path }}", &ctx)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("spec"),
        "message should name the missing step: {err}"
    );
    assert!(
        err.contains("steps.spec.output.path"),
        "message should carry the template: {err}"
    );
}

#[test]
fn eval_expr_compares_exit_against_literal() {
    let mut ctx = base_ctx();
    ctx.steps = json!({ "triage": { "exit": "defined", "output": {} } });
    assert!(eval_expr("steps.triage.exit == 'defined'", &ctx).unwrap());
    ctx.steps = json!({ "triage": { "exit": "trivial", "output": {} } });
    assert!(!eval_expr("steps.triage.exit == 'defined'", &ctx).unwrap());
}

#[test]
fn missing_key_on_a_defined_step_is_an_error_not_an_empty_render() {
    // The discriminator for UndefinedBehavior::Strict: a defined step
    // without the referenced key is a workflow bug keel reports, where
    // lenient minijinja would silently render "".
    let mut ctx = base_ctx();
    ctx.steps = json!({ "spec": { "exit": "done", "output": {} } });
    let err = render_strict("{{ steps.spec.output.path }}", &ctx)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("undefined"),
        "message should say undefined: {err}"
    );
    assert!(
        err.contains("steps.spec.output.path"),
        "message should carry the template: {err}"
    );
}

#[test]
fn eval_expr_rejects_non_boolean_output_quoting_the_value() {
    let mut ctx = base_ctx();
    ctx.inputs = json!({ "x": 5 });
    let err = eval_expr("inputs.x", &ctx).unwrap_err().to_string();
    assert!(
        err.contains("5"),
        "message should quote the produced value: {err}"
    );
    assert!(
        err.contains("boolean"),
        "message should say what was expected: {err}"
    );
}

#[test]
fn loop_context_renders_previous_output_and_iteration() {
    let ctx = Ctx {
        inputs: json!({}),
        run: RunCtx {
            id: "run-42".to_string(),
            artifacts: PathBuf::from("/tmp/artifacts"),
            workdir: PathBuf::from("/tmp/workdir"),
        },
        steps: json!({}),
        loop_: Some(LoopCtx {
            iteration: 2,
            previous: json!({ "verify": { "exit": "tests_failed", "output": { "stdout": "boom" } } }),
        }),
        foreach_: None,
    };
    assert_eq!(
        render_strict("{{ loop.previous.verify.output.stdout }}", &ctx).unwrap(),
        "boom"
    );
    assert_eq!(render_strict("{{ loop.iteration }}", &ctx).unwrap(), "2");
}

#[test]
fn without_loop_context_loop_lookups_error_naming_loop() {
    let ctx = base_ctx();
    let err = render_strict("{{ loop.previous.verify }}", &ctx)
        .unwrap_err()
        .to_string();
    assert!(err.contains("loop"), "message should name loop: {err}");
}

#[test]
fn run_renders_paths_as_strings_and_the_id() {
    let ctx = base_ctx();
    assert_eq!(
        render_strict("{{ run.artifacts }}", &ctx).unwrap(),
        "/tmp/artifacts"
    );
    assert_eq!(
        render_strict("{{ run.workdir }}", &ctx).unwrap(),
        "/tmp/workdir"
    );
    assert_eq!(render_strict("{{ run.id }}", &ctx).unwrap(), "run-42");
}

#[test]
fn empty_string_input_renders_as_empty_not_undefined() {
    let mut ctx = base_ctx();
    ctx.inputs = json!({ "feedback": "" });
    assert_eq!(render_strict("{{ inputs.feedback }}", &ctx).unwrap(), "");
}

#[test]
fn eval_expr_supports_comparison_operators() {
    let mut ctx = base_ctx();
    ctx.inputs = json!({ "x": 5 });
    assert!(eval_expr("inputs.x > 1 and inputs.x < 10", &ctx).unwrap());
}

#[test]
fn eval_expr_accepts_only_boolean_results() {
    let mut ctx = base_ctx();
    ctx.inputs = json!({ "x": 5 });
    // Only a boolean result evaluates; anything else is an error naming
    // what was expected.
    assert!(eval_expr("inputs.x == 5", &ctx).unwrap());
    assert!(!eval_expr("inputs.x == 6", &ctx).unwrap());
    let err = eval_expr("inputs.x", &ctx).unwrap_err().to_string();
    assert!(
        err.contains("boolean"),
        "message should say what was expected: {err}"
    );
    // A string that merely looks like a boolean is not a boolean.
    ctx.inputs = json!({ "flag": "TrUe" });
    assert!(eval_expr("inputs.flag", &ctx).is_err());
    ctx.inputs = json!({ "flag": true });
    assert!(eval_expr("inputs.flag", &ctx).unwrap());
}

#[test]
fn referenced_steps_finds_bare_and_bracketed_ids_once_and_ignores_lookalikes() {
    let tpl = "{{ steps.setup.output.dir }}/{{ steps['make-dir'].output.x }}/{{ mysteps.z }}/{{ steps.setup.exit }}/{{ steps }}";
    assert_eq!(
        referenced_steps(tpl),
        vec!["setup".to_string(), "make-dir".to_string()]
    );
}

#[test]
fn eval_value_returns_the_list_an_expression_names() {
    let mut ctx = base_ctx();
    ctx.steps = json!({ "plan": { "exit": "done", "output": { "tasks": ["a", "b"] } } });
    assert_eq!(
        eval_value("steps.plan.output.tasks", &ctx).unwrap(),
        json!(["a", "b"])
    );
}

#[test]
fn eval_value_of_an_undefined_name_is_an_error() {
    let ctx = base_ctx();
    assert!(eval_value("steps.plan.output.tasks", &ctx).is_err());
}

#[test]
fn foreach_item_and_index_render() {
    let mut ctx = base_ctx();
    ctx.foreach_ = Some(ForeachCtx {
        item: json!({ "title": "x" }),
        index: 2,
    });
    assert_eq!(
        render_strict("{{ foreach.index }}:{{ foreach.item.title }}", &ctx).unwrap(),
        "2:x"
    );
}

#[test]
fn a_steps_field_inside_an_output_is_not_a_step_reference() {
    assert_eq!(
        referenced_steps("{{ steps.each.output[0].steps.per.exit }}"),
        vec!["each".to_string()]
    );
}

#[test]
fn eval_value_of_a_missing_field_of_a_defined_step_is_an_error() {
    let mut ctx = base_ctx();
    ctx.steps = json!({ "plan": { "exit": "done", "output": { "tasks": ["a"] } } });
    let err = eval_value("steps.plan.output.tsks", &ctx)
        .unwrap_err()
        .to_string();
    assert!(err.contains("steps.plan.output.tsks"), "{err}");
    assert!(err.contains("undefined"), "{err}");
}

#[test]
fn referenced_steps_reads_double_quoted_brackets_too() {
    assert_eq!(
        referenced_steps(r#"steps["verify"].exit == "done""#),
        vec!["verify".to_string()]
    );
}

#[test]
fn referenced_previous_steps_reads_loop_previous_ids() {
    let tpl = "loop.iteration > 1 and loop.previous.verify.exit == 'done' and loop.previous['re-view'].exit == 'done' and steps.check.exit == 'done'";
    assert_eq!(
        referenced_previous_steps(tpl),
        vec!["verify".to_string(), "re-view".to_string()]
    );
}

#[test]
fn a_string_spelled_like_a_boolean_is_not_a_boolean() {
    let mut ctx = base_ctx();
    for s in ["True", "False", " True "] {
        ctx.inputs = json!({ "flag": s });
        let err = eval_expr("inputs.flag", &ctx).expect_err(s).to_string();
        assert!(err.contains("boolean"), "{s:?}: {err}");
    }
}

#[test]
fn a_reference_inside_a_bracketed_id_is_part_of_that_id() {
    assert_eq!(
        referenced_steps("steps['a steps.b'].exit == 'done'"),
        vec!["a steps.b".to_string()]
    );
}

#[test]
fn a_bare_id_stops_at_a_dash_as_the_expression_engine_reads_it() {
    assert_eq!(
        referenced_steps("steps.approve-spec.exit == 'done' or steps['re-view'].exit == 'done'"),
        vec!["approve".to_string(), "re-view".to_string()]
    );
}

#[test]
fn a_body_includes_a_file_of_the_workflow_folder_rendered_with_its_context() {
    let dir = TempDir::new();
    std::fs::create_dir_all(dir.as_ref().join("shared")).unwrap();
    std::fs::write(
        dir.as_ref().join("shared/rules.md"),
        "Ticket {{ inputs.ticket }}",
    )
    .unwrap();
    let out = render_body(
        "A {% include \"shared/rules.md\" %} B",
        &base_ctx(),
        dir.as_ref(),
    )
    .unwrap();
    assert_eq!(out, "A Ticket KEEL-1 B");
}

#[test]
fn an_include_cannot_leave_the_workflow_folder() {
    let tmp = TempDir::new();
    let base = tmp.as_ref().join("wf");
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(tmp.as_ref().join("secret.md"), "MARKER").unwrap();
    let out = render_body("{% include \"../secret.md\" %}", &base_ctx(), &base);
    let err = out.unwrap_err().to_string();
    assert!(err.contains("template not found"), "{err}");
}
