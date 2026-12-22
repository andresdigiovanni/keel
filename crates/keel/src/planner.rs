use crate::model::{ForeachDef, NodeDef, Resolved, StepDef, resolve_step};
use crate::run_store::{Event, RunStatus, RunStore, Stop};
use crate::template::{
    Ctx, ForeachCtx, LoopCtx, RunCtx, eval_expr, eval_value, lone_expression,
    referenced_previous_steps, referenced_steps, render_body, render_strict, render_value,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

/// Run-wide spending/parallelism envelope.
pub struct Budget {
    pub cost_usd: Option<f64>,
    pub concurrency: u32,
}

/// How a step is actually executed. The planner never spawns pi or shells
/// itself: `RealRunner` (commands/run) composes the executors behind this
/// trait, and tests drive a fake.
pub trait StepRunner: Sync {
    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        step: &StepDef,
        node: &NodeDef,
        resolved: &Resolved,
        inputs: Value,
        prompt: Option<String>,
        session: Option<String>,
        step_dir: PathBuf,
        workdir: PathBuf,
    ) -> Result<StepResult>;

    /// A step ended asking the person a question: `Some(answer)` answers
    /// in the moment (the step relaunches without parking); `None` leaves
    /// the step waiting, which parks the run in `waiting_input`. Called on
    /// a thread of its own, one question at a time: the other steps go on
    /// while it waits.
    fn ask(&self, _step: &str, _question: &crate::exec_pi::Question) -> Result<Option<String>> {
        Ok(None)
    }

    /// Run (or continue) the workflow `call.name` for `step`. The default
    /// refuses: a runner that runs workflow steps overrides it.
    fn run_workflow(&self, _step: &StepDef, _call: WorkflowCall) -> Result<StepResult> {
        anyhow::bail!("this runner cannot run workflow steps")
    }
}

#[derive(Clone)]
pub struct StepResult {
    pub exit: String,
    pub output: Option<Value>,
    pub cost_usd: f64,
    pub usage: Value,
    pub attempts: u32,
    pub pending: Option<Pending>,
}

impl StepResult {
    /// A step that failed before it ran, with what it records as output.
    pub(crate) fn failed(output: Option<Value>) -> Self {
        StepResult {
            exit: "failed".into(),
            output,
            cost_usd: 0.0,
            usage: Value::Null,
            attempts: 1,
            pending: None,
        }
    }
}

/// What a workflow step runs with.
#[derive(Debug, Clone)]
pub struct WorkflowCall {
    /// The workflow to run.
    pub name: String,
    /// The step's rendered `with:`.
    pub inputs: Value,
    /// The step's iteration (0 at the top level), as `Scope::step_iteration`.
    pub iteration: u32,
    /// The directory the step runs in: the child's launch directory.
    pub workdir: PathBuf,
    /// What the run's budget has left when the step launches; `None` without
    /// a limit.
    pub cost_cap: Option<f64>,
    /// Whether the step may park waiting on the child; false inside a foreach.
    pub may_wait: bool,
}

#[derive(Debug, Clone)]
pub enum Pending {
    Approval {
        output: Value,
    },
    /// An agent's `keel_ask` question: the step waits for the person's
    /// answer, which relaunches it in its session with the answer as its
    /// prompt (`exec_pi::answer_prompt`).
    Question(crate::exec_pi::Question),
    /// The run of the workflow the step called is parked; `human` when it
    /// waits on a human (`waiting_human`) rather than on input.
    Child {
        human: bool,
    },
}

#[derive(Debug)]
pub enum PauseReason {
    Input { step: String },
    Human { step: String, exit: String },
}

pub struct AdvanceOutcome {
    pub status: RunStatus,
    pub paused: Option<PauseReason>,
}

/// Per-step progress. `Awaiting` marks an approval parked mid-run; its
/// decision lands as a `StepFinished` event via `keel approve`. `Asking`
/// marks a question parked mid-run; the person's answer lands as a
/// `StepAnswered` event via `keel answer` (or the TTY prompt), which puts
/// the step back pending, to relaunch in its session. `Asking` also marks
/// a workflow step whose child run is parked; it relaunches through the
/// runner on the next advance.
#[derive(Clone, Debug)]
enum StepState {
    // "Not yet run": absent from the map or explicitly Pending (a resumed
    // interrupted step re-enters this state).
    #[allow(dead_code)]
    Pending,
    Awaiting,
    /// A question waits for the person's answer; `writer` is whether the
    /// asking agent may write or edit: while such a step waits, no writer
    /// agent launches (one already in flight, e.g. queued on the writers
    /// mutex, is not stopped).
    Asking {
        writer: bool,
    },
    Finished {
        exit: String,
        output: Value,
        // Carried for state.json derivation; read by later tasks (12) via
        // the event log, but kept here for run introspection.
        #[allow(dead_code)]
        attempts: u32,
        #[allow(dead_code)]
        cost_usd: f64,
        #[allow(dead_code)]
        usage: Value,
    },
    Skipped,
}

impl StepState {
    fn exit(&self) -> Option<&str> {
        match self {
            StepState::Finished { exit, .. } => Some(exit),
            StepState::Skipped => Some("skipped"),
            _ => None,
        }
    }

    fn output(&self) -> &Value {
        match self {
            StepState::Finished { output, .. } => output,
            _ => &Value::Null,
        }
    }

    fn done(&self) -> bool {
        matches!(self, StepState::Finished { exit, .. } if exit == "done")
    }

    /// Finished (any exit) or skipped: dependencies can proceed.
    fn ended(&self) -> bool {
        matches!(self, StepState::Finished { .. } | StepState::Skipped)
    }
}

/// What a settled, pending step does next (see `Planner::condition`).
enum Condition {
    Run,
    Skip,
    /// Its `when` failed while a step it reads has yet to end: it runs or
    /// skips once that step ends, and skips if nothing else can run first.
    Wait,
    /// Its `when` failed to evaluate: the step fails with this error.
    Fail(String),
}

/// A set of sibling steps: the workflow top level, a loop body on a given
/// iteration, or one item of a foreach body.
#[derive(Clone)]
struct Scope {
    steps: Vec<StepDef>,
    /// Some(loop step id) when this scope is that loop's body.
    loop_of: Option<String>,
    iteration: u32,
    /// Some when this scope is one item of a foreach body.
    item: Option<ItemFrame>,
}

/// The foreach element a scope runs for.
#[derive(Clone)]
struct ItemFrame {
    value: Value,
    /// Position of `value` in the foreach's list, from 0.
    index: u32,
}

impl Scope {
    /// The iteration a step of this scope records: its loop's, its foreach
    /// item's position + 1, or 0 at the top level.
    fn step_iteration(&self) -> u32 {
        match (&self.loop_of, &self.item) {
            (Some(_), _) => self.iteration,
            (None, Some(item)) => item.index + 1,
            (None, None) => 0,
        }
    }
}

