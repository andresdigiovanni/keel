use common::{TempDir, copy_dir, fake_pi, fixture, fixture_src, session_of, write_script_node};
use keel::commands::Format;
use keel::commands::abort::{abort_run, cmd_abort};
use keel::commands::resume::resume_workflow;
use keel::commands::run::run_workflow;
use keel::loader::load_workflow_dir;
use keel::run_store::{Event, RunStatus, RunStore};

mod common;

/// The loopdemo fixture with its `count` node replaced by a text script
/// running `count_script`, mapping only exit 0 to `done`.
fn fixture_loopdemo(count_script: &str) -> (TempDir, std::path::PathBuf) {
    let (wf, dest) = fixture("loopdemo");
    write_script_node(&dest, "count", count_script, "exit_codes: { 0: done }\n");
    (wf, dest)
}

fn append_all(store: &RunStore, events: Vec<Event>) {
    for e in events {
        store.append(&e).unwrap();
    }
}

fn started(step: &str, iteration: u32, session: Option<&str>) -> Event {
    Event::StepStarted {
        step: step.into(),
        iteration,
        attempt: 1,
        session: session.map(str::to_string),
        model: None,
        thinking: None,
    }
}

fn finished(step: &str, iteration: u32, exit: &str) -> Event {
    Event::StepFinished {
        step: step.into(),
        iteration,
        exit: exit.into(),
        cost_usd: 0.0,
        usage: serde_json::json!(null),
    }
}

/// loopdemo with `t` finished; `a` started in session `a-sess`.
fn loopdemo_store_at_a(home: &std::path::Path, wf_dir: &std::path::Path, id: &str) -> RunStore {
    let store = RunStore::create(
        home,
        id,
        "loopdemo",
        wf_dir,
        wf_dir,
        &serde_json::json!({ "ticket": "KEEL-9" }),
    )
    .unwrap();
    append_all(
        &store,
        vec![
            started("t", 0, None),
            finished("t", 0, "done"),
            started("a", 0, Some("a-sess")),
        ],
    );
    std::fs::write(store.steps_dir("t", 0).join("output.json"), "{\"n\":1}").unwrap();
    store
}

/// loopdemo with `t` and `a` finished, ready for the `build` loop.
fn loopdemo_store_past_a(home: &std::path::Path, wf_dir: &std::path::Path, id: &str) -> RunStore {
    let store = loopdemo_store_at_a(home, wf_dir, id);
    append_all(&store, vec![finished("a", 0, "done")]);
    std::fs::write(
        store.steps_dir("a", 0).join("output.json"),
        "{\"word\":\"hi\"}",
    )
    .unwrap();
    store
}

/// A run of three script steps `a` → `b` → `c` under `limits.cost_usd:
/// 0.5`, whose `a` finished having spent 1.0: the cost limit has stopped it.
fn store_over_its_cost_limit(home: &std::path::Path, id: &str) -> TempDir {
    let tmp = TempDir::new();
    let wf_dir = tmp.as_ref().join("costs");
    std::fs::create_dir_all(&wf_dir).unwrap();
    std::fs::write(
        wf_dir.join("workflow.yaml"),
        "limits: { cost_usd: 0.5 }\nsteps:\n  - id: a\n    uses: step\n  - id: b\n    uses: step\n    needs: [a]\n  - id: c\n    uses: step\n    needs: [b]\n",
    )
    .unwrap();
    write_script_node(&wf_dir, "step", "true", "");
    let store =
        RunStore::create(home, id, "costs", &wf_dir, &wf_dir, &serde_json::json!({})).unwrap();
    append_all(
        &store,
        vec![
            started("a", 0, None),
            Event::StepFinished {
                step: "a".into(),
                iteration: 0,
                exit: "done".into(),
                cost_usd: 1.0,
                usage: serde_json::json!(null),
            },
        ],
    );
    store.snapshot_state().unwrap();
    tmp
}

#[test]
fn resume_with_a_higher_cost_limit_runs_the_steps_the_limit_kept_from_starting() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");

    let _wf = store_over_its_cost_limit(&home, "cost-raised");
    let resumed =
        resume_workflow(&home, "cost-raised", None, Some(5.0), None, Format::Text).unwrap();
    assert_eq!(
        resumed.status,
        RunStatus::Succeeded,
        "--cost-limit 5 lets b and c run"
    );

    let _wf = store_over_its_cost_limit(&home, "cost-kept");
    let resumed = resume_workflow(&home, "cost-kept", None, None, None, Format::Text).unwrap();
    assert_eq!(
        resumed.status,
        RunStatus::WaitingHuman,
        "without --cost-limit the run stays over its own limit and parks"
    );
}

