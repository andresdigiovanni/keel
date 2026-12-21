//! `keel graph`: a header, then the steps in the order they can run,
//! numbered by wave, each with its node kind, the steps it enters from (and
//! on which exits), its own exits and its model; loop and foreach bodies
//! hang under their step as a tree; a legend closes it.

use keel::commands::graph::{Options, render_graph};
use keel::loader::{LoadedWorkflow, load_workflow_dir};
use keel::model::NodeDef;
use std::path::{Path, PathBuf};

const PLAIN: Options = Options {
    color: false,
    unicode: false,
};

fn lw(yaml: &str, nodes: &[(&str, NodeDef)]) -> LoadedWorkflow {
    LoadedWorkflow {
        name: "wf".to_string(),
        def: serde_yaml::from_str(yaml).expect("parse workflow"),
        nodes: nodes
            .iter()
            .map(|(id, node)| (id.to_string(), node.clone()))
            .collect(),
        base_dir: PathBuf::from("/wf"),
    }
}

fn script(yaml: &str) -> NodeDef {
    NodeDef::Script(serde_yaml::from_str(yaml).expect("script node"))
}

fn agent(yaml: &str) -> NodeDef {
    NodeDef::Agent(serde_yaml::from_str(yaml).expect("agent node"))
}

fn approval(yaml: &str) -> NodeDef {
    NodeDef::Approval(serde_yaml::from_str(yaml).expect("approval node"))
}

#[test]
fn a_workflow_step_is_drawn_as_its_own_kind_with_the_workflow_it_calls() {
    let out = render_graph(
        &lw(
            "steps:\n  - id: prep\n    uses: prep\n  - id: review\n    workflow: checks\n    needs: [prep]\n",
            &[("prep", script("script: run.sh"))],
        ),
        PLAIN,
    )
    .unwrap();
    assert_eq!(row(&out, "review"), "2 W review <- prep (workflow checks)");
    assert!(out.contains("2 (1 script, 1 workflow)"), "out:\n{out}");
    assert!(out.contains("W workflow"), "out:\n{out}");
    assert!(!out.contains("unknown node"), "out:\n{out}");
}

/// The step lines: between the blank line after the header and the blank
/// line before the legend.
fn rows(out: &str) -> Vec<&str> {
    out.split("\n\n")
        .nth(1)
        .expect("a rows section")
        .lines()
        .collect()
}

