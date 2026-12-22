//! Workflow steps end to end: a step that calls another workflow runs it
//! as a linked run of its own.

mod common;

use common::{
    TempDir, fake_pi, leaf_workflow, make_executable, write_node, write_script_node, write_workflow,
};
use keel::commands::Format;
use keel::commands::abort::abort_run;
use keel::commands::approve::cmd_approve;
use keel::commands::graph::Options;
use keel::commands::resume::resume_workflow;
use keel::commands::run::run_workflow;
use keel::commands::runs::render_run;
use keel::commands::summary::run_summary;
use keel::loader::{LoadedWorkflow, WorkflowSource, load_workflow_dir};
use keel::run_store::{Event, RunStatus, RunStore};
use serde_json::json;
use std::path::{Path, PathBuf};

/// A home and a launch dir under one temp dir.
struct Env {
    _tmp: TempDir,
    home: PathBuf,
    launch: PathBuf,
}

fn env() -> Env {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    Env {
        _tmp: tmp,
        home,
        launch,
    }
}

fn load(home: &Path, name: &str) -> LoadedWorkflow {
    WorkflowSource::live(None, home)
        .load(name)
        .expect("load workflow")
}

/// `top`: calls `leaf` with its own input `n`, then `redo` on `changes` and
/// `after` on `done`.
fn top_over_leaf(home: &Path) {
    leaf_workflow(home);
    let top = write_workflow(
        home,
        "top",
        "inputs:\n  n: { type: string, default: x }\nsteps:\n  - id: call\n    workflow: leaf\n    with: { n: \"{{ inputs.n }}\" }\n  - id: redo\n    uses: mark\n    needs: [call]\n    when: steps.call.exit == 'changes'\n  - id: after\n    uses: mark\n    needs: [call]\n",
    );
    write_script_node(&top, "mark", "true", "");
}

fn run(
    e: &Env,
    name: &str,
    inputs: Vec<(String, String)>,
) -> (keel::commands::run::RunResult, RunStore) {
    let result = run_workflow(
        &load(&e.home, name),
        &e.launch,
        &e.home,
        inputs,
        None,
        Format::Json,
    )
    .unwrap();
    let store = RunStore::open(&e.home, &result.run_id).unwrap();
    (result, store)
}

fn output_of(store: &RunStore, step: &str, iteration: u32) -> serde_json::Value {
    let path = store.steps_dir(step, iteration).join("output.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn a_workflow_step_takes_the_exit_and_output_of_the_childs_result_step() {
    let e = env();
    top_over_leaf(&e.home);
    let (result, store) = run(&e, "top", vec![]);
    assert_eq!(result.status, RunStatus::Succeeded);
    let state = store.read_state().unwrap();
    assert_eq!(state["steps"]["call"]["exit"], json!("done"));
    assert_eq!(output_of(&store, "call", 0), json!({ "v": "x" }));
    assert_eq!(state["steps"]["redo"]["exit"], json!("skipped"));
    assert_eq!(state["steps"]["after"]["exit"], json!("done"));

    // The child is a run of its own, linked both ways, launched where the
    // step ran.
    let child_id = store.child_run("call", 0).unwrap().expect("a child run");
    assert!(child_id.starts_with("leaf-"), "child id: {child_id}");
    let child = store.sibling(&child_id);
    let child_state = child.read_state().unwrap();
    assert_eq!(child_state["status"], json!("succeeded"));
    assert_eq!(child_state["workflow"], json!("leaf"));
    assert_eq!(child_state["inputs"], json!({ "n": "x" }));
    assert_eq!(
        child_state["launch_dir"],
        json!(e.launch.display().to_string())
    );
    assert_eq!(
        child_state["parent"],
        json!({ "run": result.run_id, "step": "call", "iteration": 0 })
    );
    assert!(child.root.join("workflow/nodes/out/run.sh").is_file());
}

#[test]
fn the_parent_routes_on_an_exit_of_the_child() {
    let e = env();
    top_over_leaf(&e.home);
    let (result, store) = run(&e, "top", vec![("n".into(), "redo".into())]);
    assert_eq!(result.status, RunStatus::Succeeded);
    let state = store.read_state().unwrap();
    assert_eq!(state["steps"]["call"]["exit"], json!("changes"));
    assert_eq!(state["steps"]["redo"]["exit"], json!("done"));
    assert_eq!(state["steps"]["after"]["exit"], json!("skipped"));
}

#[test]
fn the_childs_cost_is_the_cost_of_the_parents_step() {
    let e = env();
    let think = write_workflow(
        &e.home,
        "think",
        "defaults:\n  model: test/model\nresult: say\nsteps:\n  - id: say\n    uses: say\n",
    );
    write_node(
        &think,
        "say",
        "---\ntype: agent\nexits: [done]\noutput_schema: { type: object, properties: { word: { type: string } } }\n---\nSay hi.\n",
    );
    write_workflow(
        &e.home,
        "top",
        "steps:\n  - id: call\n    workflow: think\n",
    );
    let pi = fake_pi(&e.home.join("bin"), false);
    let result = run_workflow(
        &load(&e.home, "top"),
        &e.launch,
        &e.home,
        vec![],
        Some(&pi),
        Format::Json,
    )
    .unwrap();
    assert_eq!(result.status, RunStatus::Succeeded);
    let state = RunStore::open(&e.home, &result.run_id)
        .unwrap()
        .read_state()
        .unwrap();
    assert_eq!(state["steps"]["call"]["cost_usd"], json!(0.01));
    assert_eq!(state["cost_usd"], json!(0.01));
}

#[test]
fn a_child_whose_result_step_was_skipped_fails_the_step() {
    let e = env();
    let maybe = write_workflow(
        &e.home,
        "maybe",
        "inputs:\n  go: { type: string, default: \"no\" }\nresult: out\nsteps:\n  - id: out\n    uses: out\n    when: inputs.go == 'yes'\n",
    );
    write_script_node(&maybe, "out", "true", "");
    write_workflow(
        &e.home,
        "top",
        "steps:\n  - id: call\n    workflow: maybe\n",
    );
    let (result, store) = run(&e, "top", vec![]);
    assert_eq!((result.status, result.code), (RunStatus::WaitingHuman, 2));
    let child = store.child_run("call", 0).unwrap().unwrap();
    assert_eq!(
        store.read_state().unwrap()["steps"]["call"]["exit"],
        json!("failed")
    );
    assert_eq!(
        output_of(&store, "call", 0),
        json!({
            "error": format!("run {child}: result step 'out' did not run"),
            "run_id": child
        })
    );
}

#[test]
fn inputs_the_child_rejects_fail_the_step_without_creating_a_run() {
    let e = env();
    let typed = write_workflow(
        &e.home,
        "typed",
        "inputs:\n  count: { type: integer }\nresult: out\nsteps:\n  - id: out\n    uses: out\n",
    );
    write_script_node(&typed, "out", "true", "");
    write_workflow(
        &e.home,
        "top",
        "inputs:\n  c: { type: string, default: many }\nsteps:\n  - id: call\n    workflow: typed\n    with: { count: \"{{ inputs.c }}\" }\n",
    );
    let (result, store) = run(&e, "top", vec![]);
    assert_eq!(result.status, RunStatus::WaitingHuman);
    assert_eq!(store.child_run("call", 0).unwrap(), None);
    let error = output_of(&store, "call", 0)["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(error.contains("inputs.count"), "error: {error}");

    // The same child accepts a number that arrives as text (the `-i` rule).
    let (ok, _) = run(&e, "top", vec![("c".into(), "3".into())]);
    assert_eq!(ok.status, RunStatus::Succeeded);
}

#[test]
fn each_loop_iteration_runs_a_child_of_its_own() {
    let e = env();
    leaf_workflow(&e.home);
    write_workflow(
        &e.home,
        "top",
        "steps:\n  - id: again\n    loop:\n      max_iterations: 3\n      until: steps.call.exit == 'done'\n      steps:\n        - id: call\n          workflow: leaf\n          with:\n            n: \"{% if loop.iteration == 1 %}redo{% else %}x{% endif %}\"\n",
    );
    let (result, store) = run(&e, "top", vec![]);
    assert_eq!(result.status, RunStatus::Succeeded);
    let first = store.child_run("call", 1).unwrap().unwrap();
    let second = store.child_run("call", 2).unwrap().unwrap();
    assert_ne!(first, second);
    assert_eq!(store.child_run("call", 3).unwrap(), None);
    let children = store
        .events()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, Event::StepChild { .. }))
        .count();
    assert_eq!(children, 2);
    assert_eq!(output_of(&store, "call", 2), json!({ "v": "x" }));
}

