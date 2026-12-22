use common::{TempDir, write_node, write_script_node};
use keel::exec_pi::Question;
use keel::loader::{LoadedWorkflow, load_workflow_dir};
use keel::model::{NodeDef, StepDef};
use keel::planner::{
    AdvanceOutcome, Budget, PauseReason, Pending, StepResult, StepRunner, advance,
};
use keel::run_store::{Event, RunStatus, RunStore};
use keel::template::RunCtx;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

mod common;

/// Programmable runner: results per step id, records every call, tracks
/// max simultaneous calls and per-step sessions seen.
struct FakeRunner {
    /// step id -> results to return on each call (consumed in order).
    results: Mutex<BTreeMap<String, Vec<StepResult>>>,
    /// answers `ask` hands out, in order; empty means "park the question".
    answers: Mutex<Vec<String>>,
    /// how many times `ask` was called.
    asked: AtomicUsize,
    /// milliseconds each `ask` takes: the person reading and typing.
    ask_delay_ms: u64,
    /// default result for steps without a program.
    default: StepResult,
    calls: Mutex<Vec<Call>>,
    /// every `run_workflow` call: (step id, the call).
    workflow_calls: Mutex<Vec<(String, keel::planner::WorkflowCall)>>,
    inflight: AtomicUsize,
    max_inflight: AtomicUsize,
    /// steps whose calls "hold the writer lock" (agent with edit/write).
    writers: Vec<String>,
    max_writer_overlap: AtomicUsize,
    writer_inflight: AtomicUsize,
    /// milliseconds each call sleeps.
    delay_ms: u64,
    /// step id -> milliseconds its calls sleep instead of `delay_ms`.
    step_delay_ms: BTreeMap<String, u64>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
struct Call {
    step: String,
    inputs: Value,
    prompt: Option<String>,
    session: Option<String>,
    workdir: PathBuf,
}

impl FakeRunner {
    fn ok(output: Value) -> StepResult {
        StepResult {
            exit: "done".into(),
            output: Some(output),
            cost_usd: 0.0,
            usage: Value::Null,
            attempts: 1,
            pending: None,
        }
    }

    fn new(default: StepResult) -> Self {
        Self {
            results: Mutex::new(BTreeMap::new()),
            answers: Mutex::new(Vec::new()),
            asked: AtomicUsize::new(0),
            ask_delay_ms: 0,
            default,
            calls: Mutex::new(Vec::new()),
            workflow_calls: Mutex::new(Vec::new()),
            inflight: AtomicUsize::new(0),
            max_inflight: AtomicUsize::new(0),
            writers: Vec::new(),
            max_writer_overlap: AtomicUsize::new(0),
            writer_inflight: AtomicUsize::new(0),
            delay_ms: 30,
            step_delay_ms: BTreeMap::new(),
        }
    }

    fn program(&mut self, step: &str, results: Vec<StepResult>) {
        self.results
            .lock()
            .unwrap()
            .insert(step.to_string(), results);
    }

    fn calls_for(&self, step: &str) -> Vec<Call> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.step == step)
            .cloned()
            .collect()
    }

    fn assert_never_ran(&self, step: &str) {
        assert!(
            self.calls_for(step).is_empty(),
            "step {step} should not have run, calls: {:?}",
            self.calls_for(step)
        );
    }
}

impl StepRunner for FakeRunner {
    fn run(
        &self,
        step: &StepDef,
        _node: &NodeDef,
        _resolved: &keel::model::Resolved,
        inputs: Value,
        prompt: Option<String>,
        session: Option<String>,
        _step_dir: PathBuf,
        workdir: PathBuf,
    ) -> anyhow::Result<StepResult> {
        let n = self.inflight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_inflight.fetch_max(n, Ordering::SeqCst);
        let writer = self.writers.contains(&step.id);
        if writer {
            let w = self.writer_inflight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_writer_overlap.fetch_max(w, Ordering::SeqCst);
        }
        let delay = self
            .step_delay_ms
            .get(&step.id)
            .copied()
            .unwrap_or(self.delay_ms);
        std::thread::sleep(std::time::Duration::from_millis(delay));

        let result = {
            let mut programs = self.results.lock().unwrap();
            programs
                .get_mut(&step.id)
                .and_then(|v| {
                    if v.is_empty() {
                        None
                    } else {
                        Some(v.remove(0))
                    }
                })
                .unwrap_or_else(|| self.default.clone())
        };
        self.calls.lock().unwrap().push(Call {
            step: step.id.clone(),
            inputs,
            prompt,
            session,
            workdir,
        });

        if writer {
            self.writer_inflight.fetch_sub(1, Ordering::SeqCst);
        }
        self.inflight.fetch_sub(1, Ordering::SeqCst);
        Ok(result)
    }

    fn ask(&self, _step: &str, _question: &Question) -> anyhow::Result<Option<String>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(self.ask_delay_ms));
        let mut answers = self.answers.lock().unwrap();
        Ok(if answers.is_empty() {
            None
        } else {
            Some(answers.remove(0))
        })
    }

    fn run_workflow(
        &self,
        step: &StepDef,
        call: keel::planner::WorkflowCall,
    ) -> anyhow::Result<StepResult> {
        self.workflow_calls
            .lock()
            .unwrap()
            .push((step.id.clone(), call));
        let mut programs = self.results.lock().unwrap();
        Ok(programs
            .get_mut(&step.id)
            .and_then(|v| {
                if v.is_empty() {
                    None
                } else {
                    Some(v.remove(0))
                }
            })
            .unwrap_or_else(|| self.default.clone()))
    }
}

/// A workflow step whose child run is parked.
fn parked_child(human: bool) -> StepResult {
    StepResult {
        exit: String::new(),
        output: None,
        cost_usd: 0.0,
        usage: Value::Null,
        attempts: 1,
        pending: Some(Pending::Child { human }),
    }
}

const CALL_THEN_ROUTE: &str = "steps:\n  - id: call\n    workflow: leaf\n    with: { n: \"x\" }\n  - id: on_changes\n    uses: script\n    needs: [call]\n    when: steps.call.exit == 'changes'\n  - id: on_done\n    uses: script\n    needs: [call]\n";

/// A step that ended asking `question`, having spent `cost`.
fn asks(question: &str, cost: f64) -> StepResult {
    StepResult {
        exit: String::new(),
        output: None,
        cost_usd: cost,
        usage: Value::Null,
        attempts: 1,
        pending: Some(Pending::Question(Question {
            question: question.into(),
            options: vec![],
        })),
    }
}

/// A step that finished `done` having spent `cost`.
fn priced(cost: f64) -> StepResult {
    StepResult {
        cost_usd: cost,
        ..FakeRunner::ok(json!({}))
    }
}

/// A minimal workflow fixture built from YAML, in a TempDir.
struct Wf {
    _dir: TempDir,
    lw: LoadedWorkflow,
    store_home: TempDir,
}

fn build_wf(workflow_yaml: &str) -> Wf {
    let dir = TempDir::new();
    let wf_dir = dir.as_ref().join("wf");
    std::fs::create_dir_all(wf_dir.join("nodes")).unwrap();
    // Agent nodes take their model from the workflow defaults.
    std::fs::write(
        wf_dir.join("workflow.yaml"),
        format!("defaults:\n  model: test/model\n{workflow_yaml}"),
    )
    .unwrap();
    // A default agent node every `uses` can point at; tests may add more.
    write_node(
        &wf_dir,
        "agent",
        "---\ntype: agent\ninputs: {}\nexits: [done, needs_decision]\noutput_schema: { type: object }\n---\nDo the work.",
    );
    write_node(
        &wf_dir,
        "tooler",
        "---\ntype: agent\ninputs: {}\ntools: [read, edit]\nexits: [done]\noutput_schema: { type: object }\n---\nEdit.",
    );
    write_node(
        &wf_dir,
        "approver",
        "---\ntype: approval\ninputs: {}\n---\nApprove?",
    );
    write_script_node(&wf_dir, "script", "true", "");
    let lw = load_workflow_dir(&wf_dir, None).expect("load workflow");
    Wf {
        _dir: dir,
        lw,
        store_home: TempDir::new(),
    }
}

fn run_ctx(store: &RunStore) -> RunCtx {
    RunCtx {
        id: store.root.file_name().unwrap().to_string_lossy().into(),
        artifacts: store.artifacts(),
        workdir: store.artifacts(), // any path works for the fake runner
    }
}

fn store_for(wf: &Wf, id: &str) -> RunStore {
    let inputs = json!({});
    RunStore::create(
        wf.store_home.as_ref(),
        id,
        "wf",
        wf.lw.base_dir.as_path(),
        wf.lw.base_dir.as_path(),
        &inputs,
    )
    .expect("create store")
}

fn advance_with(
    wf: &Wf,
    store: &RunStore,
    runner: &dyn StepRunner,
    budget: &Budget,
) -> AdvanceOutcome {
    advance(&wf.lw, store, runner, &run_ctx(store), budget).expect("advance")
}

const DEFAULT_BUDGET: Budget = Budget {
    cost_usd: None,
    concurrency: 4,
};

#[test]
fn chain_runs_to_succeeded() {
    let wf = build_wf(
        "steps:\n  - id: a\n    uses: script\n  - id: b\n    uses: script\n    needs: [a]\n  - id: c\n    uses: script\n    needs: [b]\n",
    );
    let store = store_for(&wf, "t1");
    let runner = FakeRunner::new(FakeRunner::ok(json!({"n": 1})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert!(out.paused.is_none());
    let state = store.read_state().unwrap();
    for id in ["a", "b", "c"] {
        assert_eq!(state["steps"][id]["exit"], json!("done"), "step {id}");
    }
    let finished: Vec<_> = store
        .events()
        .unwrap()
        .into_iter()
        .filter(|e| matches!(e, Event::StepFinished { .. }))
        .collect();
    assert_eq!(finished.len(), 3);
}

#[test]
fn when_false_skips_and_propagates() {
    let wf = build_wf(
        "steps:\n  - id: a\n    uses: script\n  - id: b\n    uses: script\n    needs: [a]\n    when: steps.a.exit == 'never'\n  - id: c\n    uses: script\n    needs: [b]\n",
    );
    let store = store_for(&wf, "t2");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let state = store.read_state().unwrap();
    assert_eq!(state["steps"]["b"]["exit"], json!("skipped"));
    // c's default condition (all needs done) fails because b was skipped.
    assert_eq!(state["steps"]["c"]["exit"], json!("skipped"));
    runner.assert_never_ran("b");
    runner.assert_never_ran("c");
}

#[test]
fn parallel_runs_up_to_concurrency() {
    let wf = build_wf("steps:\n  - id: a\n    uses: script\n  - id: b\n    uses: script\n");
    // concurrency 4: both in flight at once.
    let store = store_for(&wf, "t3a");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(
        &wf,
        &store,
        &runner,
        &Budget {
            cost_usd: None,
            concurrency: 4,
        },
    );
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(
        runner.max_inflight.load(Ordering::SeqCst),
        2,
        "both parallel"
    );

    // concurrency 1: serialized.
    let store = store_for(&wf, "t3b");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(
        &wf,
        &store,
        &runner,
        &Budget {
            cost_usd: None,
            concurrency: 1,
        },
    );
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(runner.max_inflight.load(Ordering::SeqCst), 1, "serialized");
}

#[test]
fn writers_never_overlap() {
    let wf = build_wf(
        "steps:\n  - id: w1\n    uses: tooler\n  - id: w2\n    uses: tooler\n  - id: r1\n    uses: script\n  - id: r2\n    uses: script\n",
    );
    let store = store_for(&wf, "t4");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.writers = vec!["w1".into(), "w2".into()];
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    // Readers may overlap; writers must never overlap each other.
    assert_eq!(
        runner.max_writer_overlap.load(Ordering::SeqCst),
        1,
        "writers never overlap"
    );
    assert!(
        runner.max_inflight.load(Ordering::SeqCst) >= 2,
        "readers overlap"
    );
}

#[test]
fn unhandled_exit_pauses_for_human() {
    let wf = build_wf(
        "steps:\n  - id: a\n    uses: script\n  - id: b\n    uses: script\n    needs: [a]\n",
    );
    let store = store_for(&wf, "t5");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program(
        "a",
        vec![StepResult {
            exit: "needs_decision".into(),
            output: Some(json!({})),
            cost_usd: 0.0,
            usage: Value::Null,
            attempts: 1,
            pending: None,
        }],
    );
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingHuman);
    match out.paused {
        Some(PauseReason::Human { step, exit }) => {
            assert_eq!(step, "a");
            assert_eq!(exit, "needs_decision");
        }
        other => panic!("expected Human pause, got {other:?}"),
    }
    let events = store.events().unwrap();
    assert!(events.iter().any(|e| matches!(
        e,
        Event::RunPaused {
            reason: RunStatus::WaitingHuman,
            ..
        }
    )));
    runner.assert_never_ran("b");
}

fn loop_wf(until: &str, max: u32) -> Wf {
    build_wf(&format!(
        "steps:\n  - id: build\n    loop:\n      max_iterations: {max}\n      until: \"{until}\"\n      steps:\n        - id: implement\n          uses: script\n        - id: verify\n          uses: script\n          needs: [implement]\n  - id: openpr\n    uses: script\n    needs: [build]\n"
    ))
}

#[test]
fn loop_exhausts_after_max_iterations_and_pauses() {
    // verify never reaches done -> until never true -> 3 iterations, loop
    // exhausted, openpr skipped (needs not done) -> unhandled -> human.
    let wf = loop_wf("steps.verify.exit == 'done'", 3);
    let store = store_for(&wf, "t6");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program(
        "verify",
        vec![failed_result(), failed_result(), failed_result()],
    );
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingHuman);
    match out.paused {
        Some(PauseReason::Human { step, exit }) => {
            assert_eq!(step, "build");
            assert_eq!(exit, "exhausted");
        }
        other => panic!("expected Human{{build,exhausted}}, got {other:?}"),
    }
    // 3 iterations of implement and verify.
    assert_eq!(runner.calls_for("implement").len(), 3);
    assert_eq!(runner.calls_for("verify").len(), 3);
    assert_eq!(runner.calls_for("openpr").len(), 0);
    let state = store.read_state().unwrap();
    assert_eq!(state["steps"]["build"]["exit"], json!("exhausted"));
}

