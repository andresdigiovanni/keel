//! What `keel` prints on stderr while a run advances: a tree of steps,
//! one line per event, each starting with the time since the command
//! started advancing (` 1:05  `) and indented `│ ` per enclosing loop,
//! foreach or called workflow. A loop starts `⟳ name` and ends
//! `⟳ name · <total>`; a foreach `⇉ name · <n> items` (its duration at
//! the end). A step that ends prints `✓ name[ · exit] · <dur> · …` —
//! its exit only when it is not `done`, its tokens, cost and (with
//! `--verbose`) tools when it has them — and a step under 2 s that
//! exited ok prints nothing; a failure prints however brief, with its
//! redacted error under it. A retry says its attempt and reason (`↺`),
//! a question prints with its options (`? name asks: …`). A running
//! step has no line until it ends, fails or asks: in a terminal the
//! live renderer (`live.rs`) holds its row and redraws it in place each
//! second — no heartbeat — a pipe sees none (decision 5). A skipped
//! step prints nothing. A loop iteration or foreach item is named by
//! its number (`gaps #2`); a step of a run another run's step called,
//! by that run's workflow first (`review › fix`), one level under the
//! step that called it.

use super::runs::{fmt_cost, fmt_duration, fmt_tokens, is_failure_exit, newest_err};
use super::tool_feed::{ToolFeed, ToolStart};
use crate::model::StepDef;
use crate::redact::redact;
use crate::run_store::{Event, RunStore, invalidation_cutoff};
use std::collections::{BTreeMap, HashMap};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

/// The live renderer: the running steps' lines, redrawn in place (spec
/// 2026-12-18-progress-ux, "En vivo: mecánica").
pub mod live;

pub use live::{frame_diff, write_frame};

/// A step that ran less than this and exited ok prints no end line
/// (spec 2026-12-18-progress-ux, decision 2): its data stays in `keel
/// runs show`. A failure, or a step that asked, prints however brief.
const SHORT_STEP: Duration = Duration::from_secs(2);

pub struct Progress {
    /// Whether each tool an agent starts prints its own line.
    verbose: bool,
    /// The instant of the first event this process saw: the clock every
    /// progress line starts with counts from when the command started
    /// advancing the run, not from process start.
    t0: Option<Instant>,
    /// Per (run, step, iteration) seen in this process: where it sits in
    /// the tree, when it last started, how long it ran before a
    /// question stopped it (the wait for the answer is not the step's
    /// time) and — once it ends — where and how. Steps stay after they
    /// end: the live renderer freezes on `ended`/`exit`.
    steps: BTreeMap<StepKey, StepState>,
    /// Per (run, step, iteration) of a `block_started` in this process:
    /// the loop or foreach, its depth in the tree and when it started.
    blocks: BTreeMap<StepKey, BlockState>,
    /// Per agent step started in this process: the feed on its current
    /// attempt's jsonl, its last started tool and how many times each
    /// tool ran (without `keel_submit` and `keel_ask`).
    agents: HashMap<StepKey, AgentStep>,
    /// The steps that asked a question and wait: not running (the live
    /// renderer leaves them out) until their relaunch starts them
    /// again.
    paused: std::collections::HashSet<StepKey>,
    /// Each run's prefix: `<workflow> › ` for a called run, else empty.
    prefixes: HashMap<PathBuf, String>,
    /// The lines the events printed so far, as a pipe reads them and
    /// the live renderer holds them frozen: each event's, in order.
    log: Vec<String>,
    /// A pipe's lines that came while a prompt held the terminal, written
    /// first by the next draw (log mode only: a terminal's frame already
    /// holds them).
    deferred: Vec<String>,
    /// Whether stderr is a terminal: the live renderer draws the
    /// running steps' rows and redraws them in place; a pipe (log mode)
    /// sees a step when it ends, fails or asks (decision 5).
    live: bool,
    /// The frame the terminal holds drawn (live mode only): the last
    /// frame `redraw` wrote, what the next diff starts from.
    drawn: Vec<String>,
    /// The distinct models the steps that started in this process used,
    /// in order of first appearance: the tilde's fallback baseline when
    /// the header set none.
    models: Vec<String>,
    /// The workflow's front model — `defaults.model` when any agent
    /// step uses it, else the first agent step's (the header's rule,
    /// Task 3's `models_of`): the tilde's baseline (spec, decision 4),
    /// set when the header prints.
    front_model: Option<String>,
    /// Per run root: the step that called it, when another run's step
    /// did — from its `ChildOf` event, or its event log on a resume.
    callers: HashMap<PathBuf, Option<(PathBuf, String, u32)>>,
    /// Per run root, each step's enclosing block (the loop or foreach
    /// whose body holds it) from the frozen workflow; a load failure
    /// (no frozen copy) holds no parents.
    trees: HashMap<PathBuf, Option<HashMap<String, String>>>,
}

/// What one step's execution holds while it runs (spec
/// 2026-12-18-progress-ux, "Árbol de progreso"): where it started, where
/// it sits in the tree, and — once it ends — where and how it ended.
/// `ended`/`exit` are what the live renderer (Task 2) freezes its `▸`
/// line into; the log filters on them.
pub(crate) struct StepState {
    /// The step id of the loop or foreach whose body holds this step:
    /// `None` at the top level, or in a run another run's step called
    /// (its `Caller` chain carries that level). Written here, read by
    /// the live renderer (Task 4).
    #[allow(dead_code)]
    pub(crate) parent: Option<String>,
    /// `│ ` per level: one per loop or foreach that encloses the step,
    /// one per called run between it and the run the command advances.
    pub(crate) depth: u8,
    /// When this execution last started.
    pub(crate) started: Instant,
    /// The time it ran before a question stopped it; the wait for the
    /// answer is not the step's time.
    pub(crate) ran: Duration,
    /// When it ended; `None` while it runs.
    pub(crate) ended: Option<Instant>,
    /// How it ended, when it ended.
    pub(crate) exit: Option<String>,
    /// The iteration this execution is: 0 outside a loop or foreach.
    /// Read by the live renderer (Task 4).
    #[allow(dead_code)]
    pub(crate) iter: u32,
    /// Whether this execution asked a question (here or in an earlier
    /// process): a step that asked keeps its end line however brief.
    pub(crate) asked: bool,
    /// The model an agent step started with (the header, Task 3, lists
    /// them; a line shows one only when it differs from the first).
    pub(crate) model: Option<String>,
    /// The name and arguments of its last started tool.
    pub(crate) last_tool: Option<(String, String)>,
}

/// A loop or foreach in progress: when it started and its kind — `items`
/// for a foreach, `None` for a loop.
pub(crate) struct BlockState {
    pub(crate) kind: BlockKind,
    pub(crate) started: Instant,
}

pub(crate) enum BlockKind {
    Loop,
    Foreach { items: u32 },
}

/// A running step's identity: its run's root, its id, its iteration.
pub type StepKey = (PathBuf, String, u32);

/// An agent step's live reading of its attempt file (spec, "Leer el
/// jsonl de pi en directo").
#[derive(Default)]
struct AgentStep {
    feed: Option<ToolFeed>,
    /// Its last started tool, for the live renderer's running row.
    last: Option<ToolStart>,
    /// How many times each tool started, its name the key.
    counts: BTreeMap<String, u64>,
}

/// The running progress printer, built by `start` (a `OnceLock` because
/// its `verbose` comes from the command line).
static PROGRESS: OnceLock<Mutex<Progress>> = OnceLock::new();

/// The `run_store::observe` callback: prints `ev`'s lines, if it has
/// any. Does nothing until `start` built the printer. A stderr nobody
/// reads any more (`2>&1 | head`) is no reason to stop the run, so a
/// failed write is ignored.
pub(crate) fn print(store: &RunStore, ev: &Event) {
    let Some(progress) = PROGRESS.get() else {
        return;
    };
    // The terminal lock first, then the state's: an ask or approval
    // prompt holds the terminal while it reads, and every writer here
    // takes the same order — terminal, then state — so none deadlocks
    // and the frame a writer computed is the frame it writes (a writer
    // that released the state's lock between the two could write a
    // frame older than the one another wrote after it). A failure to
    // write is a broken pipe the run survives, like every progress
    // write.
    //
    // While a prompt waits on a person, the event is taken in but not
    // drawn: its lines wait in `deferred` (a pipe's) or in the frame (a
    // terminal's) for the next draw — the tick's, within a second of the
    // answer. Waiting for the terminal instead would hold up the step
    // that appended the event, and with it the run, until the answer.
    let terminal = crate::exec_ask::lock_for_draw();
    let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
    let lines = p.lines(store, ev, Instant::now());
    match terminal {
        Some(_terminal) => draw(&mut p, lines),
        None => p.defer(lines),
    }
}