#[test]
fn resume_after_kill_continues_the_session() {
    // Spec criterion 3: a killed keel leaves the step's StepStarted
    // without StepFinished. Resume relaunches that step in the pi session
    // its StepStarted recorded.
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let (_wf, wf_dir) = fixture_loopdemo("true");
    let store = loopdemo_store_at_a(&home, &wf_dir, "kill-1");
    store.snapshot_state().unwrap();
    drop(store);

    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let resumed = resume_workflow(&home, "kill-1", None, None, Some(&pi), Format::Text).unwrap();
    assert_eq!(resumed.status, RunStatus::Succeeded, "resume completes");
    assert_eq!(resumed.code, 0);

    let log = std::fs::read_to_string(tmp.as_ref().join("bin/pi.log")).unwrap();
    let say: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("Say something"))
        .collect();
    assert_eq!(say.len(), 1, "the interrupted step a re-ran once");
    assert_eq!(
        session_of(say[0]),
        "a-sess",
        "a's relaunch continued the interrupted session"
    );
}

#[test]
fn resume_continues_the_session_of_a_loop_step_interrupted_mid_iteration() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let (_wf, wf_dir) = fixture_loopdemo("true");
    std::fs::write(wf_dir.join("marker"), "").unwrap();
    let store = loopdemo_store_past_a(&home, &wf_dir, "kill-loop");
    append_all(&store, vec![started("i", 1, Some("iter1-sess"))]);
    store.snapshot_state().unwrap();
    drop(store);

    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let resumed = resume_workflow(&home, "kill-loop", None, None, Some(&pi), Format::Text).unwrap();
    assert_eq!(resumed.status, RunStatus::Succeeded);

    let log = std::fs::read_to_string(tmp.as_ref().join("bin/pi.log")).unwrap();
    let first_iter = log.lines().find(|l| l.contains("Iterate")).unwrap();
    assert_eq!(
        session_of(first_iter),
        "iter1-sess",
        "the interrupted iteration continues its own session"
    );
}

#[test]
fn session_continue_survives_a_restart_between_iterations() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let (_wf, wf_dir) = fixture_loopdemo("true");
    std::fs::write(wf_dir.join("marker"), "").unwrap();
    let store = loopdemo_store_past_a(&home, &wf_dir, "kill-between");
    // Iteration 1 finished (v asked for another lap); keel died before 2.
    append_all(
        &store,
        vec![
            started("i", 1, Some("iter1-sess")),
            finished("i", 1, "done"),
            started("v", 1, None),
            finished("v", 1, "retry"),
        ],
    );
    store.snapshot_state().unwrap();
    drop(store);

    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let resumed =
        resume_workflow(&home, "kill-between", None, None, Some(&pi), Format::Text).unwrap();
    assert_eq!(resumed.status, RunStatus::Succeeded);

    let log = std::fs::read_to_string(tmp.as_ref().join("bin/pi.log")).unwrap();
    let second_iter = log.lines().find(|l| l.contains("Iterate")).unwrap();
    assert_eq!(
        session_of(second_iter),
        "iter1-sess",
        "iteration 2 continues iteration 1's session across the restart"
    );
}

#[test]
fn resume_continues_each_foreach_item_its_own_session() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let wf = tmp.as_ref().join("wf");
    std::fs::create_dir_all(&wf).unwrap();
    std::fs::write(
        wf.join("workflow.yaml"),
        "defaults:\n  model: anthropic/claude-haiku-4-5\nsteps:\n  - id: each\n    foreach:\n      items: \"['a', 'b']\"\n      steps:\n        - id: work\n          uses: work\n          with: { item: \"{{ foreach.item }}\" }\n",
    )
    .unwrap();
    common::write_node(
        &wf,
        "work",
        "---\ntype: agent\ninputs:\n  item: { type: string }\n---\nWork on item {{ inputs.item }}.\n",
    );
    let store =
        RunStore::create(&home, "kill-each", "wf", &wf, &wf, &serde_json::json!({})).unwrap();
    // Both items were running when keel died.
    append_all(
        &store,
        vec![
            started("work", 1, Some("sess-a")),
            started("work", 2, Some("sess-b")),
        ],
    );
    store.snapshot_state().unwrap();
    drop(store);

    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let resumed = resume_workflow(&home, "kill-each", None, None, Some(&pi), Format::Text).unwrap();
    assert_eq!(resumed.status, RunStatus::Succeeded);

    let log = std::fs::read_to_string(tmp.as_ref().join("bin/pi.log")).unwrap();
    for (item, session) in [("a", "sess-a"), ("b", "sess-b")] {
        let line = log
            .lines()
            .find(|l| l.contains(&format!("Work on item {item}.")))
            .unwrap();
        assert_eq!(
            session_of(line),
            session,
            "item {item} continues its own session"
        );
    }
}