#[test]
fn a_child_that_stops_inside_a_foreach_fails_its_step() {
    let e = env();
    // `stuck` ends waiting on a human: its only step exits with an unmapped code.
    let stuck = write_workflow(
        &e.home,
        "stuck",
        "result: out\nsteps:\n  - id: out\n    uses: out\n",
    );
    write_script_node(&stuck, "out", "exit 1", "");
    write_workflow(
        &e.home,
        "top",
        "steps:\n  - id: each\n    foreach:\n      items: \"['a']\"\n      steps:\n        - id: call\n          workflow: stuck\n",
    );
    let (result, store) = run(&e, "top", vec![]);
    assert_eq!(result.status, RunStatus::WaitingHuman);
    let child = store.child_run("call", 1).unwrap().unwrap();
    assert_eq!(
        output_of(&store, "call", 1),
        json!({
            "error": format!("run {child} stopped in waiting_human; a workflow step inside a foreach cannot wait"),
            "run_id": child
        })
    );
    assert_eq!(
        store.read_state().unwrap()["steps"]["each"]["exit"],
        json!("failed")
    );
}

#[test]
fn a_child_freezes_what_it_calls_from_the_parents_copies() {
    let e = env();
    leaf_workflow(&e.home);
    write_workflow(
        &e.home,
        "mid",
        "result: call\nsteps:\n  - id: call\n    workflow: leaf\n    with: { n: deep }\n",
    );
    write_workflow(&e.home, "top", "steps:\n  - id: call\n    workflow: mid\n");
    let (result, store) = run(&e, "top", vec![]);
    assert_eq!(result.status, RunStatus::Succeeded);
    assert_eq!(output_of(&store, "call", 0), json!({ "v": "deep" }));
    let mid = store.sibling(&store.child_run("call", 0).unwrap().unwrap());
    assert!(mid.root.join("workflows/leaf/workflow.yaml").is_file());
    assert!(
        mid.child_run("call", 0)
            .unwrap()
            .unwrap()
            .starts_with("leaf-")
    );
}

#[test]
fn run_refuses_a_workflow_whose_call_is_missing_before_creating_the_run() {
    let e = env();
    write_workflow(
        &e.home,
        "top",
        "steps:\n  - id: call\n    workflow: ghost\n",
    );
    let err = run_workflow(
        &load(&e.home, "top"),
        &e.launch,
        &e.home,
        vec![],
        None,
        Format::Json,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("1 validation issue(s) in workflow 'top'"),
        "err: {err}"
    );
    assert!(!e.home.join("history").exists(), "no run was created");
}

#[test]
fn run_refuses_a_workflow_when_what_it_calls_is_invalid() {
    let e = env();
    write_workflow(&e.home, "bad", "result: nope\nsteps: []\n");
    write_workflow(&e.home, "top", "steps:\n  - id: call\n    workflow: bad\n");
    let err = run_workflow(
        &load(&e.home, "top"),
        &e.launch,
        &e.home,
        vec![],
        None,
        Format::Json,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("validation issue(s) in workflow 'top'"),
        "err: {err}"
    );
}