/// Write `lines` — an event's, or a tick's — to stderr: in live mode
/// the frame's diff (the event's lines are its new rows; writing them
/// directly would print each twice); in log mode the lines themselves,
/// a pipe that never redraws.
fn draw(p: &mut Progress, lines: Vec<String>) {
    let mut err = std::io::stderr();
    if p.live {
        let _ = write_frame(&mut err, &p.redraw(Instant::now()));
    } else {
        let deferred = std::mem::take(&mut p.deferred);
        for line in deferred.into_iter().chain(lines) {
            let _ = writeln!(err, "{line}");
        }
    }
}

/// Set the tilde's baseline from the header's front model (spec,
/// decision 4): the workflow's `defaults.model` when any agent step
/// uses it, else the first agent step's. Called by the header's print
/// site. Every header overwrites: each one is a run this process is
/// about to advance, and a called run never prints a header in-process
/// (`run_called_workflow` advances through `advance_run`, not
/// `execute_quiet`) — so the last header printed is the run whose steps
/// the live rows hold.
pub(crate) fn set_front_model(model: String) {
    let Some(progress) = PROGRESS.get() else {
        return;
    };
    let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
    p.set_front_model(model);
}

/// An approval that prompts on the terminal: its message and prompt
/// rows are the frame's own (spec, "En vivo: mecánica" — a raw write
/// below the frame leaves rows `drawn` never recorded, and the next
/// redraw lands displaced). `ask_row` pauses the step's live row and
/// freezes the message; [`note_row`] freezes the prompt row as the
/// terminal holds it (its answer's echo included) after each read.
/// Both take the terminal lock first, then the state's — the order
/// every writer takes.
pub(crate) fn ask_row(root: &Path, step: &str, iteration: u32, message: &str) {
    let Some(progress) = PROGRESS.get() else {
        return;
    };
    let _terminal = crate::exec_ask::lock_terminal();
    let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
    let key: StepKey = (root.to_path_buf(), step.to_string(), iteration);
    p.paused.insert(key);
    let mut rows = Vec::new();
    for line in message.lines().filter(|l| !l.trim().is_empty()) {
        rows.push(line.to_string());
    }
    let lines = p.note(rows);
    draw(&mut p, lines);
}

/// Freeze `row` — a prompt row the terminal already holds, its typed
/// answer's echo included — as the frame's last row: the cursor sits
/// one below it, where the next redraw's diff starts from. The row is
/// already on the screen, so it is recorded, not written; only the
/// state's lock is taken — the caller holds the terminal's.
pub(crate) fn note_row(row: String) {
    let Some(progress) = PROGRESS.get() else {
        return;
    };
    let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
    if p.live {
        p.log.push(row.clone());
        p.drawn.push(row);
    }
}

/// Whether the advancing command's `--verbose` was given: the header
/// ends its second line with the word when it was (spec
/// 2026-12-18-progress-ux, "Cabecera"). False before `start`, when the
/// process never advances a run (or a test drives `Progress` directly).
pub(crate) fn is_verbose() -> bool {
    PROGRESS
        .get()
        .and_then(|p| p.lock().ok().map(|p| p.verbose))
        .unwrap_or(false)
}

/// Install the progress printer once per process: the `run_store`
/// observer and a thread that calls `tick` every second. `verbose` adds
/// a line per tool. The mode is stderr's at start (spec: "Sin TTY en
/// stderr al arrancar: log compacto"): a terminal draws the running
/// steps' rows in place, a pipe sees a step when it ends, fails or
/// asks. Only the first call takes effect.
pub fn start(verbose: bool) {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let _ = PROGRESS.set(Mutex::new(Progress::with_live(
            verbose,
            std::io::stderr().is_terminal(),
        )));
        crate::run_store::observe(print);
        std::thread::Builder::new()
            .name("keel-progress".to_string())
            .spawn(|| {
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    let Some(progress) = PROGRESS.get() else {
                        continue;
                    };
                    // The tick reads the running agents' feeds (its tools
                    // tally and last tool) in both modes); what it draws
                    // waits for the ask and approval prompts' turn — a
                    // garbled `answer > ` prompt is worse than a late
                    // frame (the terminal lock first, like `print`). In
                    // live mode the verbose per-tool lines are frozen
                    // rows — the frame prints them; a pipe never ticks
                    // lines of its own.
                    let terminal = crate::exec_ask::lock_for_draw();
                    let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
                    let lines = p.tick(Instant::now());
                    if p.live {
                        p.log.extend(lines.iter().cloned());
                    }
                    match terminal {
                        Some(_terminal) => draw(&mut p, lines),
                        None => p.defer(lines),
                    }
                }
            })
            .expect("spawn keel-progress");
    });
}

impl Progress {
    /// No `t0` of its own: it is set by the first `lines` call, the
    /// first event this process sees.
    pub fn new(verbose: bool) -> Self {
        Self::with_live(verbose, false)
    }

    /// `new`, with the mode fixed: `live` (a terminal on stderr) draws
    /// the running steps' rows and redraws them in place; the log (a
    /// pipe) sees a step when it ends, fails or asks.
    pub fn with_live(verbose: bool, live: bool) -> Self {
        Self {
            verbose,
            t0: None,
            steps: BTreeMap::new(),
            blocks: BTreeMap::new(),
            agents: HashMap::new(),
            paused: std::collections::HashSet::new(),
            prefixes: HashMap::new(),
            log: Vec::new(),
            deferred: Vec::new(),
            live,
            drawn: Vec::new(),
            models: Vec::new(),
            front_model: None,
            callers: HashMap::new(),
            trees: HashMap::new(),
        }
    }

    /// Keep `lines` for the next draw: a prompt holds the terminal. A
    /// terminal's frame already holds them (the next redraw writes them);
    /// a pipe writes them before its next lines.
    fn defer(&mut self, lines: Vec<String>) {
        if !self.live {
            self.deferred.extend(lines);
        }
    }

    /// The tilde's baseline (spec, decision 4): the workflow's front
    /// model, as the header computes it — `defaults.model` when any
    /// agent step uses it, else the first agent step's. Called by the
    /// header's print site before any step starts; it overwrites, for
    /// the same reason the free function does.
    pub fn set_front_model(&mut self, model: String) {
        self.front_model = Some(model);
    }

    /// The clocked lines `ev` prints at `now` (empty for none): the
    /// first line of each carries the clock; a continuation line (a
    /// question's options, a failed step's error) is indented 9 spaces
    /// from column 0. The lines land in the log buffer too — the
    /// pipe's own output and the live renderer's frozen rows.
    pub fn lines(&mut self, store: &RunStore, ev: &Event, now: Instant) -> Vec<String> {
        let out = self.event_lines(store, ev, now);
        self.log.extend(out.iter().cloned());
        out
    }

