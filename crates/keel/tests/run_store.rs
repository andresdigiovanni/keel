//! Integration tests for the run store: append-only events, derived state
//! and per-run locking under `$KEEL_HOME/history/<run-id>/`.

mod common;

use common::{TempDir, copy_dir, minimal_inputs, minimal_workflow, new_store};
use keel::run_store::{Event, RunStatus, RunStore};
use serde_json::{Value, json};
use std::path::Path;

#[test]
fn create_freezes_the_workflow_copies_inputs_and_snapshots_running_state() {
    let (home, store) = new_store("run-1");
    let root = home.as_ref().join("history").join("run-1");

    let events = std::fs::read_to_string(root.join("events.jsonl")).expect("events.jsonl");
    let lines: Vec<&str> = events.lines().collect();
    assert_eq!(lines.len(), 1, "create emits exactly one event");
    let first: Value = serde_json::from_str(lines[0]).expect("parse first event");
    assert_eq!(first["type"], "run_started");
    assert_eq!(first["id"], "run-1");
    assert_eq!(first["workflow"], "minimal");

    // The workflow copy is recursive: nodes/ comes along.
    assert!(root.join("workflow").join("workflow.yaml").is_file());
    assert!(root.join("workflow/nodes/hello/NODE.md").is_file());

    let inputs_value: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("inputs.json")).expect("inputs.json"),
    )
    .expect("parse inputs.json");
    assert_eq!(inputs_value, minimal_inputs());
    assert!(root.join("artifacts").is_dir());
    assert!(!root.join("steps").exists(), "steps/ is created on demand");

    let state = store.read_state().expect("read state");
    assert_eq!(state["status"], "running");
    assert_eq!(state["workflow"], "minimal");
    assert_eq!(state["cost_usd"].as_f64(), Some(0.0));
}

#[test]
#[cfg(unix)]
fn create_freezes_a_symlinked_node_folder_as_a_real_copy() {
    let home = TempDir::new();
    let wf = minimal_workflow();
    let shared = TempDir::new();
    let hello = wf.as_ref().join("nodes/hello");
    common::copy_dir(&hello, &shared.as_ref().join("hello"));
    std::fs::remove_dir_all(&hello).expect("remove hello");
    std::os::unix::fs::symlink(shared.as_ref().join("hello"), &hello).expect("symlink hello");

    let store = RunStore::create(
        home.as_ref(),
        "run-ln",
        "minimal",
        wf.as_ref(),
        wf.as_ref(),
        &minimal_inputs(),
    )
    .expect("a symlinked node folder freezes");

    let frozen = store.root.join("workflow/nodes/hello");
    assert!(
        !frozen.is_symlink(),
        "the copy holds the folder, not the link"
    );
    assert!(frozen.join("NODE.md").is_file());
}

#[test]
#[cfg(unix)]
fn create_refuses_a_symlink_that_loops_back_into_the_workflow() {
    // A project whose node folder links to the project root, which holds
    // the workflow: following it would copy the project into itself.
    let home = TempDir::new();
    let project = TempDir::new();
    let wf = project.as_ref().join(".keel/workflows/minimal");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minimal"),
        &wf,
    );
    let link = wf.join("nodes/hello/repo");
    std::os::unix::fs::symlink(project.as_ref(), &link).expect("symlink repo");

    let err = RunStore::create(
        home.as_ref(),
        "run-loop",
        "minimal",
        &wf,
        &wf,
        &minimal_inputs(),
    )
    .expect_err("a symlink cycle must be refused");
    let msg = format!("{err:#}");
    assert!(msg.contains("symlink cycle"), "message: {msg}");
    assert!(
        msg.contains("nodes/hello/repo"),
        "message names the link: {msg}"
    );
}

#[test]
#[cfg(unix)]
fn create_refuses_a_symlink_into_the_run_being_written() {
    // A link to $KEEL_HOME reaches history/<run>/workflow, the copy being
    // written, which would grow while it is walked.
    let home = TempDir::new();
    let wf = minimal_workflow();
    std::os::unix::fs::symlink(home.as_ref(), wf.as_ref().join("nodes/hello/home"))
        .expect("symlink home");

    let err = RunStore::create(
        home.as_ref(),
        "run-home",
        "minimal",
        wf.as_ref(),
        wf.as_ref(),
        &minimal_inputs(),
    )
    .expect_err("a link into the run's own copy must be refused");
    let msg = format!("{err:#}");
    assert!(msg.contains("symlink cycle"), "message: {msg}");
    assert!(
        msg.contains("nodes/hello/home"),
        "message names the link: {msg}"
    );
}