#[test]
fn run_freezes_the_workflows_it_calls_beside_its_own_copy() {
    let e = env();
    leaf_workflow(&e.home);
    // `call` never runs (its need exits `skip`), so this holds before the
    // planner can run a workflow step.
    let top = write_workflow(
        &e.home,
        "top",
        "steps:\n  - id: gate\n    uses: gate\n  - id: call\n    workflow: leaf\n    needs: [gate]\n    when: steps.gate.exit == 'done'\n    with: { n: x }\n  - id: end\n    uses: end\n    needs: [gate]\n    when: steps.gate.exit == 'skip'\n",
    );
    write_script_node(&top, "gate", "exit 4", "exit_codes: { 0: done, 4: skip }\n");
    write_script_node(&top, "end", "true", "");
    let result = run_workflow(
        &load(&e.home, "top"),
        &e.launch,
        &e.home,
        vec![],
        None,
        Format::Json,
    )
    .unwrap();
    assert_eq!(result.status, RunStatus::Succeeded);
    let store = RunStore::open(&e.home, &result.run_id).unwrap();
    assert!(store.root.join("workflow/workflow.yaml").is_file());
    assert!(
        store
            .root
            .join("workflows/leaf/nodes/out/NODE.md")
            .is_file()
    );
}

#[test]
#[cfg(unix)]
fn a_failed_freeze_of_a_called_workflow_leaves_no_run_behind() {
    let e = env();
    let leaf = leaf_workflow(&e.home);
    // A dangling symlink cannot be copied, so freezing `leaf` fails.
    std::os::unix::fs::symlink("/nonexistent/keel-test", leaf.join("dangling"))
        .expect("symlink dangling");
    write_workflow(
        &e.home,
        "top",
        "steps:\n  - id: call\n    workflow: leaf\n    with: { n: x }\n",
    );
    let err = run_workflow(
        &load(&e.home, "top"),
        &e.launch,
        &e.home,
        vec![],
        None,
        Format::Json,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("failed to freeze"), "err: {err}");
    assert!(
        RunStore::list(&e.home).unwrap().is_empty(),
        "no run is listed"
    );
}
/// `gated`: an approval `gate`, then the json script `out` (`{"ok": true}`),
/// its result. `outer`: calls `gated`, then `after`; `extra` is appended to
/// its yaml — more steps (indented as list items) or top-level keys.
fn outer_over_gated(home: &Path, extra: &str) {
    let gated = write_workflow(
        home,
        "gated",
        "result: out\nsteps:\n  - id: gate\n    uses: gate\n  - id: out\n    uses: out\n    needs: [gate]\n",
    );
    write_node(&gated, "gate", "---\ntype: approval\n---\nShip it?\n");
    write_script_node(
        &gated,
        "out",
        "echo '{\"ok\": true}'",
        "output_format: json\noutput_schema: { type: object, properties: { ok: { type: boolean } } }\n",
    );
    let outer = write_workflow(
        home,
        "outer",
        &format!(
            "steps:\n  - id: call\n    workflow: gated\n  - id: after\n    uses: mark\n    needs: [call]\n{extra}"
        ),
    );
    write_script_node(&outer, "mark", "true", "");
    write_node(&outer, "ok", "---\ntype: approval\n---\nAll good?\n");
}

fn status(store: &RunStore) -> serde_json::Value {
    store.read_state().unwrap()["status"].clone()
}

#[test]
fn a_child_parked_on_an_approval_parks_the_parent_and_approving_the_child_finishes_both() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (result, parent) = run(&e, "outer", vec![]);
    assert_eq!((result.status, result.code), (RunStatus::WaitingInput, 2));
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    let child = parent.sibling(&child_id);
    assert_eq!(status(&child), json!("waiting_input"));
    assert_eq!(
        parent.read_state().unwrap()["steps"]["call"]["exit"],
        serde_json::Value::Null
    );

    let code = cmd_approve(&e.home, &child_id, None, None, "done", Format::Text).unwrap();
    assert_eq!(code, 0);
    assert_eq!(status(&child), json!("succeeded"));
    assert_eq!(status(&parent), json!("succeeded"));
    let state = parent.read_state().unwrap();
    assert_eq!(state["steps"]["call"]["exit"], json!("done"));
    assert_eq!(output_of(&parent, "call", 0), json!({ "ok": true }));
    assert_eq!(state["steps"]["after"]["exit"], json!("done"));
}

#[test]
fn the_command_returns_the_code_of_the_outermost_run_that_advanced() {
    let e = env();
    outer_over_gated(&e.home, "  - id: ok\n    uses: ok\n    needs: [after]\n");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();

    // The child succeeds; the parent goes on and parks on its own approval.
    let code = cmd_approve(&e.home, &child_id, None, None, "done", Format::Text).unwrap();
    assert_eq!(code, 2);
    assert_eq!(status(&parent.sibling(&child_id)), json!("succeeded"));
    assert_eq!(status(&parent), json!("waiting_input"));
}

#[test]
fn a_child_that_is_rejected_and_stops_does_not_continue_the_parent() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    // `rejected` is handled by nothing in `gated`: the child waits on a human.
    let code = cmd_approve(&e.home, &child_id, None, None, "rejected", Format::Text).unwrap();
    assert_eq!(code, 2);
    assert_eq!(status(&parent.sibling(&child_id)), json!("waiting_human"));
    assert_eq!(
        status(&parent),
        json!("waiting_input"),
        "the parent was not advanced"
    );

    // Resuming the parent finds the child waiting on a human and parks on it.
    let resumed =
        resume_workflow(&e.home, &parent.run_id(), None, None, None, Format::Text).unwrap();
    assert_eq!(resumed.status, RunStatus::WaitingHuman);
}

#[test]
fn resume_continues_the_same_child_and_resume_from_starts_a_new_one() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let first = parent.child_run("call", 0).unwrap().unwrap();

    // Resume reads the run's frozen copies, never the live folders.
    std::fs::remove_dir_all(e.home.join("workflows/gated")).unwrap();
    let resumed =
        resume_workflow(&e.home, &parent.run_id(), None, None, None, Format::Text).unwrap();
    assert_eq!((resumed.status, resumed.code), (RunStatus::WaitingInput, 2));
    assert_eq!(parent.child_run("call", 0).unwrap().unwrap(), first);

    let again = resume_workflow(
        &e.home,
        &parent.run_id(),
        Some("call"),
        None,
        None,
        Format::Text,
    )
    .unwrap();
    assert_eq!(again.status, RunStatus::WaitingInput);
    let second = parent.child_run("call", 0).unwrap().unwrap();
    assert_ne!(second, first);
    assert_eq!(status(&parent.sibling(&second)), json!("waiting_input"));
}