fn failed_result() -> StepResult {
    StepResult {
        exit: "tests_failed".into(),
        output: Some(json!({"stdout": "boom"})),
        cost_usd: 0.0,
        usage: Value::Null,
        attempts: 1,
        pending: None,
    }
}

#[test]
fn loop_finishes_when_until_true() {
    let wf = loop_wf("steps.verify.exit == 'done'", 3);
    let store = store_for(&wf, "t7");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("verify", vec![failed_result(), FakeRunner::ok(json!({}))]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert!(out.paused.is_none());
    assert_eq!(runner.calls_for("implement").len(), 2);
    assert_eq!(runner.calls_for("verify").len(), 2);
    let state = store.read_state().unwrap();
    assert_eq!(state["steps"]["build"]["exit"], json!("done"));
    // outside the loop, verify shows its LAST iteration.
    assert_eq!(state["steps"]["verify"]["exit"], json!("done"));
    assert_eq!(runner.calls_for("openpr").len(), 1);
}

#[test]
fn session_continue_passes_previous_iteration_session() {
    let wf = build_wf(
        "steps:\n  - id: build\n    loop:\n      max_iterations: 3\n      until: steps.verify.exit == 'done'\n      steps:\n        - id: implement\n          uses: agent\n          session: continue\n        - id: review\n          uses: agent\n          needs: [implement]\n        - id: verify\n          uses: script\n          needs: [review]\n",
    );
    let store = store_for(&wf, "t8");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    // verify fails once then succeeds so the loop runs twice.
    runner.program("verify", vec![failed_result(), FakeRunner::ok(json!({}))]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);

    let implement = runner.calls_for("implement");
    assert_eq!(implement.len(), 2);
    assert!(implement[0].session.is_some(), "iteration 1: a session");
    assert_eq!(
        implement[1].session, implement[0].session,
        "iteration 2 continues implement's own session"
    );
    let review = runner.calls_for("review");
    assert_ne!(
        review[1].session, review[0].session,
        "without session: continue each iteration starts its own"
    );
    assert_ne!(review[0].session, implement[0].session);
    assert_eq!(runner.calls_for("verify")[0].session, None, "scripts: none");
}

#[test]
fn foreach_items_running_together_each_get_their_own_session() {
    let wf = build_wf(
        "steps:\n  - id: each\n    foreach:\n      items: \"['a', 'b', 'c']\"\n      steps:\n        - id: work\n          uses: agent\n",
    );
    let store = store_for(&wf, "t8-each");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);

    let sessions: std::collections::BTreeSet<Option<String>> = runner
        .calls_for("work")
        .into_iter()
        .map(|c| c.session)
        .collect();
    assert!(!sessions.contains(&None), "every item has a session");
    assert_eq!(sessions.len(), 3, "one session per item: {sessions:?}");
}

#[test]
fn a_step_running_beside_a_foreach_is_recorded_when_it_ends_not_when_the_foreach_does() {
    let wf = build_wf(
        "steps:\n  - id: fast\n    uses: script\n  - id: each\n    foreach:\n      items: \"['a', 'b']\"\n      steps:\n        - id: work\n          uses: script\n",
    );
    let store = store_for(&wf, "beside-foreach");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.step_delay_ms.insert("work".into(), 400);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let finished: Vec<String> = store
        .events()
        .unwrap()
        .into_iter()
        .filter_map(|e| match e {
            Event::StepFinished { step, .. } => Some(step),
            _ => None,
        })
        .collect();
    assert_eq!(
        finished,
        ["fast", "work", "work", "each"],
        "fast ends 30 ms in, each item 400 ms in"
    );
}

#[test]
fn a_step_running_beside_a_loop_is_recorded_when_it_ends_not_when_the_loop_does() {
    let wf = build_wf(
        "steps:\n  - id: fast\n    uses: script\n  - id: rounds\n    loop:\n      max_iterations: 2\n      until: steps.work.exit == 'never'\n      steps:\n        - id: work\n          uses: script\n",
    );
    let store = store_for(&wf, "beside-loop");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.step_delay_ms.insert("work".into(), 300);
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    let finished: Vec<String> = store
        .events()
        .unwrap()
        .into_iter()
        .filter_map(|e| match e {
            Event::StepFinished { step, .. } => Some(step),
            _ => None,
        })
        .collect();
    assert_eq!(finished, ["fast", "work", "work", "rounds"]);
}

/// Milliseconds from a step's `step_started` to its `step_finished`, read
/// from the event log as written.
fn recorded_ms(store: &RunStore, step: &str) -> i64 {
    let at = |kind: &str| {
        std::fs::read_to_string(store.root.join("events.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|e| e["type"] == kind && e["step"] == step)
            .map(|e| chrono::DateTime::parse_from_rfc3339(e["at"].as_str().unwrap()).unwrap())
            .unwrap_or_else(|| panic!("no {kind} for {step}"))
    };
    (at("step_finished") - at("step_started")).num_milliseconds()
}

#[test]
fn a_step_that_ends_while_a_foreach_waits_for_a_free_slot_is_recorded_when_it_ends() {
    let wf = build_wf(
        "steps:\n  - id: fast\n    uses: script\n  - id: held\n    uses: script\n  - id: each\n    foreach:\n      items: \"['a', 'b']\"\n      steps:\n        - id: work\n          uses: script\n",
    );
    let store = store_for(&wf, "slot-wait");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.step_delay_ms.insert("held".into(), 800);
    runner.step_delay_ms.insert("work".into(), 400);
    let out = advance_with(
        &wf,
        &store,
        &runner,
        &Budget {
            cost_usd: None,
            concurrency: 2,
        },
    );
    assert_eq!(out.status, RunStatus::Succeeded);
    let ms = recorded_ms(&store, "fast");
    assert!(
        ms < 250,
        "fast runs 30 ms but was recorded {ms} ms after it started"
    );
}

#[test]
fn a_step_that_waits_for_a_free_slot_starts_its_clock_when_it_gets_one() {
    let wf =
        build_wf("steps:\n  - id: first\n    uses: script\n  - id: queued\n    uses: script\n");
    let store = store_for(&wf, "slot-clock");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.step_delay_ms.insert("first".into(), 400);
    advance_with(
        &wf,
        &store,
        &runner,
        &Budget {
            cost_usd: None,
            concurrency: 1,
        },
    );
    let ms = recorded_ms(&store, "queued");
    assert!(ms < 250, "queued runs 30 ms but was recorded as {ms} ms");
}

#[test]
fn cost_budget_stops_launching_new_steps() {
    let wf = build_wf(
        "steps:\n  - id: a\n    uses: script\n  - id: b\n    uses: script\n    needs: [a]\n  - id: c\n    uses: script\n    needs: [b]\n",
    );
    let store = store_for(&wf, "t9");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.default.cost_usd = 0.6;
    let out = advance_with(
        &wf,
        &store,
        &runner,
        &Budget {
            cost_usd: Some(1.0),
            concurrency: 4,
        },
    );
    // a (0.6) runs; b (0.6 -> 1.2) runs and finishes over budget; c is never
    // launched and the run pauses for a human on it.
    assert_eq!(out.status, RunStatus::WaitingHuman);
    match out.paused {
        Some(PauseReason::Human { step, .. }) => assert_eq!(step, "c"),
        other => panic!("expected Human{{c}}, got {other:?}"),
    }
    runner.assert_never_ran("c");
}

#[test]
fn an_advance_that_starts_over_the_cost_budget_launches_nothing() {
    let wf = build_wf(
        "steps:\n  - id: a\n    uses: script\n  - id: b\n    uses: script\n    needs: [a]\n",
    );
    let store = store_for(&wf, "t9b");
    // An earlier advance spent 1.2 on `a`, over the 1.0 budget.
    store
        .append(&Event::StepStarted {
            step: "a".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store
        .append(&Event::StepFinished {
            step: "a".into(),
            iteration: 0,
            exit: "done".into(),
            cost_usd: 1.2,
            usage: Value::Null,
        })
        .unwrap();
    store.snapshot_state().unwrap();

    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(
        &wf,
        &store,
        &runner,
        &Budget {
            cost_usd: Some(1.0),
            concurrency: 4,
        },
    );
    assert_eq!(out.status, RunStatus::WaitingHuman);
    match out.paused {
        Some(PauseReason::Human { step, .. }) => assert_eq!(step, "b"),
        other => panic!("expected Human{{b}}, got {other:?}"),
    }
    runner.assert_never_ran("b");
}

#[test]
fn node_cost_limit_rewrites_exit_to_exhausted() {
    let wf = build_wf("steps:\n  - id: a\n    uses: big\n    limits: { cost_usd: 0.5 }\n");
    // add node `big` with an explicit cost limit at the node level? The
    // limit here is at the STEP level (StepOverrides), which merges into
    // resolved limits.
    let dir_wf = wf.lw.base_dir.clone();
    write_node(
        &dir_wf,
        "big",
        "---\ntype: agent\ninputs: {}\nexits: [done]\noutput_schema: { type: object }\n---\nSpend.",
    );
    let lw = load_workflow_dir(&dir_wf, None).expect("reload");
    let store = RunStore::create(
        wf.store_home.as_ref(),
        "t10",
        "wf",
        lw.base_dir.as_path(),
        lw.base_dir.as_path(),
        &json!({}),
    )
    .expect("store");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.default.cost_usd = 0.9; // over the 0.5 step-level limit
    let out = advance(&lw, &store, &runner, &run_ctx(&store), &DEFAULT_BUDGET).unwrap();
    assert_eq!(out.status, RunStatus::WaitingHuman);
    let state = store.read_state().unwrap();
    assert_eq!(state["steps"]["a"]["exit"], json!("exhausted"));
}

#[test]
fn pending_approval_pauses_run() {
    let wf = build_wf("steps:\n  - id: gate\n    uses: approver\n");
    let store = store_for(&wf, "t11");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program(
        "gate",
        vec![StepResult {
            exit: String::new(),
            output: Some(json!({"comment": null})),
            cost_usd: 0.0,
            usage: Value::Null,
            attempts: 1,
            pending: Some(Pending::Approval {
                output: json!({"comment": null}),
            }),
        }],
    );
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingInput);
    match out.paused {
        Some(PauseReason::Input { step }) => assert_eq!(step, "gate"),
        other => panic!("expected Input{{gate}}, got {other:?}"),
    }
    let events = store.events().unwrap();
    assert!(events.iter().any(|e| matches!(
        e,
        Event::RunPaused {
            reason: RunStatus::WaitingInput,
            ..
        }
    )));
    // the step is NOT finished: no StepFinished for gate.
    assert!(!events.iter().any(|e| matches!(
        e,
        Event::StepFinished { step, .. } if step == "gate"
    )));
}

#[test]
fn resume_from_events_runs_only_pending() {
    let wf = build_wf(
        "steps:\n  - id: a\n    uses: script\n  - id: b\n    uses: script\n    needs: [a]\n",
    );
    let store = store_for(&wf, "t12");
    // Simulate a finished `a` from a previous process.
    store
        .append(&Event::StepStarted {
            step: "a".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store
        .append(&Event::StepFinished {
            step: "a".into(),
            iteration: 0,
            exit: "done".into(),
            cost_usd: 0.0,
            usage: Value::Null,
        })
        .unwrap();
    std::fs::write(
        store.steps_dir("a", 0).join("output.json"),
        serde_json::to_string(&json!({"n": 1})).unwrap(),
    )
    .unwrap();
    store.snapshot_state().unwrap();

    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    runner.assert_never_ran("a");
    assert_eq!(runner.calls_for("b").len(), 1);
    // b saw a's output in its steps context via `with` if wired; at minimum
    // the state shows both done.
    let state = store.read_state().unwrap();
    assert_eq!(state["steps"]["a"]["exit"], json!("done"));
    assert_eq!(state["steps"]["b"]["exit"], json!("done"));
}

#[test]
fn resume_relaunches_interrupted_step() {
    let wf = build_wf("steps:\n  - id: a\n    uses: script\n");
    let store = store_for(&wf, "t13");
    // A step started but never finished (keel was killed mid-run).
    store
        .append(&Event::StepStarted {
            step: "a".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store.snapshot_state().unwrap();

    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(runner.calls_for("a").len(), 1, "relaunched exactly once");
}

#[test]
fn loop_resume_continues_from_last_iteration() {
    let wf = loop_wf("steps.verify.exit == 'done'", 3);
    let store = store_for(&wf, "t14");
    // Iteration 1 fully finished (implement.1 and verify.1), until false.
    for step in ["implement", "verify"] {
        store
            .append(&Event::StepStarted {
                step: step.into(),
                iteration: 1,
                attempt: 1,
                session: None,
                model: None,
                thinking: None,
            })
            .unwrap();
        store
            .append(&Event::StepFinished {
                step: step.into(),
                iteration: 1,
                exit: if step == "verify" {
                    "tests_failed".into()
                } else {
                    "done".into()
                },
                cost_usd: 0.0,
                usage: Value::Null,
            })
            .unwrap();
        std::fs::write(
            store.steps_dir(step, 1).join("output.json"),
            serde_json::to_string(&json!({})).unwrap(),
        )
        .unwrap();
    }
    store.snapshot_state().unwrap();

    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    // Iteration 1 is not re-run; iteration 2 runs once.
    assert_eq!(runner.calls_for("implement").len(), 1);
    assert_eq!(runner.calls_for("verify").len(), 1);
}

#[test]
fn workflow_inputs_reach_with_templates() {
    // `with: { ticket: "{{ inputs.ticket }}" }` must render with the run's
    // workflow inputs (from inputs.json), not an empty object.
    let wf = build_wf(
        "steps:\n  - id: a\n    uses: script\n    with: { ticket: \"{{ inputs.ticket }}\" }\n",
    );
    let store = RunStore::create(
        wf.store_home.as_ref(),
        "t15",
        "wf",
        wf.lw.base_dir.as_path(),
        wf.lw.base_dir.as_path(),
        &json!({ "ticket": "KEEL-1" }),
    )
    .expect("store");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let calls = runner.calls_for("a");
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].inputs,
        json!({ "ticket": "KEEL-1" }),
        "with renders against the workflow inputs"
    );
}

#[test]
fn a_node_body_that_fails_to_render_fails_the_step_without_running_it() {
    let wf = build_wf("steps:\n  - id: a\n    uses: broken\n");
    write_node(
        &wf.lw.base_dir,
        "broken",
        "---\ntype: agent\ninputs: {}\nexits: [done]\noutput_schema: { type: object }\n---\n{{ inputs.missing }}",
    );
    let lw = load_workflow_dir(&wf.lw.base_dir, None).expect("reload with the node");
    let wf = Wf { lw, ..wf };
    let store = store_for(&wf, "t16");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingHuman);
    runner.assert_never_ran("a");
    let output: Value = serde_json::from_str(
        &std::fs::read_to_string(store.steps_dir("a", 0).join("output.json")).unwrap(),
    )
    .unwrap();
    let error = output["error"].as_str().unwrap_or_default();
    let node_file = wf.lw.base_dir.join("nodes/broken/NODE.md");
    assert!(
        error.starts_with(&format!("{}:body: ", node_file.display())),
        "error: {error}"
    );
}

#[test]
fn node_input_defaults_reach_the_step_and_its_body() {
    let wf = build_wf("steps:\n  - id: a\n    uses: noted\n");
    write_node(
        &wf.lw.base_dir,
        "noted",
        "---\ntype: agent\ninputs:\n  note: { type: string, default: \"hi\" }\nexits: [done]\noutput_schema: { type: object }\n---\nNote: {{ inputs.note }}",
    );
    let lw = load_workflow_dir(&wf.lw.base_dir, None).expect("reload with the node");
    let wf = Wf { lw, ..wf };
    let store = store_for(&wf, "t17");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let calls = runner.calls_for("a");
    assert_eq!(calls[0].inputs, json!({ "note": "hi" }));
    assert_eq!(calls[0].prompt.as_deref(), Some("Note: hi"));
}

/// Entering a loop or a foreach records a `block_started` with its kind
/// (and the list's length for a foreach), as the in-process `run_workflow`
/// of `tests/runs.rs` drives the real planner.
#[test]
fn entering_a_loop_or_a_foreach_records_a_block_started() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = common::write_workflow(
        &home,
        "blocks",
        "steps:\n  - id: each\n    foreach:\n      items: \"[1, 2, 3]\"\n      steps: [{ id: item, uses: ok }]\n  \
         - id: again\n    needs: [each]\n    loop:\n      max_iterations: 1\n      until: \"steps.step.exit == 'done'\"\n      steps: [{ id: step, uses: ok }]\n",
    );
    write_script_node(&wf, "ok", "true", "");
    let lw = load_workflow_dir(&wf, None).unwrap();
    let r = keel::commands::run::run_workflow(
        &lw,
        &launch,
        &home,
        vec![],
        None,
        keel::commands::Format::Json,
    )
    .unwrap();
    let blocks: Vec<(String, String, Option<u32>)> = RunStore::open(&home, &r.run_id)
        .unwrap()
        .events()
        .unwrap()
        .into_iter()
        .filter_map(|ev| match ev {
            Event::BlockStarted {
                step, kind, items, ..
            } => Some((step, kind, items)),
            _ => None,
        })
        .collect();
    assert_eq!(
        blocks,
        [
            ("each".to_string(), "foreach".to_string(), Some(3)),
            ("again".to_string(), "loop".to_string(), None),
        ]
    );
}

/// `plan` (a script) then the foreach `each` over `steps.plan.output.tasks`,
/// whose body is `body`; `after` is appended as more top-level steps.
fn foreach_wf(body: &str, after: &str) -> Wf {
    build_wf(&format!(
        "steps:\n  - id: plan\n    uses: script\n  - id: each\n    needs: [plan]\n    foreach:\n      items: steps.plan.output.tasks\n      steps:\n{body}{after}"
    ))
}

const ITEM_BODY: &str = "        - id: work\n          uses: script\n          with: { task: \"{{ foreach.item }}\", n: \"{{ foreach.index }}\" }\n        - id: check\n          uses: script\n          needs: [work]\n";

fn plan_returns(runner: &mut FakeRunner, tasks: Value) {
    runner.program("plan", vec![FakeRunner::ok(json!({ "tasks": tasks }))]);
}

fn foreach_output(store: &RunStore) -> Value {
    let path = store.steps_dir("each", 0).join("output.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn foreach_runs_the_body_once_per_item_and_lists_the_results() {
    let wf = foreach_wf(ITEM_BODY, "");
    let store = store_for(&wf, "fe1");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({ "ok": true })));
    plan_returns(&mut runner, json!(["a", "b", "c"]));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let mut seen: Vec<(String, String)> = runner
        .calls_for("work")
        .iter()
        .map(|c| {
            (
                c.inputs["task"].as_str().unwrap().into(),
                c.inputs["n"].as_str().unwrap().into(),
            )
        })
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        vec![
            ("a".into(), "0".into()),
            ("b".into(), "1".into()),
            ("c".into(), "2".into())
        ]
    );
    assert_eq!(runner.calls_for("check").len(), 3);
    for n in 1..=3 {
        assert!(
            store.steps_dir("work", n).join("output.json").is_file(),
            "work.{n}"
        );
    }
    let state = store.read_state().unwrap();
    assert_eq!(state["steps"]["each"]["exit"], json!("done"));
    let output = foreach_output(&store);
    assert_eq!(output.as_array().unwrap().len(), 3);
    assert_eq!(output[1]["item"], json!("b"));
    assert_eq!(output[1]["steps"]["check"]["exit"], json!("done"));
    assert_eq!(output[1]["steps"]["work"]["output"], json!({ "ok": true }));
}

#[test]
fn foreach_items_run_in_parallel_but_writers_never_overlap() {
    let wf = foreach_wf(
        "        - id: work\n          uses: script\n        - id: edit\n          uses: tooler\n",
        "",
    );
    let store = store_for(&wf, "fe2");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.writers = vec!["edit".into()];
    plan_returns(&mut runner, json!(["a", "b", "c"]));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert!(
        runner.max_inflight.load(Ordering::SeqCst) >= 3,
        "items overlap"
    );
    assert_eq!(
        runner.max_writer_overlap.load(Ordering::SeqCst),
        1,
        "writers never overlap"
    );
}
#[test]
fn foreach_concurrency_one_runs_each_item_to_the_end_before_the_next() {
    let wf = build_wf(
        "steps:\n  - id: plan\n    uses: script\n  - id: each\n    needs: [plan]\n    foreach:\n      items: steps.plan.output.tasks\n      concurrency: 1\n      steps:\n        - id: work\n          uses: agent\n          with: { }\n        - id: check\n          uses: agent\n          needs: [work]\n",
    );
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program(
        "plan",
        vec![FakeRunner::ok(json!({ "tasks": ["a", "b", "c"] }))],
    );
    let store = store_for(&wf, "fc1");
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    let order: Vec<String> = runner
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.step.clone())
        .collect();
    assert_eq!(
        order,
        ["plan", "work", "check", "work", "check", "work", "check"]
    );
    assert_eq!(runner.max_inflight.load(Ordering::SeqCst), 1);
}