pub fn advance(
    lw: &crate::loader::LoadedWorkflow,
    store: &RunStore,
    runner: &dyn StepRunner,
    run_ctx: &RunCtx,
    budget: &Budget,
) -> Result<AdvanceOutcome> {
    // The run's workflow inputs live in the store (inputs.json, written by
    // RunStore::create): templates see them as `inputs`.
    let wf_inputs = store
        .read_state()
        .ok()
        .and_then(|s| s.get("inputs").cloned())
        .unwrap_or(Value::Null);
    let (done_tx, done_rx) = mpsc::channel::<Finished>();
    let mut planner = Planner {
        lw,
        store,
        runner,
        run_ctx: run_ctx.clone(),
        called: crate::calls::called(lw, &crate::loader::WorkflowSource::frozen(&store.root)),
        budget: Budget {
            cost_usd: budget.cost_usd,
            concurrency: budget.concurrency.max(1),
        },
        wf_inputs,
        states: BTreeMap::new(),
        sessions: BTreeMap::new(),
        launches: 0,
        parked_loops: BTreeSet::new(),
        unhandled_in_loop: None,
        spent: 0.0,
        out_of_budget: Arc::new(AtomicBool::new(false)),
        slots: Arc::new(Mutex::new(0)),
        writers: Arc::new(Mutex::new(())),
        launch_dir_steps: lw.def.launch_dir_steps(),
        answers: BTreeMap::new(),
        segment_cost: BTreeMap::new(),
        human_children: BTreeSet::new(),
        done_tx,
        done_rx,
        ask_tx: None,
        in_flight: BTreeSet::new(),
    };
    planner.recover_from_events();
    // Budget already spent in earlier advances (resume) counts from the
    // event log so a resumed run does not get a fresh budget.
    planner.spent = planner
        .store
        .events()
        .unwrap_or_default()
        .iter()
        .filter_map(|e| match e {
            Event::StepFinished { cost_usd, .. }
            | Event::StepQuestion { cost_usd, .. }
            | Event::StepInterrupted { cost_usd, .. } => Some(*cost_usd),
            _ => None,
        })
        .sum();
    // An advance that starts over the budget launches nothing: the limit
    // was crossed before, not only once a step of this advance finishes.
    if let Some(limit) = planner.budget.cost_usd
        && planner.spent > limit
    {
        planner.out_of_budget.store(true, Ordering::SeqCst);
    }

    let top = Scope {
        steps: lw.def.steps.clone(),
        loop_of: None,
        iteration: 0,
        item: None,
    };
    // Questions are asked on a thread of their own (see `Ask`), one at a
    // time, so the coordinator goes on launching and recording the other
    // steps while a person reads and answers.
    let (ask_tx, ask_rx) = mpsc::channel::<Ask>();
    planner.ask_tx = Some(ask_tx);
    let answers_tx = planner.done_tx.clone();
    std::thread::scope(|s| {
        s.spawn(move || {
            for ask in ask_rx {
                let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    runner.ask(&ask.step.id, &ask.question)
                }))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("asking step {} panicked", ask.step.id)));
                let _ = answers_tx.send(Finished {
                    scope: ask.scope,
                    step: ask.step,
                    iteration: ask.iteration,
                    outcome: Outcome::Answered(answer),
                });
            }
        });
        let outcome = planner.run_scope(&top).and_then(|()| planner.finish());
        // The asker ends with its channel: every question it took was
        // answered before the scopes settled (each one is in flight).
        planner.ask_tx = None;
        outcome
    })
}

struct Planner<'a> {
    lw: &'a crate::loader::LoadedWorkflow,
    store: &'a RunStore,
    runner: &'a dyn StepRunner,
    run_ctx: RunCtx,
    budget: Budget,
    /// The run's workflow inputs (from the store), seen by templates.
    wf_inputs: Value,
    /// The workflows this run's `workflow:` steps call, from its frozen
    /// copy: tells which of those steps are writers.
    called: crate::calls::Called,
    /// step key (loop bodies are `id.iteration`) -> state.
    states: BTreeMap<String, StepState>,
    /// step key -> the pi session keel assigned the step's latest launch
    /// (agent steps), as its `StepStarted` recorded it.
    sessions: BTreeMap<String, String>,
    /// Agent launches so far in the run; numbers new session ids.
    launches: u32,
    /// Keys of loop steps whose body parked the run on this advance (an
    /// awaiting approval or an unhandled exit): never launched again.
    parked_loops: BTreeSet<String>,
    /// The first unhandled `(step, exit)` a loop body parked on.
    unhandled_in_loop: Option<(String, String)>,
    spent: f64,
    out_of_budget: Arc<AtomicBool>,
    /// Steps running right now, across every scope of the advance (loop
    /// bodies and foreach items included): at most `budget.concurrency`.
    slots: Arc<Mutex<u32>>,
    /// Held by an agent with `write` or `edit` while it runs: two never
    /// overlap, wherever they sit in the workflow.
    writers: Arc<Mutex<()>>,
    /// Steps that run in the launch directory although `workdir:` is set.
    launch_dir_steps: BTreeSet<String>,
    /// step key -> the answer the step relaunches with (answered, not yet
    /// relaunched).
    answers: BTreeMap<String, String>,
    /// step key -> cost of the step's earlier segments (each ended in a
    /// question).
    segment_cost: BTreeMap<String, f64>,
    /// Keys of steps whose child run waits on a human (`waiting_human`).
    human_children: BTreeSet<String>,
    /// Where every worker reports the plain step it finished, whichever
    /// scope launched it: a loop or foreach running on the coordinator
    /// records the steps its enclosing scope launched as they end, not once
    /// it returns.
    done_tx: mpsc::Sender<Finished>,
    done_rx: mpsc::Receiver<Finished>,
    /// Where a step's question goes to be asked, off the coordinator; its
    /// answer comes back on `done_rx`. `None` outside `advance`'s scope.
    ask_tx: Option<mpsc::Sender<Ask>>,
    /// Keys of the plain steps running now, across every scope.
    in_flight: BTreeSet<String>,
}

/// A plain step a worker thread finished, sent back to the coordinator.
/// What a worker reports: a step it ran, or the person's answer to the
/// question a step asked.
enum Outcome {
    Ran(Result<StepResult>),
    /// `Some(answer)` answered in the moment; `None` leaves the step
    /// waiting (no terminal, stdin ended, or the run was aborted).
    Answered(Result<Option<String>>),
}

/// A step's question, for the asker thread to put to the person.
struct Ask {
    scope: Scope,
    step: StepDef,
    iteration: u32,
    question: crate::exec_pi::Question,
}

struct Finished {
    /// The scope that launched the step.
    scope: Scope,
    step: StepDef,
    iteration: u32,
    outcome: Outcome,
}

/// Everything a worker thread needs to run one step, snapshotted before the
/// threads start so they never borrow the planner.
struct StepJob {
    writer: bool,
    node: Option<NodeDef>,
    resolved: Option<Resolved>,
    session: Option<String>,
    step_dir: PathBuf,
    /// The workflow call a `workflow:` step runs; `None` for every other
    /// step.
    call: Option<WorkflowCall>,
    /// Err: the step's directory, `with:` or node body did not render; the
    /// step fails with this message instead of running.
    start: std::result::Result<Start, String>,
    iteration: u32,
}

/// What a step runs with once its templates rendered.
struct Start {
    workdir: PathBuf,
    inputs: Value,
    prompt: Option<String>,
}

impl<'a> Planner<'a> {
    // ---------------------------------------------------------------- state

    /// Rebuild state from the event log: finished steps keep their exits and
    /// outputs (from steps/<id>/output.json); a `StepStarted` without
    /// `StepFinished` is an interrupted step — it runs again on resume.
    fn recover_from_events(&mut self) {
        // Events replay in order. `keel resume --from` emits StepInvalidated
        // (step + dependents): it drops what the step finished before it,
        // every iteration included, so the step runs again; a finish logged
        // after it (the re-run) stands.
        for ev in self.store.events().unwrap_or_default() {
            match ev {
                Event::StepInvalidated { step } => {
                    let prefix = format!("{step}.");
                    let kept = |key: &String| {
                        key != &step
                            && !key
                                .strip_prefix(&prefix)
                                .is_some_and(|n| n.parse::<u32>().is_ok())
                    };
                    self.states.retain(|key, _| kept(key));
                    self.sessions.retain(|key, _| kept(key));
                    self.answers.retain(|k, _| kept(k));
                    self.segment_cost.retain(|k, _| kept(k));
                }
                Event::StepFinished {
                    step,
                    exit,
                    cost_usd,
                    usage,
                    iteration,
                } => {
                    let output = self.read_output(&step, iteration);
                    let key = key_of(&step, iteration);
                    // A skip is recovered as a skip, as `skip_step` left
                    // it: a skipped dependent never consumes an exit.
                    let state = if exit == "skipped" {
                        StepState::Skipped
                    } else {
                        StepState::Finished {
                            exit,
                            output,
                            attempts: 1,
                            cost_usd,
                            usage,
                        }
                    };
                    self.states.insert(key.clone(), state);
                    self.answers.remove(&key);
                    self.segment_cost.remove(&key);
                }
                // An unfinished step stays pending (it may already be);
                // its session is the one a relaunch continues.
                Event::StepStarted {
                    step,
                    iteration,
                    session: Some(session),
                    ..
                } => {
                    self.launches += 1;
                    self.sessions.insert(key_of(&step, iteration), session);
                }
                // The step asked and waits: its asking segments' cost is
                // already accumulated here; the run parks when nothing
                // else can advance.
                Event::StepQuestion {
                    step,
                    iteration,
                    cost_usd,
                    ..
                } => {
                    let key = key_of(&step, iteration);
                    *self.segment_cost.entry(key.clone()).or_default() += cost_usd;
                    let writer = self
                        .lw
                        .def
                        .find_step(&step)
                        .is_some_and(|s| self.is_writer(s));
                    self.states.insert(key, StepState::Asking { writer });
                }
                // The step is still to run; what its cut-off execution
                // spent counts towards its limit.
                Event::StepInterrupted {
                    step,
                    iteration,
                    cost_usd,
                    ..
                } => {
                    *self
                        .segment_cost
                        .entry(key_of(&step, iteration))
                        .or_default() += cost_usd;
                }
                // The person answered: the step is pending again and
                // relaunches with the answer as its prompt.
                Event::StepAnswered {
                    step,
                    iteration,
                    answer,
                } => {
                    let key = key_of(&step, iteration);
                    self.states.remove(&key);
                    self.answers.insert(key, answer);
                }
                _ => {}
            }
        }
    }

