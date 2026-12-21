//! The call graph of a workflow: which workflows its `workflow:` steps
//! reach, cycles through it, and what a called workflow gives back.

mod common;

use common::{TempDir, leaf_workflow, write_node, write_script_node, write_workflow};
use keel::calls::{CallError, called};
use keel::loader::WorkflowSource;
use serde_json::json;

fn calls(name: &str) -> String {
    format!("steps:\n  - id: go\n    workflow: {name}\n    with: {{ n: x }}\n")
}

#[test]
fn called_holds_the_transitive_closure_and_what_did_not_load() {
    let home = TempDir::new();
    leaf_workflow(home.as_ref());
    write_workflow(
        home.as_ref(),
        "mid",
        &format!("result: go\n{}", calls("leaf")),
    );
    write_workflow(home.as_ref(), "broken", "steps: [\n");
    let top = write_workflow(
        home.as_ref(),
        "top",
        "steps:\n  - id: a\n    workflow: mid\n  - id: b\n    workflow: ghost\n  - id: c\n    workflow: broken\n",
    );
    let source = WorkflowSource::live(None, home.as_ref());
    let root = source.load("top").unwrap();
    assert_eq!(root.base_dir, top);

    let c = called(&root, &source);
    assert_eq!(c.workflows.keys().collect::<Vec<_>>(), ["leaf", "mid"]);
    assert_eq!(c.failed.get("ghost"), Some(&CallError::NotFound));
    assert!(
        matches!(c.failed.get("broken"), Some(CallError::Load(m)) if m.contains("workflow.yaml"))
    );
    assert_eq!(c.cycle_through(&root), None);
}

#[test]
fn a_cycle_through_the_root_is_a_closed_path_of_names() {
    let home = TempDir::new();
    write_workflow(home.as_ref(), "a", &calls("b"));
    write_workflow(home.as_ref(), "b", &calls("a"));
    write_workflow(home.as_ref(), "me", &calls("me"));
    write_workflow(home.as_ref(), "outside", &calls("a"));
    let source = WorkflowSource::live(None, home.as_ref());

    let a = source.load("a").unwrap();
    assert_eq!(
        called(&a, &source).cycle_through(&a),
        Some(vec!["a".into(), "b".into(), "a".into()])
    );
    let me = source.load("me").unwrap();
    assert_eq!(
        called(&me, &source).cycle_through(&me),
        Some(vec!["me".into(), "me".into()])
    );
    // `outside` reaches the a <-> b cycle without being on it.
    let outside = source.load("outside").unwrap();
    assert_eq!(called(&outside, &source).cycle_through(&outside), None);

    // A root with two steps: the first (`x`) dead-ends through a leaf
    // without a cycle, and the search must backtrack out of it to find
    // `a` again through `b`.
    leaf_workflow(home.as_ref());
    write_workflow(home.as_ref(), "x", &calls("leaf"));
    write_workflow(
        home.as_ref(),
        "a2",
        "steps:\n  - id: first\n    workflow: x\n  - id: second\n    workflow: a2b\n",
    );
    write_workflow(
        home.as_ref(),
        "a2b",
        "steps:\n  - id: go\n    workflow: a2\n",
    );
    let root = source.load("a2").unwrap();
    assert_eq!(
        called(&root, &source).cycle_through(&root),
        Some(vec!["a2".into(), "a2b".into(), "a2".into()])
    );
}

#[test]
fn a_cycle_is_found_whatever_name_the_root_was_loaded_under() {
    let home = TempDir::new();
    let top = write_workflow(home.as_ref(), "top", &calls("top"));
    let source = WorkflowSource::live(None, home.as_ref());
    // The root as a command that typed another name (or another letter case) loads it.
    let root = keel::loader::load_workflow_dir(&top, Some("Top")).unwrap();
    let c = called(&root, &source);
    assert_eq!(
        c.cycle_through(&root),
        Some(vec!["Top".into(), "Top".into()])
    );
}

#[test]
fn a_root_outside_the_source_named_like_a_workflow_of_it_is_not_a_cycle() {
    let home = TempDir::new();
    write_workflow(home.as_ref(), "a", "steps: []\n");
    let tmp = TempDir::new();
    let elsewhere = tmp.as_ref().join("elsewhere/a");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("workflow.yaml"), calls("a")).unwrap();
    let source = WorkflowSource::live(None, home.as_ref());
    let root = keel::loader::load_workflow_dir(&elsewhere, Some("a")).unwrap();
    let c = called(&root, &source);
    assert_eq!(c.workflows["a"].base_dir, home.as_ref().join("workflows/a"));
    assert_eq!(c.cycle_through(&root), None);
}