#[test]
fn foreach_concurrency_two_never_runs_three_items_at_once() {
    let wf = build_wf(
        "steps:\n  - id: plan\n    uses: script\n  - id: each\n    needs: [plan]\n    foreach:\n      items: steps.plan.output.tasks\n      concurrency: 2\n      steps:\n        - id: work\n          uses: agent\n",
    );
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program(
        "plan",
        vec![FakeRunner::ok(json!({ "tasks": [1, 2, 3, 4, 5] }))],
    );
    let store = store_for(&wf, "fc2");
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(runner.calls_for("work").len(), 5);
    assert_eq!(runner.max_inflight.load(Ordering::SeqCst), 2);
}
#[test]
fn foreach_concurrency_window_slides_it_does_not_run_in_batches() {
    // Items 1 and 2 finish their `work` while item 0 is still on `x1`/`x2`
    // (those run only for index 0). A sliding window starts item 2's `work`
    // as soon as item 1 settles; batched admission would wait for item 0.
    let wf = build_wf(
        "steps:\n  - id: plan\n    uses: script\n  - id: each\n    needs: [plan]\n    foreach:\n      items: steps.plan.output.tasks\n      concurrency: 2\n      steps:\n        - id: work\n          uses: agent\n        - id: x1\n          uses: agent\n          needs: [work]\n          when: foreach.index == 0\n        - id: x2\n          uses: agent\n          needs: [x1]\n          when: foreach.index == 0\n",
    );
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("plan", vec![FakeRunner::ok(json!({ "tasks": [0, 1, 2] }))]);
    let store = store_for(&wf, "fc3");
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    let order: Vec<String> = runner
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.step.clone())
        .collect();
    let works: Vec<usize> = order
        .iter()
        .enumerate()
        .filter(|(_, n)| *n == "work")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(works.len(), 3, "order: {order:?}");
    let item0_x2 = order
        .iter()
        .position(|n| n == "x2")
        .expect("x2 runs for item 0");
    assert!(
        works[2] < item0_x2,
        "the third work call must be recorded before item 0's x2; order: {order:?}"
    );
}