/// A fake pi that only answers `--version` (no agent node runs).
fn version_only_pi(dir: &Path) -> PathBuf {
    let pi = dir.join("pi");
    std::fs::write(&pi, "#!/bin/sh\necho 1.7.0\n").unwrap();
    make_executable(&pi);
    pi
}

/// Run the keel binary in `launch` with `$KEEL_HOME` = `home`.
fn keel(home: &Path, launch: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(args)
        .env("KEEL_HOME", home)
        .current_dir(launch)
        .output()
        .unwrap()
}

/// All of stdout as one JSON document.
fn json_stdout(out: &std::process::Output) -> serde_json::Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON document ({e}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

#[test]
fn approving_a_child_with_format_json_prints_one_document_with_the_parent_inside() {
    let e = env();
    outer_over_gated(&e.home, "");
    let pi = version_only_pi(&e.home);
    let run = keel(
        &e.home,
        &e.launch,
        &[
            "run",
            "outer",
            "--pi-bin",
            pi.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert_eq!(run.status.code(), Some(2));
    let parent_id = json_stdout(&run)["run_id"].as_str().unwrap().to_string();
    let parent = RunStore::open(&e.home, &parent_id).unwrap();
    let child_id = parent.child_run("call", 0).unwrap().unwrap();

    let approve = keel(
        &e.home,
        &e.launch,
        &["approve", &child_id, "--format", "json"],
    );
    assert_eq!(approve.status.code(), Some(0));
    let doc = json_stdout(&approve);
    assert_eq!(doc["run_id"], json!(child_id));
    assert_eq!(doc["status"], json!("succeeded"));
    assert_eq!(doc["parent"]["run_id"], json!(parent_id));
    assert_eq!(doc["parent"]["status"], json!("succeeded"));
    assert_eq!(doc["parent"]["steps"]["call"]["exit"], json!("done"));
    assert!(doc["parent"].get("parent").is_none());
}

#[test]
fn approving_a_child_its_parent_replaced_does_not_advance_the_parent() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let first = parent.child_run("call", 0).unwrap().unwrap();
    // `resume --from call` gives the step a new child: the first is superseded.
    resume_workflow(
        &e.home,
        &parent.run_id(),
        Some("call"),
        None,
        None,
        Format::Text,
    )
    .unwrap();
    let second = parent.child_run("call", 0).unwrap().unwrap();
    assert_ne!(second, first);
    let parent_events = parent.events().unwrap().len();

    let code = cmd_approve(&e.home, &first, None, None, "done", Format::Text).unwrap();
    assert_eq!(code, 0, "the code of the named run, which succeeded");
    assert_eq!(status(&parent.sibling(&first)), json!("succeeded"));
    assert_eq!(status(&parent), json!("waiting_input"));
    assert_eq!(
        parent.events().unwrap().len(),
        parent_events,
        "the parent was not advanced"
    );
    assert_eq!(parent.child_run("call", 0).unwrap().unwrap(), second);
    assert_eq!(status(&parent.sibling(&second)), json!("waiting_input"));
}

#[test]
fn approving_a_child_of_an_aborted_parent_leaves_the_parent_aborted() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    parent
        .append(&Event::RunFinished {
            status: RunStatus::Aborted,
            cost_usd: 0.0,
        })
        .unwrap();
    parent.snapshot_state().unwrap();
    assert_eq!(status(&parent), json!("aborted"));

    let code = cmd_approve(&e.home, &child_id, None, None, "done", Format::Text).unwrap();
    assert_eq!(code, 0, "the code of the named run, which succeeded");
    assert_eq!(status(&parent.sibling(&child_id)), json!("succeeded"));
    assert_eq!(status(&parent), json!("aborted"));
}

#[test]
fn resuming_a_child_whose_result_its_finished_parent_took_leaves_the_parent_alone() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    let child = parent.sibling(&child_id);
    cmd_approve(&e.home, &child_id, None, None, "done", Format::Text).unwrap();
    assert_eq!(status(&child), json!("succeeded"));
    assert_eq!(status(&parent), json!("succeeded"));
    let parent_events = parent.events().unwrap().len();

    // The child re-runs its last step and succeeds again.
    let resumed =
        resume_workflow(&e.home, &child_id, Some("out"), None, None, Format::Text).unwrap();
    assert_eq!((resumed.status, resumed.code), (RunStatus::Succeeded, 0));
    assert_eq!(status(&child), json!("succeeded"));
    assert_eq!(
        parent.events().unwrap().len(),
        parent_events,
        "the parent was not advanced"
    );
}

#[test]
fn resuming_a_child_whose_result_its_parent_took_does_not_advance_the_parent_parked_further_on() {
    let e = env();
    outer_over_gated(&e.home, "  - id: ok\n    uses: ok\n    needs: [after]\n");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    // The parent takes the child's result and parks on its own approval.
    cmd_approve(&e.home, &child_id, None, None, "done", Format::Text).unwrap();
    assert_eq!(status(&parent), json!("waiting_input"));
    let parent_events = parent.events().unwrap().len();

    let resumed =
        resume_workflow(&e.home, &child_id, Some("out"), None, None, Format::Text).unwrap();
    assert_eq!(
        (resumed.status, resumed.code),
        (RunStatus::Succeeded, 0),
        "the code of the named run, which succeeded"
    );
    assert_eq!(
        parent.events().unwrap().len(),
        parent_events,
        "the parent was not advanced"
    );
    assert_eq!(status(&parent), json!("waiting_input"));
}

/// `outer` parked on a second gated child, after `keel resume <parent>
/// --from call` replaced the first: the id of the first, superseded.
fn superseded_child(e: &Env) -> String {
    outer_over_gated(&e.home, "");
    let pi = version_only_pi(&e.home);
    let (_, parent) = run(e, "outer", vec![]);
    let first = parent.child_run("call", 0).unwrap().unwrap();
    let resume = keel(
        &e.home,
        &e.launch,
        &[
            "resume",
            &parent.run_id(),
            "--from",
            "call",
            "--pi-bin",
            pi.to_str().unwrap(),
        ],
    );
    assert_eq!(resume.status.code(), Some(2));
    assert_ne!(parent.child_run("call", 0).unwrap().unwrap(), first);
    first
}