/// The top-level row of step `id`, whitespace collapsed: `<wave> <glyph> <id> …`.
fn row(out: &str, id: &str) -> String {
    let line = out
        .lines()
        .find(|l| l.split_whitespace().nth(2) == Some(id))
        .unwrap_or_else(|| panic!("no row for {id} in:\n{out}"));
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The line printed right under the row of step `id`, whitespace collapsed.
fn line_after(out: &str, id: &str) -> String {
    let mut lines = out.lines();
    lines
        .find(|l| l.split_whitespace().nth(2) == Some(id))
        .unwrap_or_else(|| panic!("no row for {id}"));
    lines
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_workflow_prints_header_rows_with_kinds_edges_exits_and_models_then_a_legend() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/loopdemo");
    let lw = load_workflow_dir(&dir, None).expect("load loopdemo");
    let path = dir.join("workflow.yaml");
    assert_eq!(
        render_graph(&lw, PLAIN).expect("render"),
        format!(
            "\
loopdemo  {}
  loopdemo fixture — script + agent(pi) + loop with marker script
  inputs   ticket: string
  steps    5 (2 agent, 3 script), 1 loop
  models   claude-haiku-4-5 x2

  1 $ t                    -> done                (count)
  2 * a          <- t      -> done                (say) claude-haiku-4-5
  3 @ build      <- a      loop <=3 until v=done
    |-- 3.1 * i            -> done                (iter) claude-haiku-4-5, session: continue
    `-- 3.2 $ v  <- i      -> done | retry        (marker)
  4 $ after      <- build  -> done                (count)

  * agent  $ script  @ loop
  <- a, b       runs if every need exits done
  <- a=x | b=y  runs if a exits x or b exits y
",
            path.display()
        )
    );
}

#[test]
fn steps_that_do_not_depend_on_each_other_share_a_wave_in_declaration_order() {
    let wf = lw(
        "steps:
  - { id: a, uses: n }
  - { id: c, uses: n, needs: [a] }
  - { id: b, uses: n }
  - { id: d, uses: n, needs: [c, b] }
",
        &[("n", script("{}"))],
    );
    assert_eq!(
        rows(&render_graph(&wf, PLAIN).unwrap()),
        [
            "  1 $ a           -> done  (n)",
            "  1 $ b           -> done  (n)",
            "  2 $ c  <- a     -> done  (n)",
            "  3 $ d  <- c, b  -> done  (n)",
        ]
    );
}

#[test]
fn a_when_on_exits_of_its_needs_labels_each_need_with_the_exit_it_enters_on() {
    let wf = lw(
        "steps:
  - { id: check, uses: verify }
  - { id: fix, uses: verify, needs: [check], when: \"steps.check.exit == 'failing'\" }
  - id: committed
    uses: verify
    needs: [check, fix]
    when: \"steps.check.exit == 'done' or steps.fix.exit == \\\"done\\\"\"
",
        &[("verify", script("exit_codes: { 0: done, 1: failing }"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(
        row(&out, "fix"),
        "2 $ fix <- check=failing -> done | failing (verify)"
    );
    assert_eq!(
        row(&out, "committed"),
        "3 $ committed <- check=done | fix=done -> done | failing (verify)"
    );
    assert_ne!(
        line_after(&out, "committed").split(' ').next(),
        Some("when:")
    );
}

#[test]
fn a_when_that_repeats_the_default_of_its_only_need_shows_the_bare_need() {
    let wf = lw(
        "steps:
  - { id: a, uses: s }
  - { id: b, uses: s, needs: [a], when: \"steps.a.exit == 'done'\" }
",
        &[("s", script("{}"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(row(&out, "b"), "2 $ b <- a -> done (s)");
    assert!(!out.contains("when:"), "{out}");
}

#[test]
fn an_or_inside_a_quoted_exit_is_part_of_the_exit() {
    let wf = lw(
        "steps:
  - { id: a, uses: s }
  - { id: b, uses: s, needs: [a], when: \"steps.a.exit == 'x or y'\" }
",
        &[("s", script("{}"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(row(&out, "b"), "2 $ b <- a=x or y -> done (s)");
}

#[test]
fn any_other_when_keeps_the_bare_needs_and_prints_the_expression_under_the_row() {
    let wf = lw(
        "steps:
  - { id: a, uses: s }
  - { id: b, uses: s }
  - { id: and, uses: s, needs: [a, b], when: \"steps.a.exit == 'done' and steps.b.exit == 'done'\" }
  - { id: partial, uses: s, needs: [a, b], when: \"steps.a.exit == 'x'\" }
  - { id: output, uses: s, needs: [a], when: \"steps.a.output.ok\" }
",
        &[("s", script("{}"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    for (id, needs, when) in [
        (
            "and",
            "a, b",
            "steps.a.exit == 'done' and steps.b.exit == 'done'",
        ),
        ("partial", "a, b", "steps.a.exit == 'x'"),
        ("output", "a", "steps.a.output.ok"),
    ] {
        assert_eq!(row(&out, id), format!("2 $ {id} <- {needs} -> done (s)"));
        assert_eq!(line_after(&out, id), format!("when: {when}"));
    }
}

#[test]
fn the_legend_says_a_when_line_replaces_the_needs_rule_only_when_one_is_shown() {
    let with_when = lw(
        "steps:
  - { id: a, uses: s }
  - { id: b, uses: s, needs: [a], when: \"steps.a.output.ok\" }
",
        &[("s", script("{}"))],
    );
    let without = lw(
        "steps:
  - { id: a, uses: s }
  - { id: b, uses: s, needs: [a] }
",
        &[("s", script("{}"))],
    );
    let when_line = "\n  when: <expr>  replaces both: runs if it holds, once its needs end\n";
    let out = render_graph(&with_when, PLAIN).unwrap();
    assert!(out.ends_with(when_line), "{out}");
    let out = render_graph(&without, PLAIN).unwrap();
    assert!(!out.contains("when:"), "{out}");
}

#[test]
fn a_step_whose_node_is_missing_is_marked_counted_and_explained() {
    let wf = lw(
        "steps:
  - { id: a, uses: s }
  - { id: x, uses: nope, needs: [a] }
",
        &[("s", script("{}"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(row(&out, "x"), "2 ? x <- a (nope)");
    assert!(
        out.contains("\n  steps    2 (1 script, 1 unknown node)\n"),
        "{out}"
    );
    assert!(out.contains("\n  $ script  ? unknown node\n"), "{out}");
}

#[test]
fn a_step_names_its_node_only_when_the_node_is_named_differently() {
    let wf = lw(
        "steps:
  - { id: check, uses: verify }
  - { id: verify, uses: verify }
",
        &[("verify", script("{}"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(row(&out, "check"), "1 $ check -> done (verify)");
    assert_eq!(row(&out, "verify"), "1 $ verify -> done");
}

#[test]
fn a_loop_until_that_is_not_exits_of_its_body_is_printed_as_written() {
    let wf = lw(
        "steps:
  - { id: a, uses: s }
  - id: outside
    needs: [a]
    loop: { until: \"steps.a.exit == 'done'\", steps: [{ id: b, uses: s }] }
  - id: counter
    needs: [a]
    loop: { until: \"loop.iteration >= 2\", steps: [{ id: c, uses: s }] }
",
        &[("s", script("{}"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(
        row(&out, "outside"),
        "2 @ outside <- a loop <=3 until steps.a.exit == 'done'"
    );
    assert_eq!(
        row(&out, "counter"),
        "2 @ counter <- a loop <=3 until loop.iteration >= 2"
    );
}

#[test]
fn an_agent_whose_model_does_not_resolve_is_drawn_without_a_model() {
    let wf = lw(
        "steps:
  - { id: a, uses: ag }
",
        &[("ag", agent("{}"))],
    );
    let out = render_graph(&wf, PLAIN).expect("graph draws what validate would reject");
    assert_eq!(row(&out, "a"), "1 * a -> done (ag)");
    assert!(!out.contains("models"), "{out}");
}

#[test]
fn each_node_kind_shows_its_glyph_and_its_exits() {
    let wf = lw(
        "steps:
  - { id: build, uses: s }
  - { id: write, uses: ag, needs: [build], model: openai/gpt-5, thinking: high }
  - { id: review, uses: ap, needs: [write] }
",
        &[
            ("s", script("exit_codes: { 0: done, 2: retry, 1: failing }")),
            ("ag", agent("{ exits: [done, blocked] }")),
            ("ap", approval("{}")),
        ],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(
        row(&out, "build"),
        "1 $ build -> done | failing | retry (s)"
    );
    assert_eq!(
        row(&out, "write"),
        "2 * write <- build -> done | blocked (ag) gpt-5 (high)"
    );
    assert_eq!(
        row(&out, "review"),
        "3 ! review <- write -> done | rejected (ap)"
    );
    assert!(
        out.contains("\n  steps    3 (1 agent, 1 script, 1 approval)\n"),
        "{out}"
    );
    assert!(out.contains("\n  * agent  $ script  ! approval\n"), "{out}");
}

#[test]
fn the_header_counts_each_resolved_model_most_used_first() {
    let wf = lw(
        "defaults: { model: anthropic/claude-haiku-4-5 }
steps:
  - { id: a, uses: ag }
  - { id: b, uses: ag, model: anthropic/claude-opus-4-5 }
  - { id: c, uses: ag }
",
        &[("ag", agent("{}"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert!(
        out.contains("\n  models   claude-haiku-4-5 x2, claude-opus-4-5 x1\n"),
        "{out}"
    );
    assert_eq!(row(&out, "b"), "1 * b -> done (ag) claude-opus-4-5");
}

#[test]
fn the_header_lists_inputs_with_type_and_default_and_the_workdir() {
    let wf = lw(
        "description: does things
inputs:
  task: { type: string }
  check: { type: string, default: \"\" }
  n: { default: 3 }
workdir: \"{{ steps.a.output.dir }}\"
steps:
  - { id: a, uses: s }
",
        &[("s", script("{}"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert!(
        out.starts_with(
            "\
wf  /wf/workflow.yaml
  does things
  inputs   check: string = \"\", n = 3, task: string
  steps    1 (1 script)
  workdir  {{ steps.a.output.dir }}

"
        ),
        "{out}"
    );
}

#[test]
fn bodies_nest_as_a_tree_under_their_step() {
    let wf = lw(
        "steps:
  - { id: plan, uses: s }
  - id: each
    needs: [plan]
    foreach:
      items: steps.plan.output.tasks
      steps:
        - id: fix
          loop: { until: \"steps.chk.exit == 'done'\", steps: [{ id: chk, uses: s }] }
        - { id: after, uses: s, needs: [fix] }
",
        &[("s", script("{}"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(
        rows(&out),
        [
            "  1 $ plan                            -> done                               (s)",
            "  2 # each                   <- plan  foreach over steps.plan.output.tasks",
            "    |-- 2.1 @ fix                     loop <=3 until chk=done",
            "    |       `-- 2.1.1 $ chk           -> done                               (s)",
            "    `-- 2.2 $ after          <- fix   -> done                               (s)",
        ]
    );
    assert!(out.contains("\n  $ script  @ loop  # foreach\n"), "{out}");
}

#[test]
fn unicode_draws_glyphs_arrows_and_tree_lines() {
    let wf = lw(
        "defaults: { model: anthropic/claude-haiku-4-5 }
steps:
  - { id: a, uses: ag }
  - id: l
    needs: [a]
    loop:
      max_iterations: 2
      until: \"steps.b.exit == 'done'\"
      steps:
        - { id: b, uses: s }
        - { id: c, uses: s, needs: [b] }
",
        &[("ag", agent("{}")), ("s", script("{}"))],
    );
    assert_eq!(
        render_graph(
            &wf,
            Options {
                color: false,
                unicode: true
            }
        )
        .unwrap(),
        "\
wf  /wf/workflow.yaml
  steps    3 (1 agent, 2 script), 1 loop
  models   claude-haiku-4-5 ×1

  1 ● a               → done                (ag) claude-haiku-4-5
  2 ↺ l          ← a  loop ≤2 until b=done
    ├── 2.1 ○ b       → done                (s)
    └── 2.2 ○ c  ← b  → done                (s)

  ● agent  ○ script  ↺ loop
  ← a, b       runs if every need exits done
  ← a=x | b=y  runs if a exits x or b exits y
"
    );
}

#[test]
fn color_only_adds_escape_sequences() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/loopdemo");
    let lw = load_workflow_dir(&dir, None).expect("load loopdemo");
    let plain = render_graph(&lw, PLAIN).unwrap();
    let colored = render_graph(
        &lw,
        Options {
            color: true,
            unicode: false,
        },
    )
    .unwrap();
    assert!(colored.contains("\x1b["), "{colored}");
    let mut stripped = String::new();
    let mut chars = colored.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c == 'm' {
                    break;
                }
            }
        } else {
            stripped.push(c);
        }
    }
    assert_eq!(stripped, plain);
}

