//! Property tests for the planner over random top-level DAGs of script
//! steps, against a reference model of the spec's execution semantics
//! (docs/specs/2026-12-09-keel-requirements.md, "Semántica de ejecución").

use common::{TempDir, write_script_node};
use keel::loader::{LoadedWorkflow, load_workflow_dir};
use keel::model::{NodeDef, Resolved, StepDef};
use keel::planner::{Budget, StepResult, StepRunner, advance};
use keel::run_store::{Event, RunStatus, RunStore};
use keel::template::RunCtx;
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Mutex;

mod common;

/// One generated step: its needs (indices of earlier steps, so the graph is
/// a DAG by construction), an optional `when` on one need's exit, and the
/// exit the runner returns for it.
#[derive(Debug, Clone)]
struct GenStep {
    needs: Vec<usize>,
    /// Some((need index, literal)): `when: steps.<need>.exit == '<literal>'`.
    when: Option<(usize, &'static str)>,
    exit: &'static str,
}

/// Exits a script node can map from `exit_codes` (spec "Nodo script"); the
/// runner reports any of them, `nope` stands for a non-`done` exit.
const EXITS: [&str; 2] = ["done", "nope"];
/// Literals a `when` compares against: the two exits plus the runtime's
/// `skipped` (spec D4).
const LITERALS: [&str; 3] = ["done", "nope", "skipped"];

fn dag() -> impl Strategy<Value = Vec<GenStep>> {
    // 1..=6 steps: enough for diamonds, fan-in and chains; the size limit
    // keeps each case (a workflow on disk) fast.
    (1usize..=6).prop_flat_map(|n| {
        let steps: Vec<_> = (0..n)
            .map(|i| {
                let needs = proptest::sample::subsequence((0..i).collect::<Vec<_>>(), 0..=i);
                (
                    needs,
                    any::<bool>(),
                    0usize..3,
                    0usize..2,
                    any::<prop::sample::Index>(),
                )
                    .prop_map(|(needs, has_when, lit, exit, pick)| {
                        let when = (has_when && !needs.is_empty())
                            .then(|| (needs[pick.index(needs.len())], LITERALS[lit]));
                        GenStep {
                            needs,
                            when,
                            exit: EXITS[exit],
                        }
                    })
            })
            .collect();
        steps
    })
}

fn id(i: usize) -> String {
    format!("s{i}")
}

fn yaml(steps: &[GenStep]) -> String {
    let mut y = String::from("steps:\n");
    for (i, s) in steps.iter().enumerate() {
        y += &format!("  - id: {}\n    uses: script\n", id(i));
        if !s.needs.is_empty() {
            let needs: Vec<_> = s.needs.iter().map(|&n| id(n)).collect();
            y += &format!("    needs: [{}]\n", needs.join(", "));
        }
        if let Some((n, lit)) = s.when {
            y += &format!("    when: steps.{}.exit == '{lit}'\n", id(n));
        }
    }
    y
}

/// Reference model: for each step, Some(exit) when it runs, None when
/// skipped. Spec: a step is eligible once every need ended; it runs when
/// its `when` is true, or, without `when`, when every need exited `done`.
fn model(steps: &[GenStep]) -> Vec<Option<&'static str>> {
    let mut out: Vec<Option<&'static str>> = Vec::new();
    for s in steps {
        let exit_of = |n: usize| out[n].unwrap_or("skipped");
        let runs = match s.when {
            Some((n, lit)) => exit_of(n) == lit,
            None => s.needs.iter().all(|&n| exit_of(n) == "done"),
        };
        out.push(runs.then_some(s.exit));
    }
    out
}

/// Spec: an exit other than done/skipped with no dependent that executed
/// parks the run in waiting_human; otherwise it succeeds.
fn model_status(steps: &[GenStep], ran: &[Option<&str>]) -> RunStatus {
    for (i, r) in ran.iter().enumerate() {
        if let Some(exit) = r
            && *exit != "done"
            && !steps
                .iter()
                .enumerate()
                .any(|(j, d)| d.needs.contains(&i) && ran[j].is_some())
        {
            return RunStatus::WaitingHuman;
        }
    }
    RunStatus::Succeeded
}

struct Runner {
    exits: BTreeMap<String, &'static str>,
    calls: Mutex<Vec<String>>,
}

impl Runner {
    fn new(steps: &[GenStep]) -> Self {
        Self {
            exits: steps
                .iter()
                .enumerate()
                .map(|(i, s)| (id(i), s.exit))
                .collect(),
            calls: Mutex::new(Vec::new()),
        }
    }
    fn calls(&self) -> BTreeSet<String> {
        let calls = self.calls.lock().unwrap();
        let set: BTreeSet<String> = calls.iter().cloned().collect();
        assert_eq!(
            set.len(),
            calls.len(),
            "a step ran twice in one advance: {calls:?}"
        );
        set
    }
}

impl StepRunner for Runner {
    fn run(
        &self,
        step: &StepDef,
        _node: &NodeDef,
        _resolved: &Resolved,
        _inputs: Value,
        _prompt: Option<String>,
        _session: Option<String>,
        _step_dir: PathBuf,
        _workdir: PathBuf,
    ) -> anyhow::Result<StepResult> {
        self.calls.lock().unwrap().push(step.id.clone());
        Ok(StepResult {
            exit: self.exits[&step.id].to_string(),
            output: Some(json!({ "by": step.id })),
            cost_usd: 0.0,
            usage: Value::Null,
            attempts: 1,
            pending: None,
        })
    }
}