#[test]
fn the_contract_is_the_result_steps_node_followed_through_workflow_steps() {
    let home = TempDir::new();
    leaf_workflow(home.as_ref());
    write_workflow(
        home.as_ref(),
        "mid",
        &format!("result: go\n{}", calls("leaf")),
    );
    write_workflow(home.as_ref(), "plain", "steps: []\n");
    write_workflow(home.as_ref(), "dangling", "result: nope\nsteps: []\n");
    let loopy = write_workflow(
        home.as_ref(),
        "loopy",
        "result: inner\nsteps:\n  - id: go\n    loop:\n      until: steps.inner.exit == 'done'\n      steps:\n        - id: inner\n          uses: inner\n",
    );
    write_node(&loopy, "inner", "---\ntype: approval\n---\nOk?\n");
    write_workflow(
        home.as_ref(),
        "top",
        "steps:\n  - id: a\n    workflow: mid\n  - id: b\n    workflow: plain\n  - id: c\n    workflow: dangling\n  - id: d\n    workflow: loopy\n",
    );
    let source = WorkflowSource::live(None, home.as_ref());
    let c = called(&source.load("top").unwrap(), &source);

    let leaf = c.contract("leaf").expect("leaf has a contract");
    assert_eq!(leaf.exits, ["done", "changes"]);
    assert_eq!(leaf.output_sample, json!({ "v": "" }));
    assert_eq!(c.contract("mid"), Some(leaf));
    assert_eq!(c.contract("plain"), None);
    assert_eq!(c.contract("dangling"), None);
    // `inner` exists, but only inside the loop body: no contract.
    assert_eq!(c.contract("loopy"), None);
    assert_eq!(c.contract("ghost"), None);
}

#[test]
fn a_result_step_whose_node_does_not_exist_has_no_contract() {
    let home = TempDir::new();
    write_workflow(
        home.as_ref(),
        "ghosty",
        "result: w\nsteps:\n  - id: w\n    uses: nope\n",
    );
    write_workflow(home.as_ref(), "top", &calls("ghosty"));
    let source = WorkflowSource::live(None, home.as_ref());
    let c = called(&source.load("top").unwrap(), &source);
    assert_eq!(c.contract("ghosty"), None);
}

#[test]
fn a_result_chain_that_loops_has_no_contract() {
    let home = TempDir::new();
    write_workflow(home.as_ref(), "a", &format!("result: go\n{}", calls("b")));
    write_workflow(home.as_ref(), "b", &format!("result: go\n{}", calls("a")));
    let source = WorkflowSource::live(None, home.as_ref());
    let c = called(&source.load("a").unwrap(), &source);
    assert_eq!(c.contract("b"), None);
}

#[test]
fn writers_and_waiters_are_found_through_the_calls() {
    let home = TempDir::new();
    leaf_workflow(home.as_ref());
    let writer = write_workflow(
        home.as_ref(),
        "writer",
        "result: w\ndefaults:\n  model: test/m\nsteps:\n  - id: w\n    uses: w\n",
    );
    write_node(
        &writer,
        "w",
        "---\ntype: agent\ntools: [read, edit]\n---\nEdit.\n",
    );
    let gated = write_workflow(
        home.as_ref(),
        "gated",
        "result: g\nsteps:\n  - id: g\n    uses: g\n",
    );
    write_node(&gated, "g", "---\ntype: approval\n---\nOk?\n");
    let asker = write_workflow(
        home.as_ref(),
        "asker",
        "result: q\ndefaults:\n  model: test/m\n  ask: true\nsteps:\n  - id: q\n    uses: q\n",
    );
    write_node(&asker, "q", "---\ntype: agent\n---\nAsk.\n");
    let node_ask = write_workflow(
        home.as_ref(),
        "node_ask",
        "result: q\nsteps:\n  - id: q\n    uses: q\n",
    );
    write_node(&node_ask, "q", "---\ntype: agent\nask: true\n---\nAsk.\n");
    let off = write_workflow(
        home.as_ref(),
        "off",
        "result: q\ndefaults:\n  ask: true\nsteps:\n  - id: q\n    uses: q\n",
    );
    write_node(&off, "q", "---\ntype: agent\nask: false\n---\nNo.\n");
    let scribe = write_workflow(
        home.as_ref(),
        "scribe",
        "result: w\ndefaults:\n  model: test/m\nsteps:\n  - id: w\n    uses: w\n",
    );
    write_node(
        &scribe,
        "w",
        "---\ntype: agent\ntools: [write]\n---\nWrite.\n",
    );
    write_workflow(
        home.as_ref(),
        "via",
        &format!("result: go\n{}", calls("writer")),
    );
    write_workflow(
        home.as_ref(),
        "top",
        "steps:\n  - id: a\n    workflow: via\n  - id: b\n    workflow: gated\n  - id: c\n    workflow: asker\n  - id: d\n    workflow: leaf\n  - id: e\n    workflow: node_ask\n  - id: f\n    workflow: off\n  - id: g\n    workflow: scribe\n",
    );
    let source = WorkflowSource::live(None, home.as_ref());
    let c = called(&source.load("top").unwrap(), &source);

    assert!(c.has_writer("writer") && c.has_writer("via"));
    // `write` alone makes a writer, as `edit` does.
    assert!(c.has_writer("scribe"));
    assert!(!c.has_writer("leaf") && !c.has_writer("ghost"));
    assert!(c.may_wait("gated") && c.may_wait("asker"));
    // The node's own `ask` wins over `defaults.ask`, either way.
    assert!(c.may_wait("node_ask") && !c.may_wait("off"));
    assert!(!c.may_wait("leaf") && !c.may_wait("via"));
}