#[test]
fn approving_a_superseded_child_with_format_json_names_no_parent() {
    let e = env();
    let first = superseded_child(&e);

    let approve = keel(&e.home, &e.launch, &["approve", &first, "--format", "json"]);
    let doc = json_stdout(&approve);
    assert_eq!(doc["run_id"], json!(first));
    assert!(doc.get("parent").is_none(), "no parent in: {doc}");
    assert_eq!(approve.status.code(), Some(0));
}

#[test]
fn approving_a_superseded_child_in_text_prints_no_continuing_line() {
    let e = env();
    let first = superseded_child(&e);

    let approve = keel(&e.home, &e.launch, &["approve", &first]);
    let stderr = String::from_utf8_lossy(&approve.stderr);
    assert!(
        !stderr.lines().any(|l| l.starts_with("continuing run")),
        "stderr:\n{stderr}"
    );
    assert_eq!(approve.status.code(), Some(0));
}

#[test]
fn a_parent_another_process_is_advancing_is_reported_and_the_childs_success_stands() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    let _held = parent.try_lock().unwrap();

    let code = cmd_approve(&e.home, &child_id, None, None, "done", Format::Text)
        .expect("a parent that cannot be continued is reported, not an error");
    assert_eq!(code, 2, "the parent still waits");
    assert_eq!(status(&parent.sibling(&child_id)), json!("succeeded"));
    assert_eq!(status(&parent), json!("waiting_input"));
}

/// `outer` parked on its gated child, with the parent's launch directory
/// removed: the child (launched in `work`, the workflow's `workdir:`) can
/// still continue, the parent cannot. Returns the parent's and the child's
/// ids and `work`.
fn parent_without_its_launch_dir(e: &Env) -> (String, String, PathBuf) {
    let work = e.home.join("work");
    std::fs::create_dir_all(&work).unwrap();
    outer_over_gated(&e.home, &format!("workdir: {}\n", work.display()));
    let (_, parent) = run(e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    std::fs::remove_dir_all(&e.launch).unwrap();
    (parent.run_id(), child_id, work)
}

#[test]
fn a_parent_that_cannot_be_continued_is_an_error_inside_the_json_document() {
    let e = env();
    let (parent_id, child_id, work) = parent_without_its_launch_dir(&e);

    let approve = keel(&e.home, &work, &["approve", &child_id, "--format", "json"]);
    assert_eq!(approve.status.code(), Some(2));
    let doc = json_stdout(&approve);
    assert_eq!(doc["run_id"], json!(child_id));
    assert_eq!(doc["status"], json!("succeeded"));
    assert_eq!(doc["parent"]["run_id"], json!(parent_id));
    let error = doc["parent"]["error"].as_str().unwrap_or_default();
    assert!(error.contains("no longer exists"), "doc: {doc}");
}

#[test]
fn a_parent_that_cannot_be_continued_is_named_in_text_with_the_command_to_continue_it() {
    let e = env();
    let (parent_id, child_id, work) = parent_without_its_launch_dir(&e);

    let approve = keel(&e.home, &work, &["approve", &child_id]);
    assert_eq!(approve.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&approve.stderr);
    let not_continued = format!("run {parent_id} not continued: ");
    let reported = stderr
        .lines()
        .position(|l| l.starts_with(&not_continued) && l.contains("no longer exists"));
    let next = stderr
        .lines()
        .position(|l| l == format!("  continue    keel resume {parent_id}"));
    assert!(
        matches!((reported, next), (Some(r), Some(n)) if n == r + 1),
        "stderr:\n{stderr}"
    );
    // The parent could not be continued, so the child is the outermost
    // run that advanced: its result is stdout's.
    let stdout = String::from_utf8_lossy(&approve.stdout);
    assert_eq!(stdout, "ok: true\n", "{stdout}");
}

#[test]
fn a_child_another_process_is_advancing_keeps_the_parent_waiting_on_it() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    let _held = parent.sibling(&child_id).try_lock().unwrap();

    let resumed = resume_workflow(&e.home, &parent.run_id(), None, None, None, Format::Text)
        .expect("a child in progress does not abort the parent's advance");
    assert_eq!((resumed.status, resumed.code), (RunStatus::WaitingInput, 2));
    assert_eq!(parent.child_run("call", 0).unwrap().unwrap(), child_id);
}

#[test]
fn the_continue_lines_list_each_waiting_child_and_resume_the_parent_once() {
    let e = env();
    // Two `workflow:` steps in parallel, each calling `gated`: both
    // children stand `running` and locked (a first advance in flight
    // elsewhere), so both map to `keel resume <parent>` — once.
    write_workflow(
        &e.home,
        "twin",
        "steps:\n  - id: a\n    workflow: gated\n  - id: b\n    workflow: gated\n",
    );
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "twin", vec![]);
    let mut held = Vec::new();
    for step in ["a", "b"] {
        let child = parent.sibling(&parent.child_run(step, 0).unwrap().unwrap());
        child
            .append(&Event::RunPaused {
                reason: RunStatus::Running,
                stop: None,
            })
            .unwrap();
        child.snapshot_state().unwrap();
        held.push(child.try_lock().unwrap());
    }
    let pi = version_only_pi(&e.home);

    let resume = keel(
        &e.home,
        &e.launch,
        &["resume", &parent.run_id(), "--pi-bin", pi.to_str().unwrap()],
    );
    assert_eq!(resume.status.code(), Some(2));
    let text = String::from_utf8_lossy(&resume.stderr);
    // One `keel resume <parent>` however many children are not waiting.
    let parent_id = parent.run_id();
    let resume_lines: Vec<&str> = text
        .lines()
        .filter(|l| {
            l.trim_start_matches(' ')
                .ends_with(&format!("keel resume {parent_id}"))
        })
        .collect();
    assert_eq!(
        resume_lines.len(),
        1,
        "the resume command appears once: {text}"
    );
}