/// Run loopdemo to the end, then `resume --from <from>`: the first logged
/// invocation containing `marker` after the resume must not run in any
/// session that invocations containing `marker` used before it.
fn assert_from_reruns_in_a_new_session(from: &str, marker: &str) {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let (_wf, wf_dir) = fixture_loopdemo("true");
    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let first = run_workflow(
        &lw,
        &wf_dir,
        &home,
        vec![("ticket".into(), "KEEL-9".into())],
        Some(&pi),
        Format::Text,
    )
    .unwrap();
    assert_eq!(first.status, RunStatus::Succeeded);
    let log_path = tmp.as_ref().join("bin/pi.log");
    let before = std::fs::read_to_string(&log_path).unwrap();
    let old: Vec<&str> = before
        .lines()
        .filter(|l| l.contains(marker))
        .map(session_of)
        .collect();
    assert!(!old.is_empty());

    let resumed = resume_workflow(
        &home,
        &first.run_id,
        Some(from),
        None,
        Some(&pi),
        Format::Text,
    )
    .unwrap();
    assert_eq!(resumed.status, RunStatus::Succeeded);
    let after = std::fs::read_to_string(&log_path).unwrap();
    let rerun = after[before.len()..]
        .lines()
        .find(|l| l.contains(marker))
        .expect("the step re-ran");
    assert!(
        !old.contains(&session_of(rerun)),
        "the re-run starts a new session, not one of {old:?}: {rerun}"
    );
}

#[test]
fn resume_from_a_loop_reruns_its_agents_in_new_sessions() {
    assert_from_reruns_in_a_new_session("build", "Iterate");
}

#[test]
fn resume_from_the_first_agent_step_reruns_it_in_a_new_session() {
    assert_from_reruns_in_a_new_session("a", "Say something");
}

#[test]
fn resume_runs_in_the_launch_directory_not_the_current_one() {
    // A run is resumed from wherever the user is; its steps still run in
    // the directory the run was launched from (recorded at creation).
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let (_wf, wf_dir) = fixture_loopdemo("true");
    let launch = TempDir::new();
    let store = RunStore::create(
        &home,
        "launch-1",
        "loopdemo",
        &wf_dir,
        launch.as_ref(),
        &serde_json::json!({ "ticket": "KEEL-9" }),
    )
    .unwrap();
    drop(store);

    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let resumed = resume_workflow(&home, "launch-1", None, None, Some(&pi), Format::Text).unwrap();
    assert_eq!(resumed.status, RunStatus::Succeeded);
    // The marker step touches $KEEL_WORKDIR/marker.
    assert!(
        launch.as_ref().join("marker").is_file(),
        "resumed steps ran in the launch directory"
    );
}

#[test]
fn resume_renders_the_workdir_from_the_recorded_producer_output() {
    // `--from build` re-runs the loop only; setup keeps its recorded output,
    // so the body still runs in the directory setup returned.
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let wf_dir = tmp.as_ref().join("workdir");
    copy_dir(&fixture_src("workdir"), &wf_dir);
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let launch = launch.canonicalize().unwrap();
    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let first = run_workflow(&lw, &launch, &home, vec![], Some(&pi), Format::Text).unwrap();
    assert_eq!(first.status, RunStatus::Succeeded);
    let marker = launch.join("inner").join("marker");
    std::fs::remove_file(&marker).unwrap();

    let resumed = resume_workflow(
        &home,
        &first.run_id,
        Some("build"),
        None,
        Some(&pi),
        Format::Text,
    )
    .unwrap();
    assert_eq!(resumed.status, RunStatus::Succeeded);
    assert!(
        marker.is_file(),
        "the re-run body ran in the recorded workdir"
    );
    assert!(!launch.join("marker").exists());
}

