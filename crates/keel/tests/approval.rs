//! Integration tests for approval nodes: `wait_approval` (parking a run on
//! `waiting_input` or collecting a TTY decision) and `keel approve` /
//! `keel reject` (recording the decision and continuing the run).
//!
//! A real TTY cannot be simulated under cargo test: stdout is captured, so
//! the interactive prompt is only reached when both stdin and stdout are
//! terminals. The y/n answers themselves are covered by `parse_decision`
//! below; the interactive:true-without-a-TTY call covers the fallback to
//! pending (the same path a sudden EOF takes).

mod common;

use common::{TempDir, new_store, write_node, write_script_node};
use keel::commands::Format;
use keel::commands::approve::cmd_approve;
use keel::commands::run::run_workflow;
use keel::exec_approval::{Decision, choice_prompt, parse_choice, parse_decision, wait_approval};
use keel::loader::load_workflow_dir;
use keel::run_store::{Event, RunStatus, RunStore};
use serde_json::{Value, json};
use std::io::IsTerminal;
use std::path::PathBuf;

/// A run of `steps_yaml` parked on `waiting_input`. The workflow has an
/// approval node `gate` and script nodes `ok` and `no` that touch a file of
/// their name in the launch directory. Under cargo test stdout is not a
/// TTY, so every approval step parks.
struct Parked {
    _tmp: TempDir,
    home: PathBuf,
    launch: PathBuf,
    run_id: String,
}

impl Parked {
    fn new(steps_yaml: &str) -> Self {
        Self::with_gate("type: approval\ninputs: {}\n", steps_yaml)
    }

    /// As [`Parked::new`], with `gate_frontmatter` as the gate node's
    /// frontmatter.
    fn with_gate(gate_frontmatter: &str, steps_yaml: &str) -> Self {
        let tmp = TempDir::new();
        let wf = tmp.as_ref().join("wf");
        std::fs::create_dir_all(&wf).expect("create wf");
        std::fs::write(wf.join("workflow.yaml"), format!("steps:\n{steps_yaml}"))
            .expect("write workflow.yaml");
        write_node(
            &wf,
            "gate",
            &format!("---\n{gate_frontmatter}---\nApprove?\n"),
        );
        write_script_node(&wf, "ok", "touch ok", "exit_codes: { 0: done }\n");
        write_script_node(&wf, "no", "touch no", "exit_codes: { 0: done }\n");
        let home = tmp.as_ref().join("home");
        let launch = tmp.as_ref().join("launch");
        std::fs::create_dir_all(&launch).expect("create launch");
        let lw = load_workflow_dir(&wf, None).expect("load workflow");
        let first = run_workflow(&lw, &launch, &home, vec![], None, Format::Text).expect("run");
        assert_eq!(first.status, RunStatus::WaitingInput);
        Parked {
            _tmp: tmp,
            home,
            launch,
            run_id: first.run_id,
        }
    }

    /// `gate`, then `ok` when approved or `no` when rejected.
    fn single() -> Self {
        Self::new(
            "  - id: gate\n    uses: gate\n\
             \x20 - id: on_ok\n    uses: ok\n    needs: [gate]\n\
             \x20 - id: on_no\n    uses: no\n    needs: [gate]\n    when: steps.gate.exit == 'rejected'\n",
        )
    }

    fn store(&self) -> RunStore {
        RunStore::open(&self.home, &self.run_id).expect("open store")
    }

    fn status(&self) -> Value {
        self.store().read_state().expect("state")["status"].clone()
    }

    fn approve(
        &self,
        step: Option<&str>,
        message: Option<&str>,
        exit: &str,
    ) -> anyhow::Result<i32> {
        cmd_approve(
            &self.home,
            &self.run_id,
            step.map(str::to_string),
            message.map(str::to_string),
            exit,
            Format::Text,
        )
    }
}

fn step_output(store: &RunStore, step: &str) -> Value {
    let path = store.root.join("steps").join(step).join("output.json");
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_slice(&bytes).expect("parse output.json")
}

fn default_exits() -> Vec<String> {
    vec!["done".to_string(), "rejected".to_string()]
}

#[test]
fn wait_approval_non_interactive_parks_the_run_with_the_message() {
    let (_home, store) = new_store("appr-1");
    let out = wait_approval(
        &store,
        "approve-spec",
        "Revisa la spec en `docs/spec.md`.",
        &default_exits(),
        false,
        0,
    )
    .expect("wait_approval");

    assert_eq!(out.exit, None);
    assert_eq!(out.output, json!({"comment": null}));

    let events = store.events().expect("events");
    let message = events
        .iter()
        .find_map(|ev| match ev {
            Event::StepMessage { step, text } if step == "approve-spec" => Some(text.clone()),
            _ => None,
        })
        .expect("step_message with the message");
    assert_eq!(message, "Revisa la spec en `docs/spec.md`.");
    assert!(events.iter().any(|ev| matches!(
        ev,
        Event::RunPaused {
            reason: RunStatus::WaitingInput,
            ..
        }
    )));
    let state = store.read_state().expect("state");
    assert_eq!(state["status"], json!("waiting_input"));
}