#[test]
fn an_unhandled_exit_in_one_item_fails_the_foreach_and_a_consumer_runs() {
    let wf = foreach_wf(
        ITEM_BODY,
        "  - id: report\n    uses: script\n    needs: [each]\n    when: steps.each.exit == 'failed'\n",
    );
    let store = store_for(&wf, "fe3");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    plan_returns(&mut runner, json!(["a", "b"]));
    runner.program("check", vec![FakeRunner::ok(json!({})), failed_result()]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let state = store.read_state().unwrap();
    assert_eq!(runner.calls_for("check").len(), 2, "both items ran");
    assert_eq!(state["steps"]["each"]["exit"], json!("failed"));
    assert_eq!(runner.calls_for("report").len(), 1);
}

#[test]
fn an_exit_consumed_inside_the_item_does_not_fail_the_foreach() {
    let wf = foreach_wf(
        "        - id: work\n          uses: script\n        - id: fix\n          uses: script\n          needs: [work]\n          when: steps.work.exit == 'tests_failed'\n",
        "",
    );
    let store = store_for(&wf, "fe3b");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    plan_returns(&mut runner, json!(["a"]));
    runner.program("work", vec![failed_result()]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(runner.calls_for("fix").len(), 1);
    assert_eq!(
        store.read_state().unwrap()["steps"]["each"]["exit"],
        json!("done")
    );
}

#[test]
fn a_failed_foreach_nobody_consumes_parks_the_run() {
    let wf = foreach_wf(ITEM_BODY, "");
    let store = store_for(&wf, "fe4");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    plan_returns(&mut runner, json!(["a"]));
    runner.program("check", vec![failed_result()]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingHuman);
    assert_eq!(runner.calls_for("check").len(), 1, "the item ran");
    match out.paused {
        Some(PauseReason::Human { step, exit }) => {
            assert_eq!((step.as_str(), exit.as_str()), ("each", "failed"))
        }
        other => panic!("expected Human pause, got {other:?}"),
    }
}

#[test]
fn foreach_over_an_empty_list_is_done_with_an_empty_output() {
    let wf = foreach_wf(ITEM_BODY, "");
    let store = store_for(&wf, "fe5");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    plan_returns(&mut runner, json!([]));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    runner.assert_never_ran("work");
    assert_eq!(foreach_output(&store), json!([]));
}

#[test]
fn items_that_are_not_a_list_fail_the_foreach_with_an_error() {
    let wf = foreach_wf(ITEM_BODY, "");
    let store = store_for(&wf, "fe6");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    plan_returns(&mut runner, json!("not a list"));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingHuman);
    runner.assert_never_ran("work");
    let output = foreach_output(&store);
    let error = output["error"].as_str().unwrap();
    assert!(
        error.ends_with(
            "workflow.yaml:steps.each.foreach.items: foreach.items must evaluate to a list"
        ),
        "{error}"
    );
}

#[test]
fn foreach_resume_does_not_rerun_finished_item_steps() {
    let wf = foreach_wf(ITEM_BODY, "");
    let store = store_for(&wf, "fe7");
    // plan done; item 1 (index 0) fully finished; item 2 interrupted in work.
    let finish = |step: &str, iteration: u32, output: Value| {
        store
            .append(&Event::StepStarted {
                step: step.into(),
                iteration,
                attempt: 1,
                session: None,
                model: None,
                thinking: None,
            })
            .unwrap();
        store
            .append(&Event::StepFinished {
                step: step.into(),
                iteration,
                exit: "done".into(),
                cost_usd: 0.0,
                usage: Value::Null,
            })
            .unwrap();
        std::fs::write(
            store.steps_dir(step, iteration).join("output.json"),
            output.to_string(),
        )
        .unwrap();
    };
    finish("plan", 0, json!({ "tasks": ["a", "b"] }));
    finish("work", 1, json!({}));
    finish("check", 1, json!({}));
    store
        .append(&Event::StepStarted {
            step: "work".into(),
            iteration: 2,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store.snapshot_state().unwrap();

    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    runner.assert_never_ran("plan");
    let work = runner.calls_for("work");
    assert_eq!(work.len(), 1, "only the interrupted item re-runs");
    assert_eq!(work[0].inputs["task"], json!("b"));
    assert_eq!(runner.calls_for("check").len(), 1);
}

#[test]
fn a_resumed_foreach_still_fails_when_the_failed_steps_dependent_was_skipped() {
    let wf = foreach_wf(ITEM_BODY, "");
    let store = store_for(&wf, "fe8");
    // Before the interruption: plan done, work.1 tests_failed, check.1 skipped
    // (its default condition needs work done). The foreach never finished.
    let finish = |step: &str, iteration: u32, exit: &str, output: Value| {
        store
            .append(&Event::StepStarted {
                step: step.into(),
                iteration,
                attempt: 1,
                session: None,
                model: None,
                thinking: None,
            })
            .unwrap();
        store
            .append(&Event::StepFinished {
                step: step.into(),
                iteration,
                exit: exit.into(),
                cost_usd: 0.0,
                usage: Value::Null,
            })
            .unwrap();
        std::fs::write(
            store.steps_dir(step, iteration).join("output.json"),
            output.to_string(),
        )
        .unwrap();
    };
    finish("plan", 0, "done", json!({ "tasks": ["a"] }));
    finish("work", 1, "tests_failed", json!({}));
    store
        .append(&Event::StepFinished {
            step: "check".into(),
            iteration: 1,
            exit: "skipped".into(),
            cost_usd: 0.0,
            usage: Value::Null,
        })
        .unwrap();
    store.snapshot_state().unwrap();

    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingHuman);
    assert_eq!(
        store.read_state().unwrap()["steps"]["each"]["exit"],
        json!("failed")
    );
}

#[test]
fn a_budget_stopped_foreach_is_exhausted_and_parks() {
    // Every item's `work` launches in the first wave; the budget is spent
    // after it, so no `check` ever starts.
    let wf = foreach_wf(ITEM_BODY, "");
    let store = store_for(&wf, "fe9");
    let mut runner = FakeRunner::new(StepResult {
        cost_usd: 1.0,
        ..FakeRunner::ok(json!({}))
    });
    plan_returns(&mut runner, json!(["a", "b", "c"]));
    let out = advance_with(
        &wf,
        &store,
        &runner,
        &Budget {
            cost_usd: Some(0.5),
            concurrency: 2,
        },
    );
    match out.paused {
        Some(PauseReason::Human { step, exit }) => {
            assert_eq!((step.as_str(), exit.as_str()), ("each", "exhausted"))
        }
        other => panic!("expected Human{{each, exhausted}}, got {other:?}"),
    }
    runner.assert_never_ran("check");
    assert_eq!(
        store.read_state().unwrap()["steps"]["each"]["exit"],
        json!("exhausted")
    );
}

#[test]
fn a_body_step_reads_its_own_items_steps() {
    let wf = foreach_wf(
        "        - id: work\n          uses: script\n        - id: fix\n          uses: script\n          needs: [work]\n          when: steps.work.exit == 'tests_failed'\n          with: { task: \"{{ foreach.item }}\" }\n",
        "",
    );
    let store = store_for(&wf, "fe10");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.delay_ms = 0;
    plan_returns(&mut runner, json!(["a", "b", "c"]));
    // One of the three `work` calls fails (which item gets it depends on
    // thread order). Reading its own item, exactly one `fix` runs; reading
    // another item's `work` would run none or all three.
    runner.program(
        "work",
        vec![
            FakeRunner::ok(json!({})),
            failed_result(),
            FakeRunner::ok(json!({})),
        ],
    );
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let fixes = runner.calls_for("fix");
    assert_eq!(
        fixes.len(),
        1,
        "only the item whose own work failed runs fix: {fixes:?}"
    );
}

#[test]
fn a_workflow_step_runs_through_run_workflow_and_routes_on_its_result() {
    let wf = build_wf(CALL_THEN_ROUTE);
    let store = store_for(&wf, "w1");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program(
        "call",
        vec![StepResult {
            exit: "changes".into(),
            cost_usd: 0.5,
            ..FakeRunner::ok(json!({ "v": "x" }))
        }],
    );
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);

    let calls = runner.workflow_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    let (step, call) = &calls[0];
    assert_eq!((step.as_str(), call.name.as_str()), ("call", "leaf"));
    assert_eq!(call.inputs, json!({ "n": "x" }));
    assert_eq!(
        (call.iteration, call.may_wait, call.cost_cap),
        (0, true, None)
    );
    runner.assert_never_ran("call"); // never through `run`

    let state = store.read_state().unwrap();
    assert_eq!(state["steps"]["call"]["exit"], json!("changes"));
    assert_eq!(state["steps"]["call"]["cost_usd"], json!(0.5));
    assert_eq!(state["steps"]["on_changes"]["exit"], json!("done"));
    assert_eq!(state["steps"]["on_done"]["exit"], json!("skipped"));
}

#[test]
fn a_parked_child_parks_the_run_on_input_and_the_step_relaunches_on_the_next_advance() {
    let wf = build_wf(CALL_THEN_ROUTE);
    let store = store_for(&wf, "w2");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program(
        "call",
        vec![parked_child(false), FakeRunner::ok(json!({ "v": "x" }))],
    );

    let first = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(first.status, RunStatus::WaitingInput);
    assert!(matches!(first.paused, Some(PauseReason::Input { ref step }) if step == "call"));
    assert_eq!(
        store.read_state().unwrap()["steps"]["call"]["exit"],
        Value::Null
    );
    runner.assert_never_ran("on_done");

    let second = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(second.status, RunStatus::Succeeded);
    assert_eq!(runner.workflow_calls.lock().unwrap().len(), 2);
    assert_eq!(
        store.read_state().unwrap()["steps"]["on_done"]["exit"],
        json!("done")
    );
}

#[test]
fn a_child_waiting_on_a_human_parks_the_run_on_a_human() {
    let wf = build_wf(CALL_THEN_ROUTE);
    let store = store_for(&wf, "w3");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("call", vec![parked_child(true)]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingHuman);
    assert!(matches!(out.paused, Some(PauseReason::Human { ref step, .. }) if step == "call"));
}

#[test]
fn a_child_waiting_on_a_human_beside_an_approval_parks_the_run_on_input() {
    let wf =
        build_wf("steps:\n  - id: call\n    workflow: leaf\n  - id: gate\n    uses: approver\n");
    let store = store_for(&wf, "w4");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("call", vec![parked_child(true)]);
    runner.program("gate", vec![pending_approval()]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingInput);
}

#[test]
fn a_workflow_step_gets_what_the_budget_has_left_and_may_not_wait_inside_a_foreach() {
    let wf = build_wf(
        "inputs:\n  list: { type: array, default: [a, b] }\nsteps:\n  - id: first\n    uses: script\n  - id: call\n    workflow: leaf\n    needs: [first]\n  - id: each\n    needs: [call]\n    foreach:\n      items: \"['a', 'b']\"\n      steps:\n        - id: inner\n          workflow: leaf\n",
    );
    let store = store_for(&wf, "w5");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("first", vec![priced(2.0)]);
    let budget = Budget {
        cost_usd: Some(5.0),
        concurrency: 4,
    };
    let out = advance_with(&wf, &store, &runner, &budget);
    assert_eq!(out.status, RunStatus::Succeeded);

    let calls = runner.workflow_calls.lock().unwrap().clone();
    let call = &calls.iter().find(|(s, _)| s == "call").unwrap().1;
    assert_eq!((call.cost_cap, call.may_wait), (Some(3.0), true));
    let inner: Vec<_> = calls.iter().filter(|(s, _)| s == "inner").collect();
    assert_eq!(inner.len(), 2);
    assert!(inner.iter().all(|(_, c)| !c.may_wait));
    let mut iterations: Vec<u32> = inner.iter().map(|(_, c)| c.iteration).collect();
    iterations.sort();
    assert_eq!(iterations, [1, 2]);
}

#[test]
fn two_workflow_steps_whose_workflows_write_never_overlap() {
    let wf =
        build_wf("steps:\n  - id: one\n    workflow: writer\n  - id: two\n    workflow: writer\n");
    let store = store_for(&wf, "w6");
    // The run's frozen copy of `writer`: one agent that may edit.
    let writer = store.root.join("workflows/writer");
    std::fs::create_dir_all(&writer).unwrap();
    std::fs::write(
        writer.join("workflow.yaml"),
        "defaults:\n  model: test/model\nresult: w\nsteps:\n  - id: w\n    uses: w\n",
    )
    .unwrap();
    write_node(
        &writer,
        "w",
        "---\ntype: agent\ntools: [read, edit]\n---\nEdit.\n",
    );

    let overlap = AtomicUsize::new(0);
    let max = AtomicUsize::new(0);
    struct Slow<'a>(&'a AtomicUsize, &'a AtomicUsize);
    impl StepRunner for Slow<'_> {
        fn run(
            &self,
            _: &StepDef,
            _: &NodeDef,
            _: &keel::model::Resolved,
            _: Value,
            _: Option<String>,
            _: Option<String>,
            _: PathBuf,
            _: PathBuf,
        ) -> anyhow::Result<StepResult> {
            unreachable!("only workflow steps here")
        }
        fn run_workflow(
            &self,
            _: &StepDef,
            _: keel::planner::WorkflowCall,
        ) -> anyhow::Result<StepResult> {
            let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            self.1.fetch_max(n, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(50));
            self.0.fetch_sub(1, Ordering::SeqCst);
            Ok(FakeRunner::ok(json!({})))
        }
    }
    let out = advance_with(&wf, &store, &Slow(&overlap, &max), &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(
        max.load(Ordering::SeqCst),
        1,
        "writer workflows ran one at a time"
    );
}

#[test]
fn a_child_parked_inside_a_foreach_item_fails_its_step_and_the_foreach() {
    let wf = build_wf(
        "steps:\n  - id: each\n    foreach:\n      items: \"['a']\"\n      steps:\n        - id: inner\n          workflow: leaf\n",
    );
    let store = store_for(&wf, "w7");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("inner", vec![parked_child(false)]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingHuman);
    assert_eq!(
        foreach_output(&store)[0]["steps"]["inner"],
        json!({
            "exit": "failed",
            "output": { "error": "a workflow step inside a foreach cannot wait on its run" },
        })
    );
    assert_eq!(
        store.read_state().unwrap()["steps"]["each"]["exit"],
        json!("failed")
    );
}

#[test]
fn a_child_parked_inside_a_loop_relaunches_on_the_next_advance() {
    let wf = build_wf(
        "steps:\n  - id: build\n    loop:\n      max_iterations: 2\n      until: steps.inner.exit == 'done'\n      steps:\n        - id: inner\n          workflow: leaf\n",
    );
    let store = store_for(&wf, "w8");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program(
        "inner",
        vec![parked_child(false), FakeRunner::ok(json!({}))],
    );
    let first = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(first.status, RunStatus::WaitingInput);

    let second = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(second.status, RunStatus::Succeeded);
    let calls = runner.workflow_calls.lock().unwrap();
    assert_eq!(
        calls.iter().filter(|(step, _)| step == "inner").count(),
        2,
        "inner relaunches"
    );
}

#[test]
fn a_workflow_step_with_its_own_workdir_calls_the_workflow_there() {
    let wf = build_wf("steps:\n  - id: call\n    workflow: leaf\n    workdir: sub\n");
    let store = store_for(&wf, "w10");
    let sub = store.artifacts().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    let calls = runner.workflow_calls.lock().unwrap().clone();
    assert_eq!(calls[0].1.workdir, sub);
}

#[test]
fn a_child_waiting_on_a_human_inside_a_loop_parks_the_run_on_the_body_step() {
    let wf = build_wf(
        "steps:\n  - id: build\n    loop:\n      max_iterations: 2\n      until: steps.inner.exit == 'done'\n      steps:\n        - id: inner\n          workflow: leaf\n",
    );
    let store = store_for(&wf, "w11");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("inner", vec![parked_child(true)]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingHuman);
    match out.paused {
        Some(PauseReason::Human { step, .. }) => assert_eq!(step, "inner"),
        other => panic!("expected Human{{inner}}, got {other:?}"),
    }
}

#[test]
fn a_workflow_step_whose_with_does_not_render_fails_without_calling_the_workflow() {
    let wf = build_wf(
        "steps:\n  - id: call\n    workflow: leaf\n    with: { n: \"{{ steps.missing.output.x }}\" }\n",
    );
    let store = store_for(&wf, "w12");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert!(
        runner.workflow_calls.lock().unwrap().is_empty(),
        "the workflow was called"
    );
    assert_eq!(
        store.read_state().unwrap()["steps"]["call"]["exit"],
        json!("failed")
    );
    assert!(
        step_output(&store, "call", 0)["error"].is_string(),
        "output: {}",
        step_output(&store, "call", 0)
    );
}

/// Run `f` on its own thread and fail the test, instead of hanging it, when
/// it does not return within `secs`.
fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(std::time::Duration::from_secs(secs))
        .expect("advance did not return")
}

fn pending_approval() -> StepResult {
    StepResult {
        exit: String::new(),
        output: Some(json!({"comment": null})),
        cost_usd: 0.0,
        usage: Value::Null,
        attempts: 1,
        pending: Some(Pending::Approval {
            output: json!({"comment": null}),
        }),
    }
}