#[test]
fn resume_after_the_launch_directory_is_gone_is_refused_untouched() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    // count exits 1 (unmapped → failed, unhandled): the run parks.
    let (_wf, wf_dir) = fixture_loopdemo("exit 1");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let first = run_workflow(
        &lw,
        &launch,
        &home,
        vec![("ticket".into(), "KEEL-9".into())],
        Some(&pi),
        Format::Text,
    )
    .unwrap();
    assert_eq!(first.status, RunStatus::WaitingHuman);
    std::fs::remove_dir_all(&launch).unwrap();

    let root = home.join("history").join(&first.run_id);
    let events_before = std::fs::read(root.join("events.jsonl")).unwrap();
    let state_before = std::fs::read(root.join("state.json")).unwrap();
    let err = resume_workflow(
        &home,
        &first.run_id,
        Some("t"),
        None,
        Some(&pi),
        Format::Text,
    )
    .expect_err("a missing launch directory must refuse the resume");
    let msg = format!("{err:#}");
    assert!(
        msg.contains(&launch.display().to_string()) && msg.contains("no longer exists"),
        "got: {msg}"
    );
    assert_eq!(
        std::fs::read(root.join("events.jsonl")).unwrap(),
        events_before,
        "events untouched"
    );
    assert_eq!(
        std::fs::read(root.join("state.json")).unwrap(),
        state_before,
        "state untouched"
    );
}

#[test]
fn resume_from_invalidates_step_and_dependents() {
    let (_wf, wf_dir) = fixture_loopdemo("true");
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let first = run_workflow(
        &lw,
        wf_dir.as_path(),
        &home,
        vec![("ticket".into(), "KEEL-9".into())],
        Some(&pi),
        Format::Text,
    )
    .unwrap();
    assert_eq!(first.status, RunStatus::Succeeded);

    // Everything depends on t (directly or transitively): --from t reruns it
    // all; the say body prompt appears a second time in a FRESH pi log.
    let pi2 = fake_pi(&tmp.as_ref().join("bin2"), false);
    let resumed = resume_workflow(
        &home,
        &first.run_id,
        Some("t"),
        None,
        Some(&pi2),
        Format::Text,
    )
    .unwrap();
    assert_eq!(resumed.status, RunStatus::Succeeded);

    let log = std::fs::read_to_string(tmp.as_ref().join("bin2/pi.log")).unwrap();
    let say = log.lines().filter(|l| l.contains("Say something")).count();
    assert_eq!(say, 1, "say re-ran once after invalidation");

    let store = RunStore::open(&home, &first.run_id).unwrap();
    let events = store.events().unwrap();
    let invalidated: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, Event::StepInvalidated { .. }))
        .collect();
    assert!(
        invalidated.len() >= 4,
        "t plus dependents invalidated: {invalidated:?}"
    );
}

#[test]
fn resume_from_loop_reruns_the_body() {
    // Spec criterion 4c: `keel resume --from <loop>` re-runs the loop. The
    // loop step and its body steps are invalidated, so the loop starts at
    // iteration 1 again.
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let (_wf, wf_dir) = fixture_loopdemo("true");
    let pi = fake_pi(&tmp.as_ref().join("bin1"), false);
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let first = run_workflow(
        &lw,
        wf_dir.as_path(),
        &home,
        vec![("ticket".into(), "KEEL-9".into())],
        Some(&pi),
        Format::Text,
    )
    .unwrap();
    assert_eq!(first.status, RunStatus::Succeeded);

    let store = RunStore::open(&home, &first.run_id).unwrap();
    let v_runs_before = store
        .events()
        .unwrap()
        .into_iter()
        .filter(|e| matches!(e, Event::StepFinished { step, .. } if step == "v"))
        .count();
    assert!(v_runs_before >= 1);
    // Remove the marker so the verify gate fails once again (fresh loop).
    let workdir = wf_dir.canonicalize().unwrap();
    std::fs::remove_file(workdir.join("marker")).ok();
    drop(store);

    let pi2 = fake_pi(&tmp.as_ref().join("bin2"), false);
    let resumed = resume_workflow(
        &home,
        &first.run_id,
        Some("build"),
        None,
        Some(&pi2),
        Format::Text,
    )
    .unwrap();
    assert_eq!(resumed.status, RunStatus::Succeeded, "loop rerun completes");

    let store = RunStore::open(&home, &first.run_id).unwrap();
    let v_starts = store
        .events()
        .unwrap()
        .into_iter()
        .filter(|e| matches!(e, Event::StepStarted { step, .. } if step == "v"))
        .count();
    assert!(
        v_starts > v_runs_before,
        "verify re-ran in the re-run loop: {v_starts} vs {v_runs_before}"
    );
    // The iter agent re-ran inside the loop (its body prompt appears in the
    // new pi log).
    let log = std::fs::read_to_string(tmp.as_ref().join("bin2/pi.log")).unwrap();
    assert!(
        log.lines().any(|l| l.contains("Iterate once more")),
        "loop body agent re-ran"
    );
}