#[test]
fn wait_approval_interactive_without_a_real_tty_falls_back_to_pending() {
    // With both streams a real TTY (a terminal running `cargo test`), the
    // interactive path would read stdin and block. Skip instead of hanging:
    // the case only reproduces where the streams are not terminals, which
    // is the normal harness and CI environment.
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        eprintln!("skipping: test needs non-TTY streams (interactive would block)");
        return;
    }
    let (_home, store) = new_store("appr-2");
    let out = wait_approval(
        &store,
        "approve-spec",
        "Revisa la spec en `docs/spec.md`.",
        &default_exits(),
        true,
        0,
    )
    .expect("wait_approval");

    assert_eq!(out.exit, None);
    assert_eq!(out.output, json!({"comment": null}));
    let events = store.events().expect("events");
    assert!(events.iter().any(|ev| matches!(
        ev,
        Event::RunPaused {
            reason: RunStatus::WaitingInput,
            ..
        }
    )));
    assert_eq!(
        store.read_state().expect("state")["status"],
        json!("waiting_input")
    );
}

#[test]
fn parse_decision_maps_each_answer_line() {
    assert_eq!(parse_decision(""), Decision::Rejected);
    assert_eq!(parse_decision("n"), Decision::Rejected);
    assert_eq!(parse_decision("y"), Decision::Done);
    assert_eq!(parse_decision("yes"), Decision::Done);
    assert_eq!(parse_decision("Y"), Decision::Done);
    assert_eq!(parse_decision("maybe"), Decision::Rejected);
    assert_eq!(parse_decision("YES"), Decision::Done);
    // read_line keeps the newline; the answer is matched trimmed.
    assert_eq!(parse_decision("y\n"), Decision::Done);
    assert_eq!(parse_decision("\n"), Decision::Rejected);
}

#[test]
fn approve_records_the_decision_and_continues_the_run_to_success() {
    let run = Parked::single();
    let code = run.approve(None, Some("ok"), "done").expect("approve");

    assert_eq!(code, 0, "exit code of a run that ends succeeded");
    assert_eq!(run.status(), json!("succeeded"));
    assert!(
        run.launch.join("ok").is_file(),
        "the step after the approval ran"
    );
    assert!(!run.launch.join("no").exists());
    let store = run.store();
    assert!(store.events().expect("events").iter().any(|ev| matches!(
        ev,
        Event::StepFinished { step, iteration: 0, exit, cost_usd, usage }
            if step == "gate" && exit == "done" && *cost_usd == 0.0 && usage.is_null()
    )));
    assert_eq!(step_output(&store, "gate"), json!({"comment": "ok"}));
}

#[test]
fn reject_records_the_rejected_exit_and_continues_down_the_rejected_branch() {
    let run = Parked::single();
    let code = run.approve(None, Some("no"), "rejected").expect("reject");

    assert_eq!(code, 0);
    assert_eq!(run.status(), json!("succeeded"));
    assert!(run.launch.join("no").is_file(), "the rejected branch ran");
    assert!(!run.launch.join("ok").exists());
    assert_eq!(step_output(&run.store(), "gate"), json!({"comment": "no"}));
}

#[test]
fn approve_exits_2_when_the_run_parks_again_on_another_approval() {
    let run = Parked::new(
        "  - id: first\n    uses: gate\n\
         \x20 - id: second\n    uses: gate\n    needs: [first]\n\
         \x20 - id: on_ok\n    uses: ok\n    needs: [second]\n",
    );
    assert_eq!(run.approve(None, None, "done").expect("approve first"), 2);
    assert_eq!(run.status(), json!("waiting_input"));
    assert!(!run.launch.join("ok").exists());

    assert_eq!(run.approve(None, None, "done").expect("approve second"), 0);
    assert!(run.launch.join("ok").is_file());
}

#[test]
fn approve_without_a_step_fails_when_several_are_awaiting() {
    // Two approvals in parallel: both park in the same advance.
    let run = Parked::new(
        "  - id: a\n    uses: gate\n\
         \x20 - id: b\n    uses: gate\n\
         \x20 - id: on_ok\n    uses: ok\n    needs: [a, b]\n",
    );
    let err = run
        .approve(None, None, "done")
        .expect_err("two awaiting steps without a pick must fail");
    let msg = err.to_string();
    let listed = msg
        .strip_prefix("multiple steps awaiting approval: ")
        .and_then(|rest| rest.strip_suffix(" — specify one"))
        .unwrap_or_else(|| panic!("{msg}"));
    let mut listed: Vec<&str> = listed.split(", ").collect();
    listed.sort();
    assert_eq!(listed, ["a", "b"], "{msg}");

    assert_eq!(run.approve(Some("b"), None, "done").expect("approve b"), 2);
    assert_eq!(run.approve(None, None, "done").expect("approve a"), 0);
    assert!(run.launch.join("ok").is_file());
}