struct Fixture {
    _dir: TempDir,
    _home: TempDir,
    lw: LoadedWorkflow,
    store: RunStore,
}

fn fixture(steps: &[GenStep]) -> Fixture {
    let dir = TempDir::new();
    let wf_dir = dir.as_ref().join("wf");
    std::fs::create_dir_all(wf_dir.join("nodes")).unwrap();
    std::fs::write(wf_dir.join("workflow.yaml"), yaml(steps)).unwrap();
    write_script_node(
        &wf_dir,
        "script",
        "true",
        "exit_codes: { 0: done, 1: nope }\n",
    );
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let home = TempDir::new();
    let store = RunStore::create(home.as_ref(), "pbt", "wf", &wf_dir, &wf_dir, &json!({})).unwrap();
    Fixture {
        _dir: dir,
        _home: home,
        lw,
        store,
    }
}

fn run(fx: &Fixture, runner: &Runner) -> RunStatus {
    let ctx = RunCtx {
        id: "pbt".into(),
        artifacts: fx.store.artifacts(),
        workdir: fx.store.artifacts(),
    };
    advance(
        &fx.lw,
        &fx.store,
        runner,
        &ctx,
        &Budget {
            cost_usd: None,
            concurrency: 4,
        },
    )
    .unwrap()
    .status
}

/// The steps `resume --from <from>` invalidates: it and every transitive
/// dependent (commands/resume.rs doc; spec CLI table for `--from`).
fn descendants(steps: &[GenStep], from: usize) -> BTreeSet<usize> {
    let mut set = BTreeSet::from([from]);
    for (i, s) in steps.iter().enumerate() {
        if s.needs.iter().any(|n| set.contains(n)) {
            set.insert(i);
        }
    }
    set
}

fn ran_ids(ran: &[Option<&str>], among: impl Fn(usize) -> bool) -> BTreeSet<String> {
    ran.iter()
        .enumerate()
        .filter(|(i, r)| r.is_some() && among(*i))
        .map(|(i, _)| id(i))
        .collect()
}

fn routing_matches_the_spec(steps: Vec<GenStep>) -> Result<(), TestCaseError> {
    let fx = fixture(&steps);
    let ran = model(&steps);
    let runner = Runner::new(&steps);
    let status = run(&fx, &runner);
    prop_assert_eq!(
        runner.calls(),
        ran_ids(&ran, |_| true),
        "yaml:\n{}",
        yaml(&steps)
    );
    prop_assert_eq!(
        status,
        model_status(&steps, &ran),
        "yaml:\n{}",
        yaml(&steps)
    );
    Ok(())
}

/// Spec "Interrupción"/D8: the event log is the source of truth; advancing
/// a settled run again re-runs nothing and reaches the same status.
fn advancing_a_settled_run_runs_nothing(steps: Vec<GenStep>) -> Result<(), TestCaseError> {
    let fx = fixture(&steps);
    let first = run(&fx, &Runner::new(&steps));
    let again = Runner::new(&steps);
    let status = run(&fx, &again);
    prop_assert_eq!(again.calls(), BTreeSet::new(), "yaml:\n{}", yaml(&steps));
    prop_assert_eq!(status, first);
    Ok(())
}

/// Spec CLI `resume --from`: re-runs that step and its descendants and
/// reuses the saved outputs of the rest; once that advance settles, the
/// run is settled like any other: a further advance (what `keel approve`
/// or a plain `keel resume` does) re-runs nothing.
fn resume_from_reruns_descendants_once(
    steps: Vec<GenStep>,
    from: usize,
) -> Result<(), TestCaseError> {
    let fx = fixture(&steps);
    let ran = model(&steps);
    let first = run(&fx, &Runner::new(&steps));
    let invalid = descendants(&steps, from);
    for &i in &invalid {
        fx.store
            .append(&Event::StepInvalidated { step: id(i) })
            .unwrap();
    }
    let second = Runner::new(&steps);
    let status = run(&fx, &second);
    prop_assert_eq!(
        second.calls(),
        ran_ids(&ran, |i| invalid.contains(&i)),
        "yaml:\n{}",
        yaml(&steps)
    );
    prop_assert_eq!(status, first);
    let third = Runner::new(&steps);
    run(&fx, &third);
    prop_assert_eq!(
        third.calls(),
        BTreeSet::new(),
        "from s{}; yaml:\n{}",
        from,
        yaml(&steps)
    );
    Ok(())
}

proptest! {
    #[test]
    fn pbt_routing_matches_the_spec(steps in dag()) {
        routing_matches_the_spec(steps)?;
    }

    #[test]
    fn pbt_advancing_a_settled_run_runs_nothing(steps in dag()) {
        advancing_a_settled_run_runs_nothing(steps)?;
    }

    #[test]
    fn pbt_resume_from_reruns_descendants_once(steps in dag(), from in any::<prop::sample::Index>()) {
        let from = from.index(steps.len());
        resume_from_reruns_descendants_once(steps, from)?;
    }
}