#[test]
fn nodes_no_step_uses_do_not_make_a_workflow_wait_or_write() {
    let home = TempDir::new();
    // The folder holds an approval and a `write` agent that no step runs;
    // the one step is a plain script.
    let shelf = write_workflow(
        home.as_ref(),
        "shelf",
        "result: s\nsteps:\n  - id: s\n    uses: s\n",
    );
    write_script_node(&shelf, "s", "true", "exit_codes: { 0: done }\n");
    write_node(&shelf, "gate", "---\ntype: approval\n---\nOk?\n");
    write_node(
        &shelf,
        "w",
        "---\ntype: agent\ntools: [write]\n---\nWrite.\n",
    );
    write_workflow(home.as_ref(), "top", &calls("shelf"));
    let source = WorkflowSource::live(None, home.as_ref());
    let c = called(&source.load("top").unwrap(), &source);
    assert!(!c.may_wait("shelf"), "unused approval must not wait");
    assert!(!c.has_writer("shelf"), "unused write agent must not write");
}

#[test]
fn a_node_used_by_a_step_inside_a_loop_body_makes_a_workflow_wait() {
    let home = TempDir::new();
    let loopy = write_workflow(
        home.as_ref(),
        "loopy",
        "result: l\nsteps:\n  - id: l\n    loop:\n      until: steps.g.exit == 'ok'\n      steps:\n        - id: g\n          uses: g\n",
    );
    write_node(&loopy, "g", "---\ntype: approval\n---\nOk?\n");
    write_workflow(home.as_ref(), "top", &calls("loopy"));
    let source = WorkflowSource::live(None, home.as_ref());
    let c = called(&source.load("top").unwrap(), &source);
    assert!(c.may_wait("loopy"));
}

#[test]
fn a_write_agent_used_by_a_step_inside_a_foreach_body_makes_a_workflow_write() {
    let home = TempDir::new();
    let fan = write_workflow(
        home.as_ref(),
        "fan",
        "defaults:\n  model: test/m\nsteps:\n  - id: f\n    foreach:\n      items: \"[1]\"\n      steps:\n        - id: w\n          uses: w\n",
    );
    write_node(&fan, "w", "---\ntype: agent\ntools: [write]\n---\nWrite.\n");
    write_workflow(home.as_ref(), "top", &calls("fan"));
    let source = WorkflowSource::live(None, home.as_ref());
    let c = called(&source.load("top").unwrap(), &source);
    assert!(c.has_writer("fan"));
}

#[test]
fn a_uses_beside_workflow_on_a_step_names_no_node() {
    let home = TempDir::new();
    leaf_workflow(home.as_ref());
    // Both steps call `leaf`; the `uses` beside `workflow:` runs nothing.
    let stray = write_workflow(
        home.as_ref(),
        "stray",
        "steps:\n  - id: a\n    workflow: leaf\n    uses: gate\n    with: { n: x }\n  - id: b\n    workflow: leaf\n    uses: w\n    with: { n: x }\n",
    );
    write_node(&stray, "gate", "---\ntype: approval\n---\nOk?\n");
    write_node(
        &stray,
        "w",
        "---\ntype: agent\ntools: [write]\n---\nWrite.\n",
    );
    write_workflow(home.as_ref(), "top", &calls("stray"));
    let source = WorkflowSource::live(None, home.as_ref());
    let c = called(&source.load("top").unwrap(), &source);
    assert!(!c.has_writer("stray"), "a stray uses must not write");
    assert!(!c.may_wait("stray"), "a stray uses must not wait");
}