#[test]
fn snapshot_derives_step_and_run_outcome_from_events() {
    let (_home, store) = new_store("run-2");
    store
        .append(&Event::StepStarted {
            step: "go".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store
        .append(&Event::StepFinished {
            step: "go".into(),
            iteration: 0,
            exit: "done".into(),
            cost_usd: 0.5,
            usage: json!({"tokens": 10}),
        })
        .unwrap();
    store
        .append(&Event::RunFinished {
            status: RunStatus::Succeeded,
            cost_usd: 0.5,
        })
        .unwrap();
    store.snapshot_state().unwrap();

    let state = store.read_state().unwrap();
    assert_eq!(state["status"], "succeeded");
    assert_eq!(state["steps"]["go"]["exit"], "done");
    assert_eq!(state["steps"]["go"]["cost_usd"].as_f64(), Some(0.5));
    assert_eq!(state["cost_usd"].as_f64(), Some(0.5));
}

#[test]
fn second_lock_fails_until_the_first_guard_is_dropped() {
    let (_home, store) = new_store("run-3");
    let guard = store.try_lock().expect("first lock succeeds");
    let err = store.try_lock().expect_err("second lock must fail");
    assert!(
        err.to_string().contains("already"),
        "unexpected error: {err}"
    );
    drop(guard);
    store.try_lock().expect("lock again after drop");
}

#[test]
fn lock_if_free_is_none_while_another_guard_holds_the_lock_and_takes_it_once_dropped() {
    let (_home, store) = new_store("run-3-free");
    let guard = store.try_lock().expect("first lock succeeds");
    let held = store
        .lock_if_free()
        .expect("a lock held elsewhere is not an error");
    assert!(held.is_none(), "the lock is held by the first guard");
    drop(guard);
    let free = store.lock_if_free().expect("the lock is free");
    assert!(
        free.is_some(),
        "the lock is taken once the guard is dropped"
    );
}

#[test]
fn snapshot_is_idempotent() {
    let (_home, store) = new_store("run-4");
    store
        .append(&Event::StepStarted {
            step: "go".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store.snapshot_state().unwrap();
    let first = std::fs::read_to_string(store.root.join("state.json")).unwrap();
    store.snapshot_state().unwrap();
    let second = std::fs::read_to_string(store.root.join("state.json")).unwrap();
    assert_eq!(first, second);
}

#[test]
fn events_round_trips_every_event_in_order() {
    let (_home, store) = new_store("run-5");
    store
        .append(&Event::StepStarted {
            step: "go".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store
        .append(&Event::StepFinished {
            step: "go".into(),
            iteration: 0,
            exit: "done".into(),
            cost_usd: 0.5,
            usage: json!({"tokens": 10}),
        })
        .unwrap();
    store
        .append(&Event::RunFinished {
            status: RunStatus::Succeeded,
            cost_usd: 0.5,
        })
        .unwrap();

    let evs = store.events().unwrap();
    assert_eq!(evs.len(), 4);

    let started = serde_json::to_value(&evs[0]).unwrap();
    assert_eq!(started["type"], "run_started");
    assert_eq!(started["id"], "run-5");
    assert_eq!(started["workflow"], "minimal");
    assert!(started["launch_dir"].is_string());
    assert!(started["started_at"].is_string());

    assert_eq!(
        serde_json::to_value(&evs[1]).unwrap(),
        json!({"type": "step_started", "step": "go", "iteration": 0, "attempt": 1})
    );
    assert_eq!(
        serde_json::to_value(&evs[2]).unwrap(),
        json!({"type": "step_finished", "step": "go", "iteration": 0, "exit": "done", "cost_usd": 0.5, "usage": {"tokens": 10}})
    );
    assert_eq!(
        serde_json::to_value(&evs[3]).unwrap(),
        json!({"type": "run_finished", "status": "succeeded", "cost_usd": 0.5})
    );
}

#[test]
fn run_paused_then_run_finished_last_event_wins_for_status() {
    let (_home, store) = new_store("run-6");
    store
        .append(&Event::RunPaused {
            reason: RunStatus::WaitingHuman,
            stop: None,
        })
        .unwrap();
    store.snapshot_state().unwrap();
    assert_eq!(store.read_state().unwrap()["status"], "waiting_human");

    store
        .append(&Event::RunFinished {
            status: RunStatus::Aborted,
            cost_usd: 0.0,
        })
        .unwrap();
    store.snapshot_state().unwrap();
    assert_eq!(store.read_state().unwrap()["status"], "aborted");
}

#[test]
fn list_orders_runs_by_started_at_desc_and_skips_runs_without_state() {
    let home = TempDir::new();
    let wf = minimal_workflow();
    let succ = RunStore::create(
        home.as_ref(),
        "run-succ",
        "minimal",
        wf.as_ref(),
        wf.as_ref(),
        &minimal_inputs(),
    )
    .unwrap();
    let live = RunStore::create(
        home.as_ref(),
        "run-live",
        "minimal",
        wf.as_ref(),
        wf.as_ref(),
        &minimal_inputs(),
    )
    .unwrap();

    // Fixed timestamps: the succeeded run started at 12:00, the live one at 12:05.
    std::fs::write(
        succ.root.join("events.jsonl"),
        concat!(
            r#"{"type":"run_started","id":"run-succ","workflow":"minimal","launch_dir":"/tmp","started_at":"2026-12-09T12:00:00Z"}"#,
            "\n",
            r#"{"type":"run_finished","status":"succeeded","cost_usd":0.25}"#,
            "\n",
        ),
    )
    .unwrap();
    succ.snapshot_state().unwrap();
    std::fs::write(
        live.root.join("events.jsonl"),
        concat!(
            r#"{"type":"run_started","id":"run-live","workflow":"minimal","launch_dir":"/tmp","started_at":"2026-12-09T12:05:00Z"}"#,
            "\n",
        ),
    )
    .unwrap();
    live.snapshot_state().unwrap();

    // A run interrupted mid-create: history entry without state.json.
    std::fs::create_dir_all(home.as_ref().join("history").join("interrupted")).unwrap();

    // A keel advances run-live; without one it would show as interrupted.
    let live = RunStore::open(home.as_ref(), "run-live").unwrap();
    let _advancing = live.try_lock().unwrap();
    let metas = RunStore::list(home.as_ref()).unwrap();
    assert_eq!(metas.len(), 2, "interrupted run is skipped");
    assert_eq!(metas[0].id, "run-live");
    assert_eq!(metas[0].status, RunStatus::Running);
    assert_eq!(metas[1].id, "run-succ");
    assert_eq!(metas[1].status, RunStatus::Succeeded);
}
/// A run whose `state.json` does not parse — one written by the previous
/// binary, holding the old `waiting_approval` status — must not break the
/// listing: `list` skips it (one line on stderr) and still returns every
/// run it can parse.
#[test]
fn list_skips_a_run_whose_state_json_does_not_parse() {
    let home = TempDir::new();
    let wf = minimal_workflow();
    let good = RunStore::create(
        home.as_ref(),
        "run-good",
        "minimal",
        wf.as_ref(),
        wf.as_ref(),
        &minimal_inputs(),
    )
    .unwrap();
    let stale = RunStore::create(
        home.as_ref(),
        "run-stale",
        "minimal",
        wf.as_ref(),
        wf.as_ref(),
        &minimal_inputs(),
    )
    .unwrap();

    std::fs::write(
        good.root.join("events.jsonl"),
        concat!(
            r#"{"type":"run_started","id":"run-good","workflow":"minimal","launch_dir":"/tmp","started_at":"2026-12-09T12:00:00Z"}"#,
            "\n",
        ),
    )
    .unwrap();
    good.snapshot_state().unwrap();
    // The stale run's state, as the previous binary derived it: a status
    // the current `RunStatus` no longer knows.
    std::fs::write(
        stale.root.join("state.json"),
        r##"{"id":"run-stale","workflow":"minimal","status":"waiting_approval","cost_usd":0.0,"started_at":"2026-12-09T11:00:00Z"}"##,
    )
    .unwrap();

    let metas = RunStore::list(home.as_ref()).unwrap();
    assert_eq!(metas.len(), 1, "the stale run is skipped");
    assert_eq!(metas[0].id, "run-good");
}

#[test]
fn steps_dir_is_plain_without_iteration_and_dotted_with_it() {
    let (_home, store) = new_store("run-8");
    let top = store.steps_dir("go", 0);
    assert_eq!(top, store.root.join("steps").join("go"));
    assert!(top.is_dir());

    let looped = store.steps_dir("implement", 2);
    assert_eq!(looped, store.root.join("steps").join("implement.2"));
    assert!(looped.is_dir());
}

#[test]
fn create_rejects_an_existing_run_id() {
    let (home, _) = new_store("run-9");
    let wf = minimal_workflow();
    let err = RunStore::create(
        home.as_ref(),
        "run-9",
        "minimal",
        wf.as_ref(),
        wf.as_ref(),
        &minimal_inputs(),
    )
    .expect_err("second create must fail");
    assert!(
        err.to_string().contains("already exists"),
        "unexpected error: {err}"
    );
}

#[test]
fn of_runs_created_at_once_with_one_id_only_one_is() {
    let home = TempDir::new();
    let wf = minimal_workflow();
    for round in 0..20 {
        let id = format!("run-{round}");
        let start = std::sync::Barrier::new(4);
        let errors: Vec<String> = std::thread::scope(|s| {
            let create = || {
                start.wait();
                RunStore::create(
                    home.as_ref(),
                    &id,
                    "minimal",
                    wf.as_ref(),
                    wf.as_ref(),
                    &minimal_inputs(),
                )
            };
            let all: Vec<_> = (0..4).map(|_| s.spawn(create)).collect();
            all.into_iter()
                .filter_map(|t| t.join().unwrap().err())
                .map(|e| format!("{e:#}"))
                .collect()
        });
        assert_eq!(errors, vec![format!("run '{id}' already exists"); 3]);
    }
}

#[test]
fn state_pid_is_the_last_proc_started_without_proc_exited() {
    let (_home, store) = new_store("run-10");
    store
        .append(&Event::ProcStarted {
            step: "go".into(),
            pid: 123,
            started: None,
        })
        .unwrap();
    store
        .append(&Event::ProcStarted {
            step: "go".into(),
            pid: 456,
            started: None,
        })
        .unwrap();
    store
        .append(&Event::ProcExited {
            step: "go".into(),
            pid: 123,
        })
        .unwrap();
    store.snapshot_state().unwrap();
    assert_eq!(store.read_state().unwrap()["steps"]["go"]["pid"], 456);

    store
        .append(&Event::ProcExited {
            step: "go".into(),
            pid: 456,
        })
        .unwrap();
    store.snapshot_state().unwrap();
    assert_eq!(
        store.read_state().unwrap()["steps"]["go"]["pid"],
        Value::Null
    );
}

#[test]
fn parallel_snapshots_all_succeed_and_the_last_one_holds_every_event() {
    // Parallel steps each hold their own RunStore on the same run and
    // snapshot from their own thread (an approval parking, a step finishing).
    let (home, store) = new_store("run-11");
    let threads = 8;
    let per_thread = 25;
    std::thread::scope(|s| {
        for t in 0..threads {
            let home = home.as_ref();
            s.spawn(move || {
                let mine = RunStore::open(home, "run-11").expect("open");
                for i in 0..per_thread {
                    mine.append(&Event::StepStarted {
                        step: format!("s{t}-{i}"),
                        iteration: 0,
                        attempt: 1,
                        session: None,
                        model: None,
                        thinking: None,
                    })
                    .expect("append");
                    mine.snapshot_state().expect("snapshot");
                }
            });
        }
    });
    let steps = store.read_state().expect("state")["steps"]
        .as_object()
        .expect("steps")
        .len();
    assert_eq!(steps, threads * per_thread);
}

#[test]
fn every_event_line_carries_its_utc_time() {
    let (_home, store) = new_store("run-at");
    store
        .append(&Event::StepStarted {
            step: "go".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    let text = std::fs::read_to_string(store.root.join("events.jsonl")).unwrap();
    for line in text.lines() {
        let v: Value = serde_json::from_str(line).unwrap();
        let at = v["at"]
            .as_str()
            .unwrap_or_else(|| panic!("no at in {line}"));
        assert!(at.ends_with('Z'), "{at}");
        chrono::DateTime::parse_from_rfc3339(at).unwrap();
    }
    let timed = store.timed_events().unwrap();
    assert_eq!(timed.len(), 2);
    assert!(timed.iter().all(|(at, _)| at.is_some()));
}

#[test]
fn state_derives_launch_dir_times_and_tokens_from_the_events() {
    let (_home, store) = new_store("run-derive");
    let usage = |t: f64| json!({ "totalTokens": t });
    store
        .append(&Event::StepStarted {
            step: "go".into(),
            iteration: 1,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store
        .append(&Event::StepFinished {
            step: "go".into(),
            iteration: 1,
            exit: "failing".into(),
            cost_usd: 0.1,
            usage: usage(12448.0),
        })
        .unwrap();
    store
        .append(&Event::StepStarted {
            step: "go".into(),
            iteration: 2,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store
        .append(&Event::StepFinished {
            step: "go".into(),
            iteration: 2,
            exit: "done".into(),
            cost_usd: 0.1,
            usage: usage(100.0),
        })
        .unwrap();
    store.snapshot_state().unwrap();
    let s = store.read_state().unwrap();
    assert!(
        s["launch_dir"].as_str().is_some_and(|d| !d.is_empty()),
        "{s}"
    );
    assert_eq!(s["finished_at"], Value::Null, "running runs have no end");
    let go = &s["steps"]["go"];
    assert_eq!(go["tokens"], json!(12548));
    let started = chrono::DateTime::parse_from_rfc3339(go["started_at"].as_str().unwrap()).unwrap();
    let finished =
        chrono::DateTime::parse_from_rfc3339(go["finished_at"].as_str().unwrap()).unwrap();
    assert!(started <= finished);

    store
        .append(&Event::RunFinished {
            status: RunStatus::Succeeded,
            cost_usd: 0.2,
        })
        .unwrap();
    store.snapshot_state().unwrap();
    let s = store.read_state().unwrap();
    chrono::DateTime::parse_from_rfc3339(s["finished_at"].as_str().unwrap()).unwrap();
}

#[test]
fn a_line_without_a_time_has_none_and_its_step_no_start() {
    let (_home, store) = new_store("run-old");
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(store.root.join("events.jsonl"))
        .unwrap();
    writeln!(
        f,
        r#"{{"type":"step_started","step":"go","iteration":0,"attempt":1}}"#
    )
    .unwrap();
    drop(f);
    let timed = store.timed_events().unwrap();
    assert_eq!(timed.last().unwrap().0, None);
    store.snapshot_state().unwrap();
    let s = store.read_state().unwrap();
    assert_eq!(s["steps"]["go"]["started_at"], Value::Null);
    assert_eq!(s["steps"]["go"]["tokens"], Value::Null);
}

#[test]
fn run_paused_after_run_finished_clears_the_run_finished_at() {
    let (_home, store) = new_store("run-pause");
    store
        .append(&Event::StepStarted {
            step: "go".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store
        .append(&Event::StepFinished {
            step: "go".into(),
            iteration: 0,
            exit: "done".into(),
            cost_usd: 0.1,
            usage: json!({}),
        })
        .unwrap();
    store
        .append(&Event::RunFinished {
            status: RunStatus::Aborted,
            cost_usd: 0.1,
        })
        .unwrap();
    store
        .append(&Event::RunPaused {
            reason: RunStatus::WaitingHuman,
            stop: None,
        })
        .unwrap();
    store.snapshot_state().unwrap();
    let s = store.read_state().unwrap();
    assert_eq!(s["status"], "waiting_human");
    assert_eq!(s["finished_at"], Value::Null, "a paused run has no end");
    assert_eq!(
        s["steps"]["go"]["tokens"],
        Value::Null,
        "no step_finished carried usage.totalTokens"
    );
}

#[test]
fn step_times_are_the_first_start_and_last_finish_carrying_an_at() {
    let (_home, store) = new_store("run-times");
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(store.root.join("events.jsonl"))
        .unwrap();
    writeln!(f, r#"{{"type":"step_started","step":"go","iteration":1,"attempt":1,"at":"2026-01-01T00:00:00.100Z"}}"#).unwrap();
    writeln!(f, r#"{{"type":"step_finished","step":"go","iteration":1,"exit":"failing","cost_usd":0.1,"usage":{{}},"at":"2026-01-01T00:00:10.200Z"}}"#).unwrap();
    writeln!(f, r#"{{"type":"step_started","step":"go","iteration":2,"attempt":1,"at":"2026-01-01T00:00:20.300Z"}}"#).unwrap();
    writeln!(f, r#"{{"type":"step_finished","step":"go","iteration":2,"exit":"done","cost_usd":0.1,"usage":{{}},"at":"2026-01-01T00:00:30.400Z"}}"#).unwrap();
    drop(f);
    store.snapshot_state().unwrap();
    let s = store.read_state().unwrap();
    assert_eq!(
        s["steps"]["go"]["started_at"],
        json!("2026-01-01T00:00:00.100Z"),
        "the first step_started with an at"
    );
    assert_eq!(
        s["steps"]["go"]["finished_at"],
        json!("2026-01-01T00:00:30.400Z"),
        "the last step_finished"
    );
}

#[test]
fn a_step_started_after_run_finished_clears_the_run_finished_at() {
    let (_home, store) = new_store("run-restart");
    store
        .append(&Event::StepStarted {
            step: "go".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store
        .append(&Event::StepFinished {
            step: "go".into(),
            iteration: 0,
            exit: "done".into(),
            cost_usd: 0.1,
            usage: json!({}),
        })
        .unwrap();
    store
        .append(&Event::RunFinished {
            status: RunStatus::Aborted,
            cost_usd: 0.1,
        })
        .unwrap();
    store
        .append(&Event::StepStarted {
            step: "go".into(),
            iteration: 1,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store.snapshot_state().unwrap();
    let s = store.read_state().unwrap();
    assert_eq!(s["finished_at"], Value::Null, "the run is in flight again");
}

#[test]
fn a_step_invalidated_restarts_the_step_started_at() {
    let (_home, store) = new_store("run-invalidate");
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(store.root.join("events.jsonl"))
        .unwrap();
    writeln!(f, r#"{{"type":"step_started","step":"go","iteration":0,"attempt":1,"at":"2026-01-01T00:00:00.100Z"}}"#).unwrap();
    writeln!(f, r#"{{"type":"step_finished","step":"go","iteration":0,"exit":"done","cost_usd":0.1,"usage":{{}},"at":"2026-01-01T00:00:10.200Z"}}"#).unwrap();
    writeln!(
        f,
        r#"{{"type":"step_invalidated","step":"go","at":"2026-01-01T00:00:20.300Z"}}"#
    )
    .unwrap();
    writeln!(f, r#"{{"type":"step_started","step":"go","iteration":0,"attempt":1,"at":"2026-01-01T00:00:30.400Z"}}"#).unwrap();
    drop(f);
    store.snapshot_state().unwrap();
    let s = store.read_state().unwrap();
    assert_eq!(
        s["steps"]["go"]["started_at"],
        json!("2026-01-01T00:00:30.400Z"),
        "the first step_started since the step was invalidated"
    );
}

#[test]
fn a_question_segment_costs_count_for_the_step_and_the_run() {
    let (_tmp, store) = new_store("q-cost");
    for e in [
        Event::StepStarted {
            step: "go".into(),
            iteration: 0,
            attempt: 1,
            session: Some("s".into()),
            model: None,
            thinking: None,
        },
        Event::StepQuestion {
            step: "go".into(),
            iteration: 0,
            question: "?".into(),
            options: vec![],
            cost_usd: 0.25,
        },
        Event::StepAnswered {
            step: "go".into(),
            iteration: 0,
            answer: "a".into(),
        },
        Event::StepStarted {
            step: "go".into(),
            iteration: 0,
            attempt: 1,
            session: Some("s".into()),
            model: None,
            thinking: None,
        },
        Event::StepFinished {
            step: "go".into(),
            iteration: 0,
            exit: "done".into(),
            cost_usd: 0.5,
            usage: json!(null),
        },
    ] {
        store.append(&e).unwrap();
    }
    store.snapshot_state().unwrap();
    let state = store.read_state().unwrap();
    assert_eq!(state["steps"]["go"]["cost_usd"], json!(0.75));
    assert_eq!(state["cost_usd"], json!(0.75));
}

/// Spec Q8: asking is not an attempt — the relaunch after an answer
/// continues the same attempt.
#[test]
fn the_relaunch_after_an_answer_is_not_another_attempt() {
    let (_tmp, store) = new_store("q-attempts");
    let started = || Event::StepStarted {
        step: "go".into(),
        iteration: 0,
        attempt: 1,
        session: Some("s".into()),
        model: None,
        thinking: None,
    };
    for e in [
        started(),
        Event::StepQuestion {
            step: "go".into(),
            iteration: 0,
            question: "?".into(),
            options: vec![],
            cost_usd: 0.0,
        },
        Event::StepAnswered {
            step: "go".into(),
            iteration: 0,
            answer: "a".into(),
        },
        started(),
        Event::StepFinished {
            step: "go".into(),
            iteration: 0,
            exit: "done".into(),
            cost_usd: 0.0,
            usage: json!(null),
        },
    ] {
        store.append(&e).unwrap();
    }
    store.snapshot_state().unwrap();
    assert_eq!(
        store.read_state().unwrap()["steps"]["go"]["attempts"],
        json!(1)
    );
}

#[test]
fn a_line_whose_time_is_not_rfc_3339_has_none() {
    let (_home, store) = new_store("run-bad-at");
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(store.root.join("events.jsonl"))
        .unwrap();
    writeln!(
        f,
        r#"{{"type":"step_started","step":"go","iteration":0,"attempt":1,"at":"yesterday"}}"#
    )
    .unwrap();
    drop(f);
    let timed = store.timed_events().unwrap();
    assert_eq!(timed.len(), 2);
    assert_eq!(timed.last().unwrap().0, None);
}

#[test]
fn a_child_link_is_read_back_from_both_runs_and_shows_in_the_childs_state() {
    let (_home, store) = common::new_store("parent-1");
    assert_eq!(store.parent().unwrap(), None);
    assert_eq!(
        store.read_state().unwrap()["parent"],
        serde_json::Value::Null
    );

    store
        .append(&Event::ChildOf {
            run: "top-1".into(),
            step: "call".into(),
            iteration: 2,
        })
        .unwrap();
    store.snapshot_state().unwrap();
    assert_eq!(
        store.parent().unwrap(),
        Some(keel::run_store::ParentRef {
            run: "top-1".into(),
            step: "call".into(),
            iteration: 2
        })
    );
    assert_eq!(
        store.read_state().unwrap()["parent"],
        serde_json::json!({ "run": "top-1", "step": "call", "iteration": 2 })
    );
    assert!(store.sibling("other").root.ends_with("history/other"));
}

/// The last `child_of` wins, in `parent()` as in the derived state: a run
/// is created once, but the events stay append-only.
#[test]
fn parent_is_the_last_child_of_event() {
    let (_home, store) = common::new_store("parent-1b");
    for run in ["top-1", "top-2"] {
        store
            .append(&Event::ChildOf {
                run: run.into(),
                step: "call".into(),
                iteration: 2,
            })
            .unwrap();
    }
    store.snapshot_state().unwrap();
    assert_eq!(
        store.parent().unwrap().map(|p| p.run),
        Some("top-2".to_string())
    );
    assert_eq!(store.read_state().unwrap()["parent"]["run"], "top-2");
}

#[test]
fn child_run_is_per_iteration_and_forgotten_once_the_step_is_invalidated() {
    let (_home, store) = common::new_store("parent-2");
    let child = |iteration, run: &str| Event::StepChild {
        step: "call".into(),
        iteration,
        run: run.into(),
    };
    store.append(&child(1, "leaf-a")).unwrap();
    store.append(&child(2, "leaf-b")).unwrap();
    assert_eq!(
        store.child_run("call", 1).unwrap().as_deref(),
        Some("leaf-a")
    );
    assert_eq!(
        store.child_run("call", 2).unwrap().as_deref(),
        Some("leaf-b")
    );
    assert_eq!(store.child_run("call", 3).unwrap(), None);
    assert_eq!(store.child_run("other", 1).unwrap(), None);

    // Invalidating another step does not forget `call`'s children.
    store
        .append(&Event::StepInvalidated {
            step: "other".into(),
        })
        .unwrap();
    assert_eq!(
        store.child_run("call", 1).unwrap().as_deref(),
        Some("leaf-a")
    );
    store
        .append(&Event::StepInvalidated {
            step: "call".into(),
        })
        .unwrap();
    assert_eq!(store.child_run("call", 1).unwrap(), None);
    store.append(&child(1, "leaf-c")).unwrap();
    assert_eq!(
        store.child_run("call", 1).unwrap().as_deref(),
        Some("leaf-c")
    );
}

#[test]
fn open_children_are_the_ones_whose_step_has_not_finished() {
    let (_home, store) = common::new_store("parent-3");
    for (step, run) in [("a", "leaf-a"), ("b", "leaf-b"), ("c", "leaf-c")] {
        store
            .append(&Event::StepChild {
                step: step.into(),
                iteration: 0,
                run: run.into(),
            })
            .unwrap();
    }
    store
        .append(&Event::StepFinished {
            step: "a".into(),
            iteration: 0,
            exit: "done".into(),
            cost_usd: 0.0,
            usage: serde_json::Value::Null,
        })
        .unwrap();
    store
        .append(&Event::StepInvalidated { step: "c".into() })
        .unwrap();
    assert_eq!(
        store.open_children().unwrap(),
        vec![("b".to_string(), "leaf-b".to_string())]
    );
    store
        .snapshot_state()
        .expect("step_child does not break the snapshot");
}

/// `open_children` tracks each `(step, iteration)` on its own: a finish
/// of one iteration leaves the other iteration's child open.
#[test]
fn open_children_track_each_iteration_of_a_step_separately() {
    let (_home, store) = common::new_store("parent-5");
    for (step, iteration, run) in [("call", 1, "x"), ("call", 2, "y"), ("b", 0, "z")] {
        store
            .append(&Event::StepChild {
                step: step.into(),
                iteration,
                run: run.into(),
            })
            .unwrap();
    }
    store
        .append(&Event::StepFinished {
            step: "call".into(),
            iteration: 1,
            exit: "done".into(),
            cost_usd: 0.0,
            usage: serde_json::Value::Null,
        })
        .unwrap();
    assert_eq!(
        store.open_children().unwrap(),
        vec![
            ("call".to_string(), "y".to_string()),
            ("b".to_string(), "z".to_string())
        ]
    );
}
/// Two `step_child` events of one `(step, iteration)` without an
/// invalidation between them: the last one wins, in `child_run` and in
/// `open_children` alike.
#[test]
fn the_last_step_child_of_a_step_and_iteration_wins() {
    let (_home, store) = common::new_store("parent-6");
    let child = |run: &str| Event::StepChild {
        step: "call".into(),
        iteration: 1,
        run: run.into(),
    };
    store.append(&child("leaf-a")).unwrap();
    store.append(&child("leaf-a2")).unwrap();
    assert_eq!(
        store.child_run("call", 1).unwrap().as_deref(),
        Some("leaf-a2")
    );
    assert_eq!(
        store.open_children().unwrap(),
        vec![("call".to_string(), "leaf-a2".to_string())]
    );
}

#[test]
fn create_calling_copies_each_called_workflow_folder_under_workflows() {
    let home = TempDir::new();
    let top = common::minimal_workflow();
    let wf = common::leaf_workflow(home.as_ref());
    let lw = keel::loader::load_workflow_dir(&wf, Some("leaf")).unwrap();
    let store = RunStore::create_calling(
        home.as_ref(),
        "parent-4",
        "minimal",
        top.as_ref(),
        &std::collections::BTreeMap::from([("leaf".to_string(), lw)]),
        top.as_ref(),
        &minimal_inputs(),
    )
    .unwrap();
    assert!(store.root.join("workflows/leaf/workflow.yaml").is_file());
    assert!(store.root.join("workflows/leaf/nodes/out/run.sh").is_file());
    // The called workflows freeze before the run is recorded as started:
    // one event, the run_started one, is all a created run has.
    assert_eq!(
        std::fs::read_to_string(store.root.join("events.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

/// `open_children_status` reads where each open child stands from the
/// child's own `state.json`.
#[test]
fn open_children_status_reads_each_open_childs_status() {
    let (home, store) = common::new_store("parent-7");
    let wf = minimal_workflow();
    let child = RunStore::create(
        home.as_ref(),
        "leaf-a",
        "minimal",
        wf.as_ref(),
        wf.as_ref(),
        &minimal_inputs(),
    )
    .unwrap();
    child
        .append(&Event::RunPaused {
            reason: RunStatus::WaitingInput,
            stop: None,
        })
        .unwrap();
    child.snapshot_state().unwrap();
    store
        .append(&Event::StepChild {
            step: "a".into(),
            iteration: 0,
            run: "leaf-a".into(),
        })
        .unwrap();
    assert_eq!(
        store.open_children_status().unwrap(),
        vec![(
            "a".to_string(),
            "leaf-a".to_string(),
            Some(RunStatus::WaitingInput)
        )]
    );
}

#[test]
fn an_open_child_whose_folder_does_not_exist_has_no_status() {
    let (_home, store) = common::new_store("parent-8");
    store
        .append(&Event::StepChild {
            step: "b".into(),
            iteration: 0,
            run: "gone".into(),
        })
        .unwrap();
    assert_eq!(
        store.open_children_status().unwrap(),
        vec![("b".to_string(), "gone".to_string(), None)]
    );
}

/// `children` keeps what `open_children` drops: the child of a finished
/// step and the one a `step_invalidated` replaced.
#[test]
fn children_are_every_step_child_in_order_whatever_became_of_its_step() {
    let (_home, store) = common::new_store("parent-9");
    let child = |step: &str, run: &str| Event::StepChild {
        step: step.into(),
        iteration: 0,
        run: run.into(),
    };
    store.append(&child("a", "leaf-a")).unwrap();
    store.append(&child("b", "leaf-b")).unwrap();
    store.append(&child("c", "leaf-c")).unwrap();
    store
        .append(&Event::StepFinished {
            step: "a".into(),
            iteration: 0,
            exit: "done".into(),
            cost_usd: 0.0,
            usage: serde_json::Value::Null,
        })
        .unwrap();
    store
        .append(&Event::StepInvalidated { step: "c".into() })
        .unwrap();
    store.append(&child("c", "leaf-c2")).unwrap();
    let pair = |step: &str, run: &str| (step.to_string(), run.to_string());
    assert_eq!(
        store.children().unwrap(),
        vec![
            pair("a", "leaf-a"),
            pair("b", "leaf-b"),
            pair("c", "leaf-c"),
            pair("c", "leaf-c2")
        ]
    );
}