#[test]
fn abort_kills_live_process_and_marks_aborted() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let store = RunStore::create(
        &home,
        "abort-1",
        "wf",
        &fixture_src("loopdemo"),
        &fixture_src("loopdemo"),
        &serde_json::json!({}),
    )
    .unwrap();

    // A live process this test owns, recorded as the run's child.
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let pid = child.id();
    store
        .append(&Event::ProcStarted {
            step: "x".into(),
            pid,
            started: keel::child::process_identity(pid),
        })
        .unwrap();

    // SAFETY: the only env-mutating test in this binary.
    unsafe {
        std::env::set_var("KEEL_HOME", &home);
    }
    let code = cmd_abort("abort-1").unwrap();
    unsafe {
        std::env::remove_var("KEEL_HOME");
    }
    assert_eq!(code, 0);

    // The child died (wait reaps it; a signal exit is still an exit).
    let _ = child.wait();
    let events = store.events().unwrap();
    assert!(events.iter().any(|e| matches!(
        e,
        Event::RunFinished {
            status: RunStatus::Aborted,
            ..
        }
    )));
}

#[test]
fn abort_returns_the_number_of_processes_it_killed() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let store = RunStore::create(
        &home,
        "abort-2",
        "wf",
        &fixture_src("loopdemo"),
        &fixture_src("loopdemo"),
        &serde_json::json!({}),
    )
    .unwrap();
    // A live process whose parent is gone: once killed it is reaped at
    // once, so it is no longer there when the abort stops waiting for it.
    let out = std::process::Command::new("sh")
        .args(["-c", "sleep 60 >/dev/null 2>&1 & echo $!"])
        .output()
        .unwrap();
    let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
    store
        .append(&Event::ProcStarted {
            step: "x".into(),
            pid,
            started: keel::child::process_identity(pid),
        })
        .unwrap();

    assert_eq!(abort_run(&home, "abort-2").unwrap(), 1);
}

#[test]
fn abort_kills_the_processes_a_step_process_started() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let store = RunStore::create(
        &home,
        "abort-3",
        "wf",
        &fixture_src("loopdemo"),
        &fixture_src("loopdemo"),
        &serde_json::json!({}),
    )
    .unwrap();
    // A step process with a subshell below it, and a sleep below that.
    let deep_file = tmp.as_ref().join("deep.pid");
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!(
            "(sleep 60 & echo $! > '{}'; wait) & sleep 60",
            deep_file.display()
        ))
        .spawn()
        .unwrap();
    // The file exists before echo writes into it: wait for a whole pid.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let deep = loop {
        let text = std::fs::read_to_string(&deep_file).unwrap_or_default();
        if text.trim().parse::<u32>().is_ok() {
            break text;
        }
        assert!(std::time::Instant::now() < deadline, "no grandchild pid");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    store
        .append(&Event::ProcStarted {
            step: "x".into(),
            pid: child.id(),
            started: keel::child::process_identity(child.id()),
        })
        .unwrap();
    // Reaped as soon as it dies, so the abort does not wait on a zombie.
    let reaper = std::thread::spawn(move || child.wait());

    assert_eq!(abort_run(&home, "abort-3").unwrap(), 1);
    let _ = reaper.join();

    // Re-parented once its parent died, the sleep is reaped by init as soon
    // as it is killed.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut alive = true;
    while alive && std::time::Instant::now() < deadline {
        alive = std::process::Command::new("kill")
            .args(["-0", deep.trim()])
            .output()
            .is_ok_and(|o| o.status.success());
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        !alive,
        "the step's grandchild {} outlived the abort",
        deep.trim()
    );
}