#[test]
fn a_uses_beside_a_loop_or_foreach_body_names_no_node() {
    let home = TempDir::new();
    // The loop and the foreach run their bodies (a plain script); the
    // `uses` beside each body runs nothing.
    let stray = write_workflow(
        home.as_ref(),
        "stray",
        "steps:\n  - id: l\n    uses: gate\n    loop:\n      until: \"true\"\n      steps:\n        - id: s\n          uses: s\n  - id: f\n    uses: w\n    foreach:\n      items: \"[1]\"\n      steps:\n        - id: t\n          uses: s\n",
    );
    write_script_node(&stray, "s", "true", "exit_codes: { 0: done }\n");
    write_node(&stray, "gate", "---\ntype: approval\n---\nOk?\n");
    write_node(
        &stray,
        "w",
        "---\ntype: agent\ntools: [write]\n---\nWrite.\n",
    );
    write_workflow(home.as_ref(), "top", &calls("stray"));
    let source = WorkflowSource::live(None, home.as_ref());
    let c = called(&source.load("top").unwrap(), &source);
    assert!(!c.has_writer("stray"), "a stray uses must not write");
    assert!(!c.may_wait("stray"), "a stray uses must not wait");
}

#[test]
fn two_workflows_that_call_each_other_and_have_no_nodes_have_no_writer_or_waiter() {
    let home = TempDir::new();
    write_workflow(home.as_ref(), "a", &calls("b"));
    write_workflow(home.as_ref(), "b", &calls("a"));
    let source = WorkflowSource::live(None, home.as_ref());
    let c = called(&source.load("a").unwrap(), &source);
    assert!(!c.has_writer("a"));
    assert!(!c.may_wait("a"));
}

#[test]
fn a_name_that_differs_from_its_folder_only_in_case_is_not_found() {
    let home = TempDir::new();
    write_workflow(home.as_ref(), "Top", &calls("top"));
    let source = WorkflowSource::live(None, home.as_ref());
    let root = source.load("Top").unwrap();
    let c = called(&root, &source);
    assert!(c.workflows.is_empty(), "loaded: {:?}", c.workflows.keys());
    assert_eq!(c.failed.get("top"), Some(&CallError::NotFound));
}

#[test]
fn a_folder_that_differs_only_in_case_does_not_hide_the_exact_one_behind_it() {
    let project = TempDir::new();
    let keel_dir = project.as_ref().join(".keel");
    let home = TempDir::new();
    write_workflow(&keel_dir, "Review", "steps: []\n");
    let review = write_workflow(home.as_ref(), "review", "steps: []\n");
    write_workflow(home.as_ref(), "top", &calls("review"));
    let source = WorkflowSource::live(Some(&keel_dir), home.as_ref());
    let c = called(&source.load("top").unwrap(), &source);
    assert!(c.failed.is_empty(), "failed: {:?}", c.failed);
    assert_eq!(c.workflows.keys().collect::<Vec<_>>(), ["review"]);
    assert_eq!(c.workflows["review"].base_dir, review);
}

#[test]
fn a_name_that_is_not_a_plain_folder_name_is_never_looked_up() {
    let home = TempDir::new();
    // A real workflow folder that `../outside` would reach from `<home>/workflows`.
    let outside = home.as_ref().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("workflow.yaml"), "result: x\nsteps: []\n").unwrap();
    // Folders that exist under exactly these names, outside the alphabet:
    // only the name's shape keeps them from loading.
    write_workflow(home.as_ref(), "a.b", "result: x\nsteps: []\n");
    write_workflow(home.as_ref(), "my flow", "result: x\nsteps: []\n");
    write_workflow(
        home.as_ref(),
        "top",
        &format!(
            "steps:\n  - id: a\n    workflow: ../outside\n  - id: b\n    workflow: {}\n  - id: c\n    workflow: \"\"\n  - id: d\n    workflow: a.b\n  - id: e\n    workflow: \"my flow\"\n",
            outside.display()
        ),
    );
    let source = WorkflowSource::live(None, home.as_ref());
    let c = called(&source.load("top").unwrap(), &source);
    assert!(c.workflows.is_empty(), "loaded: {:?}", c.workflows.keys());
    assert_eq!(c.failed.len(), 5);
    assert!(c.failed.values().all(|e| *e == CallError::NotFound));
    assert_eq!(c.failed.get("a.b"), Some(&CallError::NotFound));
    assert_eq!(c.failed.get("my flow"), Some(&CallError::NotFound));
    assert!(
        keel::calls::valid_name("review-2_b")
            && !keel::calls::valid_name("a/b")
            && !keel::calls::valid_name("")
            && !keel::calls::valid_name("a.b")
    );
}