#[test]
fn an_approval_inside_a_loop_parks_the_run_and_its_decision_continues_the_loop() {
    let (first, second, gate_calls, build_exit, after_calls) = within(10, || {
        let wf = build_wf(
            "steps:\n  - id: build\n    loop:\n      max_iterations: 3\n      until: steps.gate.exit == 'done'\n      steps:\n        - id: gate\n          uses: approver\n  - id: after\n    uses: script\n    needs: [build]\n",
        );
        let store = store_for(&wf, "la1");
        let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
        runner.program("gate", vec![pending_approval()]);
        let first = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);

        // The decision, as `keel approve` records it.
        std::fs::write(
            store.steps_dir("gate", 1).join("output.json"),
            r#"{"comment":null}"#,
        )
        .unwrap();
        store
            .append(&Event::StepFinished {
                step: "gate".into(),
                iteration: 1,
                exit: "done".into(),
                cost_usd: 0.0,
                usage: Value::Null,
            })
            .unwrap();
        let second = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
        let state = store.read_state().unwrap();
        (
            first,
            second,
            runner.calls_for("gate").len(),
            state["steps"]["build"]["exit"].clone(),
            runner.calls_for("after").len(),
        )
    });
    assert_eq!(first.status, RunStatus::WaitingInput);
    match first.paused {
        Some(PauseReason::Input { step }) => assert_eq!(step, "gate"),
        other => panic!("expected Input{{gate}}, got {other:?}"),
    }
    assert_eq!(second.status, RunStatus::Succeeded);
    assert_eq!(gate_calls, 1, "the decided approval is not asked again");
    assert_eq!(build_exit, json!("done"));
    assert_eq!(after_calls, 1);
}

#[test]
fn an_unhandled_exit_inside_a_loop_parks_the_run_after_that_iteration() {
    let (out, implement_calls, verify_calls) = within(10, || {
        let wf = loop_wf("steps.verify.exit == 'done'", 3);
        let store = store_for(&wf, "la2");
        let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
        runner.program(
            "implement",
            vec![StepResult {
                exit: "needs_decision".into(),
                ..FakeRunner::ok(json!({}))
            }],
        );
        let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
        (
            out,
            runner.calls_for("implement").len(),
            runner.calls_for("verify").len(),
        )
    });
    assert_eq!(out.status, RunStatus::WaitingHuman);
    match out.paused {
        Some(PauseReason::Human { step, exit }) => {
            assert_eq!(
                (step.as_str(), exit.as_str()),
                ("implement", "needs_decision")
            )
        }
        other => panic!("expected Human{{implement, needs_decision}}, got {other:?}"),
    }
    assert_eq!(
        implement_calls, 1,
        "no further iteration after the unhandled exit"
    );
    assert_eq!(verify_calls, 0);
}

#[test]
fn an_exit_a_body_dependent_consumes_does_not_park_the_loop() {
    let (out, fix_calls) = within(10, || {
        let wf = build_wf(
            "steps:\n  - id: build\n    loop:\n      until: steps.fix.exit == 'done'\n      steps:\n        - id: implement\n          uses: script\n        - id: fix\n          uses: script\n          needs: [implement]\n          when: steps.implement.exit != 'done'\n",
        );
        let store = store_for(&wf, "la4");
        let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
        runner.program("implement", vec![failed_result()]);
        let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
        (out, runner.calls_for("fix").len())
    });
    assert_eq!(out.status, RunStatus::Succeeded, "paused: {:?}", out.paused);
    assert_eq!(fix_calls, 1);
}

#[test]
fn from_the_tenth_iteration_on_steps_shows_the_newest_iteration() {
    // verify fails nine times and passes on iteration 10: `until` must see
    // verify.10, not verify.9 (which sorts after it as text).
    let wf = loop_wf("steps.verify.exit == 'done'", 12);
    let store = store_for(&wf, "lo1");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.delay_ms = 0;
    runner.program(
        "verify",
        std::iter::repeat_with(failed_result).take(9).collect(),
    );
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded, "paused: {:?}", out.paused);
    assert_eq!(runner.calls_for("verify").len(), 10);
    assert_eq!(
        store.read_state().unwrap()["steps"]["build"]["exit"],
        json!("done")
    );
}

fn needs_decision() -> StepResult {
    StepResult {
        exit: "needs_decision".into(),
        ..FakeRunner::ok(json!({}))
    }
}