#[test]
fn runs_lists_runs_with_status() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    for (id, status) in [
        ("r-succ", RunStatus::Succeeded),
        ("r-wait", RunStatus::WaitingHuman),
    ] {
        let store = RunStore::create(
            &home,
            id,
            "wf",
            &fixture_src("loopdemo"),
            &fixture_src("loopdemo"),
            &serde_json::json!({}),
        )
        .unwrap();
        store
            .append(&Event::RunFinished {
                status,
                cost_usd: 0.5,
            })
            .unwrap();
        store.snapshot_state().unwrap();
    }
    let runs = RunStore::list(&home).unwrap();
    assert_eq!(runs.len(), 2);
    let ids: Vec<&str> = runs.iter().map(|r| r.id.as_str()).collect();
    assert!(ids.contains(&"r-succ") && ids.contains(&"r-wait"));
}

#[test]
fn runs_show_prints_steps_and_paths() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let (_wf, wf_dir) = fixture_loopdemo("true");
    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let result = run_workflow(
        &lw,
        wf_dir.as_path(),
        &home,
        vec![("ticket".into(), "KEEL-9".into())],
        Some(&pi),
        Format::Text,
    )
    .unwrap();
    assert_eq!(result.status, RunStatus::Succeeded);

    // runs show prints the state the store derives; assert the underlying
    // state plus the artifacts path the command reports.
    let store = RunStore::open(&home, &result.run_id).unwrap();
    let state = store.read_state().unwrap();
    assert_eq!(state["steps"]["a"]["exit"], serde_json::json!("done"));
    assert!(store.artifacts().exists());
}

#[test]
fn resume_refuses_a_run_whose_workflow_copy_uses_the_old_node_layout() {
    // A run frozen before nodes became folders: its copy holds flat
    // `nodes/<name>.md` files, which load as no nodes at all.
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let (_wf, wf_dir) = fixture_loopdemo("true");
    let store = RunStore::create(
        &home,
        "old-1",
        "loopdemo",
        &wf_dir,
        &wf_dir,
        &serde_json::json!({ "ticket": "KEEL-9" }),
    )
    .unwrap();
    let nodes = store.root.join("workflow/nodes");
    for entry in std::fs::read_dir(&nodes).unwrap() {
        let dir = entry.unwrap().path();
        let name = dir.file_name().unwrap().to_string_lossy().to_string();
        std::fs::rename(dir.join("NODE.md"), nodes.join(format!("{name}.md"))).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
    let events_before = store.events().unwrap().len();
    let state_before = std::fs::read(store.root.join("state.json")).unwrap();
    drop(store);

    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    for from in [None, Some("t")] {
        let err = resume_workflow(&home, "old-1", from, None, Some(&pi), Format::Text)
            .expect_err("an old-layout copy must be refused");
        assert!(
            format!("{err:#}").contains("validation issue"),
            "from {from:?}: {err:#}"
        );
        let store = RunStore::open(&home, "old-1").unwrap();
        assert_eq!(
            store.events().unwrap().len(),
            events_before,
            "from {from:?}: nothing appended to the run"
        );
        assert_eq!(
            std::fs::read(store.root.join("state.json")).unwrap(),
            state_before,
            "from {from:?}: state untouched"
        );
    }
    assert!(!tmp.as_ref().join("bin/pi.log").exists(), "no step ran");
}

#[test]
fn resume_from_a_foreach_reruns_every_item() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = tmp.as_ref().join("wf");
    std::fs::create_dir_all(&wf).unwrap();
    std::fs::write(
        wf.join("workflow.yaml"),
        "steps:\n  - id: each\n    foreach:\n      items: \"['a', 'b']\"\n      steps:\n        - id: mark\n          uses: mark\n          with: { name: \"{{ foreach.item }}\" }\n",
    )
    .unwrap();
    write_script_node(
        &wf,
        "mark",
        "echo x >> \"$KEEL_INPUT_NAME\"",
        "inputs: { name: { type: string } }\n",
    );
    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let lw = load_workflow_dir(&wf, None).unwrap();
    let first = run_workflow(&lw, &launch, &home, vec![], Some(&pi), Format::Text).unwrap();
    assert_eq!(first.status, RunStatus::Succeeded);

    let resumed = resume_workflow(
        &home,
        &first.run_id,
        Some("each"),
        None,
        Some(&pi),
        Format::Text,
    )
    .unwrap();
    assert_eq!(resumed.status, RunStatus::Succeeded);
    for item in ["a", "b"] {
        let lines = std::fs::read_to_string(launch.join(item))
            .unwrap()
            .lines()
            .count();
        assert_eq!(lines, 2, "item {item} ran once per advance");
    }
}