    fn read_output(&self, step: &str, iteration: u32) -> Value {
        let path = self.store.steps_dir(step, iteration).join("output.json");
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|body| serde_json::from_str(&body).ok())
            .unwrap_or(Value::Null)
    }

    // ------------------------------------------------------------ scheduling

    /// Run one scope to settlement.
    fn run_scope(&mut self, scope: &Scope) -> Result<()> {
        self.run_scopes(std::slice::from_ref(scope), None)
    }

    /// Run sibling scopes (the items of a foreach, or a single scope) to
    /// settlement together: launch each step as soon as it is eligible,
    /// under the run's one concurrency limit and writer gate, skip
    /// `when`-false steps, run loop and foreach steps. With a `window`,
    /// only the scopes with fewer than it unsettled predecessors are
    /// considered each turn (a foreach's `concurrency`).
    ///
    /// Plain steps run on worker threads and report back over the run's one
    /// channel; the coordinator records each result as it arrives and
    /// launches what it made eligible, without waiting for unrelated steps.
    /// Loop and foreach steps run on the coordinator, after the plain steps
    /// eligible with them were launched, so those run alongside the loop;
    /// while it runs, the loop's own scopes record those steps as they end.
    /// `mine` holds the keys this call launched and has not recorded yet:
    /// it returns only once they are recorded.
    fn run_scopes(&mut self, scopes: &[Scope], window: Option<usize>) -> Result<()> {
        let mut mine: BTreeSet<String> = BTreeSet::new();
        std::thread::scope(|s| -> Result<()> {
            let outcome = (|| -> Result<()> {
                loop {
                    while let Ok(done) = self.done_rx.try_recv() {
                        self.record_finished(done)?;
                    }
                    mine.retain(|key| self.in_flight.contains(key));
                    // `keel abort` marked the run: launch nothing, settle
                    // nothing more (each record drops its result).
                    if self.store.is_aborted() || self.out_of_budget.load(Ordering::SeqCst) {
                        // Launch nothing more; settle what is running.
                        self.settle(&mut mine)?;
                        return Ok(());
                    }

                    // A foreach's `concurrency` (spec): scope *i* is admitted
                    // while fewer than `window` earlier scopes are unsettled
                    // (a scope is settled when none of its steps is pending or
                    // in flight), so items start in list order. No window
                    // admits every scope.
                    let admitted: Vec<bool> = match window {
                        None => vec![true; scopes.len()],
                        Some(n) => {
                            let mut unsettled_before = 0;
                            scopes
                                .iter()
                                .map(|scope| {
                                    let unsettled = scope.steps.iter().any(|s| {
                                        self.is_pending(s, scope)
                                            || self.in_flight.contains(&self.key(&s.id, scope))
                                    });
                                    let admit = unsettled_before < n;
                                    unsettled_before += usize::from(unsettled);
                                    admit
                                })
                                .collect()
                        }
                    };

                    // Settle what no longer depends on anything running: a
                    // `when` that fails to evaluate fails its step with the
                    // error, as a `with:` that fails to render does (never a
                    // skip), and a false condition skips its step now, so what
                    // waits on it is not held back by unrelated steps in flight.
                    let mut settled_any = false;
                    for (scope, &admit) in scopes.iter().zip(&admitted) {
                        if !admit {
                            continue;
                        }
                        for step in &scope.steps {
                            if !(self.is_pending(step, scope)
                                && !self.in_flight.contains(&self.key(&step.id, scope))
                                && self.needs_settled(step, scope))
                            {
                                continue;
                            }
                            match self.condition(step, scope) {
                                Condition::Fail(error) => {
                                    self.fail_step(step, scope, error)?;
                                    settled_any = true;
                                }
                                Condition::Skip
                                    if !(step.loop_.is_some()
                                        && self
                                            .parked_loops
                                            .contains(&self.key(&step.id, scope))) =>
                                {
                                    self.skip_step(step, scope);
                                    settled_any = true;
                                }
                                _ => {}
                            }
                        }
                    }
                    if settled_any {
                        continue;
                    }

                    let launchable: Vec<(usize, StepDef)> = scopes
                        .iter()
                        .zip(&admitted)
                        .enumerate()
                        .filter(|(_, (_, admitted))| **admitted)
                        .flat_map(|(si, (scope, _))| {
                            scope
                                .steps
                                .iter()
                                .filter(|s| {
                                    let key = self.key(&s.id, scope);
                                    self.is_pending(s, scope)
                                        && !self.in_flight.contains(&key)
                                        && !(s.loop_.is_some() && self.parked_loops.contains(&key))
                                        && self.eligible(s, scope)
                                        && !self.held_by_gate(s, scope)
                                })
                                .map(move |s| (si, s.clone()))
                        })
                        .collect();

                    if launchable.is_empty() {
                        if !mine.is_empty() {
                            let done = self.done_rx.recv().expect("the planner holds a sender");
                            self.record_finished(done)?;
                            continue;
                        }
                        // Nothing can run: a step whose condition is false is
                        // skipped, and so is one still waiting on a step its
                        // `when` reads, which cannot end before it in this scope
                        // — unless that step waits on a person (directly or
                        // through what it waits on): it ends after the answer
                        // or decision, so the step stays pending and the run
                        // parks.
                        let mut skipped_any = false;
                        for (scope, &admit) in scopes.iter().zip(&admitted) {
                            if !admit {
                                continue;
                            }
                            for step in &scope.steps {
                                if self.is_pending(step, scope)
                                    && self.needs_settled(step, scope)
                                    && match self.condition(step, scope) {
                                        Condition::Skip => true,
                                        Condition::Wait => !self.reads_input_bound(
                                            step,
                                            scope,
                                            &mut BTreeSet::new(),
                                        ),
                                        _ => false,
                                    }
                                {
                                    self.skip_step(step, scope);
                                    skipped_any = true;
                                }
                            }
                        }
                        if skipped_any {
                            continue;
                        }
                        return Ok(());
                    }

                    let (plain, nested): (Vec<_>, Vec<_>) = launchable
                        .into_iter()
                        .partition(|(_, s)| s.loop_.is_none() && s.foreach.is_none());
                    for (si, step) in plain {
                        let scope = &scopes[si];
                        let session = self.session_for(&step, scope);
                        if let Some(id) = &session {
                            self.sessions.insert(self.key(&step.id, scope), id.clone());
                        }
                        let job = self.step_job(&step, scope, session);
                        // The relaunch consumed the answer.
                        self.answers.remove(&self.key(&step.id, scope));
                        // The slot first, so the step's clock starts when it
                        // can run, not while it waits; then StepStarted BEFORE
                        // the attempts run: a kill -9 leaves the in-flight
                        // step recorded (live output + resume).
                        self.acquire_slot()?;
                        // An agent step names the model and thinking it
                        // starts with; script and approval steps have none.
                        let (model, thinking) = match (&job.node, &job.resolved) {
                            (Some(NodeDef::Agent(_)), Some(resolved)) => {
                                (Some(resolved.model.clone()), resolved.thinking.clone())
                            }
                            _ => (None, None),
                        };
                        // From its StepStarted on, the `attempt-*` files of
                        // an agent step are this execution's only.
                        if matches!(job.node, Some(NodeDef::Agent(_))) {
                            crate::exec_pi::keep_earlier_attempts(&job.step_dir)?;
                        }
                        let _ = self.store.append(&Event::StepStarted {
                            step: step.id.clone(),
                            iteration: job.iteration,
                            attempt: 1,
                            session: job.session.clone(),
                            model,
                            thinking,
                        });
                        let key = self.key(&step.id, scope);
                        self.in_flight.insert(key.clone());
                        mine.insert(key);
                        let (tx, runner, slots, writers, scope) = (
                            self.done_tx.clone(),
                            self.runner,
                            self.slots.clone(),
                            self.writers.clone(),
                            scope.clone(),
                        );
                        s.spawn(move || {
                            // Whatever happens in the job — a panic
                            // included, even outside the runner — the slot
                            // is released and the coordinator hears back:
                            // it waits on this channel, and a worker that
                            // never reports would hang the run.
                            let result =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    run_job(runner, &step, &job, &writers)
                                }))
                                .unwrap_or_else(|_| {
                                    Err(anyhow::anyhow!("step {} panicked", step.id))
                                });
                            release_slot(&slots);
                            let _ = tx.send(Finished {
                                scope,
                                step,
                                iteration: job.iteration,
                                outcome: Outcome::Ran(result),
                            });
                        });
                    }
                    for (si, step) in nested {
                        // A loop or foreach run before this one may have
                        // parked on a writer's question: this one stays
                        // pending rather than run a body whose writers
                        // the gate holds.
                        if self.held_by_gate(&step, &scopes[si]) {
                            continue;
                        }
                        if let Some(l) = &step.loop_ {
                            self.execute_loop(&step, l, &scopes[si])?;
                        } else if let Some(f) = &step.foreach {
                            self.execute_foreach(&step, f, &scopes[si])?;
                        }
                    }
                }
            })();
            // An error leaves the run to be resumed: record what finished
            // beside it first, so those steps do not run again.
            if outcome.is_err() {
                // The error may come from recording one of `mine` (a runner
                // error): it is out of `in_flight` already, nothing to wait on.
                mine.retain(|key| self.in_flight.contains(key));
                while !mine.is_empty() {
                    let done = self.done_rx.recv().expect("the planner holds a sender");
                    let _ = self.record_finished(done);
                    mine.retain(|key| self.in_flight.contains(key));
                }
            }
            outcome
        })
    }

    /// Record every step in `mine` as it ends, whichever scope's step ends
    /// first.
    fn settle(&mut self, mine: &mut BTreeSet<String>) -> Result<()> {
        mine.retain(|key| self.in_flight.contains(key));
        while !mine.is_empty() {
            let done = self.done_rx.recv().expect("the planner holds a sender");
            self.record_finished(done)?;
            mine.retain(|key| self.in_flight.contains(key));
        }
        Ok(())
    }

    /// Record a step a worker finished and take it out of `in_flight`.
    /// Once `keel abort` marked the run, nothing is recorded: the step's
    /// process was killed under it, so its result is the abort's, not the
    /// step's — it stays started-but-unfinished and reruns on a resume.
    fn record_finished(&mut self, done: Finished) -> Result<()> {
        self.in_flight.remove(&self.key(&done.step.id, &done.scope));
        if self.store.is_aborted() {
            return Ok(());
        }
        match done.outcome {
            Outcome::Ran(result) => {
                self.record_result(&done.step, &done.scope, done.iteration, result?)
            }
            Outcome::Answered(answer) => self.record_answer(&done.step, &done.scope, answer?),
        }
    }

    /// The person's answer to the question `step` asked: answered, the
    /// step is pending again and relaunches in its session with the
    /// answer as its prompt; unanswered, it keeps waiting and parks the
    /// run.
    fn record_answer(
        &mut self,
        step: &StepDef,
        scope: &Scope,
        answer: Option<String>,
    ) -> Result<()> {
        if let Some(answer) = answer {
            let key = self.key(&step.id, scope);
            self.store.append(&Event::StepAnswered {
                step: step.id.clone(),
                iteration: scope.step_iteration(),
                answer: answer.clone(),
            })?;
            self.states.remove(&key);
            self.answers.insert(key, answer);
        }
        self.store.snapshot_state()
    }

    /// Everything a worker thread needs to run `step`, snapshotted so it
    /// never touches the planner.
    fn step_job(&self, step: &StepDef, scope: &Scope, session: Option<String>) -> StepJob {
        let iteration = scope.step_iteration();
        let node = self.lw.nodes.get(&step.uses).cloned();
        let resolved = node
            .as_ref()
            .and_then(|n| resolve_step(n, &step.overrides, &self.lw.def.defaults).ok());
        let answer = self.answers.get(&self.key(&step.id, scope)).cloned();
        let start = self.step_workdir(step, scope).and_then(|workdir| {
            // A step's own templates see run.workdir as the directory it
            // runs in.
            let mut ctx = self.ctx_for(scope);
            ctx.run = RunCtx {
                workdir: workdir.clone(),
                ..self.run_ctx.clone()
            };
            let at = format!(
                "{}:steps.{}.with",
                self.lw.base_dir.join("workflow.yaml").display(),
                step.id
            );
            let declared = match step.workflow.as_deref() {
                Some(name) => self.called.workflows.get(name).map(|wf| &wf.def.inputs),
                None => self.lw.nodes.get(&step.uses).map(|n| n.inputs()),
            };
            let mut inputs = render_with(step, declared, &ctx).map_err(|e| format!("{at}: {e}"))?;
            // Inputs the step's `with:` leaves out take the node's declared
            // default.
            if let (Some(node), Value::Object(given)) = (self.lw.nodes.get(&step.uses), &mut inputs)
            {
                for (name, field) in node.inputs() {
                    if let Some(default) = &field.default {
                        given.entry(name.clone()).or_insert_with(|| default.clone());
                    }
                    if let Some(value) = given.get_mut(name) {
                        *value = field
                            .accept(value.take())
                            .map_err(|e| format!("{at}.{name}: {e}"))?;
                    }
                }
            }
            let prompt = match &answer {
                Some(a) => Some(crate::exec_pi::answer_prompt(a)),
                None => self.node_prompt(step, &inputs, &ctx)?,
            };
            Ok(Start {
                workdir,
                inputs,
                prompt,
            })
        });
        // A `workflow:` step runs no node of its own: what it runs with is
        // the call, under the budget's remaining headroom.
        let call = match (step.workflow.as_deref(), &start) {
            (Some(name), Ok(s)) => Some(WorkflowCall {
                name: name.to_string(),
                inputs: s.inputs.clone(),
                iteration,
                workdir: s.workdir.clone(),
                cost_cap: self
                    .budget
                    .cost_usd
                    .map(|limit| (limit - self.spent).max(0.0)),
                may_wait: scope.item.is_none(),
            }),
            _ => None,
        };
        StepJob {
            writer: self.is_writer(step),
            node,
            resolved,
            session,
            step_dir: self.store.steps_dir(&step.id, iteration),
            call,
            start,
            iteration,
        }
    }

    /// Take one of the run's `limits.concurrency` slots. While none is free,
    /// record the steps that end: every slot is held by a plain step's
    /// worker, which frees it before it reports on the run's channel.
    fn acquire_slot(&mut self) -> Result<()> {
        loop {
            {
                let mut taken = self.slots.lock().unwrap_or_else(|e| e.into_inner());
                if *taken < self.budget.concurrency {
                    *taken += 1;
                    return Ok(());
                }
            }
            let done = self.done_rx.recv().expect("the planner holds a sender");
            self.record_finished(done)?;
        }
    }

    /// Charge, apply limits, and persist a finished step.
    fn record_result(
        &mut self,
        step: &StepDef,
        scope: &Scope,
        _iteration: u32,
        result: StepResult,
    ) -> Result<()> {
        self.spent += result.cost_usd;
        if let Some(limit) = self.budget.cost_usd
            && self.spent > limit
        {
            self.out_of_budget.store(true, Ordering::SeqCst);
        }
        let key = self.key(&step.id, scope);
        // A step that asked earlier carries its segments' cost into the
        // node's limit: `limits.cost_usd` bounds the whole step.
        let step_cost = self.segment_cost.get(&key).copied().unwrap_or(0.0) + result.cost_usd;
        let mut exit = result.exit.clone();
        if exit != "exhausted" {
            let node_limit = self
                .lw
                .nodes
                .get(&step.uses)
                .and_then(|n| resolve_step(n, &step.overrides, &self.lw.def.defaults).ok())
                .and_then(|r| r.limits.cost_usd);
            if let Some(node_limit) = node_limit
                && step_cost > node_limit
            {
                exit = "exhausted".into();
            }
        }
        // A question that arrives once the run's budget is spent (by
        // any step) is never asked: the step finishes exhausted, like
        // the node-limit case. A plain step over the run budget keeps
        // its exit — the budget stops launches, it does not rewrite
        // exits.
        if matches!(result.pending, Some(Pending::Question(_)))
            && self.out_of_budget.load(Ordering::SeqCst)
        {
            exit = "exhausted".into();
        }

        match result.pending {
            Some(Pending::Question(q)) if exit != "exhausted" => {
                self.store.append(&Event::StepQuestion {
                    step: step.id.clone(),
                    iteration: scope.step_iteration(),
                    question: q.question.clone(),
                    options: q.options.clone(),
                    cost_usd: result.cost_usd,
                })?;
                self.segment_cost.insert(key.clone(), step_cost);
                // The step waits from now on — a writer's question holds
                // the other writers back — while the asker puts the
                // question to the person; the step stays in flight until
                // the answer (or its absence) comes back, so no scope
                // settles before it.
                let writer = self.is_writer(step);
                self.states
                    .insert(key.clone(), StepState::Asking { writer });
                self.store.snapshot_state()?;
                let asked = self.ask_tx.as_ref().is_some_and(|tx| {
                    tx.send(Ask {
                        scope: scope.clone(),
                        step: step.clone(),
                        iteration: scope.step_iteration(),
                        question: q,
                    })
                    .is_ok()
                });
                if asked {
                    self.in_flight.insert(key);
                }
                return Ok(());
            }
            Some(Pending::Approval { .. }) => {
                self.states.insert(key, StepState::Awaiting);
                self.store.snapshot_state()?;
                return Ok(());
            }
            // The child run is parked: the step waits on it (it relaunches
            // through the runner on the next advance) and takes no exit.
            Some(Pending::Child { human }) => {
                // No step of a foreach parks: the foreach would finish
                // without it.
                if scope.item.is_some() {
                    return self.finish_step(
                        step,
                        scope,
                        "failed",
                        json!({ "error": "a workflow step inside a foreach cannot wait on its run" }),
                        result.cost_usd,
                        result.usage,
                        result.attempts,
                    );
                }
                let writer = self.is_writer(step);
                if human {
                    self.human_children.insert(key.clone());
                } else {
                    self.human_children.remove(&key);
                }
                self.states.insert(key, StepState::Asking { writer });
                self.store.snapshot_state()?;
                return Ok(());
            }
            _ => {}
        }

        let output = result.output.unwrap_or(Value::Null);
        self.finish_step(
            step,
            scope,
            &exit,
            output,
            result.cost_usd,
            result.usage,
            result.attempts,
        )
    }

    fn is_pending(&self, step: &StepDef, scope: &Scope) -> bool {
        matches!(
            self.states.get(&self.key(&step.id, scope)),
            None | Some(StepState::Pending)
        )
    }

    fn key(&self, id: &str, scope: &Scope) -> String {
        key_of(id, scope.step_iteration())
    }

    fn needs_settled(&self, step: &StepDef, scope: &Scope) -> bool {
        step.needs.iter().all(|need| {
            self.states
                .get(&self.key(need, scope))
                .map(|s| s.ended())
                .unwrap_or(false)
        })
    }

    /// Whether a settled step runs: its `when` when it has one; without one,
    /// every need must have exited `done` (the default condition; how skips
    /// propagate). A `when` that fails to evaluate is `Wait` while a step it
    /// reads has yet to end, and otherwise `Fail`, with the error in keel's
    /// `<file>:<field>: <message>` form.
    fn condition(&self, step: &StepDef, scope: &Scope) -> Condition {
        let Some(when) = &step.when else {
            let all_done = step.needs.iter().all(|need| {
                self.states
                    .get(&self.key(need, scope))
                    .map(|s| s.done())
                    .unwrap_or(false)
            });
            return if all_done {
                Condition::Run
            } else {
                Condition::Skip
            };
        };
        let ctx = self.ctx_for(scope);
        match eval_expr(when, &ctx) {
            Ok(true) => Condition::Run,
            Ok(false) => Condition::Skip,
            Err(_)
                if referenced_steps(when).iter().any(|id| {
                    self.lw.def.find_step(id).is_some() && ctx.steps.get(id).is_none()
                }) =>
            {
                Condition::Wait
            }
            Err(e) => Condition::Fail(format!(
                "{}:steps.{}.when: {e}",
                self.lw.base_dir.join("workflow.yaml").display(),
                step.id
            )),
        }
    }

    /// Whether a step `step`'s `when` reads (in `scope`) ends only after a
    /// person answers or decides; `seen` guards against cycles.
    fn reads_input_bound(
        &self,
        step: &StepDef,
        scope: &Scope,
        seen: &mut BTreeSet<String>,
    ) -> bool {
        step.when.as_deref().is_some_and(|when| {
            referenced_steps(when)
                .iter()
                .any(|id| self.ends_after_input(id, scope, seen))
        })
    }

    /// Whether step `id` of `scope` ends only after a person answers or
    /// decides: it waits on a question or an approval, is a loop parked on
    /// one, is held by the writer gate, or is pending on (a need or a
    /// `when` read of) a step that is. Steps outside `scope` are not.
    fn ends_after_input(&self, id: &str, scope: &Scope, seen: &mut BTreeSet<String>) -> bool {
        let Some(step) = scope.steps.iter().find(|s| s.id == id) else {
            return false;
        };
        let key = self.key(id, scope);
        if !seen.insert(key.clone()) {
            return false;
        }
        match self.states.get(&key) {
            Some(StepState::Awaiting | StepState::Asking { .. }) => true,
            None | Some(StepState::Pending) => {
                self.parked_loops.contains(&key)
                    || self.held_by_gate(step, scope)
                    || step
                        .needs
                        .iter()
                        .any(|need| self.ends_after_input(need, scope, seen))
                    || self.reads_input_bound(step, scope, seen)
            }
            _ => false,
        }
    }

    fn eligible(&self, step: &StepDef, scope: &Scope) -> bool {
        self.needs_settled(step, scope) && matches!(self.condition(step, scope), Condition::Run)
    }

    fn skip_step(&mut self, step: &StepDef, scope: &Scope) {
        let key = self.key(&step.id, scope);
        self.states.insert(key, StepState::Skipped);
        let iteration = scope.step_iteration();
        let _ = self.store.append(&Event::StepFinished {
            step: step.id.clone(),
            iteration,
            exit: "skipped".into(),
            cost_usd: 0.0,
            usage: Value::Null,
        });
    }

    fn is_writer(&self, step: &StepDef) -> bool {
        if let Some(name) = &step.workflow {
            return self.called.has_writer(name);
        }
        match self.lw.nodes.get(&step.uses) {
            Some(NodeDef::Agent(a)) => a
                .tools
                .as_ref()
                .map(|t| t.iter().any(|x| x == "write" || x == "edit"))
                .unwrap_or(false),
            _ => false,
        }
    }
    /// A writer agent is waiting for an answer: no writer launches until it
    /// is answered, so the files it asked about do not change under it. A
    /// workflow step that counts as a writer and whose child run is parked
    /// also counts as a writer that asked, for the rest of the advance that
    /// parked it and no longer. A writer already in flight (say, queued on
    /// the writers mutex) is not stopped.
    fn writer_asking(&self) -> bool {
        self.states
            .values()
            .any(|s| matches!(s, StepState::Asking { writer: true }))
    }

    /// Whether launching `step` would put a writer agent to work: it is one
    /// itself, or (a loop or foreach step) its body contains one. Such a
    /// step does not launch while some writer waits for an answer (see
    /// [`Self::held_by_gate`]); the body of a loop or foreach would
    /// otherwise never run while the gate holds its writers. Writers
    /// already in flight are not stopped.
    fn holds_writer(&self, step: &StepDef) -> bool {
        self.is_writer(step)
            || step
                .body()
                .is_some_and(|body| body.iter().any(|s| self.is_writer(s)))
    }

    /// Whether the writer gate keeps `step` of `scope` from launching now:
    /// it would put a writer to work while a writer waits for an answer.
    /// A workflow step whose child run is parked also counts as a writer
    /// that asked, for the rest of the advance that parked it.
    /// A step answered and waiting to relaunch is not held: it was the one
    /// asking, and the answer it waited for has come. Nor is a loop or
    /// foreach step whose body holds such a step (at any iteration or
    /// item): it relaunches through its parent.
    fn held_by_gate(&self, step: &StepDef, scope: &Scope) -> bool {
        self.holds_writer(step) && self.writer_asking() && !self.answered(step, scope)
    }

    /// Whether `step` of `scope`, or (a loop or foreach step) a step of its
    /// body at any iteration or item, waits to relaunch with an answer.
    fn answered(&self, step: &StepDef, scope: &Scope) -> bool {
        self.answers.contains_key(&self.key(&step.id, scope))
            || step.body().is_some_and(|body| {
                body.iter().any(|s| {
                    self.answers.keys().any(|key| {
                        key.strip_prefix(s.id.as_str()).is_some_and(|rest| {
                            rest.is_empty()
                                || rest
                                    .strip_prefix('.')
                                    .is_some_and(|n| n.parse::<u32>().is_ok())
                        })
                    })
                })
            })
    }

    // ------------------------------------------------------------- execution

    /// The node body rendered with the node-level context: `inputs`, `run`
    /// and, inside a loop, `loop` from the step's context `step_ctx` (no
    /// `steps` — the spec's context table). None for scripts; Err, in
    /// keel's `<file>:<field>: <message>` form, when the body fails to render.
    fn node_prompt(
        &self,
        step: &StepDef,
        inputs: &Value,
        step_ctx: &Ctx,
    ) -> std::result::Result<Option<String>, String> {
        let Some(node) = self.lw.nodes.get(&step.uses) else {
            return Ok(None);
        };
        let body = match node {
            NodeDef::Agent(a) => &a.body,
            NodeDef::Approval(a) => &a.body,
            NodeDef::Script(_) => return Ok(None),
        };
        // Includes resolve against the run's frozen workflow copy (the
        // store freezes it at creation), never the live folder: an edit
        // there during a run cannot reach a later step's prompt.
        render_body(
            body,
            &node_ctx(inputs, step_ctx),
            &self.store.root.join("workflow"),
        )
        .map(Some)
        .map_err(|e| format!("{}:body: {e}", node.path().display()))
    }

    /// The directory `step` runs in. Its own `workdir` template when set;
    /// otherwise the workflow's, except for the steps that set it (and
    /// what they depend on), which run in the launch directory. Err is the
    /// user-facing message, in keel's `<file>:<field>: <message>` form.
    fn step_workdir(&self, step: &StepDef, scope: &Scope) -> std::result::Result<PathBuf, String> {
        if let Some(tpl) = &step.workdir {
            let at = format!(
                "{}:steps.{}.workdir",
                self.lw.base_dir.join("workflow.yaml").display(),
                step.id
            );
            return self.resolve_dir(tpl, scope, &at);
        }
        let Some(tpl) = &self.lw.def.workdir else {
            return Ok(self.run_ctx.workdir.clone());
        };
        if self.launch_dir_steps.contains(&step.id) {
            return Ok(self.run_ctx.workdir.clone());
        }
        let at = format!(
            "{}:workdir",
            self.lw.base_dir.join("workflow.yaml").display()
        );
        self.resolve_dir(tpl, scope, &at)
    }

    /// Render a `workdir` template, trim it, resolve it against the launch
    /// directory, and check it is an existing directory.
    fn resolve_dir(
        &self,
        tpl: &str,
        scope: &Scope,
        at: &str,
    ) -> std::result::Result<PathBuf, String> {
        let rendered =
            render_strict(tpl, &self.ctx_for(scope)).map_err(|e| format!("{at}: {e}"))?;
        let rendered = rendered.trim();
        if rendered.is_empty() {
            return Err(format!("{at}: rendered empty"));
        }
        let dir = self.run_ctx.workdir.join(rendered);
        if !dir.is_dir() {
            return Err(format!("{at}: directory {} does not exist", dir.display()));
        }
        Ok(dir)
    }

    /// The pi session an agent step runs in; `None` for script and approval
    /// steps. keel assigns it and its `StepStarted` records it, so a
    /// relaunch reads it from the events: a `session: continue` step inside
    /// a loop takes the previous iteration's (spec D15 exception), a step
    /// relaunched after keel stopped mid-step takes its own back, and any
    /// other launch starts a new session — `resume --from` included, whose
    /// `StepInvalidated` drops the old one.
    fn session_for(&mut self, step: &StepDef, scope: &Scope) -> Option<String> {
        if !matches!(self.lw.nodes.get(&step.uses), Some(NodeDef::Agent(_))) {
            return None;
        }
        if step.session.is_some()
            && scope.loop_of.is_some()
            && scope.iteration >= 2
            && let Some(previous) =
                self.sessions
                    .get(&format!("{}.{}", step.id, scope.iteration - 1))
        {
            return Some(previous.clone());
        }
        if let Some(own) = self.sessions.get(&self.key(&step.id, scope)) {
            return Some(own.clone());
        }
        self.launches += 1;
        Some(format!(
            "keel-{}-{}-{}",
            step.id,
            scope.step_iteration(),
            self.launches
        ))
    }

    /// Persist a finished step: state, output.json, StepFinished.
    #[allow(clippy::too_many_arguments)]
    fn finish_step(
        &mut self,
        step: &StepDef,
        scope: &Scope,
        exit: &str,
        output: Value,
        cost_usd: f64,
        usage: Value,
        attempts: u32,
    ) -> Result<()> {
        let iteration = scope.step_iteration();
        let key = self.key(&step.id, scope);
        let step_dir = self.store.steps_dir(&step.id, iteration);
        std::fs::create_dir_all(&step_dir)?;
        let _ = std::fs::write(
            step_dir.join("output.json"),
            serde_json::to_string(&output)?,
        );
        self.states.insert(
            key,
            StepState::Finished {
                exit: exit.to_string(),
                output,
                attempts,
                cost_usd,
                usage: usage.clone(),
            },
        );
        let _ = self.store.append(&Event::StepFinished {
            step: step.id.clone(),
            iteration,
            exit: exit.to_string(),
            cost_usd,
            usage,
        });
        Ok(())
    }

    /// Drive a loop step: iterations of its body until `until` or the cap.
    fn execute_loop(
        &mut self,
        step: &StepDef,
        l: &crate::model::LoopDef,
        enclosing: &Scope,
    ) -> Result<()> {
        let _ = self.store.append(&Event::BlockStarted {
            step: step.id.clone(),
            iteration: enclosing.step_iteration(),
            kind: "loop".to_string(),
            items: None,
        });
        // A resumed loop starts again from iteration 1: body steps already
        // finished in an iteration are not pending, so they do not re-run.
        let mut iteration = 1;
        while iteration <= l.max_iterations {
            if self.store.is_aborted() {
                return Ok(());
            }
            if self.out_of_budget.load(Ordering::SeqCst) {
                break;
            }
            let body = Scope {
                steps: l.steps.clone(),
                loop_of: Some(step.id.clone()),
                iteration,
                item: None,
            };
            self.run_scope(&body)?;
            // An aborted run ends nothing: the loop is left unfinished.
            if self.store.is_aborted() {
                return Ok(());
            }
            // A paused (awaiting approval or asking) body step, or one the
            // writer gate holds while another writer asks, parks the whole
            // run without evaluating `until` or advancing the iteration.
            if body.steps.iter().any(|s| {
                matches!(
                    self.states.get(&self.key(&s.id, &body)),
                    Some(StepState::Awaiting | StepState::Asking { .. })
                ) || (self.is_pending(s, &body) && self.held_by_gate(s, &body))
            }) {
                self.parked_loops.insert(self.key(&step.id, enclosing));
                return Ok(());
            }
            // Unhandled exit inside the body pauses the run (spec: checked
            // at the end of each iteration, before `until`).
            if let Some(unhandled) = self.body_unhandled(&body, &l.until) {
                self.parked_loops.insert(self.key(&step.id, enclosing));
                self.unhandled_in_loop.get_or_insert(unhandled);
                return Ok(());
            }
            // `until` over the finished body states; one that fails to
            // evaluate fails the loop with the error, never another lap.
            let ctx = self.ctx_for(&body);
            let done = match eval_expr(&l.until, &ctx) {
                Ok(done) => done,
                Err(e) => {
                    let error = format!(
                        "{}:steps.{}.loop.until: {e}",
                        self.lw.base_dir.join("workflow.yaml").display(),
                        step.id
                    );
                    return self.fail_step(step, enclosing, error);
                }
            };
            if done {
                self.finish_step(step, enclosing, "done", Value::Null, 0.0, Value::Null, 1)?;
                return Ok(());
            }
            iteration += 1;
        }
        // Cap reached (or budget stopped us) without `until`: exhausted.
        self.finish_step(
            step,
            enclosing,
            "exhausted",
            Value::Null,
            0.0,
            Value::Null,
            1,
        )
    }

    /// The first body step that exited with something not consumed inside
    /// the loop, as `(step, exit)`: exits of the steps `until` references,
    /// or whose dependent in the body executed, are consumed (spec).
    fn body_unhandled(&self, body: &Scope, until: &str) -> Option<(String, String)> {
        let mut in_until = referenced_steps(until);
        in_until.extend(referenced_previous_steps(until));
        body.steps
            .iter()
            .find_map(|s| match self.states.get(&self.key(&s.id, body)) {
                Some(StepState::Finished { exit, .. })
                    if exit != "done"
                        && exit != "skipped"
                        && !in_until.contains(&s.id)
                        && !self.dependent_ran_in(&s.id, body) =>
                {
                    Some((s.id.clone(), exit.clone()))
                }
                _ => None,
            })
    }

    /// True when a step of `scope` that needs `id` executed (not skipped).
    fn dependent_ran_in(&self, id: &str, scope: &Scope) -> bool {
        scope.steps.iter().any(|d| {
            d.needs.iter().any(|n| n == id)
                && matches!(
                    self.states.get(&self.key(&d.id, scope)),
                    Some(StepState::Finished { .. })
                )
        })
    }

    /// Drive a foreach step: one scope per element of `items`, all run
    /// together so they share the concurrency and writer gates. The step
    /// exits `failed` when some item left an exit nothing in it consumed,
    /// `exhausted` when the budget left item steps unlaunched, else `done`;
    /// its output lists every item with its body steps' exits and outputs.
    fn execute_foreach(&mut self, step: &StepDef, f: &ForeachDef, enclosing: &Scope) -> Result<()> {
        let at = format!(
            "{}:steps.{}.foreach.items",
            self.lw.base_dir.join("workflow.yaml").display(),
            step.id
        );
        let items = match eval_value(&f.items, &self.ctx_for(enclosing)) {
            Ok(Value::Array(items)) => items,
            Ok(_) => {
                return self.fail_step(
                    step,
                    enclosing,
                    format!("{at}: foreach.items must evaluate to a list"),
                );
            }
            Err(e) => return self.fail_step(step, enclosing, format!("{at}: {e}")),
        };
        let _ = self.store.append(&Event::BlockStarted {
            step: step.id.clone(),
            iteration: enclosing.step_iteration(),
            kind: "foreach".to_string(),
            items: Some(items.len() as u32),
        });
        let scopes: Vec<Scope> = items
            .into_iter()
            .enumerate()
            .map(|(index, value)| Scope {
                steps: f.steps.clone(),
                loop_of: None,
                iteration: 0,
                item: Some(ItemFrame {
                    value,
                    index: index as u32,
                }),
            })
            .collect();
        self.run_scopes(&scopes, f.concurrency.map(|n| n as usize))?;
        if self.store.is_aborted() {
            return Ok(());
        }
        // Approvals cannot run in a foreach: only the budget leaves item
        // steps unlaunched.
        if scopes
            .iter()
            .any(|s| s.steps.iter().any(|b| self.is_pending(b, s)))
        {
            return self.finish_step(
                step,
                enclosing,
                "exhausted",
                Value::Null,
                0.0,
                Value::Null,
                1,
            );
        }
        let exit = if scopes.iter().any(|s| self.item_has_unhandled(s)) {
            "failed"
        } else {
            "done"
        };
        let output = Value::Array(
            scopes
                .iter()
                .map(|s| {
                    json!({
                        "item": s.item.as_ref().map(|i| i.value.clone()),
                        "steps": self.scope_steps_value(s),
                    })
                })
                .collect(),
        );
        self.finish_step(step, enclosing, exit, output, 0.0, Value::Null, 1)
    }

    /// Finish a step that could not start with `failed` and `{ error }`.
    fn fail_step(&mut self, step: &StepDef, scope: &Scope, error: String) -> Result<()> {
        warn(&format!("keel: step {}: {error}", step.id));
        self.finish_step(
            step,
            scope,
            "failed",
            json!({ "error": error }),
            0.0,
            Value::Null,
            1,
        )
    }

    /// True when a step of the item exited with something other than
    /// `done`/`skipped` and no dependent in the same item executed.
    fn item_has_unhandled(&self, item: &Scope) -> bool {
        item.steps.iter().any(|s| {
            let exit = self
                .states
                .get(&self.key(&s.id, item))
                .and_then(|st| match st {
                    StepState::Finished { exit, .. } => Some(exit.as_str()),
                    _ => None,
                });
            exit.is_some_and(|e| e != "done" && e != "skipped")
                && !self.dependent_ran_in(&s.id, item)
        })
    }

    /// `{ <id>: { exit, output } }` of the settled steps of one scope.
    fn scope_steps_value(&self, scope: &Scope) -> Value {
        let mut steps = serde_json::Map::new();
        for s in &scope.steps {
            if let Some(state) = self.states.get(&self.key(&s.id, scope))
                && let Some(exit) = state.exit()
            {
                steps.insert(
                    s.id.clone(),
                    json!({ "exit": exit, "output": state.output() }),
                );
            }
        }
        Value::Object(steps)
    }

    // --------------------------------------------------------------- contexts

    /// Workflow-level context for `when`/`with`/`until`: every settled
    /// step under its plain id (outside a loop, a loop body exposes its
    /// latest iteration). Inside a loop iteration or a foreach item, its
    /// body steps are that iteration's or item's own, and `foreach`
    /// carries the item.
    fn ctx_for(&self, scope: &Scope) -> Ctx {
        let mut steps = serde_json::Map::new();
        let mut newest: BTreeMap<&str, u32> = BTreeMap::new();
        for (key, state) in &self.states {
            let Some(exit) = state.exit() else { continue };
            // `id` or `id.iteration`: expose under `id`, newest iteration
            // wins. Compared as numbers: as text, `id.10` sorts before `id.9`.
            let (id, iteration) = key
                .split_once('.')
                .map(|(id, n)| (id, n.parse().unwrap_or(0)))
                .unwrap_or((key.as_str(), 0));
            if newest.get(id).is_some_and(|&seen| seen > iteration) {
                continue;
            }
            newest.insert(id, iteration);
            let output = state.output().clone();
            steps.insert(
                id.into(),
                serde_json::json!({ "exit": exit, "output": output }),
            );
        }
        // Inside a foreach item or a loop iteration, the body's steps are
        // that item's or iteration's own: one not settled there yet is
        // absent (a `when` that reads it waits), never an earlier
        // iteration's — `loop.previous` is how a body reads that.
        if scope.item.is_some() || scope.loop_of.is_some() {
            for s in &scope.steps {
                steps.remove(&s.id);
            }
            if let Value::Object(own) = self.scope_steps_value(scope) {
                steps.extend(own);
            }
        }
        let loop_ = scope.loop_of.as_ref().map(|_| LoopCtx {
            iteration: scope.iteration,
            previous: self.previous_iteration_ctx(scope),
        });
        Ctx {
            inputs: self.wf_inputs.clone(),
            run: self.run_ctx.clone(),
            steps: Value::Object(steps),
            loop_,
            foreach_: scope.item.as_ref().map(|i| ForeachCtx {
                item: i.value.clone(),
                index: i.index,
            }),
        }
    }

    fn previous_iteration_ctx(&self, scope: &Scope) -> Value {
        if scope.loop_of.is_none() || scope.iteration <= 1 {
            return Value::Null;
        }
        let prev_iter = scope.iteration - 1;
        let mut prev = serde_json::Map::new();
        for (key, state) in &self.states {
            if let Some((id, it)) = key.rsplit_once('.')
                && it == prev_iter.to_string()
                && let Some(exit) = state.exit()
            {
                let output = state.output().clone();
                prev.insert(
                    id.into(),
                    serde_json::json!({ "exit": exit, "output": output }),
                );
            }
        }
        Value::Object(prev)
    }

    // --------------------------------------------------------------- outcome

    /// Decide the run's final status now that every scope settled.
    fn finish(&mut self) -> Result<AdvanceOutcome> {
        // `keel abort` already recorded how the run ended.
        if self.store.is_aborted() {
            return Ok(AdvanceOutcome {
                status: RunStatus::Aborted,
                paused: None,
            });
        }
        // Awaiting approvals, unanswered questions and workflow steps whose
        // child run is parked.
        let awaiting: Vec<String> = self
            .states
            .iter()
            .filter(|(_, s)| matches!(s, StepState::Awaiting | StepState::Asking { .. }))
            .map(|(k, _)| k.clone())
            .collect();
        if !awaiting.is_empty() {
            let step = awaiting[0]
                .split('.')
                .next()
                .unwrap_or(&awaiting[0])
                .to_string();
            // Every waiting step a child on a human parks the run on the
            // human — on its own unhandled step when it has one, the
            // children still waiting; any other waiting step parks it on
            // input.
            if awaiting.iter().all(|key| self.human_children.contains(key)) {
                if let Some((own, exit)) = self.unhandled() {
                    return self.pause_human(&own, &exit, self.stop(&own, Some(&exit)));
                }
                return self.pause_human(&step, "waiting_human", None);
            }
            self.store.append(&Event::RunPaused {
                reason: RunStatus::WaitingInput,
                stop: None,
            })?;
            self.store.snapshot_state()?;
            return Ok(AdvanceOutcome {
                status: RunStatus::WaitingInput,
                paused: Some(PauseReason::Input { step }),
            });
        }

        if let Some((step, exit)) = self.unhandled() {
            return self.pause_human(&step, &exit, self.stop(&step, Some(&exit)));
        }

        let all_steps = self.lw.def.steps.clone();
        // Budget exhaustion with steps never launched: park as human.
        if self.out_of_budget.load(Ordering::SeqCst) {
            for step in &all_steps {
                let key = step.id.clone();
                if matches!(self.states.get(&key), None | Some(StepState::Pending)) {
                    return self.pause_human(&step.id, "exhausted", self.stop(&step.id, None));
                }
            }
        }

        // Everything settled: succeeded.
        self.store.append(&Event::RunFinished {
            status: RunStatus::Succeeded,
            cost_usd: self.spent,
        })?;
        self.store.snapshot_state()?;
        Ok(AdvanceOutcome {
            status: RunStatus::Succeeded,
            paused: None,
        })
    }

    /// The step of the run's own that parks it on a human, with its exit:
    /// the exit a loop left unhandled, else the first top-level step whose
    /// exit nothing handled.
    fn unhandled(&mut self) -> Option<(String, String)> {
        if let Some(in_loop) = self.unhandled_in_loop.take() {
            return Some(in_loop);
        }
        let all_steps = &self.lw.def.steps;
        // A child run's caller consumes its result step's exit (the whole
        // point of `result:`), so that exit never parks the child; a
        // result step that failed or ran out still parks it, and a run
        // that is not a child keeps the rule (D19).
        let is_child = matches!(self.store.parent(), Ok(Some(_)));
        let result_step = self.lw.def.result.as_deref();
        all_steps.iter().find_map(|step| {
            let exit = self.states.get(&step.id)?.exit()?;
            (exit != "done"
                && exit != "skipped"
                && !self.dependent_ran_top(&step.id, all_steps)
                && !(is_child
                    && Some(step.id.as_str()) == result_step
                    && exit != "failed"
                    && exit != "exhausted"))
                .then(|| (step.id.clone(), exit.to_string()))
        })
    }

    /// A dependent "ran" when it actually executed (not skipped): a skip
    /// does not consume the upstream exit (spec: unhandled = no dependent
    /// executed).
    fn dependent_ran_top(&self, id: &str, steps: &[StepDef]) -> bool {
        steps.iter().any(|s| {
            s.needs.iter().any(|n| n == id)
                && matches!(self.states.get(&s.id), Some(StepState::Finished { .. }))
        })
    }

    /// The reason of a pause that `step` causes, ended `exit` or never
    /// started.
    fn stop(&self, step: &str, exit: Option<&str>) -> Option<Stop> {
        Some(Stop {
            step: step.to_string(),
            exit: exit.map(str::to_string),
            cost_limit_usd: self
                .budget
                .cost_usd
                .filter(|_| self.out_of_budget.load(Ordering::SeqCst)),
        })
    }

    fn pause_human(
        &mut self,
        step: &str,
        exit: &str,
        stop: Option<Stop>,
    ) -> Result<AdvanceOutcome> {
        self.store.append(&Event::RunPaused {
            reason: RunStatus::WaitingHuman,
            stop,
        })?;
        self.store.snapshot_state()?;
        Ok(AdvanceOutcome {
            status: RunStatus::WaitingHuman,
            paused: Some(PauseReason::Human {
                step: step.to_string(),
                exit: exit.to_string(),
            }),
        })
    }
}