#[test]
fn a_needs_cycle_is_an_error_with_the_same_path_validate_reports() {
    let wf = lw(
        "steps:
  - { id: a, uses: n, needs: [b] }
  - { id: b, uses: n, needs: [a] }
",
        &[],
    );
    let err = render_graph(&wf, PLAIN).expect_err("a cycle has no waves");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("cycle in needs: 'a' -> 'b' -> 'a'"),
        "message: {msg}"
    );
}

#[test]
fn a_need_naming_no_step_is_an_error() {
    let wf = lw(
        "steps:
  - { id: a, uses: n, needs: [ghost] }
",
        &[],
    );
    let err = render_graph(&wf, PLAIN).expect_err("an unknown need has no wave");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("steps.a.needs: needs references unknown step 'ghost'"),
        "same wording as keel validate: {msg}"
    );
}

#[test]
fn a_loop_body_step_cannot_need_a_top_level_step() {
    let wf = lw(
        "steps:
  - { id: a, uses: n }
  - id: l
    needs: [a]
    loop: { until: x, steps: [{ id: b, uses: n, needs: [a] }] }
",
        &[],
    );
    let err = render_graph(&wf, PLAIN).expect_err("needs only see their own scope");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("steps.b.needs: needs references unknown step 'a'"),
        "message: {msg}"
    );
}