#[test]
fn only_the_outermost_run_prints_its_result_on_stdout() {
    let e = env();
    // `outer` calls the gated child, then `after`, then its own approval
    // `ok`: approving the child succeeds it and continues the parent,
    // which parks on `ok` — nothing goes to stdout, and the exit code
    // is the parent's (2).
    outer_over_gated(&e.home, "  - id: ok\n    uses: ok\n    needs: [after]\n");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();

    let approve = keel(&e.home, &e.launch, &["approve", &child_id]);
    assert_eq!(approve.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&approve.stdout);
    assert!(
        stdout.is_empty(),
        "the parent parked: stdout holds only its result, and it has none yet:\n{stdout}"
    );

    // The same approve of a parent that runs to the end: only the
    // parent's result is on stdout, not the child's.
    let e = env();
    // `outer` ends with `fin`, its result — a value unlike the child's
    // `ok: true` of `gated`'s `out`.
    outer_over_gated(
        &e.home,
        "  - id: fin\n    uses: fin\n    needs: [after]\nresult: fin\n",
    );
    write_script_node(
        &e.home.join("workflows/outer"),
        "fin",
        "echo '{\"done\": \"parent-done\"}'",
        "output_format: json\noutput_schema: { type: object, properties: { done: { type: string } } }\n",
    );
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();

    let approve = keel(&e.home, &e.launch, &["approve", &child_id]);
    assert_eq!(approve.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&approve.stdout);
    // The parent ran to the end and is the outermost run that advanced:
    // its result is stdout's whole content; the child's must not leak.
    assert_eq!(stdout, "done: parent-done\n", "{stdout}");
    assert!(!stdout.contains("ok: true"), "{stdout}");
}

#[test]
fn approving_a_child_in_text_reports_the_child_then_the_parent_it_continues() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let parent_id = parent.run_id();
    let child_id = parent.child_run("call", 0).unwrap().unwrap();

    let approve = keel(&e.home, &e.launch, &["approve", &child_id]);
    assert_eq!(approve.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&approve.stderr);
    let line = |wanted: &dyn Fn(&str) -> bool| stderr.lines().position(wanted);
    let child_done = line(&|l| l.contains("✓ succeeded"));
    let continuing = line(&|l| l == format!("continuing run {parent_id}"));
    let parent_done = line(&|l| l.contains(&format!("  details     keel runs-show {parent_id}")));
    assert!(
        matches!(
            (child_done, continuing, parent_done),
            (Some(c), Some(k), Some(p)) if c < k && k < p
        ),
        "stderr:\n{stderr}"
    );
}

#[test]
fn approving_the_innermost_of_three_levels_finishes_all_three() {
    let e = env();
    // `outer` is callable: `after` is its result.
    outer_over_gated(&e.home, "result: after\n");
    write_workflow(
        &e.home,
        "grand",
        "steps:\n  - id: call\n    workflow: outer\n",
    );
    let (result, grand) = run(&e, "grand", vec![]);
    assert_eq!((result.status, result.code), (RunStatus::WaitingInput, 2));
    let outer_id = grand.child_run("call", 0).unwrap().unwrap();
    let outer = grand.sibling(&outer_id);
    let gated_id = outer.child_run("call", 0).unwrap().unwrap();

    let approve = keel(
        &e.home,
        &e.launch,
        &["approve", &gated_id, "--format", "json"],
    );
    assert_eq!(approve.status.code(), Some(0));
    assert_eq!(status(&grand.sibling(&gated_id)), json!("succeeded"));
    assert_eq!(status(&outer), json!("succeeded"));
    assert_eq!(status(&grand), json!("succeeded"));
    let doc = json_stdout(&approve);
    assert_eq!(doc["run_id"], json!(gated_id));
    assert_eq!(doc["parent"]["run_id"], json!(outer_id));
    assert_eq!(doc["parent"]["parent"]["run_id"], json!(grand.run_id()));
}

#[test]
fn a_child_resumed_from_its_gate_parks_on_it_again_and_its_approval_finishes_the_parent() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    let child = parent.sibling(&child_id);
    cmd_approve(&e.home, &child_id, None, None, "rejected", Format::Text).unwrap();
    assert_eq!(status(&child), json!("waiting_human"));

    let resumed =
        resume_workflow(&e.home, &child_id, Some("gate"), None, None, Format::Text).unwrap();
    assert_eq!((resumed.status, resumed.code), (RunStatus::WaitingInput, 2));
    assert_eq!(status(&parent), json!("waiting_input"));

    let code = cmd_approve(&e.home, &child_id, None, None, "done", Format::Text).unwrap();
    assert_eq!(code, 0);
    assert_eq!(status(&child), json!("succeeded"));
    assert_eq!(status(&parent), json!("succeeded"));
}

#[test]
fn resuming_a_child_that_then_succeeds_continues_its_parent() {
    let e = env();
    // `flaky`: its only step fails until the file `go` exists where it runs.
    let flaky = write_workflow(
        &e.home,
        "flaky",
        "result: out\nsteps:\n  - id: out\n    uses: out\n",
    );
    write_script_node(&flaky, "out", "test -f go", "");
    write_workflow(
        &e.home,
        "top",
        "steps:\n  - id: call\n    workflow: flaky\n",
    );
    let (result, parent) = run(&e, "top", vec![]);
    assert_eq!(result.status, RunStatus::WaitingHuman);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    assert_eq!(status(&parent.sibling(&child_id)), json!("waiting_human"));

    std::fs::write(e.launch.join("go"), "").unwrap();
    let resumed =
        resume_workflow(&e.home, &child_id, Some("out"), None, None, Format::Text).unwrap();
    assert_eq!(resumed.run_id, child_id);
    assert_eq!((resumed.status, resumed.code), (RunStatus::Succeeded, 0));
    assert_eq!(status(&parent), json!("succeeded"));
    assert_eq!(
        parent.read_state().unwrap()["steps"]["call"]["exit"],
        json!("done")
    );
}