/// The key a step lives under in the planner's maps: the plain id, or
/// `<step>.<iteration>` inside a loop body or foreach item.
fn key_of(step: &str, iteration: u32) -> String {
    match iteration {
        0 => step.to_string(),
        n => format!("{step}.{n}"),
    }
}

/// Run one step's job on a worker thread: the step that could not start
/// fails with its error; a runner that panics is an error, not a lost
/// result. Writers hold the gate for the whole run.
fn run_job(
    runner: &dyn StepRunner,
    step: &StepDef,
    job: &StepJob,
    writers: &Mutex<()>,
) -> Result<StepResult> {
    let _writer_hold = job
        .writer
        .then(|| writers.lock().unwrap_or_else(|e| e.into_inner()));
    match (&job.start, &job.node, &job.resolved) {
        (Err(error), _, _) => {
            warn(&format!("keel: step {}: {error}", step.id));
            Ok(StepResult::failed(Some(json!({ "error": error }))))
        }
        // A `workflow:` step runs the workflow, not a node.
        (Ok(_), None, None) if let Some(call) = &job.call => {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                runner.run_workflow(step, call.clone())
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("step {} panicked", step.id)))
        }
        (Ok(start), Some(node), Some(resolved)) => {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                runner.run(
                    step,
                    node,
                    resolved,
                    start.inputs.clone(),
                    start.prompt.clone(),
                    job.session.clone(),
                    job.step_dir.clone(),
                    start.workdir.clone(),
                )
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("step {} panicked", step.id)))
        }
        _ => Ok(StepResult::failed(None)),
    }
}