fn step_output(store: &RunStore, step: &str, iteration: u32) -> Value {
    let path = store.steps_dir(step, iteration).join("output.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn a_step_rerun_after_its_invalidation_is_not_run_again_by_the_next_advance() {
    // `resume --from a` re-runs a and b once; the advance after it (what
    // `keel approve` or `keel resume` does) reuses those new results.
    let wf = build_wf(
        "steps:\n  - id: a\n    uses: script\n  - id: b\n    uses: script\n    needs: [a]\n",
    );
    let store = store_for(&wf, "inv1");
    advance_with(
        &wf,
        &store,
        &FakeRunner::new(FakeRunner::ok(json!({}))),
        &DEFAULT_BUDGET,
    );
    for step in ["a", "b"] {
        store
            .append(&Event::StepInvalidated { step: step.into() })
            .unwrap();
    }
    let rerun = FakeRunner::new(FakeRunner::ok(json!({})));
    advance_with(&wf, &store, &rerun, &DEFAULT_BUDGET);
    assert_eq!(
        (rerun.calls_for("a").len(), rerun.calls_for("b").len()),
        (1, 1)
    );

    let after = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &after, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    after.assert_never_ran("a");
    after.assert_never_ran("b");
}

#[test]
fn a_body_exit_is_unhandled_when_until_only_names_a_step_whose_id_contains_it() {
    // `verify_all` appears in `until`; `verify` does not, so its
    // tests_failed is unhandled and parks the run.
    let wf = build_wf(
        "steps:\n  - id: build\n    loop:\n      max_iterations: 2\n      until: steps.verify_all.exit == 'done'\n      steps:\n        - id: verify\n          uses: script\n        - id: verify_all\n          uses: script\n",
    );
    let store = store_for(&wf, "sub1");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("verify", vec![failed_result()]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    match out.paused {
        Some(PauseReason::Human { step, exit }) => {
            assert_eq!((step.as_str(), exit.as_str()), ("verify", "tests_failed"))
        }
        other => panic!(
            "expected Human{{verify, tests_failed}}, got {other:?} ({:?})",
            out.status
        ),
    }
}

#[test]
fn a_when_that_fails_to_evaluate_fails_the_step_with_the_error() {
    // b is skipped (a did not exit done), so b.output is null and reading
    // b.output.stdout is a strict-mode error: c fails, it is not skipped.
    let wf = build_wf(
        "steps:\n  - id: a\n    uses: script\n  - id: b\n    uses: script\n    needs: [a]\n  - id: c\n    uses: script\n    needs: [a, b]\n    when: steps.a.exit == 'needs_decision' and steps.b.output.stdout != 'x'\n",
    );
    let store = store_for(&wf, "when1");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("a", vec![needs_decision()]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    runner.assert_never_ran("c");
    assert_eq!(
        store.read_state().unwrap()["steps"]["c"]["exit"],
        json!("failed")
    );
    let error = step_output(&store, "c", 0)["error"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        error.contains("workflow.yaml:steps.c.when: "),
        "error: {error:?}"
    );
    match out.paused {
        Some(PauseReason::Human { step, exit }) => {
            assert_eq!((step.as_str(), exit.as_str()), ("c", "failed"))
        }
        other => panic!("expected Human{{c, failed}}, got {other:?}"),
    }
}

#[test]
fn an_until_that_fails_to_evaluate_fails_the_loop_with_the_error() {
    let wf = loop_wf("steps.verify.output.missing == 1", 3);
    let store = store_for(&wf, "until1");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(runner.calls_for("verify").len(), 1, "no further iterations");
    assert_eq!(
        store.read_state().unwrap()["steps"]["build"]["exit"],
        json!("failed")
    );
    let error = step_output(&store, "build", 0)["error"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        error.contains("workflow.yaml:steps.build.loop.until: "),
        "error: {error:?}"
    );
    match out.paused {
        Some(PauseReason::Human { step, exit }) => {
            assert_eq!((step.as_str(), exit.as_str()), ("build", "failed"))
        }
        other => panic!("expected Human{{build, failed}}, got {other:?}"),
    }
}

#[test]
fn a_when_naming_a_step_that_has_not_ended_waits_for_it() {
    // c does not need a, but its `when` reads a: it runs once a has ended,
    // it neither fails nor skips while a is still to run.
    let wf = build_wf(
        "steps:\n  - id: a\n    uses: script\n  - id: c\n    uses: script\n    when: steps.a.exit == 'done'\n",
    );
    let store = store_for(&wf, "when2");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded, "paused: {:?}", out.paused);
    assert_eq!(runner.calls_for("c").len(), 1);
}

#[test]
fn a_body_when_guarded_on_the_iteration_skips_on_the_first_lap() {
    // The documented guard: `loop.iteration > 1 and loop.previous…` reads
    // no previous iteration on lap 1, so fix is skipped there, not failed.
    let wf = build_wf(
        "steps:\n  - id: build\n    loop:\n      until: steps.verify.exit == 'done'\n      steps:\n        - id: verify\n          uses: script\n        - id: fix\n          uses: script\n          needs: [verify]\n          when: loop.iteration > 1 and loop.previous.verify.exit == 'tests_failed'\n",
    );
    let store = store_for(&wf, "prev1");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded, "paused: {:?}", out.paused);
    runner.assert_never_ran("fix");
}

#[test]
fn a_body_exit_named_in_until_with_double_quotes_is_handled() {
    let wf = build_wf(
        "steps:\n  - id: build\n    loop:\n      until: 'steps[\"verify\"].exit == \"done\"'\n      steps:\n        - id: verify\n          uses: script\n",
    );
    let store = store_for(&wf, "dq1");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("verify", vec![failed_result()]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded, "paused: {:?}", out.paused);
    assert_eq!(runner.calls_for("verify").len(), 2);
}

#[test]
fn a_body_exit_named_in_until_through_loop_previous_is_handled() {
    let wf = build_wf(
        "steps:\n  - id: build\n    loop:\n      until: loop.iteration > 1 and loop.previous.verify.exit == 'done'\n      steps:\n        - id: verify\n          uses: script\n",
    );
    let store = store_for(&wf, "prev2");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("verify", vec![failed_result()]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded, "paused: {:?}", out.paused);
    assert_eq!(runner.calls_for("verify").len(), 3);
}

#[test]
fn a_when_reading_a_step_that_cannot_end_first_is_skipped() {
    // c reads d, but d needs c: d cannot end before c, so c is skipped
    // once nothing else can run (and d after it), never left pending.
    let wf = build_wf(
        "steps:\n  - id: c\n    uses: script\n    when: steps.d.exit == 'done'\n  - id: d\n    uses: script\n    needs: [c]\n",
    );
    let store = store_for(&wf, "when3");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    runner.assert_never_ran("c");
    let state = store.read_state().unwrap();
    assert_eq!(
        (
            state["steps"]["c"]["exit"].clone(),
            state["steps"]["d"]["exit"].clone()
        ),
        (json!("skipped"), json!("skipped"))
    );
    assert_eq!(out.status, RunStatus::Succeeded);
}

/// Runs every step for `delays_ms[step]` (0 if absent) and records when each
/// call started and ended, and the most calls (and writer calls) in flight.
struct TimedRunner {
    delays_ms: BTreeMap<String, u64>,
    writers: Vec<String>,
    spans: Mutex<Vec<(String, std::time::Instant, std::time::Instant)>>,
    inflight: AtomicUsize,
    max_inflight: AtomicUsize,
    writer_inflight: AtomicUsize,
    max_writer_overlap: AtomicUsize,
}

impl TimedRunner {
    fn new(delays_ms: &[(&str, u64)]) -> Self {
        Self {
            delays_ms: delays_ms.iter().map(|(s, d)| (s.to_string(), *d)).collect(),
            writers: Vec::new(),
            spans: Mutex::new(Vec::new()),
            inflight: AtomicUsize::new(0),
            max_inflight: AtomicUsize::new(0),
            writer_inflight: AtomicUsize::new(0),
            max_writer_overlap: AtomicUsize::new(0),
        }
    }

    /// (start, end) of the first call of `step`.
    fn span(&self, step: &str) -> (std::time::Instant, std::time::Instant) {
        let spans = self.spans.lock().unwrap();
        let (_, start, end) = spans
            .iter()
            .find(|(s, _, _)| s == step)
            .unwrap_or_else(|| panic!("{step} never ran"));
        (*start, *end)
    }
}

impl StepRunner for TimedRunner {
    fn run(
        &self,
        step: &StepDef,
        _node: &NodeDef,
        _resolved: &keel::model::Resolved,
        _inputs: Value,
        _prompt: Option<String>,
        _session: Option<String>,
        _step_dir: PathBuf,
        _workdir: PathBuf,
    ) -> anyhow::Result<StepResult> {
        let start = std::time::Instant::now();
        let n = self.inflight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_inflight.fetch_max(n, Ordering::SeqCst);
        let writer = self.writers.contains(&step.id);
        if writer {
            let w = self.writer_inflight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_writer_overlap.fetch_max(w, Ordering::SeqCst);
        }
        std::thread::sleep(std::time::Duration::from_millis(
            *self.delays_ms.get(&step.id).unwrap_or(&20),
        ));
        if writer {
            self.writer_inflight.fetch_sub(1, Ordering::SeqCst);
        }
        self.inflight.fetch_sub(1, Ordering::SeqCst);
        self.spans
            .lock()
            .unwrap()
            .push((step.id.clone(), start, std::time::Instant::now()));
        Ok(FakeRunner::ok(json!({})))
    }
}

#[test]
fn a_step_starts_as_soon_as_its_needs_end_not_when_unrelated_steps_do() {
    let wf = build_wf(
        "steps:\n  - id: fast\n    uses: script\n  - id: slow\n    uses: script\n  - id: after\n    uses: script\n    needs: [fast]\n",
    );
    let store = store_for(&wf, "sched1");
    let runner = TimedRunner::new(&[("fast", 10), ("slow", 600), ("after", 10)]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let (after_start, _) = runner.span("after");
    let (_, slow_end) = runner.span("slow");
    assert!(
        after_start < slow_end,
        "after waited for the unrelated slow step"
    );
}

#[test]
fn a_plain_step_runs_while_a_sibling_loop_does() {
    let wf = build_wf(
        "steps:\n  - id: lp\n    loop:\n      max_iterations: 1\n      until: steps.body.exit == 'done'\n      steps:\n        - id: body\n          uses: script\n  - id: plain\n    uses: script\n",
    );
    let store = store_for(&wf, "sched2");
    let runner = TimedRunner::new(&[("body", 400), ("plain", 400)]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let (body_start, body_end) = runner.span("body");
    let (plain_start, plain_end) = runner.span("plain");
    assert!(
        plain_start < body_end && body_start < plain_end,
        "the loop and the plain step did not overlap"
    );
}

#[test]
fn concurrency_and_the_writer_gate_hold_across_a_loop_body_and_its_siblings() {
    let wf = build_wf(
        "steps:\n  - id: lp\n    loop:\n      max_iterations: 1\n      until: steps.body.exit == 'done'\n      steps:\n        - id: body\n          uses: tooler\n        - id: body2\n          uses: script\n  - id: plain\n    uses: tooler\n  - id: plain2\n    uses: script\n",
    );
    let store = store_for(&wf, "sched3");
    let mut runner = TimedRunner::new(&[
        ("body", 150),
        ("body2", 150),
        ("plain", 150),
        ("plain2", 150),
    ]);
    runner.writers = vec!["body".into(), "plain".into()];
    let budget = Budget {
        cost_usd: None,
        concurrency: 2,
    };
    let out = advance_with(&wf, &store, &runner, &budget);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert!(
        runner.max_inflight.load(Ordering::SeqCst) <= 2,
        "max in flight {}",
        runner.max_inflight.load(Ordering::SeqCst)
    );
    assert_eq!(runner.max_writer_overlap.load(Ordering::SeqCst), 1);
}

#[test]
fn a_step_whose_condition_turns_false_is_skipped_without_waiting_for_unrelated_steps() {
    // check ends done while slow runs: fix (when check failed) is skipped
    // and openpr runs right away, not after slow.
    let wf = build_wf(
        "steps:\n  - id: slow\n    uses: script\n  - id: check\n    uses: script\n  - id: fix\n    uses: script\n    needs: [check]\n    when: steps.check.exit == 'failed'\n  - id: openpr\n    uses: script\n    needs: [fix, check]\n    when: steps.check.exit == 'done' or steps.fix.exit == 'done'\n",
    );
    let store = store_for(&wf, "sched4");
    let runner = TimedRunner::new(&[("slow", 600), ("check", 10), ("openpr", 10)]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded, "paused: {:?}", out.paused);
    let (openpr_start, _) = runner.span("openpr");
    let (_, slow_end) = runner.span("slow");
    assert!(
        openpr_start < slow_end,
        "openpr waited for the unrelated slow step"
    );
}

/// Fails `body` after a pause; every other step succeeds at once.
struct FailingBodyRunner;

impl StepRunner for FailingBodyRunner {
    fn run(
        &self,
        step: &StepDef,
        _node: &NodeDef,
        _resolved: &keel::model::Resolved,
        _inputs: Value,
        _prompt: Option<String>,
        _session: Option<String>,
        _step_dir: PathBuf,
        _workdir: PathBuf,
    ) -> anyhow::Result<StepResult> {
        if step.id == "body" {
            std::thread::sleep(std::time::Duration::from_millis(200));
            anyhow::bail!("runner broke");
        }
        Ok(FakeRunner::ok(json!({})))
    }
}

#[test]
fn a_runner_error_still_records_the_steps_that_finished_beside_it() {
    let wf = build_wf(
        "steps:\n  - id: lp\n    loop:\n      max_iterations: 1\n      until: steps.body.exit == 'done'\n      steps:\n        - id: body\n          uses: script\n  - id: plain\n    uses: script\n",
    );
    let store = store_for(&wf, "sched5");
    let err = advance(
        &wf.lw,
        &store,
        &FailingBodyRunner,
        &run_ctx(&store),
        &DEFAULT_BUDGET,
    );
    assert!(err.is_err(), "the runner error reaches the caller");
    let recorded = store
        .events()
        .unwrap()
        .iter()
        .any(|e| matches!(e, Event::StepFinished { step, exit, .. } if step == "plain" && exit == "done"));
    assert!(
        recorded,
        "plain finished while the loop ran, so it must be recorded"
    );
}

#[test]
fn a_node_bodys_include_reaches_the_runner_prompt() {
    let wf = build_wf("steps:\n  - id: a\n    uses: noter\n    with: { ticket: KEEL-1 }\n");
    std::fs::create_dir_all(wf.lw.base_dir.join("shared")).unwrap();
    std::fs::write(
        wf.lw.base_dir.join("shared/rules.md"),
        "Rules for {{ inputs.ticket }}",
    )
    .unwrap();
    write_node(
        &wf.lw.base_dir,
        "noter",
        "---\ntype: agent\ninputs:\n  ticket: { type: string }\nexits: [done]\noutput_schema: { type: object }\n---\nWork.\n{% include \"shared/rules.md\" %}",
    );
    let lw = load_workflow_dir(&wf.lw.base_dir, None).expect("reload with the node");
    let wf = Wf { lw, ..wf };
    let store = store_for(&wf, "t18");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let prompt = runner.calls_for("a")[0].prompt.clone().unwrap();
    assert!(prompt.contains("Work."), "{prompt}");
    assert!(prompt.contains("Rules for KEEL-1"), "{prompt}");
}

#[test]
fn a_node_bodys_include_resolves_against_the_frozen_workflow_copy() {
    // store_for freezes the workflow; an edit to the live folder after that
    // must never reach a later step's prompt (planner.rs node_prompt).
    let wf = build_wf("steps:\n  - id: a\n    uses: noter\n    with: { ticket: KEEL-1 }\n");
    std::fs::create_dir_all(wf.lw.base_dir.join("shared")).unwrap();
    std::fs::write(
        wf.lw.base_dir.join("shared/rules.md"),
        "Rules for {{ inputs.ticket }}",
    )
    .unwrap();
    write_node(
        &wf.lw.base_dir,
        "noter",
        "---\ntype: agent\ninputs:\n  ticket: { type: string }\nexits: [done]\noutput_schema: { type: object }\n---\nWork.\n{% include \"shared/rules.md\" %}",
    );
    let lw = load_workflow_dir(&wf.lw.base_dir, None).expect("reload with the node");
    let wf = Wf { lw, ..wf };
    let store = store_for(&wf, "t19");
    // The live folder changes after the run's frozen copy was made.
    std::fs::write(
        wf.lw.base_dir.join("shared/rules.md"),
        "TAMPERED RULES for {{ inputs.ticket }}",
    )
    .unwrap();
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let prompt = runner.calls_for("a")[0].prompt.clone().unwrap();
    assert!(prompt.contains("Rules for KEEL-1"), "{prompt}");
    assert!(!prompt.contains("TAMPERED"), "{prompt}");
}

#[test]
fn a_step_runs_in_its_own_workdir() {
    let target = TempDir::new();
    let wf = build_wf(
        "steps:\n  - id: mk\n    uses: script\n  - id: a\n    uses: agent\n    needs: [mk]\n    workdir: \"{{ steps.mk.output.dir }}\"\n",
    );
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program(
        "mk",
        vec![FakeRunner::ok(
            json!({ "dir": target.as_ref().display().to_string() }),
        )],
    );
    let store = store_for(&wf, "wd1");
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(runner.calls_for("a")[0].workdir, target.as_ref());
}

#[test]
fn a_steps_own_workdir_wins_over_the_workflow_workdir() {
    let wf_dir = TempDir::new();
    let own = TempDir::new();
    let wf = build_wf(
        "workdir: \"{{ steps.ws.output.dir }}\"\nsteps:\n  - id: ws\n    uses: script\n  - id: a\n    uses: agent\n    needs: [ws]\n    workdir: \"{{ steps.ws.output.own }}\"\n",
    );
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program(
        "ws",
        vec![FakeRunner::ok(json!({
            "dir": wf_dir.as_ref().display().to_string(),
            "own": own.as_ref().display().to_string(),
        }))],
    );
    let store = store_for(&wf, "wd3");
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(runner.calls_for("a")[0].workdir, own.as_ref());
}

#[test]
fn a_step_whose_workdir_does_not_exist_fails_naming_it() {
    let wf = build_wf("steps:\n  - id: a\n    uses: agent\n    workdir: \"/no/such/dir\"\n");
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let store = store_for(&wf, "wd2");
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    runner.assert_never_ran("a");
    let output: Value = serde_json::from_str(
        &std::fs::read_to_string(store.steps_dir("a", 0).join("output.json")).unwrap(),
    )
    .unwrap();
    assert!(
        output["error"]
            .as_str()
            .unwrap()
            .contains("steps.a.workdir: directory /no/such/dir does not exist"),
        "error: {}",
        output["error"]
    );
    assert_eq!(
        store.read_state().unwrap()["steps"]["a"]["exit"],
        json!("failed")
    );
}
#[test]
fn a_question_parks_the_run_waiting_for_input() {
    let wf = build_wf(
        "steps:\n  - id: work\n    uses: agent\n  - id: next\n    uses: script\n    needs: [work]\n",
    );
    let store = store_for(&wf, "q1");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("work", vec![asks("Which db?", 0.25)]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingInput);
    assert!(matches!(out.paused, Some(PauseReason::Input { ref step }) if step == "work"));
    runner.assert_never_ran("next");
    let asked: Vec<_> = store
        .events()
        .unwrap()
        .into_iter()
        .filter_map(|e| match e {
            Event::StepQuestion {
                step,
                question,
                cost_usd,
                ..
            } => Some((step, question, cost_usd)),
            _ => None,
        })
        .collect();
    assert_eq!(
        asked,
        vec![("work".to_string(), "Which db?".to_string(), 0.25)]
    );
    assert_eq!(store.read_state().unwrap()["cost_usd"], json!(0.25));
}

#[test]
fn an_answer_relaunches_the_step_in_its_session_with_the_answer() {
    let wf = build_wf("steps:\n  - id: work\n    uses: agent\n");
    let store = store_for(&wf, "q2");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("work", vec![asks("Which db?", 0.0)]);
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    store
        .append(&Event::StepAnswered {
            step: "work".into(),
            iteration: 0,
            answer: "pg".into(),
        })
        .unwrap();
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let calls = runner.calls_for("work");
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[1].prompt.as_deref(),
        Some(keel::exec_pi::answer_prompt("pg").as_str())
    );
    assert!(calls[0].session.is_some());
    assert_eq!(calls[1].session, calls[0].session, "same pi session");
}

#[test]
fn a_question_inside_a_loop_does_not_use_up_an_iteration() {
    let wf = build_wf(
        "steps:\n  - id: build\n    loop:\n      max_iterations: 1\n      until: steps.verify.exit == 'done'\n      steps:\n        - id: implement\n          uses: agent\n        - id: verify\n          uses: script\n          needs: [implement]\n",
    );
    let store = store_for(&wf, "q3");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("implement", vec![asks("Which db?", 0.0)]);
    assert_eq!(
        advance_with(&wf, &store, &runner, &DEFAULT_BUDGET).status,
        RunStatus::WaitingInput
    );
    store
        .append(&Event::StepAnswered {
            step: "implement".into(),
            iteration: 1,
            answer: "pg".into(),
        })
        .unwrap();
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(
        out.status,
        RunStatus::Succeeded,
        "max_iterations: 1 still reaches until"
    );
    assert_eq!(
        store.read_state().unwrap()["steps"]["build"]["exit"],
        json!("done")
    );
    let iterations: Vec<u32> = store
        .events()
        .unwrap()
        .into_iter()
        .filter_map(|e| match e {
            Event::StepStarted {
                step, iteration, ..
            } if step == "implement" => Some(iteration),
            _ => None,
        })
        .collect();
    assert_eq!(iterations, vec![1, 1]);
}

#[test]
fn an_answer_given_in_the_moment_relaunches_without_parking() {
    let wf = build_wf("steps:\n  - id: work\n    uses: agent\n");
    let store = store_for(&wf, "q4");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("work", vec![asks("Which db?", 0.0)]);
    runner.answers = Mutex::new(vec!["sqlite".into()]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(
        runner.calls_for("work")[1].prompt.as_deref(),
        Some(keel::exec_pi::answer_prompt("sqlite").as_str())
    );
    assert!(
        store
            .events()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Event::StepAnswered { answer, .. } if answer == "sqlite"))
    );
}

#[test]
fn the_node_cost_limit_counts_every_segment_of_a_step() {
    let wf = pricey_wf();
    let store = store_for(&wf, "q5");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("work", vec![asks("Which db?", 0.6), priced(0.6)]);
    runner.answers = Mutex::new(vec!["pg".into()]);
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(
        store.read_state().unwrap()["steps"]["work"]["exit"],
        json!("exhausted")
    );
}

#[test]
fn a_question_is_not_asked_when_its_segment_used_up_the_run_budget_in_the_moment() {
    let wf = build_wf("steps:\n  - id: work\n    uses: agent\n");
    let store = store_for(&wf, "q-budget1");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("work", vec![asks("Which db?", 1.5)]);
    runner.answers = Mutex::new(vec!["pg".into()]);
    let out = advance_with(
        &wf,
        &store,
        &runner,
        &Budget {
            cost_usd: Some(1.0),
            concurrency: 4,
        },
    );
    assert_eq!(
        store.read_state().unwrap()["steps"]["work"]["exit"],
        json!("exhausted"),
        "the step finishes exhausted, it does not ask"
    );
    assert!(
        !store
            .events()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Event::StepQuestion { .. })),
        "the question is not recorded"
    );
    assert!(
        !runner.answers.lock().unwrap().is_empty(),
        "ask was never called"
    );
    assert_ne!(out.status, RunStatus::WaitingInput);
}