    /// `lines` without the recording: the body of the renderer.
    fn event_lines(&mut self, store: &RunStore, ev: &Event, now: Instant) -> Vec<String> {
        let t0 = *self.t0.get_or_insert(now);
        let clock = |text: String| clocked(now - t0, &text);
        let root = store.root.clone();
        match ev {
            // A run being created has no parent yet; `ChildOf` follows
            // when another run's step created it.
            Event::RunStarted { .. } => {
                self.prefixes.insert(root, String::new());
                return Vec::new();
            }
            Event::ChildOf {
                run,
                step,
                iteration,
            } => {
                self.prefixes.insert(root.clone(), called_prefix(store));
                let caller_root = root.with_file_name(run);
                self.callers
                    .insert(root, Some((caller_root, step.clone(), *iteration)));
                return Vec::new();
            }
            _ => {}
        }
        let prefix = self
            .prefixes
            .entry(root.clone())
            .or_insert_with(|| match store.parent() {
                Ok(Some(_)) => called_prefix(store),
                _ => String::new(),
            })
            .clone();
        match ev {
            Event::StepStarted {
                step,
                iteration,
                attempt,
                model,
                ..
            } => {
                let key = (root.clone(), step.clone(), *iteration);
                self.paused.remove(&key);
                // Where the step sits: its enclosing block, plus one
                // level per called run between this one and the run the
                // command advances.
                let (depth, parent) = self.place(&root, step);
                // A relaunch after an answer: an earlier process's
                // `StepQuestion` for this execution is still open in the
                // log (its `StepFinished` is yet to come). A step that
                // asked keeps its end line however brief — only a key
                // this process has not seen yet can carry one.
                let asked = !self.steps.contains_key(&key)
                    && store.events().ok().is_some_and(|events| {
                        let from = invalidation_cutoff(events.iter(), step);
                        events[from..]
                            .iter()
                            .rev()
                            .take_while(|ev| {
                                !matches!(
                                    ev,
                                    Event::StepFinished {
                                        step: s, ..
                                    } if s == step
                                )
                            })
                            .any(|ev| {
                                matches!(
                                    ev,
                                    Event::StepQuestion {
                                        step: s,
                                        iteration: i,
                                        ..
                                    } if s == step && *i == *iteration
                                )
                            })
                    });
                // The model rides the live renderer's row when it
                // differs from the first this process saw (spec,
                // decision 4): the first is the run's own first step's.
                if let Some(model) = model
                    && !self.models.contains(model)
                {
                    self.models.push(model.clone());
                }
                self.steps
                    .entry(key.clone())
                    .and_modify(|s| {
                        // A relaunch: the clock restarts, the time it
                        // ran before the question stays (the wait for
                        // the answer is not the step's time).
                        s.started = now;
                        s.ended = None;
                        s.exit = None;
                        s.model = model.clone();
                    })
                    .or_insert_with(|| StepState {
                        parent: parent.clone(),
                        depth,
                        started: now,
                        ran: Duration::ZERO,
                        ended: None,
                        exit: None,
                        iter: *iteration,
                        model: model.clone(),
                        last_tool: None,
                        asked,
                    });
                if model.is_some() {
                    // The agent step's tools: read its attempt file as pi
                    // writes it. Whatever the file holds now is an
                    // earlier pass's — a first start (this process or a
                    // `keel answer` relaunch) appended its StepStarted
                    // before pi rewrites the file, a retry after a
                    // question starts over in attempt-1 — so the feed
                    // leaves it unread until pi rewrites it.
                    let path = store
                        .steps_dir(step, *iteration)
                        .join(format!("attempt-{attempt}.jsonl"));
                    let agent = self.agents.entry(key).or_default();
                    agent.feed = Some(ToolFeed::after_current(path));
                }
                // A running step's row is the live renderer's (a
                // terminal): it prints with the next frame's diff, not
                // here. A pipe sees the step when it ends, fails or asks
                // (decision 5); its `StepStarted` prints nothing.
                Vec::new()
            }
            Event::StepRetry {
                step,
                iteration,
                attempt,
                reason,
            } => {
                // The last tools of the attempt that just ended, before
                // the feed moves to the next attempt's file (spec: "Al
                // acabar el paso se lee lo que falte").
                let indent = self.indent(&root, step, *iteration);
                let name = format!("{indent}{prefix}{}", step_name(step, *iteration));
                let mut lines = Vec::new();
                if let Some(agent) = self
                    .agents
                    .get_mut(&(root.clone(), step.clone(), *iteration))
                {
                    lines = read_agent(agent, t0, now, &name, self.verbose);
                    let dir = store.steps_dir(step, *iteration);
                    // The next attempt's file, when it appears, is this
                    // pass's — whatever is there now is an earlier
                    // execution's (`resume --from` left it behind).
                    agent.feed = Some(ToolFeed::after_current(
                        dir.join(format!("attempt-{attempt}.jsonl")),
                    ));
                }
                lines.push(clock(format!(
                    "{indent}↺ {prefix}{}  retry {attempt} — {}",
                    step_name(step, *iteration),
                    clip(&redact(reason), 120)
                )));
                lines
            }
            Event::BlockStarted {
                step,
                iteration,
                kind,
                items,
            } => {
                // The block's own place: its body steps nest one level
                // under it (plus one per called run above).
                let (depth, parent) = self.place(&root, step);
                let kind = match (kind.as_str(), items) {
                    ("foreach", Some(items)) => BlockKind::Foreach { items: *items },
                    ("foreach", None) => BlockKind::Foreach { items: 0 },
                    _ => BlockKind::Loop,
                };
                let tail = match kind {
                    BlockKind::Foreach { items } => format!(" · {items} items"),
                    BlockKind::Loop => String::new(),
                };
                let glyph = match kind {
                    BlockKind::Foreach { .. } => '⇉',
                    BlockKind::Loop => '⟳',
                };
                self.blocks.insert(
                    (root.clone(), step.clone(), *iteration),
                    BlockState { kind, started: now },
                );
                // The block step runs its body itself: it holds a place
                // in the tree like any step, for its own `StepFinished`.
                self.steps
                    .entry((root.clone(), step.clone(), *iteration))
                    .or_insert_with(|| StepState {
                        parent,
                        depth,
                        started: now,
                        ran: Duration::ZERO,
                        ended: None,
                        exit: None,
                        iter: *iteration,
                        model: None,
                        last_tool: None,
                        asked: false,
                    });
                let indent = "│ ".repeat(depth as usize);
                vec![clock(format!(
                    "{indent}{glyph} {prefix}{}{tail}",
                    step_name(step, *iteration)
                ))]
            }
            Event::StepQuestion {
                step,
                iteration,
                question,
                options,
                ..
            } => {
                let key = (root.clone(), step.clone(), *iteration);
                let indent = self.indent(&root, step, *iteration);
                if let Some(state) = self.steps.get_mut(&key) {
                    state.ran += now - state.started;
                    state.asked = true;
                }
                // The last tools of this pass: the relaunch rewrites
                // attempt-1.jsonl from 0, so this is the last chance to
                // read them. The step then waits: not running (the live
                // renderer leaves it out), its feed kept for the
                // relaunch.
                let name = format!("{indent}{prefix}{}", step_name(step, *iteration));
                let mut lines = Vec::new();
                if let Some(agent) = self.agents.get_mut(&key) {
                    lines = read_agent(agent, t0, now, &name, self.verbose);
                }
                self.paused.insert(key);
                lines.push(clock(format!(
                    "{indent}? {prefix}{} asks: {}",
                    step_name(step, *iteration),
                    flat_row(question),
                )));
                // The options follow the question's indentation: the
                // clock's 7 columns, then two per tree level — each one
                // physical row, a `\n` inside collapsed (the frame counts
                // a row as one; a wrapped one breaks the cursor's
                // arithmetic).
                let cont = continuation(&indent);
                for (i, option) in options.iter().enumerate() {
                    lines.push(format!("{cont}{}) {}", i + 1, flat_row(option)));
                }
                lines
            }
            Event::StepFinished {
                step,
                iteration,
                exit,
                cost_usd,
                usage,
            } => {
                let key = (root.clone(), step.clone(), *iteration);
                let agent = self.agents.remove(&key);
                self.paused.remove(&key);
                if exit == "skipped" {
                    return Vec::new();
                }
                let failure = is_failure_exit(exit);
                let mut ran = Duration::ZERO;
                let mut asked = false;
                if let Some(state) = self.steps.get_mut(&key) {
                    state.ended = Some(now);
                    state.exit = Some(exit.clone());
                    ran = state.ran + (now - state.started);
                    asked = state.asked;
                }
                let name = step_name(step, *iteration);
                // A loop or foreach ends with its own glyph and its whole
                // duration; a foreach repeats its item count; an exit
                // other than `done` names itself. A block that ends
                // `failed` (its `until` did not evaluate, its body broke)
                // ends with `✗` and its error under it, like a failed
                // step; other exits keep the block's glyph.
                if let Some(block) = self.blocks.get(&key) {
                    let block_indent = self.indent(&root, step, *iteration);
                    let dur = fmt_duration((now - block.started).as_millis() as i64);
                    // A foreach repeats its item count, then the whole
                    // duration follows.
                    let items = match block.kind {
                        BlockKind::Foreach { items } => format!(" · {items} items"),
                        BlockKind::Loop => String::new(),
                    };
                    let exit_seg = if *exit != "done" {
                        format!(" · {exit}")
                    } else {
                        String::new()
                    };
                    let glyph = if *exit == "failed" {
                        '✗'
                    } else {
                        match block.kind {
                            BlockKind::Foreach { .. } => '⇉',
                            BlockKind::Loop => '⟳',
                        }
                    };
                    let mut line =
                        format!("{block_indent}{glyph} {prefix}{name}{items}{exit_seg} · {dur}");
                    let failures = if *exit == "failed" {
                        failure_lines(store, step, *iteration)
                    } else {
                        Vec::new()
                    };
                    if let Some(first) = failures.first() {
                        line.push_str(&format!(" · {}", clip(first, 60)));
                    }
                    let mut lines = vec![clock(line)];
                    if *exit == "failed" {
                        let cont = continuation(&block_indent);
                        for error in failures {
                            lines.push(format!("{cont}{error}"));
                        }
                    }
                    return lines;
                }
                // A step that ran under 2 s and exited ok prints nothing
                // (spec, decision 2): its data stays in `keel runs show`.
                // A failure, or a step that asked, prints however brief.
                // Only a step this process saw start: a decision
                // (`keel approve`) records the exit of a step that
                // started in another process — its line prints however
                // brief (with no duration either), like a rejection's.
                if !failure && !asked && ran < SHORT_STEP && self.steps.contains_key(&key) {
                    return Vec::new();
                }
                let indent = self.indent(&root, step, *iteration);
                let glyph = if failure { '✗' } else { '✓' };
                let mut line = format!("{indent}{glyph} {prefix}{name}");
                if *exit != "done" {
                    line.push_str(&format!(" · {exit}"));
                }
                // The duration only when this process saw the step run:
                // a decision (`keel approve`/`reject`) records the exit
                // of a step that started in another process — a `· 0s`
                // there would invent a time.
                if let Some(state) = self.steps.get(&key) {
                    line.push_str(" · ");
                    line.push_str(&fmt_duration(
                        (state.ran + (now - state.started)).as_millis() as i64,
                    ));
                }
                let tokens = usage["totalTokens"].as_f64().unwrap_or(0.0) as u64;
                if tokens > 0 {
                    line.push_str(" · ");
                    line.push_str(&fmt_tokens(tokens));
                }
                if *cost_usd > 0.0 {
                    line.push_str(" · ");
                    line.push_str(&fmt_cost(*cost_usd));
                }
                // A failure's first error line rides its end line (spec,
                // "Un paso que falla": `<error en la misma línea>`),
                // clipped, right after the duration; the whole detail
                // goes under it below.
                let failures = if failure {
                    failure_lines(store, step, *iteration)
                } else {
                    Vec::new()
                };
                if let Some(first) = failures.first() {
                    line.push_str(&format!(" · {}", clip(first, 60)));
                }
                // The agent's tools: what its attempt file still holds,
                // read once more before counting — the ticker may have
                // missed a fast step's last tools (spec, "Leer el jsonl
                // de pi en directo").
                let mut lines = Vec::new();
                if let Some(mut ag) = agent {
                    let name = format!("{indent}{prefix}{name}");
                    lines = read_agent(&mut ag, t0, now, &name, self.verbose);
                    // The tools tally stays behind --verbose (spec,
                    // decision 3): without it the line ends at the
                    // tokens.
                    if self.verbose && !ag.counts.is_empty() {
                        line.push_str(" · ");
                        line.push_str(&tools_summary(&ag.counts));
                    }
                }
                lines.push(clock(line));
                if failure {
                    // The whole detail follows its step's indentation:
                    // the clock's 7 columns, then two per tree level.
                    let cont = continuation(&indent);
                    for error in failures {
                        lines.push(format!("{cont}{error}"));
                    }
                }
                lines
            }
            _ => Vec::new(),
        }
    }