/// One line on stderr, never a panic: a stderr nobody reads any more
/// (`keel run … 2>&1 | head`) is no reason to stop, or hang, the run —
/// `eprintln!` panics when the write fails.
fn warn(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// Give back a concurrency slot; the worker reports on the run's channel
/// right after, which is what a coordinator waiting for a slot listens to.
fn release_slot(slots: &Mutex<u32>) {
    *slots.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
}

/// Render a step's `with` into the input object of what it runs, whose
/// inputs are `declared`. An input that is no string, given a lone
/// `{{ expression }}`, takes the expression's value itself: a list or an
/// object printed as text is not always JSON to read back.
fn render_with(
    step: &StepDef,
    declared: Option<&crate::model::InputSpec>,
    ctx: &Ctx,
) -> Result<Value> {
    let mut inputs = serde_json::Map::new();
    for (k, v) in &step.with {
        let reads_json = declared
            .and_then(|inputs| inputs.get(k))
            .is_some_and(|field| field.reads_json());
        let value = match v.as_str().and_then(lone_expression) {
            Some(expr) if reads_json => eval_value(expr, ctx)?,
            _ => render_value(v, ctx)?,
        };
        inputs.insert(k.clone(), value);
    }
    Ok(Value::Object(inputs))
}

/// Node-level context: the rendered inputs plus the step context's `run`,
/// `loop` and `foreach` (spec's context table; `steps` is workflow-level only).
fn node_ctx(inputs: &Value, step_ctx: &Ctx) -> Ctx {
    Ctx {
        inputs: inputs.clone(),
        run: step_ctx.run.clone(),
        steps: Value::Null,
        loop_: step_ctx.loop_.clone(),
        foreach_: step_ctx.foreach_.clone(),
    }
}