#[test]
fn approving_a_child_with_format_json_exits_2_when_its_parent_parks_again() {
    let e = env();
    outer_over_gated(&e.home, "  - id: ok\n    uses: ok\n    needs: [after]\n");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();

    let approve = keel(
        &e.home,
        &e.launch,
        &["approve", &child_id, "--format", "json"],
    );
    assert_eq!(approve.status.code(), Some(2));
    let doc = json_stdout(&approve);
    assert_eq!(doc["status"], json!("succeeded"));
    assert_eq!(doc["parent"]["status"], json!("waiting_input"));
}

const PLAIN: Options = Options {
    color: false,
    unicode: false,
};

fn frozen(store: &RunStore) -> LoadedWorkflow {
    load_workflow_dir(&store.root.join("workflow"), Some(&store.run_id())).unwrap()
}

#[test]
fn the_summary_and_runs_show_name_the_child_a_parent_waits_on() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();

    let summary = run_summary(&parent, &frozen(&parent)).unwrap();
    assert_eq!(
        summary["awaiting"],
        json!([{ "step": "call", "kind": "workflow", "run_id": child_id, "status": "waiting_input" }])
    );

    let shown = render_run(&parent, &frozen(&parent), PLAIN).unwrap();
    assert!(
        shown.contains(&format!(
            "  waiting on run {child_id}: call\n    keel runs-show {child_id}\n"
        )),
        "shown:\n{shown}"
    );
    // The workflow step's row carries its own glyph.
    assert!(
        shown.lines().any(|l| l
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .starts_with("1 W call")),
        "shown:\n{shown}"
    );
}

#[test]
fn a_parent_waiting_on_a_child_that_waits_on_a_human_says_so_instead_of_resume_from() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    cmd_approve(&e.home, &child_id, None, None, "rejected", Format::Text).unwrap();
    resume_workflow(&e.home, &parent.run_id(), None, None, None, Format::Text).unwrap();
    assert_eq!(status(&parent), json!("waiting_human"));

    let summary = run_summary(&parent, &frozen(&parent)).unwrap();
    assert_eq!(
        summary["awaiting"],
        json!([{ "step": "call", "kind": "workflow", "run_id": child_id, "status": "waiting_human" }])
    );
    let shown = render_run(&parent, &frozen(&parent), PLAIN).unwrap();
    assert!(
        shown.contains(&format!("  waiting on run {child_id}: call\n")),
        "shown:\n{shown}"
    );
    assert!(!shown.contains("--from"), "shown:\n{shown}");
}

#[test]
fn a_finished_run_awaits_no_child() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    cmd_approve(&e.home, &child_id, None, None, "done", Format::Text).unwrap();
    assert_eq!(
        run_summary(&parent, &frozen(&parent)).unwrap()["awaiting"],
        json!([])
    );
}

#[test]
fn aborting_a_parent_aborts_the_child_it_waits_on() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child = parent.sibling(&parent.child_run("call", 0).unwrap().unwrap());

    abort_run(&e.home, &parent.run_id()).unwrap();
    assert_eq!(status(&parent), json!("aborted"));
    assert_eq!(status(&child), json!("aborted"));
}

#[test]
fn a_child_aborted_on_its_own_fails_the_parents_step_on_resume() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();

    abort_run(&e.home, &child_id).unwrap();
    assert_eq!(
        status(&parent),
        json!("waiting_input"),
        "aborting a child leaves the parent alone"
    );
    // Until it is resumed the parent still names the child, and the
    // command that moves it on.
    assert_eq!(
        run_summary(&parent, &frozen(&parent)).unwrap()["awaiting"],
        json!([{ "step": "call", "kind": "workflow", "run_id": child_id, "status": "aborted" }])
    );
    let shown = render_run(&parent, &frozen(&parent), PLAIN).unwrap();
    assert!(
        shown.contains(&format!(
            "  run {child_id} is aborted: call\n    keel resume {}\n",
            parent.run_id()
        )),
        "shown:\n{shown}"
    );

    let resumed =
        resume_workflow(&e.home, &parent.run_id(), None, None, None, Format::Text).unwrap();
    assert_eq!(resumed.status, RunStatus::WaitingHuman);
    assert_eq!(
        parent.read_state().unwrap()["steps"]["call"]["exit"],
        json!("failed")
    );
    assert_eq!(
        output_of(&parent, "call", 0),
        json!({ "error": format!("run {child_id} ended aborted"), "run_id": child_id })
    );
}

/// The one run of `workflow` under `home`.
fn run_of(home: &Path, workflow: &str) -> RunStore {
    let runs = RunStore::list(home).unwrap();
    let meta = runs
        .iter()
        .find(|m| m.workflow == workflow)
        .unwrap_or_else(|| panic!("no run of {workflow}"));
    RunStore::open(home, &meta.id).unwrap()
}

#[test]
fn the_paused_report_points_at_the_child() {
    let e = env();
    outer_over_gated(&e.home, "");
    let pi = version_only_pi(&e.home);
    let out = keel(
        &e.home,
        &e.launch,
        &["run", "outer", "--pi-bin", pi.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(2));
    let text = String::from_utf8_lossy(&out.stderr).to_string();
    let child_id = run_of(&e.home, "outer")
        .child_run("call", 0)
        .unwrap()
        .unwrap();
    assert!(
        text.lines()
            .any(|l| l == format!("  continue    keel runs-show {child_id}")),
        "{text}"
    );
    assert!(text.lines().any(|l| l == "  waiting     call"), "{text}");
}

#[test]
fn the_paused_report_of_a_parent_waiting_on_a_child_on_a_human_points_at_the_child_only() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    let pi = version_only_pi(&e.home);

    let reject = keel(&e.home, &e.launch, &["reject", &child_id]);
    assert_eq!(reject.status.code(), Some(2));
    let resume = keel(
        &e.home,
        &e.launch,
        &["resume", &parent.run_id(), "--pi-bin", pi.to_str().unwrap()],
    );
    assert_eq!(resume.status.code(), Some(2));
    let text = String::from_utf8_lossy(&resume.stderr);
    assert!(
        text.lines()
            .any(|l| l == format!("  continue    keel runs-show {child_id}")),
        "{text}"
    );
    assert!(text.lines().any(|l| l == "  waiting     call"), "{text}");
    assert!(!text.contains("--from"), "{text}");
}