    /// Where `step` of `root` sits in the tree: `(depth, parent)` — one
    /// `│ ` per loop or foreach that encloses it in its own run, plus
    /// one per called run between it and the run the command advances.
    /// `parent` is the innermost enclosing block's step id, when there is
    /// one — the structure of the run's frozen workflow, not what this
    /// process happened to see.
    fn place(&mut self, root: &Path, step: &str) -> (u8, Option<String>) {
        let depth = self.call_level(root) + self.block_depth(root, step);
        (
            depth as u8,
            self.parents_of(root).and_then(|p| p.get(step).cloned()),
        )
    }

    /// How many called runs sit between `root` and the run the command
    /// advances: one per `ChildOf` link from `root` up, 0 at the top —
    /// the calling step's own depth counts too, so a step of a run
    /// called from inside a loop nests under that loop as well.
    fn call_level(&mut self, root: &Path) -> u32 {
        match self.caller_of(root) {
            None => 0,
            Some((caller_root, caller_step, _)) => {
                1 + self.call_level(&caller_root) + self.block_depth(&caller_root, &caller_step)
            }
        }
    }

    /// The step of the run that called `root`, when one did: its
    /// `ChildOf` event, from the callers this process recorded or read
    /// back from `root`'s own log.
    fn caller_of(&mut self, root: &Path) -> Option<(PathBuf, String, u32)> {
        if let Some(caller) = self.callers.get(root) {
            return caller.clone();
        }
        let caller = RunStore {
            root: root.to_path_buf(),
        }
        .parent()
        .ok()
        .flatten()
        .map(|p| (root.with_file_name(p.run), p.step, p.iteration));
        self.callers.insert(root.to_path_buf(), caller.clone());
        caller
    }

    /// How many loops or foreaches enclose `step` in `root`'s frozen
    /// workflow: the parent chain's length. A run without a frozen
    /// workflow (or one that does not load) has no levels.
    fn block_depth(&mut self, root: &Path, step: &str) -> u32 {
        let Some(parents) = self.parents_of(root) else {
            return 0;
        };
        let mut depth = 0;
        let mut current = step;
        while let Some(parent) = parents.get(current) {
            depth += 1;
            current = parent;
        }
        depth
    }

    /// Each step of `root`'s frozen workflow and the block whose body
    /// holds it — the innermost enclosing loop or foreach, keyed by step
    /// id — cached per run. A workflow that does not load (no frozen
    /// copy) holds no parents.
    fn parents_of(&mut self, root: &Path) -> Option<HashMap<String, String>> {
        if let Some(tree) = self.trees.get(root) {
            return tree.clone();
        }
        let tree = crate::loader::load_workflow_dir(&root.join("workflow"), None)
            .ok()
            .map(|lw| {
                fn collect(steps: &[StepDef], into: &mut HashMap<String, String>) {
                    for step in steps {
                        if let Some(body) = step.body() {
                            for child in body {
                                into.insert(child.id.clone(), step.id.clone());
                            }
                            collect(body, into);
                        }
                    }
                }
                let mut parents = HashMap::new();
                collect(&lw.def.steps, &mut parents);
                parents
            });
        self.trees.insert(root.to_path_buf(), tree.clone());
        tree
    }

    /// `│ ` per level of `step`'s place in the tree: the depth its
    /// `StepStarted` recorded for this run (a block records its own
    /// `BlockStarted`, so its end line indents like its start).
    pub(crate) fn indent(&self, root: &Path, step: &str, iter: u32) -> String {
        self.steps
            .get(&(root.to_path_buf(), step.to_string(), iter))
            .map(|state| "│ ".repeat(state.depth as usize))
            .unwrap_or_default()
    }

    /// `lines` — rows an approval's message, or a prompt row the
    /// terminal already holds — become the frame's frozen rows, under
    /// everything frozen so far; the diff prints them. The caller holds
    /// the terminal lock and the state's.
    pub(crate) fn note(&mut self, lines: Vec<String>) -> Vec<String> {
        let out = lines;
        self.log.extend(out.iter().cloned());
        out
    }