#[test]
fn a_needs_cycle_inside_a_loop_body_is_an_error() {
    let wf = lw(
        "steps:
  - id: l
    loop:
      until: x
      steps:
        - { id: b, uses: n, needs: [c] }
        - { id: c, uses: n, needs: [b] }
",
        &[],
    );
    let err = render_graph(&wf, PLAIN).expect_err("a nested cycle has no waves");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("cycle in needs: 'b' -> 'c' -> 'b'"),
        "message: {msg}"
    );
}

#[test]
fn a_duplicate_step_id_is_an_error() {
    // With two `a`, `needs: [a]` has no single target: the first `a` and
    // `b` would need each other through it.
    let wf = lw(
        "steps:
  - { id: a, uses: n, needs: [b] }
  - { id: b, uses: n, needs: [a] }
  - { id: a, uses: n }
",
        &[],
    );
    let err = render_graph(&wf, PLAIN).expect_err("duplicate ids have no waves");
    let msg = format!("{err:#}");
    assert!(msg.contains("duplicate step id 'a'"), "message: {msg}");
}

#[test]
fn a_script_exit_that_several_codes_share_is_listed_once() {
    let wf = lw(
        "steps:
  - { id: a, uses: s }
",
        &[(
            "s",
            script("exit_codes: { 0: done, 1: failed, 2: retry, 3: failed }"),
        )],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(row(&out, "a"), "1 $ a -> done | failed | retry (s)");
}

#[test]
fn a_when_on_a_step_without_needs_is_explained_in_the_legend() {
    let wf = lw(
        "steps:
  - { id: a, uses: s, when: inputs.go }
",
        &[("s", script("{}"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(line_after(&out, "a"), "when: inputs.go");
    assert!(
        out.ends_with("\n  $ script\n  when: <expr>  runs if it holds\n"),
        "{out}"
    );
}

#[test]
fn a_bracketed_step_reference_compacts_like_a_bare_one() {
    let wf = lw(
        "steps:
  - { id: approve-spec, uses: ap }
  - { id: b, uses: s, needs: [approve-spec], when: \"steps['approve-spec'].exit == 'approved'\" }
  - { id: c, uses: s, needs: [approve-spec], when: \"steps[\\\"approve-spec\\\"].exit == 'approved' or steps['approve-spec'].exit == 'rejected'\" }
",
        &[
            ("ap", approval("exits: [approved, rejected]")),
            ("s", script("{}")),
        ],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(row(&out, "b"), "2 $ b <- approve-spec=approved -> done (s)");
    assert_eq!(
        row(&out, "c"),
        "2 $ c <- approve-spec=approved | approve-spec=rejected -> done (s)"
    );
}

#[test]
fn a_bare_reference_to_a_hyphenated_id_is_printed_as_written() {
    // `steps.approve-spec.exit` is a subtraction to the expression engine,
    // which is why validate rejects it: the graph must not read it as a step.
    let wf = lw(
        "steps:
  - { id: approve-spec, uses: ap }
  - { id: b, uses: s, needs: [approve-spec], when: \"steps.approve-spec.exit == 'approved'\" }
",
        &[
            ("ap", approval("exits: [approved, rejected]")),
            ("s", script("{}")),
        ],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(row(&out, "b"), "2 $ b <- approve-spec -> done (s)");
    assert_eq!(
        line_after(&out, "b"),
        "when: steps.approve-spec.exit == 'approved'"
    );
}

#[test]
fn a_dot_before_a_bracket_is_not_a_step_reference() {
    // `steps.['a']` is a syntax error to the expression engine.
    let wf = lw(
        "steps:
  - { id: a, uses: s }
  - { id: b, uses: s, needs: [a], when: \"steps.['a'].exit == 'done'\" }
",
        &[("s", script("{}"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(row(&out, "b"), "2 $ b <- a -> done (s)");
    assert_eq!(line_after(&out, "b"), "when: steps.['a'].exit == 'done'");
}

#[test]
fn a_multi_line_description_prints_as_one_header_line() {
    let wf = lw(
        "description: |
  first line

  second line
steps:
  - { id: a, uses: s }
",
        &[("s", script("{}"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert!(
        out.starts_with(
            "wf  /wf/workflow.yaml\n  first line second line\n  steps    1 (1 script)\n\n"
        ),
        "{out}"
    );
    assert_eq!(rows(&out), ["  1 $ a  -> done  (s)"]);
}

#[test]
fn a_loop_until_on_a_bracketed_body_step_compacts_and_a_bare_hyphenated_one_does_not() {
    let wf = lw(
        "steps:
  - id: bracketed
    loop: { until: \"steps['fix-it'].exit == 'done'\", steps: [{ id: fix-it, uses: s }] }
  - id: bare
    loop: { until: \"steps.fix-it.exit == 'done'\", steps: [{ id: fix-it, uses: s }] }
",
        &[("s", script("{}"))],
    );
    let out = render_graph(&wf, PLAIN).unwrap();
    assert_eq!(
        row(&out, "bracketed"),
        "1 @ bracketed loop <=3 until fix-it=done"
    );
    assert_eq!(
        row(&out, "bare"),
        "1 @ bare loop <=3 until steps.fix-it.exit == 'done'"
    );
}