#[test]
fn the_paused_report_tells_to_resume_the_parent_of_a_child_that_is_not_waiting() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    let child = parent.sibling(&child_id);
    // The child as a first advance in flight in another process leaves
    // it: `running` and locked.
    child
        .append(&Event::RunPaused {
            reason: RunStatus::Running,
            stop: None,
        })
        .unwrap();
    child.snapshot_state().unwrap();
    let _held = child.try_lock().unwrap();
    let pi = version_only_pi(&e.home);

    let resume = keel(
        &e.home,
        &e.launch,
        &["resume", &parent.run_id(), "--pi-bin", pi.to_str().unwrap()],
    );
    assert_eq!(resume.status.code(), Some(2));
    let text = String::from_utf8_lossy(&resume.stderr);
    assert!(
        text.lines()
            .any(|l| l == format!("  continue    keel resume {}", parent.run_id())),
        "{text}"
    );
    // A child that is not waiting is resumed through the parent, not
    // shown; its id appears in no line.
    assert!(!text.contains(&child_id), "{text}");
}

#[test]
fn an_open_child_that_cannot_be_read_is_listed_without_a_status() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    std::fs::remove_dir_all(&parent.sibling(&child_id).root).unwrap();

    assert_eq!(
        run_summary(&parent, &frozen(&parent)).unwrap()["awaiting"],
        json!([{ "step": "call", "kind": "workflow", "run_id": child_id, "status": null }])
    );
    let shown = render_run(&parent, &frozen(&parent), PLAIN).unwrap();
    assert!(
        shown.contains(&format!(
            "  run {child_id} is unreadable: call\n    keel resume {}\n",
            parent.run_id()
        )),
        "shown:\n{shown}"
    );
}

/// `stuck`: its only step, its result, exits with an unmapped code — the
/// run ends waiting on a human.
fn stuck_workflow(home: &Path) {
    let stuck = write_workflow(
        home,
        "stuck",
        "result: out\nsteps:\n  - id: out\n    uses: out\n",
    );
    write_script_node(&stuck, "out", "exit 1", "");
}

/// `mixed`: two independent steps — `bad`, a script that exits with an
/// unmapped code, and `call`, which calls `stuck`.
fn failing_beside_stuck(home: &Path) {
    stuck_workflow(home);
    let mixed = write_workflow(
        home,
        "mixed",
        "steps:\n  - id: bad\n    uses: bad\n  - id: call\n    workflow: stuck\n",
    );
    write_script_node(&mixed, "bad", "exit 7", "");
}

#[test]
fn runs_show_names_a_failed_step_of_the_parent_beside_the_child_it_waits_on() {
    let e = env();
    failing_beside_stuck(&e.home);
    let (result, parent) = run(&e, "mixed", vec![]);
    assert_eq!(result.status, RunStatus::WaitingHuman);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();

    let shown = render_run(&parent, &frozen(&parent), PLAIN).unwrap();
    assert!(
        shown.contains(&format!("  waiting on run {child_id}: call\n")),
        "shown:\n{shown}"
    );
    assert!(
        shown.contains(&format!("    keel resume {} --from bad\n", parent.run_id())),
        "shown:\n{shown}"
    );
    assert!(!shown.contains("waiting for a human"), "shown:\n{shown}");
}

#[test]
fn the_paused_report_names_the_child_and_how_to_resume_a_parent_with_a_failed_step() {
    let e = env();
    failing_beside_stuck(&e.home);
    let pi = version_only_pi(&e.home);
    let out = keel(
        &e.home,
        &e.launch,
        &["run", "mixed", "--pi-bin", pi.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(2));
    let text = String::from_utf8_lossy(&out.stderr);
    let parent = run_of(&e.home, "mixed");
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    assert!(
        text.lines()
            .any(|l| l == format!("              keel runs-show {child_id}")),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|l| l == format!("  continue    keel resume {} --from bad", parent.run_id())),
        "{text}"
    );
    // The spec's order: the run's own commands first (`--from` here),
    // then the children it waits on.
    let from_at = text
        .lines()
        .position(|l| l.contains(format!("keel resume {} --from bad", parent.run_id()).as_str()))
        .unwrap();
    let child_at = text
        .lines()
        .position(|l| *l == format!("              keel runs-show {child_id}"))
        .unwrap();
    assert!(
        from_at < child_at,
        "the run's own command precedes the children's: {text}"
    );
}

#[test]
fn aborting_a_parent_aborts_the_child_of_a_step_that_already_finished() {
    let e = env();
    stuck_workflow(&e.home);
    write_workflow(
        &e.home,
        "top",
        "steps:\n  - id: each\n    foreach:\n      items: \"['a']\"\n      steps:\n        - id: call\n          workflow: stuck\n",
    );
    let (_, parent) = run(&e, "top", vec![]);
    let child = parent.sibling(&parent.child_run("call", 1).unwrap().unwrap());
    assert_eq!(status(&child), json!("waiting_human"));
    assert_eq!(
        parent.open_children().unwrap(),
        vec![],
        "the foreach finished the step"
    );

    abort_run(&e.home, &parent.run_id()).unwrap();
    assert_eq!(status(&child), json!("aborted"));
}

#[test]
fn a_child_already_aborted_is_not_aborted_again_with_its_parent() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();

    abort_run(&e.home, &child_id).unwrap();
    abort_run(&e.home, &parent.run_id()).unwrap();
    let finished = parent
        .sibling(&child_id)
        .events()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, Event::RunFinished { .. }))
        .count();
    assert_eq!(finished, 1);
    assert_eq!(status(&parent), json!("aborted"));
}

#[test]
fn aborting_a_parent_whose_childs_folder_is_gone_still_aborts_the_parent() {
    let e = env();
    outer_over_gated(&e.home, "");
    let (_, parent) = run(&e, "outer", vec![]);
    let child_id = parent.child_run("call", 0).unwrap().unwrap();
    std::fs::remove_dir_all(&parent.sibling(&child_id).root).unwrap();

    abort_run(&e.home, &parent.run_id()).expect("an unreadable child is skipped");
    assert_eq!(status(&parent), json!("aborted"));
}