    /// The lines due at `now`, for the ticker: with `verbose`, one line
    /// per new tool. The heartbeat is gone — the live renderer's rows
    /// tick in place, a pipe sees only events (decision 5) — and a
    /// pipe's tools print with the event that closes the pass (its end,
    /// question or retry), which reads what the attempt file holds. The
    /// ticker itself keeps running; the live renderer draws from these
    /// reads (the last tool of each running step). Until the first event
    /// sets `t0`, nothing is due.
    pub fn tick(&mut self, now: Instant) -> Vec<String> {
        let Some(t0) = self.t0 else {
            return Vec::new();
        };
        if !self.live {
            return Vec::new();
        }
        let mut out = Vec::new();
        // Verbose: one line per new tool. A step waiting on a question
        // prints nothing until it relaunches.
        let keys: Vec<(PathBuf, String, u32)> = self
            .agents
            .keys()
            .filter(|key| !self.paused.contains(key))
            .cloned()
            .collect();
        for key in keys {
            // The indent first, the called run's prefix inside it —
            // the order every event line prints (`│ ✓ inner › work`).
            let name = format!(
                "{}{}{}",
                self.indent(&key.0, &key.1, key.2),
                self.prefixes.get(&key.0).cloned().unwrap_or_default(),
                step_name(&key.1, key.2)
            );
            let last = self.agents.get_mut(&key).map(|agent| {
                let lines = read_agent(agent, t0, now, &name, self.verbose);
                let last = agent.last.clone();
                (lines, last)
            });
            if let Some((lines, last)) = last {
                out.extend(lines);
                self.sync_last_tool(&key, &last);
            }
        }
        out
    }

    /// The step's `last_tool`, from its agent's latest started tool: the
    /// live renderer (Task 4) prints it beside a running step's time.
    fn sync_last_tool(&mut self, key: &StepKey, last: &Option<ToolStart>) {
        if let Some(state) = self.steps.get_mut(key)
            && let Some(tool) = last
        {
            state.last_tool = Some((tool.name.clone(), tool.args.clone()));
        }
    }
}

/// Read `agent`'s feed once: its last tool and — with `verbose`, one
/// clocked line per new tool (`keel_submit` and `keel_ask` never print
/// and never count).
fn read_agent(
    agent: &mut AgentStep,
    t0: Instant,
    now: Instant,
    name: &str,
    verbose: bool,
) -> Vec<String> {
    let Some(feed) = agent.feed.as_mut() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for tool in feed.read() {
        if tool.name == "keel_submit" || tool.name == "keel_ask" {
            continue;
        }
        let line = verbose.then(|| {
            clocked(
                now - t0,
                &format!(
                    "  · {name} {}: {}",
                    tool.name,
                    clip(&redact(&tool.args), 120)
                ),
            )
        });
        let ToolStart { name, args } = tool;
        agent.last = Some(ToolStart {
            name: name.clone(),
            args: args.clone(),
        });
        *agent.counts.entry(name).or_insert(0) += 1;
        if let Some(line) = line {
            out.push(line);
        }
    }
    out
}

/// `<n> tools: <t>×<k> …`: the most used first, ties by name, up to
/// five, then `+<n> more` (spec, "Tools de un paso").
pub(crate) fn tools_summary(counts: &BTreeMap<String, u64>) -> String {
    let total: u64 = counts.values().sum();
    let mut by_use: Vec<(&String, &u64)> = counts.iter().collect();
    by_use.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    let list: Vec<String> = by_use
        .iter()
        .take(5)
        .map(|(name, n)| format!("{name}×{n}"))
        .collect();
    let mut summary = format!(
        "{total} tool{}: {}",
        if total == 1 { "" } else { "s" },
        list.join(" ")
    );
    if by_use.len() > 5 {
        summary.push_str(&format!(" +{} more", by_use.len() - 5));
    }
    summary
}

/// The clock column: `m:ss` (`h:mm:ss` past an hour), right-aligned in 5,
/// then two spaces.
pub(crate) fn clocked(since_start: Duration, text: &str) -> String {
    let s = since_start.as_secs();
    let clock = if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    };
    format!("{clock:>5}  {text}")
}