#[test]
fn a_question_is_not_asked_when_its_segment_used_up_the_run_budget_parked() {
    let wf = build_wf("steps:\n  - id: work\n    uses: agent\n");
    let store = store_for(&wf, "q-budget2");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("work", vec![asks("Which db?", 1.5)]);
    let out = advance_with(
        &wf,
        &store,
        &runner,
        &Budget {
            cost_usd: Some(1.0),
            concurrency: 4,
        },
    );
    assert_eq!(
        store.read_state().unwrap()["steps"]["work"]["exit"],
        json!("exhausted"),
        "the step finishes exhausted, it does not ask"
    );
    assert!(
        !store
            .events()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Event::StepQuestion { .. })),
        "the question is not recorded"
    );
    assert_ne!(
        out.status,
        RunStatus::WaitingInput,
        "the run does not park for an answer"
    );
}

#[test]
fn the_budget_rebuilt_on_resume_counts_the_asking_segment() {
    let wf = build_wf("steps:\n  - id: work\n    uses: agent\n");
    let store = store_for(&wf, "q-budget3");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("work", vec![asks("Which db?", 0.25), priced(0.5)]);
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    store
        .append(&Event::StepAnswered {
            step: "work".into(),
            iteration: 0,
            answer: "pg".into(),
        })
        .unwrap();
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    // The resumed advance's spent budget carries the asking segment's
    // cost into the run's finished cost.
    assert_eq!(store.read_state().unwrap()["cost_usd"], json!(0.75));
}

#[test]
fn the_node_cost_limit_counts_segments_recovered_from_the_event_log() {
    let wf = pricey_wf();
    let store = store_for(&wf, "q-budget4");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("work", vec![asks("Which db?", 0.6), priced(0.6)]);
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    store
        .append(&Event::StepAnswered {
            step: "work".into(),
            iteration: 0,
            answer: "pg".into(),
        })
        .unwrap();
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(
        store.read_state().unwrap()["steps"]["work"]["exit"],
        json!("exhausted")
    );
}

/// A one-step workflow whose step `work` uses the `pricey` node
/// (`limits: { cost_usd: 1 }`).
fn pricey_wf() -> Wf {
    let wf = build_wf("steps:\n  - id: work\n    uses: pricey\n");
    write_node(
        wf.lw.base_dir.as_path(),
        "pricey",
        "---\ntype: agent\ninputs: {}\nlimits: { cost_usd: 1 }\n---\nGo.",
    );
    Wf {
        lw: load_workflow_dir(&wf.lw.base_dir, None).unwrap(),
        ..wf
    }
}

#[test]
fn a_question_segment_over_the_node_cost_limit_finishes_exhausted_without_asking() {
    let wf = pricey_wf();
    let store = store_for(&wf, "q-node1");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("work", vec![asks("A?", 0.6), asks("B?", 0.6)]);
    runner.answers = Mutex::new(vec!["pg".into()]);
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(
        store.read_state().unwrap()["steps"]["work"]["exit"],
        json!("exhausted")
    );
    let questions: Vec<String> = store
        .events()
        .unwrap()
        .into_iter()
        .filter_map(|e| match e {
            Event::StepQuestion { question, .. } => Some(question),
            _ => None,
        })
        .collect();
    assert_eq!(questions, vec!["A?".to_string()], "B? is not recorded");
    assert_eq!(runner.asked.load(Ordering::SeqCst), 1, "B? is never asked");
}

#[test]
fn resume_from_drops_the_cost_of_the_discarded_question() {
    let wf = pricey_wf();
    let store = store_for(&wf, "q-node2");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("work", vec![asks("?", 0.6), priced(0.6)]);
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    store
        .append(&Event::StepInvalidated {
            step: "work".into(),
        })
        .unwrap();
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(
        store.read_state().unwrap()["steps"]["work"]["exit"],
        json!("done"),
        "the re-run's 0.6 alone is within the node's limit of 1"
    );
}

#[test]
fn resume_from_drops_a_pending_question() {
    let wf = build_wf("steps:\n  - id: work\n    uses: agent\n");
    let store = store_for(&wf, "q6");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("work", vec![asks("Which db?", 0.0)]);
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    store
        .append(&Event::StepInvalidated {
            step: "work".into(),
        })
        .unwrap();
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let calls = runner.calls_for("work");
    assert_eq!(
        calls[1].prompt.as_deref(),
        Some("Do the work."),
        "the node body again, no answer"
    );
    assert_ne!(calls[1].session, calls[0].session, "a new session");
}
#[test]
fn no_writer_starts_while_a_writer_waits_for_an_answer() {
    let wf = build_wf(
        "steps:\n  - id: w1\n    uses: tooler\n  - id: w2\n    uses: tooler\n  - id: r\n    uses: agent\n",
    );
    let store = store_for(&wf, "q-gate");
    // w1 started and asked; keel stopped before anything else ran.
    for e in [
        Event::StepStarted {
            step: "w1".into(),
            iteration: 0,
            attempt: 1,
            session: Some("s1".into()),
            model: None,
            thinking: None,
        },
        Event::StepQuestion {
            step: "w1".into(),
            iteration: 0,
            question: "?".into(),
            options: vec![],
            cost_usd: 0.0,
        },
    ] {
        store.append(&e).unwrap();
    }
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingInput);
    assert_eq!(runner.calls_for("r").len(), 1, "readers still run");
    runner.assert_never_ran("w2");
    runner.assert_never_ran("w1");

    store
        .append(&Event::StepAnswered {
            step: "w1".into(),
            iteration: 0,
            answer: "go".into(),
        })
        .unwrap();
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(runner.calls_for("w2").len(), 1);
}

#[test]
fn a_reader_waiting_for_an_answer_does_not_hold_back_writers() {
    let wf = build_wf("steps:\n  - id: q\n    uses: agent\n  - id: w\n    uses: tooler\n");
    let store = store_for(&wf, "q-reader");
    for e in [
        Event::StepStarted {
            step: "q".into(),
            iteration: 0,
            attempt: 1,
            session: Some("s1".into()),
            model: None,
            thinking: None,
        },
        Event::StepQuestion {
            step: "q".into(),
            iteration: 0,
            question: "?".into(),
            options: vec![],
            cost_usd: 0.0,
        },
    ] {
        store.append(&e).unwrap();
    }
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(runner.calls_for("w").len(), 1);
}

#[test]
fn a_writer_asking_holds_back_a_loop_whose_body_has_a_writer() {
    let wf = build_wf(
        "steps:\n  - id: w1\n    uses: tooler\n  - id: fix\n    loop:\n      max_iterations: 2\n      until: steps.edit.exit == 'done'\n      steps:\n        - id: edit\n          uses: tooler\n",
    );
    let store = store_for(&wf, "q-gate-loop");
    // w1 started and asked; keel stopped before anything else ran.
    for e in [
        Event::StepStarted {
            step: "w1".into(),
            iteration: 0,
            attempt: 1,
            session: Some("s1".into()),
            model: None,
            thinking: None,
        },
        Event::StepQuestion {
            step: "w1".into(),
            iteration: 0,
            question: "?".into(),
            options: vec![],
            cost_usd: 0.0,
        },
    ] {
        store.append(&e).unwrap();
    }
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingInput);
    runner.assert_never_ran("edit");
    assert!(
        store.read_state().unwrap()["steps"]["fix"]["exit"].is_null(),
        "the loop step has no exit while held"
    );

    store
        .append(&Event::StepAnswered {
            step: "w1".into(),
            iteration: 0,
            answer: "go".into(),
        })
        .unwrap();
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(runner.calls_for("edit").len(), 1);
    assert_eq!(runner.calls_for("w1").len(), 1, "w1 relaunches once");
}

#[test]
fn a_writer_asking_holds_back_a_foreach_whose_body_has_a_writer() {
    let wf = build_wf(
        "steps:\n  - id: w1\n    uses: tooler\n  - id: each\n    foreach:\n      items: \"['a']\"\n      steps:\n        - id: edit\n          uses: tooler\n",
    );
    let store = store_for(&wf, "q-gate-foreach");
    for e in [
        Event::StepStarted {
            step: "w1".into(),
            iteration: 0,
            attempt: 1,
            session: Some("s1".into()),
            model: None,
            thinking: None,
        },
        Event::StepQuestion {
            step: "w1".into(),
            iteration: 0,
            question: "?".into(),
            options: vec![],
            cost_usd: 0.0,
        },
    ] {
        store.append(&e).unwrap();
    }
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingInput);
    runner.assert_never_ran("edit");
    assert!(
        store.read_state().unwrap()["steps"]["each"]["exit"].is_null(),
        "the foreach step has no exit while held"
    );

    store
        .append(&Event::StepAnswered {
            step: "w1".into(),
            iteration: 0,
            answer: "go".into(),
        })
        .unwrap();
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(runner.calls_for("edit").len(), 1);
    assert_eq!(runner.calls_for("w1").len(), 1, "w1 relaunches once");
}

/// `step` (iteration `iteration`) started and asked; keel stopped before
/// anything else ran.
fn seed_question(store: &RunStore, step: &str, iteration: u32) {
    for e in [
        Event::StepStarted {
            step: step.into(),
            iteration,
            attempt: 1,
            session: Some("s1".into()),
            model: None,
            thinking: None,
        },
        Event::StepQuestion {
            step: step.into(),
            iteration,
            question: "?".into(),
            options: vec![],
            cost_usd: 0.0,
        },
    ] {
        store.append(&e).unwrap();
    }
}

fn answer(store: &RunStore, step: &str, iteration: u32) {
    store
        .append(&Event::StepAnswered {
            step: step.into(),
            iteration,
            answer: "go".into(),
        })
        .unwrap();
}

/// First advance parks on the question with `c` neither run nor ended;
/// after the answer the run succeeds and `c` ran.
fn assert_c_waits_for_the_answer(wf: &Wf, store: &RunStore, asking: &str, iteration: u32) {
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(wf, store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingInput);
    runner.assert_never_ran("c");
    assert!(
        store.read_state().unwrap()["steps"]["c"]["exit"].is_null(),
        "c is not skipped while what it reads waits on the answer"
    );

    answer(store, asking, iteration);
    let out = advance_with(wf, store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(runner.calls_for("c").len(), 1, "c runs after the answer");
}

#[test]
fn a_when_reading_a_writer_held_by_the_gate_waits_for_the_answer() {
    let wf = build_wf(
        "steps:\n  - id: w1\n    uses: tooler\n  - id: w2\n    uses: tooler\n  - id: c\n    uses: script\n    when: steps.w2.exit == 'done'\n",
    );
    let store = store_for(&wf, "q-when-gate");
    seed_question(&store, "w1", 0);
    assert_c_waits_for_the_answer(&wf, &store, "w1", 0);
}

#[test]
fn a_when_reading_the_asking_step_waits_for_the_answer() {
    let wf = build_wf(
        "steps:\n  - id: w1\n    uses: tooler\n  - id: c\n    uses: script\n    when: steps.w1.exit == 'done'\n",
    );
    let store = store_for(&wf, "q-when-asking");
    seed_question(&store, "w1", 0);
    assert_c_waits_for_the_answer(&wf, &store, "w1", 0);
}

#[test]
fn a_when_reading_a_step_that_needs_a_held_writer_waits_for_the_answer() {
    let wf = build_wf(
        "steps:\n  - id: w1\n    uses: tooler\n  - id: w2\n    uses: tooler\n  - id: x\n    uses: script\n    needs: [w2]\n  - id: c\n    uses: script\n    when: steps.x.exit == 'done'\n",
    );
    let store = store_for(&wf, "q-when-chain");
    seed_question(&store, "w1", 0);
    assert_c_waits_for_the_answer(&wf, &store, "w1", 0);
}

#[test]
fn a_when_reading_a_loop_parked_on_a_question_waits_for_the_answer() {
    let wf = build_wf(
        "steps:\n  - id: fix\n    loop:\n      max_iterations: 2\n      until: steps.ask.exit == 'done'\n      steps:\n        - id: ask\n          uses: agent\n  - id: c\n    uses: script\n    when: steps.fix.exit == 'done'\n",
    );
    let store = store_for(&wf, "q-when-loop");
    seed_question(&store, "ask", 1);
    assert_c_waits_for_the_answer(&wf, &store, "ask", 1);
}

#[test]
fn a_writer_that_asks_live_holds_back_the_writers_after_it() {
    let wf = build_wf(
        "steps:\n  - id: w1\n    uses: tooler\n  - id: r\n    uses: script\n  - id: w2\n    uses: tooler\n    needs: [r]\n",
    );
    let store = store_for(&wf, "q-gate-live");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("w1", vec![asks("?", 0.0)]);
    let out = advance_with(
        &wf,
        &store,
        &runner,
        &Budget {
            cost_usd: None,
            concurrency: 1,
        },
    );
    assert_eq!(out.status, RunStatus::WaitingInput);
    assert_eq!(runner.calls_for("r").len(), 1, "readers still run");
    runner.assert_never_ran("w2");
}

#[test]
fn a_writer_asking_in_one_loop_holds_back_a_sibling_loop_with_a_writer_body() {
    let wf = build_wf(
        "steps:\n  - id: l1\n    loop:\n      max_iterations: 1\n      until: steps.ask_w.exit == 'done'\n      steps:\n        - id: ask_w\n          uses: tooler\n  - id: l2\n    loop:\n      max_iterations: 1\n      until: steps.edit.exit == 'done'\n      steps:\n        - id: edit\n          uses: tooler\n",
    );
    let store = store_for(&wf, "q-gate-nested");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("ask_w", vec![asks("?", 0.0)]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingInput);
    runner.assert_never_ran("edit");
    assert!(
        store.read_state().unwrap()["steps"]["l2"]["exit"].is_null(),
        "the held loop has no exit"
    );

    answer(&store, "ask_w", 1);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(runner.calls_for("edit").len(), 1);
}

#[test]
fn an_answered_writer_relaunches_while_another_writer_still_asks() {
    let wf = build_wf("steps:\n  - id: a\n    uses: tooler\n  - id: b\n    uses: tooler\n");
    let store = store_for(&wf, "q-gate-answered");
    seed_question(&store, "a", 0);
    seed_question(&store, "b", 0);
    answer(&store, "a", 0);
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(
        runner.calls_for("a").len(),
        1,
        "a relaunches with its answer"
    );
    runner.assert_never_ran("b");
    assert_eq!(out.status, RunStatus::WaitingInput);
}

#[test]
fn a_when_reading_a_step_waiting_for_approval_waits_for_the_decision() {
    let wf = build_wf(
        "steps:\n  - id: gate\n    uses: approver\n  - id: c\n    uses: script\n    when: steps.gate.exit == 'done'\n",
    );
    let store = store_for(&wf, "q-when-approval");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("gate", vec![pending_approval()]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingInput);
    runner.assert_never_ran("c");
    assert!(
        store.read_state().unwrap()["steps"]["c"]["exit"].is_null(),
        "c is not skipped while the approval waits"
    );

    // The decision, as `keel approve` records it.
    std::fs::write(
        store.steps_dir("gate", 0).join("output.json"),
        r#"{"comment":null}"#,
    )
    .unwrap();
    store
        .append(&Event::StepFinished {
            step: "gate".into(),
            iteration: 0,
            exit: "done".into(),
            cost_usd: 0.0,
            usage: Value::Null,
        })
        .unwrap();
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(runner.calls_for("c").len(), 1, "c runs after the decision");
}

#[test]
fn resume_from_discards_an_answer_not_yet_used() {
    let wf = build_wf("steps:\n  - id: work\n    uses: agent\n");
    let store = store_for(&wf, "q-from-answer");
    seed_question(&store, "work", 0);
    store
        .append(&Event::StepAnswered {
            step: "work".into(),
            iteration: 0,
            answer: "pg".into(),
        })
        .unwrap();
    store
        .append(&Event::StepInvalidated {
            step: "work".into(),
        })
        .unwrap();
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    let calls = runner.calls_for("work");
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].prompt.as_deref(),
        Some("Do the work."),
        "the node body, not the discarded answer"
    );
    assert_ne!(calls[0].session.as_deref(), Some("s1"), "a new session");
}