#[test]
fn approve_of_a_step_that_is_not_awaiting_fails() {
    let run = Parked::single();
    let err = run
        .approve(Some("zzz"), None, "done")
        .expect_err("zzz is not awaiting approval");
    assert!(
        err.to_string()
            .contains("step 'zzz' is not awaiting approval")
    );
}

#[test]
fn approve_without_a_comment_writes_a_null_comment() {
    let run = Parked::single();
    run.approve(None, None, "done").expect("approve");
    assert_eq!(step_output(&run.store(), "gate"), json!({"comment": null}));
}

#[test]
fn approving_twice_fails_because_the_decision_is_already_recorded() {
    let run = Parked::single();
    run.approve(None, None, "done").expect("first approve");
    let err = run
        .approve(None, None, "done")
        .expect_err("already decided");
    assert!(
        err.to_string().contains("run is not waiting for input"),
        "{err}"
    );
    // The first decision is untouched.
    assert_eq!(step_output(&run.store(), "gate"), json!({"comment": null}));
}

#[test]
fn approve_while_the_run_is_locked_is_refused_untouched() {
    let run = Parked::single();
    let store = run.store();
    let events_before = std::fs::read(store.root.join("events.jsonl")).unwrap();
    let _guard = store.try_lock().expect("lock");

    let err = run
        .approve(None, None, "done")
        .expect_err("another process holds the run");
    assert!(err.to_string().contains("already in progress"), "{err}");
    assert_eq!(
        std::fs::read(store.root.join("events.jsonl")).unwrap(),
        events_before
    );
}

#[test]
fn approve_after_the_launch_directory_is_gone_is_refused_untouched() {
    let run = Parked::single();
    let root = run.store().root;
    let events_before = std::fs::read(root.join("events.jsonl")).unwrap();
    std::fs::remove_dir_all(&run.launch).unwrap();

    let err = run
        .approve(None, None, "done")
        .expect_err("no launch directory to continue in");
    assert!(format!("{err:#}").contains("no longer exists"), "{err:#}");
    assert_eq!(
        std::fs::read(root.join("events.jsonl")).unwrap(),
        events_before,
        "no decision written"
    );
    assert!(!root.join("steps").join("gate").join("output.json").exists());
}

#[test]
fn approve_with_a_declared_exit_routes_down_that_branch() {
    let p = Parked::with_gate(
        "type: approval\nexits: [done, rework]\n",
        "  - id: gate\n    uses: gate\n\
         \x20 - id: on_rework\n    uses: ok\n    needs: [gate]\n    when: steps.gate.exit == 'rework'\n",
    );
    assert_eq!(p.approve(None, Some("redo the spec"), "rework").unwrap(), 0);
    assert!(p.launch.join("ok").exists(), "the rework branch ran");
    assert_eq!(
        p.store().read_state().unwrap()["steps"]["gate"]["exit"],
        json!("rework")
    );
    assert_eq!(
        step_output(&p.store(), "gate"),
        json!({"comment": "redo the spec"})
    );
}

#[test]
fn approve_with_an_undeclared_exit_fails_and_writes_nothing() {
    let p = Parked::single();
    let before = p.store().events().unwrap().len();
    let err = p.approve(None, None, "nope").unwrap_err().to_string();
    assert_eq!(
        err,
        "exit 'nope' is not declared by step 'gate' (declared: done, rejected)"
    );
    assert_eq!(p.store().events().unwrap().len(), before);
}

#[test]
fn reject_fails_when_the_gate_does_not_declare_rejected() {
    let p = Parked::with_gate(
        "type: approval\nexits: [done, rework]\n",
        "  - id: gate\n    uses: gate\n",
    );
    let err = p.approve(None, None, "rejected").unwrap_err().to_string();
    assert_eq!(
        err,
        "exit 'rejected' is not declared by step 'gate' (declared: done, rework)"
    );
}

#[test]
fn parse_choice_takes_a_number_or_an_exact_name() {
    let exits = vec!["done".to_string(), "rework".to_string()];
    assert_eq!(parse_choice(" 2 \n", &exits).as_deref(), Some("rework"));
    assert_eq!(parse_choice("done", &exits).as_deref(), Some("done"));
    for line in ["", "\n", "0", "3", "Done", "y"] {
        assert_eq!(parse_choice(line, &exits), None, "{line:?}");
    }
}

#[test]
fn the_choice_prompt_numbers_every_exit() {
    let exits = vec![
        "done".to_string(),
        "rework".to_string(),
        "out_of_scope".to_string(),
    ];
    assert_eq!(
        choice_prompt(&exits),
        "choose an exit: 1) done  2) rework  3) out_of_scope > "
    );
}