/// The lines under a failed step: its error, one entry per line,
/// redacted and clipped to 120 characters (spec, "Error de un paso
/// fallido"); empty when there is none. The `error` field of its
/// `output.json` first, then the reason of its last retry, then the last
/// non-empty lines of its newest `attempt-<n>.err`.
pub(crate) fn failure_lines(store: &RunStore, step: &str, iteration: u32) -> Vec<String> {
    let dir = store.steps_dir(step, iteration);
    let mut out = Vec::new();
    // Only the step's current execution counts: a `resume --from` left
    // the earlier execution's attempt files in the directory and its
    // retries in the events.
    let events = store.events().unwrap_or_default();
    let from = invalidation_cutoff(events.iter(), step);
    let current: &[Event] = &events[from..];
    let last_started = current.iter().rposition(|ev| {
        matches!(ev, Event::StepStarted { step: s, iteration: it, .. }
                if s == step && *it == iteration)
    });
    // (1) The top-level `error` of its output: a failed script's output
    // is `{stdout, stderr, error}`; a step that could not start fails
    // with `{error}`.
    let error = std::fs::read_to_string(dir.join("output.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|output| output["error"].as_str().map(str::to_string));
    if let Some(error) = error {
        for line in error.lines() {
            out.push(clip(&redact(line), 120));
        }
    }
    // (2) The reason of the last retry of this execution — after the
    // step's last start, so a relaunch after an answered question does
    // not show the question's retry reason.
    let retries = || {
        current
            .iter()
            .skip(last_started.map_or(0, |at| at + 1))
            .filter_map(|ev| match ev {
                Event::StepRetry {
                    step: s,
                    iteration: it,
                    attempt,
                    reason,
                } if s == step && *it == iteration => Some((*attempt, reason.clone())),
                _ => None,
            })
            .max_by_key(|(attempt, _)| *attempt)
    };
    if out.is_empty()
        && let Some((_, reason)) = retries()
    {
        out.push(clip(&redact(&reason), 120));
    }
    // (3) The last five non-empty lines of this execution's current
    // `attempt-<n>.err`: a higher-numbered file of the step's earlier
    // executions does not count.
    let attempt = super::runs::current_attempt(current.iter(), step, iteration);
    let Ok(dir_rel) = dir.strip_prefix(store.root.join("steps")) else {
        return out;
    };
    if let Some((_, tail)) = newest_err(
        &store.root,
        &format!("steps/{}", dir_rel.display()),
        attempt,
    ) {
        out.extend(tail.into_iter().map(|l| clip(&redact(&l), 120)));
    }
    out
}

/// `s` on one line (whitespace runs collapsed), cut to `max` characters
/// plus `…`.
pub(crate) fn clip(s: &str, max: usize) -> String {
    let one_line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        return one_line;
    }
    let mut cut: String = one_line.chars().take(max).collect();
    cut.push('…');
    cut
}

/// The continuation column of a line indented with `indent`: the clock's
/// 7 columns, the glyph's 2, then the tree's — 9 spaces at the top
/// (under the step's name, as today), one `│ ` more per level.
fn continuation(indent: &str) -> String {
    format!("       {indent}  ")
}

/// A question or option an agent sent, as one frame row: whitespace
/// collapsed to single spaces (a `\n` inside would wrap in the terminal,
/// and a row spanning 2+ physical rows counts as 1 in the frame — every
/// later up-move undershoots), cut to the row's width so `render`'s
/// clip adds nothing.
fn flat_row(s: &str) -> String {
    clip(s, 100)
}

/// `step`, or `step #<n>` for a loop iteration or foreach item.
fn step_name(step: &str, iteration: u32) -> String {
    match iteration {
        0 => step.to_string(),
        n => format!("{step} #{n}"),
    }
}

/// `<workflow> › ` for a run another run's step called: its `workflow`
/// from the run's own log — the state snapshot first (it is there
/// already when the run created), the `RunStarted` event when it is not
/// (a child observed between its creation and its first snapshot).
fn called_prefix(store: &RunStore) -> String {
    let workflow = store
        .read_state()
        .ok()
        .and_then(|s| s["workflow"].as_str().map(str::to_string))
        .or_else(|| {
            store.events().ok().and_then(|events| {
                events.iter().find_map(|ev| match ev {
                    Event::RunStarted { workflow, .. } => Some(workflow.clone()),
                    _ => None,
                })
            })
        });
    workflow.map(|w| format!("{w} › ")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_answered_in_the_moment_does_not_count_the_wait_as_its_time() {
        let home = std::env::temp_dir().join(format!("keel-progress-{}", std::process::id()));
        let store = RunStore {
            root: home.join("history").join("r"),
        };
        let mut p = Progress::new(false);
        p.prefixes.insert(store.root.clone(), String::new());
        let started = || Event::StepStarted {
            step: "work".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        };
        let now = Instant::now();
        p.lines(&store, &started(), now);
        // The step works for over a second before it asks.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        p.lines(
            &store,
            &Event::StepQuestion {
                step: "work".into(),
                iteration: 0,
                question: "Which db?".into(),
                options: Vec::new(),
                cost_usd: 0.0,
            },
            Instant::now(),
        );
        // The person thinks for over a second before answering.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        p.lines(&store, &started(), Instant::now());
        let done = p.lines(
            &store,
            &Event::StepFinished {
                step: "work".into(),
                iteration: 0,
                exit: "done".into(),
                cost_usd: 0.0,
                usage: serde_json::Value::Null,
            },
            Instant::now(),
        );
        assert_eq!(
            done,
            vec![" 0:02  ✓ work · 1s".to_string()],
            "the wait is not the step's time"
        );
    }

    #[test]
    fn the_clock_is_right_aligned_in_five_columns_then_two_spaces() {
        assert_eq!(clocked(Duration::from_secs(5), "▸ work"), " 0:05  ▸ work");
        assert_eq!(
            clocked(Duration::from_secs(65), "✓ work done"),
            " 1:05  ✓ work done"
        );
        assert_eq!(
            clocked(Duration::from_secs(3661), "⟳ again"),
            "1:01:01  ⟳ again"
        );
    }

    #[test]
    fn a_failed_step_shows_only_its_current_execution_error() {
        // A run whose `work` retried, exhausted and was resumed --from:
        // its directory still holds the earlier execution's attempt files
        // and its events the earlier step_retry. Only the current
        // execution's error may show.
        let home = std::env::temp_dir().join(format!("keel-progress-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let store = RunStore {
            root: home.join("history").join("r"),
        };
        std::fs::create_dir_all(store.root.join("steps").join("work")).unwrap();
        // The earlier execution: attempt-2.err, then a retry, then the
        // resume invalidating the step.
        let stale = store.root.join("steps/work/attempt-2.err");
        std::fs::write(&stale, "OLD-ERR-2\n").unwrap();
        // Newer than everything below: which file is the current
        // execution's comes from the events, never from file times.
        std::fs::File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(10))
            .unwrap();
        let started = || Event::StepStarted {
            step: "work".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        };
        store.append(&started()).unwrap();
        store
            .append(&Event::StepRetry {
                step: "work".into(),
                iteration: 0,
                attempt: 2,
                reason: "the run ended without calling keel_submit".into(),
            })
            .unwrap();
        store
            .append(&Event::StepFinished {
                step: "work".into(),
                iteration: 0,
                exit: "exhausted".into(),
                cost_usd: 0.0,
                usage: serde_json::Value::Null,
            })
            .unwrap();
        store
            .append(&Event::StepInvalidated {
                step: "work".into(),
            })
            .unwrap();
        // The current execution: attempt-1.err only.
        store.append(&started()).unwrap();
        std::fs::write(store.root.join("steps/work/attempt-1.err"), "NEW-ERR\n").unwrap();

        let lines = failure_lines(&store, "work", 0);

        assert_eq!(
            lines,
            vec!["NEW-ERR".to_string()],
            "the earlier execution's retry reason and attempt-2.err must not show"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_failed_foreach_item_shows_its_error_despite_a_later_item_starting() {
        // A foreach with concurrency: item 1 starts, item 2 starts, item 1
        // retries and writes its attempt file, item 3 starts, then item 1
        // fails. Item 3's start is not item 1's execution.
        let home = std::env::temp_dir().join(format!("keel-progress-each-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let store = RunStore {
            root: home.join("history").join("r"),
        };
        std::fs::create_dir_all(store.steps_dir("work", 1)).unwrap();
        // Each event stamped one second after the previous one, so the
        // attempt file's time falls strictly between item 1's and item 3's
        // starts.
        let base = chrono::Utc::now() - chrono::Duration::seconds(60);
        let at = |s: i64| base + chrono::Duration::seconds(s);
        let mut log = String::new();
        let mut put = |secs: i64, ev: Event| {
            let mut value = serde_json::to_value(&ev).unwrap();
            value["at"] =
                serde_json::json!(at(secs).to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
            log.push_str(&format!("{value}\n"));
        };
        let started = |iteration| Event::StepStarted {
            step: "work".into(),
            iteration,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        };
        put(0, started(1));
        put(1, started(2));
        put(
            2,
            Event::StepRetry {
                step: "work".into(),
                iteration: 1,
                attempt: 2,
                reason: "the run ended without calling keel_submit".into(),
            },
        );
        put(4, started(3));
        put(
            5,
            Event::StepFinished {
                step: "work".into(),
                iteration: 1,
                exit: "exhausted".into(),
                cost_usd: 0.0,
                usage: serde_json::Value::Null,
            },
        );
        std::fs::write(store.root.join("events.jsonl"), log).unwrap();
        let err = store.steps_dir("work", 1).join("attempt-2.err");
        std::fs::write(&err, "ITEM-1-ERR\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&err)
            .unwrap()
            .set_modified(at(3).into())
            .unwrap();

        let lines = failure_lines(&store, "work", 1);

        assert_eq!(
            lines,
            vec![
                "the run ended without calling keel_submit".to_string(),
                "ITEM-1-ERR".to_string()
            ],
            "another item's later start must not hide item 1's error"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn clip_collapses_whitespace_and_cuts_at_max_characters() {
        assert_eq!(clip("a  b\n c", 10), "a b c");
        assert_eq!(clip("abcdefghij", 5), "abcde…");
        // Cut at characters, not bytes.
        assert_eq!(clip("ííííí", 3), "ííí…");
    }

    /// A temp store root with the events and the attempt file the tests
    /// below need, and the helpers that build iteration-0 events.
    struct Fixture {
        home: PathBuf,
        store: RunStore,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    impl Fixture {
        /// Write `file` in the step's directory — after the step started:
        /// pi creates its files, and writes them, only once it runs.
        fn write(&self, file: &str, text: &str) {
            std::fs::write(self.store.steps_dir("work", 0).join(file), text).unwrap();
        }
    }

    fn fixture(attempt: &str) -> Fixture {
        let home = std::env::temp_dir().join(format!(
            "keel-progress-tools-{}-{:?}",
            std::process::id(),
            std::time::Instant::now()
        ));
        std::fs::create_dir_all(&home).unwrap();
        let store = RunStore {
            root: home.join("history").join("r"),
        };
        std::fs::create_dir_all(store.steps_dir("work", 0)).unwrap();
        if !attempt.is_empty() {
            std::fs::write(store.steps_dir("work", 0).join("attempt-1.jsonl"), attempt).unwrap();
        }
        Fixture { home, store }
    }

    /// A child run `inner` whose `work` step the parent's `fix` called,
    /// with its RunStarted and ChildOf appended to its log: `inner ›
    /// work`, one level under `fix`.
    fn called_run(store: &RunStore) -> RunStore {
        let child = store.sibling("inner");
        std::fs::create_dir_all(child.root.join("workflow").join("nodes")).unwrap();
        std::fs::write(
            child.root.join("workflow").join("workflow.yaml"),
            "steps:\n  - id: work\n    uses: work\n",
        )
        .unwrap();
        child
            .append(&Event::RunStarted {
                id: "inner".into(),
                workflow: "inner".into(),
                launch_dir: String::new(),
                started_at: chrono::Utc::now(),
            })
            .unwrap();
        child
            .append(&Event::ChildOf {
                run: "r".into(),
                step: "fix".into(),
                iteration: 0,
            })
            .unwrap();
        child
    }

    fn started(model: Option<&str>) -> Event {
        Event::StepStarted {
            step: "work".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: model.map(str::to_string),
            thinking: None,
        }
    }

    fn finished(exit: &str) -> Event {
        Event::StepFinished {
            step: "work".into(),
            iteration: 0,
            exit: exit.into(),
            cost_usd: 0.0,
            usage: serde_json::Value::Null,
        }
    }

    #[test]
    fn a_verbose_tools_line_of_a_called_runs_step_indents_before_the_prefix() {
        // A step of a run another run's step called: the tree's indent
        // comes first, the called run's prefix (`inner › `) inside it —
        // every event line puts the indent first (`│ ✓ inner › work`).
        let fx = fixture("");
        let child = called_run(&fx.store);
        let t0 = Instant::now();
        let mut p = Progress::with_live(true, true);
        let started = started(Some("x/mod"));
        child.append(&started).unwrap();
        p.lines(&child, &started, t0);
        // pi writes the attempt file only once it runs, after the start.
        std::fs::create_dir_all(child.steps_dir("work", 0)).unwrap();
        std::fs::write(
            child.steps_dir("work", 0).join("attempt-1.jsonl"),
            "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg rc\"}}\n",
        )
        .unwrap();
        assert_eq!(
            p.tick(t0 + Duration::from_secs(1)),
            vec![" 0:01    · │ inner › work bash: rg rc".to_string()]
        );
    }

    #[test]
    fn a_live_line_of_a_called_runs_step_indents_before_the_prefix() {
        // The live row of a called run's step, like every event line:
        // the indent first, the caller's prefix inside it — `│ ▸ inner
        // › work · 30s (bash: rg rc)`.
        let fx = fixture("");
        let child = called_run(&fx.store);
        let t0 = Instant::now();
        let mut p = Progress::with_live(false, true);
        let started = started(Some("x/mod"));
        child.append(&started).unwrap();
        p.lines(&child, &started, t0);
        // pi writes the attempt file only once it runs, after the start.
        std::fs::create_dir_all(child.steps_dir("work", 0)).unwrap();
        std::fs::write(
            child.steps_dir("work", 0).join("attempt-1.jsonl"),
            "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg rc\"}}\n",
        )
        .unwrap();
        p.tick(t0 + Duration::from_secs(30));
        assert_eq!(
            p.render(t0 + Duration::from_secs(30)),
            vec![" 0:00  │ ▸ inner › work · 30s  bash: rg rc".to_string()]
        );
    }

    #[test]
    fn verbose_prints_a_line_per_tool_as_it_starts_and_counts_them_when_the_step_ends() {
        let fx = fixture("");
        let t0 = Instant::now();
        let mut p = Progress::with_live(true, true);
        p.prefixes.insert(fx.store.root.clone(), String::new());
        p.lines(&fx.store, &started(Some("x/mod")), t0);
        // The attempt file appears only once pi runs, after the start.
        fx.write(
            "attempt-1.jsonl",
            concat!(
                "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg rc\"}}\n",
                "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"ls\"}}\n",
                "{\"type\":\"tool_execution_start\",\"toolName\":\"read\",\"args\":{\"path\":\"a.rs\"}}\n",
                "{\"type\":\"tool_execution_start\",\"toolName\":\"keel_submit\",\"args\":{\"exit\":\"done\"}}\n",
            ),
        );
        let tools = p.tick(t0 + Duration::from_secs(1));
        assert_eq!(tools[0], " 0:01    · work bash: rg rc");
        assert_eq!(tools.len(), 3, "keel_submit is not listed: {tools:?}");
        let done = p.lines(&fx.store, &finished("done"), t0 + Duration::from_secs(2));
        assert!(done[0].ends_with(" · 3 tools: bash×2 read×1"), "{done:?}");
    }

    #[test]
    fn a_fast_verbose_step_prints_its_last_tools_under_its_own_end_line() {
        // No tick before the step ends: the final read prints them.
        let fx = fixture("");
        let t0 = Instant::now();
        let mut p = Progress::new(true);
        p.prefixes.insert(fx.store.root.clone(), String::new());
        p.lines(&fx.store, &started(Some("x/mod")), t0);
        // The attempt file appears only once pi runs, after the start.
        fx.write(
            "attempt-1.jsonl",
            concat!(
                "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg rc\"}}\n",
                "{\"type\":\"tool_execution_start\",\"toolName\":\"read\",\"args\":{\"path\":\"a.rs\"}}\n",
            ),
        );
        let done = p.lines(&fx.store, &finished("done"), t0 + Duration::from_secs(2));
        assert_eq!(
            done,
            vec![
                " 0:02    · work bash: rg rc".to_string(),
                " 0:02    · work read: a.rs".to_string(),
                " 0:02  ✓ work · 2s · 2 tools: bash×1 read×1".to_string(),
            ],
            "{done:?}"
        );
    }

    #[test]
    fn the_tools_of_the_attempt_before_a_retry_count_too() {
        let fx = fixture("");
        let t0 = Instant::now();
        let mut p = Progress::new(true);
        p.prefixes.insert(fx.store.root.clone(), String::new());
        p.lines(&fx.store, &started(Some("x/mod")), t0);
        // No tick: attempt-1's bash only shows through the retry's read.
        // pi writes attempt-1 only after the step started.
        fx.write(
            "attempt-1.jsonl",
            "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg rc\"}}\n",
        );
        p.lines(
            &fx.store,
            &Event::StepRetry {
                step: "work".into(),
                iteration: 0,
                attempt: 2,
                reason: "the run ended without calling keel_submit".into(),
            },
            t0 + Duration::from_secs(1),
        );
        // pi writes attempt-2 only after the retry started it.
        fx.write(
            "attempt-2.jsonl",
            "{\"type\":\"tool_execution_start\",\"toolName\":\"read\",\"args\":{\"path\":\"a.rs\"}}\n",
        );
        let done = p.lines(&fx.store, &finished("done"), t0 + Duration::from_secs(2));
        // The verbose per-tool line of attempt-2's read comes with the
        // finish: the end line is the last.
        assert!(
            done.last().unwrap().ends_with(" · 2 tools: bash×1 read×1"),
            "{done:?}"
        );
    }

    #[test]
    fn the_tools_before_a_question_count_through_the_relaunch() {
        let fx = fixture("");
        let t0 = Instant::now();
        let mut p = Progress::with_live(true, true);
        p.prefixes.insert(fx.store.root.clone(), String::new());
        p.lines(&fx.store, &started(Some("x/mod")), t0);
        // pi writes the attempt file after the step started; the
        // question reads what the first pass started.
        fx.write(
            "attempt-1.jsonl",
            "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg rc\"}}\n",
        );
        p.lines(
            &fx.store,
            &Event::StepQuestion {
                step: "work".into(),
                iteration: 0,
                question: "Which db?".into(),
                options: Vec::new(),
                cost_usd: 0.0,
            },
            t0 + Duration::from_secs(1),
        );
        // The relaunch's start comes before pi rewrites attempt-1.jsonl
        // (a writer step can wait minutes on the writers lock): the
        // first pass's file is still there, and must not count again.
        p.lines(
            &fx.store,
            &started(Some("x/mod")),
            t0 + Duration::from_secs(2),
        );
        let gap = p.tick(t0 + Duration::from_secs(3));
        assert!(gap.is_empty(), "the first pass read again: {gap:?}");
        // The new pass outgrows the first one before the next tick.
        fx.write(
            "attempt-1.jsonl",
            concat!(
                "{\"type\":\"tool_execution_start\",\"toolName\":\"read\",\"args\":{\"path\":\"a.rs\"}}\n",
                "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"cargo test --quiet\"}}\n",
            ),
        );
        assert_eq!(
            p.tick(t0 + Duration::from_secs(4)),
            vec![
                " 0:04    · work read: a.rs".to_string(),
                " 0:04    · work bash: cargo test --quiet".to_string(),
            ]
        );
        let done = p.lines(&fx.store, &finished("done"), t0 + Duration::from_secs(5));
        assert_eq!(done.len(), 1, "{done:?}");
        assert!(done[0].ends_with(" · 3 tools: bash×2 read×1"), "{done:?}");
    }

    #[test]
    fn a_step_started_by_a_new_process_does_not_replay_an_earlier_passs_tools() {
        // `keel answer` relaunches an answered step in a new process: the
        // relaunch's StepStarted lands while attempt-1.jsonl still holds
        // the earlier pass — pi rewrites the file only once it runs,
        // behind the writers mutex maybe minutes later. The earlier
        // pass's tools must not print or count; the new pass's must,
        // once pi rewrites the file.
        let fx = fixture(
            "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"OLD OLD OLD OLD OLD\"}}\n",
        );
        let t0 = Instant::now();
        let mut p = Progress::with_live(true, true);
        p.prefixes.insert(fx.store.root.clone(), String::new());
        p.lines(&fx.store, &started(Some("x/mod")), t0);
        let replayed = p.tick(t0 + Duration::from_secs(1));
        assert!(
            replayed.is_empty(),
            "the earlier pass replayed: {replayed:?}"
        );
        // The new pass: three bash tools, a longer file than the old one.
        fx.write(
            "attempt-1.jsonl",
            concat!(
                "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg a\"}}\n",
                "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg b\"}}\n",
                "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg c\"}}\n",
            ),
        );
        assert_eq!(
            p.tick(t0 + Duration::from_secs(2)),
            vec![
                " 0:02    · work bash: rg a".to_string(),
                " 0:02    · work bash: rg b".to_string(),
                " 0:02    · work bash: rg c".to_string(),
            ]
        );
        assert_eq!(
            p.lines(&fx.store, &finished("done"), t0 + Duration::from_secs(3)),
            vec![" 0:03  ✓ work · 3s · 3 tools: bash×3".to_string()]
        );
    }

    #[test]
    fn a_retry_by_a_new_process_does_not_count_an_earlier_executions_leftover_attempt() {
        // `resume --from` left attempt-1 and attempt-2 of an earlier
        // execution behind: neither file's tools may print or count for
        // the new pass.
        let fx = fixture(
            "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"OLD\"}}\n",
        );
        fx.write(
            "attempt-2.jsonl",
            "{\"type\":\"tool_execution_start\",\"toolName\":\"read\",\"args\":{\"path\":\"OLD-a.rs\"}}\n",
        );
        let t0 = Instant::now();
        let mut p = Progress::with_live(true, true);
        p.prefixes.insert(fx.store.root.clone(), String::new());
        p.lines(&fx.store, &started(Some("x/mod")), t0);
        let replayed = p.tick(t0 + Duration::from_secs(1));
        assert!(replayed.is_empty(), "attempt-1 replayed: {replayed:?}");
        p.lines(
            &fx.store,
            &Event::StepRetry {
                step: "work".into(),
                iteration: 0,
                attempt: 2,
                reason: "the run ended without calling keel_submit".into(),
            },
            t0 + Duration::from_secs(2),
        );
        let leftover = p.tick(t0 + Duration::from_secs(3));
        assert!(
            leftover.is_empty(),
            "the leftover attempt-2 replayed: {leftover:?}"
        );
        // pi rewrites attempt-2 for the retried pass.
        fx.write(
            "attempt-2.jsonl",
            "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg new\"}}\n",
        );
        assert_eq!(
            p.tick(t0 + Duration::from_secs(4)),
            vec![" 0:04    · work bash: rg new".to_string()]
        );
        assert_eq!(
            p.lines(&fx.store, &finished("done"), t0 + Duration::from_secs(5)),
            vec![" 0:05  ✓ work · 5s · 1 tool: bash×1".to_string()]
        );
    }

    #[test]
    fn verbose_lines_keep_their_order_across_a_retry_and_a_question() {
        let fx = fixture("");
        let t0 = Instant::now();
        let mut p = Progress::new(true);
        p.prefixes.insert(fx.store.root.clone(), String::new());
        let mut all = p.lines(&fx.store, &started(Some("x/mod")), t0);
        // pi writes attempt-1 after the step started; the retry reads it.
        fx.write(
            "attempt-1.jsonl",
            "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg rc\"}}\n",
        );
        all.extend(p.lines(
            &fx.store,
            &Event::StepRetry {
                step: "work".into(),
                iteration: 0,
                attempt: 2,
                reason: "boom".into(),
            },
            t0 + Duration::from_secs(1),
        ));
        // pi writes attempt-2 after the retry started it; the question
        // reads it before the step waits.
        fx.write(
            "attempt-2.jsonl",
            "{\"type\":\"tool_execution_start\",\"toolName\":\"read\",\"args\":{\"path\":\"a.rs\"}}\n",
        );
        all.extend(p.lines(
            &fx.store,
            &Event::StepQuestion {
                step: "work".into(),
                iteration: 0,
                question: "Which db?".into(),
                options: Vec::new(),
                cost_usd: 0.0,
            },
            t0 + Duration::from_secs(2),
        ));
        all.extend(p.lines(
            &fx.store,
            &started(Some("x/mod")),
            t0 + Duration::from_secs(3),
        ));
        // The relaunch started; pi rewrites attempt-1 with its new pass.
        fx.write(
            "attempt-1.jsonl",
            "{\"type\":\"tool_execution_start\",\"toolName\":\"ls\",\"args\":{\"path\":\".\"}}\n",
        );
        all.extend(p.lines(&fx.store, &finished("done"), t0 + Duration::from_secs(4)));
        assert_eq!(
            all,
            vec![
                " 0:01    · work bash: rg rc".to_string(),
                " 0:01  ↺ work  retry 2 — boom".to_string(),
                " 0:02    · work read: a.rs".to_string(),
                " 0:02  ? work asks: Which db?".to_string(),
                " 0:04    · work ls: .".to_string(),
                " 0:04  ✓ work · 3s · 3 tools: bash×1 ls×1 read×1".to_string(),
            ]
        );
    }

    #[test]
    fn a_tool_end_whose_result_names_a_tool_start_is_not_a_tool() {
        // An agent that greps keel's source: the result text of its
        // `tool_execution_end` holds the string `tool_execution_start`.
        let fx = fixture("");
        let t0 = Instant::now();
        let mut p = Progress::with_live(true, true);
        p.prefixes.insert(fx.store.root.clone(), String::new());
        p.lines(&fx.store, &started(Some("x/mod")), t0);
        // The attempt file appears only once pi runs, after the start.
        fx.write(
            "attempt-1.jsonl",
            concat!(
                "{\"type\":\"tool_execution_start\",\"toolCallId\":\"c1\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg tool_execution_start\"}}\n",
                "{\"type\":\"tool_execution_end\",\"toolCallId\":\"c1\",\"toolName\":\"bash\",\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"src/tool_feed.rs: line.contains(\\\"tool_execution_start\\\")\"}]},\"isError\":false}\n",
            ),
        );
        assert_eq!(
            p.tick(t0 + Duration::from_secs(1)),
            vec![" 0:01    · work bash: rg tool_execution_start".to_string()]
        );
        let done = p.lines(&fx.store, &finished("done"), t0 + Duration::from_secs(2));
        assert_eq!(
            done,
            vec![" 0:02  ✓ work · 2s · 1 tool: bash×1".to_string()]
        );
    }

    #[test]
    fn a_step_waiting_on_its_answer_leaves_the_live_rows() {
        // A step that asked stops ticking: its row leaves the frame and
        // the frozen question holds its place.
        let fx = fixture("");
        let t0 = Instant::now();
        let mut p = Progress::with_live(false, true);
        p.prefixes.insert(fx.store.root.clone(), String::new());
        p.lines(&fx.store, &started(Some("x/mod")), t0);
        p.lines(
            &fx.store,
            &Event::StepQuestion {
                step: "work".into(),
                iteration: 0,
                question: "Which db?".into(),
                options: Vec::new(),
                cost_usd: 0.0,
            },
            t0 + Duration::from_secs(1),
        );
        assert!(
            p.tick(t0 + Duration::from_secs(30)).is_empty(),
            "a parked step is not running"
        );
        assert_eq!(
            p.render(t0 + Duration::from_secs(30)),
            vec![" 0:01  ? work asks: Which db?".to_string()],
            "the asking step froze at the clock it asked at"
        );
    }
}