#[test]
fn a_loop_whose_body_writer_was_answered_relaunches_while_another_writer_still_asks() {
    let wf = build_wf(
        "steps:\n  - id: l1\n    loop:\n      max_iterations: 1\n      until: steps.ask_w.exit == 'done'\n      steps:\n        - id: ask_w\n          uses: tooler\n  - id: b\n    uses: tooler\n",
    );
    let store = store_for(&wf, "q-gate-answered-loop");
    seed_question(&store, "ask_w", 1);
    seed_question(&store, "b", 0);
    answer(&store, "ask_w", 1);
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(
        runner.calls_for("ask_w").len(),
        1,
        "ask_w relaunches with its answer"
    );
    runner.assert_never_ran("b");
    assert_eq!(out.status, RunStatus::WaitingInput);
}

/// A workflow whose `result` step `out` is its only step, so nothing inside
/// it consumes an exit the runner gives it.
fn result_workflow() -> Wf {
    build_wf("result: out\nsteps:\n  - id: out\n    uses: script\n")
}

/// A step that finished with `exit` and an empty output.
fn exiting(exit: &str) -> StepResult {
    StepResult {
        exit: exit.into(),
        output: Some(json!({})),
        cost_usd: 0.0,
        usage: Value::Null,
        attempts: 1,
        pending: None,
    }
}

#[test]
fn a_top_level_run_parks_on_its_result_steps_unconsumed_exit() {
    let wf = result_workflow();
    let store = store_for(&wf, "result-top");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("out", vec![exiting("changes")]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingHuman);
}

#[test]
fn a_child_consumes_its_result_steps_exit() {
    let wf = result_workflow();
    let store = store_for(&wf, "result-child");
    store
        .append(&Event::ChildOf {
            run: "top-1".into(),
            step: "call".into(),
            iteration: 0,
        })
        .unwrap();
    store.snapshot_state().unwrap();
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("out", vec![exiting("changes")]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(
        store.read_state().unwrap()["steps"]["out"]["exit"],
        json!("changes")
    );
}

#[test]
fn a_child_still_parks_when_its_result_step_fails() {
    for exit in ["failed", "exhausted"] {
        let wf = result_workflow();
        let store = store_for(&wf, "result-child-failed");
        store
            .append(&Event::ChildOf {
                run: "top-1".into(),
                step: "call".into(),
                iteration: 0,
            })
            .unwrap();
        store.snapshot_state().unwrap();
        let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
        runner.program("out", vec![exiting(exit)]);
        let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
        assert_eq!(out.status, RunStatus::WaitingHuman, "exit {exit}");
    }
}

#[test]
fn a_child_parks_on_another_steps_exit_even_when_the_result_step_ran_done() {
    let wf = build_wf(
        "result: out\nsteps:\n  - id: out\n    uses: script\n  - id: side\n    uses: script\n",
    );
    let store = store_for(&wf, "result-child-side");
    store
        .append(&Event::ChildOf {
            run: "top-1".into(),
            step: "call".into(),
            iteration: 0,
        })
        .unwrap();
    store.snapshot_state().unwrap();
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("out", vec![exiting("done")]);
    runner.program("side", vec![exiting("changes")]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingHuman);
    assert!(matches!(out.paused, Some(PauseReason::Human { ref step, .. }) if step == "side"));
}
#[test]
fn a_loop_parks_when_its_body_reaches_a_writer_held_by_the_gate() {
    let wf = build_wf(
        "steps:\n  - id: l1\n    loop:\n      max_iterations: 1\n      until: steps.w2.exit == 'done'\n      steps:\n        - id: ask_w\n          uses: tooler\n        - id: w2\n          uses: tooler\n          needs: [ask_w]\n  - id: b\n    uses: tooler\n",
    );
    let store = store_for(&wf, "q-gate-loop-held-body");
    seed_question(&store, "ask_w", 1);
    seed_question(&store, "b", 0);
    answer(&store, "ask_w", 1);
    let runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingInput);
    assert_eq!(runner.calls_for("ask_w").len(), 1, "ask_w relaunches");
    runner.assert_never_ran("w2");
    assert!(
        store.read_state().unwrap()["steps"]["l1"]["exit"].is_null(),
        "the loop parks: no exit while its body writer is held"
    );

    answer(&store, "b", 0);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(runner.calls_for("w2").len(), 1, "w2 runs after b's answer");
}

/// A run that waits on a child on a human and also has a step of its own
/// nothing handled pauses on that step: the reason names what the run
/// itself needs, the child keeps waiting.
#[test]
fn a_failed_step_beside_a_child_waiting_on_a_human_is_the_pause_reason() {
    let wf = build_wf("steps:\n  - id: bad\n    uses: script\n  - id: call\n    workflow: leaf\n");
    let store = store_for(&wf, "w-mixed");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("bad", vec![failed_result()]);
    runner.program("call", vec![parked_child(true)]);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::WaitingHuman);
    match out.paused {
        Some(PauseReason::Human { step, exit }) => {
            assert_eq!((step.as_str(), exit.as_str()), ("bad", "tests_failed"));
        }
        other => panic!("expected Human pause, got {other:?}"),
    }
    assert_eq!(
        store.read_state().unwrap()["steps"]["call"]["exit"],
        Value::Null,
        "the step keeps waiting on its child"
    );
}

#[test]
fn a_loop_body_when_reads_its_own_iteration_not_the_previous_one() {
    // `b` reads `a` without needing it: in each iteration it waits for
    // that iteration's `a`. Iteration 1's `a` is done (b skips),
    // iteration 2's is `other` (b runs) — b must not decide iteration 2
    // on iteration 1's exit before `a` even ran.
    let wf = build_wf(
        "steps:\n  - id: l\n    loop:\n      max_iterations: 2\n      until: steps.b.exit == 'done'\n      steps:\n        - id: a\n          uses: script\n        - id: b\n          uses: script\n          when: steps.a.exit == 'other'\n",
    );
    let store = store_for(&wf, "loop-own-iteration");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    let other = StepResult {
        exit: "other".into(),
        ..FakeRunner::ok(json!({}))
    };
    runner.program("a", vec![FakeRunner::ok(json!({})), other]);
    runner.step_delay_ms.insert("a".into(), 100);
    advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(runner.calls_for("a").len(), 2);
    assert_eq!(
        runner.calls_for("b").len(),
        1,
        "b runs in iteration 2, on that iteration's `a`"
    );
    let b_finishes: Vec<(u32, String)> = store
        .events()
        .unwrap()
        .into_iter()
        .filter_map(|e| match e {
            Event::StepFinished {
                step,
                iteration,
                exit,
                ..
            } if step == "b" => Some((iteration, exit)),
            _ => None,
        })
        .collect();
    assert_eq!(
        b_finishes,
        vec![(1, "skipped".to_string()), (2, "done".to_string())]
    );
}

/// A runner whose step `a` is aborted (`keel abort` from another process)
/// while it runs.
struct AbortingRunner {
    root: PathBuf,
    calls: Mutex<Vec<String>>,
}

impl StepRunner for AbortingRunner {
    fn run(
        &self,
        step: &StepDef,
        _node: &NodeDef,
        _resolved: &keel::model::Resolved,
        _inputs: Value,
        _prompt: Option<String>,
        _session: Option<String>,
        _step_dir: PathBuf,
        _workdir: PathBuf,
    ) -> anyhow::Result<StepResult> {
        self.calls.lock().unwrap().push(step.id.clone());
        if step.id == "a" {
            RunStore {
                root: self.root.clone(),
            }
            .mark_aborted()?;
            // The abort killed the process: the step "failed".
            return Ok(StepResult {
                exit: "failed".into(),
                ..FakeRunner::ok(json!({}))
            });
        }
        Ok(FakeRunner::ok(json!({})))
    }
}

#[test]
fn an_aborted_run_launches_nothing_more_and_records_nothing() {
    let wf = build_wf(
        "steps:\n  - id: a\n    uses: script\n  - id: b\n    uses: script\n    needs: [a]\n    when: steps.a.exit == 'failed'\n",
    );
    let store = store_for(&wf, "aborted");
    let runner = AbortingRunner {
        root: store.root.clone(),
        calls: Mutex::new(Vec::new()),
    };
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Aborted);
    assert!(out.paused.is_none());
    assert_eq!(*runner.calls.lock().unwrap(), vec!["a".to_string()]);
    let events = store.events().unwrap();
    assert!(
        !events.iter().any(|e| matches!(
            e,
            Event::StepFinished { .. } | Event::RunFinished { .. } | Event::RunPaused { .. }
        )),
        "the aborted run records no finish nor pause: {events:?}"
    );
}

/// The position in the log of the first event `matches` accepts.
fn first_event(store: &RunStore, matches: impl Fn(&Event) -> bool) -> usize {
    store
        .events()
        .unwrap()
        .iter()
        .position(matches)
        .expect("event in the log")
}

#[test]
fn a_question_asked_in_the_moment_does_not_hold_up_its_siblings() {
    // `a` asks and the person takes 300 ms to answer; `b` and its
    // dependent `c` run meanwhile — they end before the answer lands.
    let wf = build_wf(
        "steps:\n  - id: a\n    uses: agent\n  - id: b\n    uses: script\n  - id: c\n    uses: script\n    needs: [b]\n",
    );
    let store = store_for(&wf, "ask-siblings");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("a", vec![asks("which db?", 0.0), FakeRunner::ok(json!({}))]);
    runner.answers = Mutex::new(vec!["pg".into()]);
    runner.ask_delay_ms = 300;
    runner.delay_ms = 10;
    runner.step_delay_ms.insert("b".into(), 50);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    assert_eq!(
        runner.calls_for("a").len(),
        2,
        "a relaunched after the answer"
    );
    let answered = first_event(&store, |e| matches!(e, Event::StepAnswered { .. }));
    let c_finished = first_event(
        &store,
        |e| matches!(e, Event::StepFinished { step, .. } if step == "c"),
    );
    assert!(
        c_finished < answered,
        "c ran while a's question waited: {:?}",
        store.events().unwrap()
    );
}

#[test]
fn a_writer_waiting_on_its_answer_holds_other_writers_back() {
    // w1 asks at once; w2, a writer too, becomes ready while the person
    // reads (after `s`): it starts only once the answer came.
    let wf = build_wf(
        "steps:\n  - id: w1\n    uses: tooler\n  - id: s\n    uses: script\n  - id: w2\n    uses: tooler\n    needs: [s]\n",
    );
    let store = store_for(&wf, "ask-writers");
    let mut runner = FakeRunner::new(FakeRunner::ok(json!({})));
    runner.program("w1", vec![asks("ok?", 0.0), FakeRunner::ok(json!({}))]);
    runner.answers = Mutex::new(vec!["yes".into()]);
    runner.ask_delay_ms = 300;
    runner.delay_ms = 10;
    runner.step_delay_ms.insert("s".into(), 50);
    let out = advance_with(&wf, &store, &runner, &DEFAULT_BUDGET);
    assert_eq!(out.status, RunStatus::Succeeded);
    let s_finished = first_event(
        &store,
        |e| matches!(e, Event::StepFinished { step, .. } if step == "s"),
    );
    let answered = first_event(&store, |e| matches!(e, Event::StepAnswered { .. }));
    let w2_started = first_event(
        &store,
        |e| matches!(e, Event::StepStarted { step, .. } if step == "w2"),
    );
    assert!(s_finished < answered, "s ran while w1 waited");
    assert!(answered < w2_started, "w2 waited for w1's answer");
}
