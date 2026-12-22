//! Run store: append-only events, derived state and per-run locking under
//! `$KEEL_HOME/history/<run-id>/`.
//!
//! Golden rule: `events.jsonl` is the source of truth; `state.json` is a
//! derived snapshot rebuilt from the events on every `snapshot_state` call.

use super::loader::LoadedWorkflow;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Status of a run. `WaitingInput`/`WaitingHuman` are set by a `RunPaused`
/// event (emitted by the planner when it parks the run); a `RunFinished`
/// event always carries the terminal status (`Succeeded`/`Aborted`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    /// Recorded as `Running`, but no keel advances it: killed, or crashed.
    /// Only shown, never recorded.
    Interrupted,
    WaitingInput,
    WaitingHuman,
    Succeeded,
    Aborted,
}

/// What parked a run on a human: a step whose exit nothing handled, or one
/// the run's cost limit kept from starting (no `exit`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stop {
    pub step: String,
    pub exit: Option<String>,
    /// The run's cost limit, when it was reached.
    pub cost_limit_usd: Option<f64>,
}

/// One event in the run's append-only log. `Proc*` events are emitted by the
/// runners around each child process.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    RunStarted {
        id: String,
        workflow: String,
        /// The directory the run was launched from; `resume` runs there.
        launch_dir: String,
        started_at: chrono::DateTime<chrono::Utc>,
    },
    StepStarted {
        step: String,
        iteration: u32,
        attempt: u32,
        /// The pi session keel assigned an agent step; absent for script
        /// and approval steps.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        /// The model an agent step starts with (what `resolve_step`
        /// produced); absent for script and approval steps.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// The agent step's `thinking` mode; absent when it has none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking: Option<String>,
    },
    /// A retry of an agent step: `attempt` is the one about to start (>= 2),
    /// `reason` the retry prompt's reason.
    StepRetry {
        step: String,
        iteration: u32,
        attempt: u32,
        reason: String,
    },
    /// The planner entered a loop (`kind: "loop"`) or a foreach
    /// (`kind: "foreach"`, `items` = its list's length).
    BlockStarted {
        step: String,
        iteration: u32,
        kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        items: Option<u32>,
    },
    StepFinished {
        step: String,
        iteration: u32,
        exit: String,
        cost_usd: f64,
        usage: serde_json::Value,
    },
    /// An agent's `keel_ask` question: the step waits for the person's
    /// answer, which relaunches it in its session. `cost_usd` is the cost
    /// of the segment that ended asking.
    StepQuestion {
        step: String,
        iteration: u32,
        question: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<String>,
        cost_usd: f64,
    },
    /// The person answered a `step_question`: the step relaunches in its
    /// session with the answer as its prompt.
    StepAnswered {
        step: String,
        iteration: u32,
        answer: String,
    },
    /// An agent execution keel never saw end (it was killed, or the run
    /// aborted) had already spent this: the step is still to run, but the
    /// cost counts for the step and the run.
    StepInterrupted {
        step: String,
        iteration: u32,
        cost_usd: f64,
        usage: serde_json::Value,
    },
    RunFinished {
        status: RunStatus,
        cost_usd: f64,
    },
    /// Emitted by the planner when it parks the run waiting on a human or an
    /// approval; `snapshot_state` maps `reason` onto the run status.
    RunPaused {
        reason: RunStatus,
        /// Why, on a pause for a human that a step of the run caused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop: Option<Stop>,
    },
    /// A step (and its transitive dependents) will re-run: `keel resume
    /// --from` emits it before advancing so `recover_from_events` ignores
    /// the step's earlier `StepFinished` (events stay append-only).
    StepInvalidated {
        step: String,
    },
    StepMessage {
        step: String,
        text: String,
    },
    /// A workflow step created the run `run` of the workflow it calls.
    StepChild {
        step: String,
        iteration: u32,
        run: String,
    },
    /// This run was created by step `step` (at `iteration`) of run `run`.
    ChildOf {
        run: String,
        step: String,
        iteration: u32,
    },
    ProcStarted {
        step: String,
        pid: u32,
        /// What tells the process from a later one given the same pid
        /// (`child::process_identity`); absent when it could not be read,
        /// and then nothing is ever signalled on the pid's word alone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started: Option<String>,
    },
    ProcExited {
        step: String,
        pid: u32,
    },
}

/// Metadata for `keel runs list`, read from each run's `state.json`.
#[derive(Deserialize)]
pub struct RunMeta {
    pub id: String,
    pub workflow: String,
    pub status: RunStatus,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub cost_usd: f64,
    #[serde(default)]
    pub launch_dir: Option<String>,
    #[serde(default)]
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Where `step`'s events start counting: the index just past its last
/// `step_invalidated` (a `keel resume --from`), 0 when it was never
/// invalidated. Earlier events of the step do not count, as in the derived
/// state.
pub(crate) fn invalidation_cutoff<'e>(
    mut events: impl DoubleEndedIterator<Item = &'e Event> + ExactSizeIterator,
    step: &str,
) -> usize {
    events
        .rposition(|ev| matches!(ev, Event::StepInvalidated { step: s } if s == step))
        .map_or(0, |at| at + 1)
}

/// The latest exit of each execution of `step` in `events` — one per
/// `iteration` — in first-recorded order. Callers pass the events from
/// `invalidation_cutoff` on.
pub(crate) fn latest_exits<'e>(
    events: impl IntoIterator<Item = &'e Event>,
    step: &str,
) -> Vec<(u32, &'e str)> {
    let mut latest: Vec<(u32, &'e str)> = Vec::new();
    for ev in events {
        if let Event::StepFinished {
            step: s,
            iteration,
            exit,
            ..
        } = ev
            && s == step
        {
            match latest.iter_mut().find(|(it, _)| it == iteration) {
                Some(slot) => slot.1 = exit,
                None => latest.push((*iteration, exit)),
            }
        }
    }
    latest
}

/// What `append` calls with each event once it is written; set by
/// `observe`.
static OBSERVER: std::sync::OnceLock<fn(&RunStore, &Event)> = std::sync::OnceLock::new();

/// Call `f` with each event any run of this process appends from now on,
/// once it is written. Only the first call takes effect.
pub fn observe(f: fn(&RunStore, &Event)) {
    let _ = OBSERVER.set(f);
}

/// A run's directory tree: `<home>/history/<run-id>/`.
#[derive(Debug)]
pub struct RunStore {
    pub root: PathBuf,
}

/// The step of another run that created this run.
#[derive(Debug, Clone, PartialEq)]
pub struct ParentRef {
    pub run: String,
    pub step: String,
    pub iteration: u32,
}

/// The fields of a run's `RunStarted` event, borrowed from the event log.
struct Started<'e> {
    id: &'e str,
    workflow: &'e str,
    launch_dir: &'e str,
    started_at: &'e chrono::DateTime<chrono::Utc>,
}

impl RunStore {
    /// Create a new run directory. Freezes a recursive copy of
    /// `workflow_dir` into `root/workflow/`, writes `inputs.json`, emits the
    /// `RunStarted` event (carrying `launch_dir`, the directory steps run in
    /// unless the workflow's `workdir:` says otherwise) and takes the first
    /// state snapshot.
    pub fn create(
        home: &Path,
        id: &str,
        workflow: &str,
        workflow_dir: &Path,
        launch_dir: &Path,
        inputs: &serde_json::Value,
    ) -> Result<Self> {
        Self::create_calling(
            home,
            id,
            workflow,
            workflow_dir,
            &BTreeMap::new(),
            launch_dir,
            inputs,
        )
    }

    /// `create`, also freezing the workflows the run calls into
    /// `<root>/workflows/<name>/` before the run is recorded as started.
    pub fn create_calling(
        home: &Path,
        id: &str,
        workflow: &str,
        workflow_dir: &Path,
        called: &BTreeMap<String, LoadedWorkflow>,
        launch_dir: &Path,
        inputs: &serde_json::Value,
    ) -> Result<Self> {
        let history = home.join("history");
        let root = history.join(id);
        std::fs::create_dir_all(&history)
            .with_context(|| format!("failed to create {}", history.display()))?;
        // Creating the folder is what claims the id: of two runs that got the
        // same one at once, only one goes on.
        if let Err(e) = std::fs::create_dir(&root) {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                bail!("run '{id}' already exists");
            }
            return Err(e).with_context(|| format!("failed to create {}", root.display()));
        }

        let frozen = root.join("workflow");
        copy_dir_recursive(workflow_dir, &frozen).with_context(|| {
            format!("failed to freeze workflow from {}", workflow_dir.display())
        })?;
        let called_dir = root.join("workflows");
        for (name, lw) in called {
            copy_dir_recursive(&lw.base_dir, &called_dir.join(name)).with_context(|| {
                format!("failed to freeze workflow from {}", lw.base_dir.display())
            })?;
        }

        std::fs::create_dir_all(root.join("artifacts"))
            .with_context(|| format!("failed to create {}", root.join("artifacts").display()))?;

        let inputs_path = root.join("inputs.json");
        std::fs::write(&inputs_path, serde_json::to_string_pretty(inputs)?)
            .with_context(|| format!("failed to write {}", inputs_path.display()))?;

        let store = Self { root };
        store.append(&Event::RunStarted {
            id: id.to_string(),
            workflow: workflow.to_string(),
            launch_dir: launch_dir.to_string_lossy().into_owned(),
            started_at: chrono::Utc::now(),
        })?;
        store.snapshot_state()?;
        Ok(store)
    }

    /// The run id a person's `text` names: an id; `last`, the newest run
    /// launched from `cwd` that no other run created; or the start or the end
    /// of one id, at least 4 characters (`budget-2026`, `c506`).
    pub fn resolve(home: &Path, text: &str, cwd: Option<&Path>) -> Result<String> {
        const SHORTEST: usize = 4;
        let history = home.join("history");
        let mut ids: Vec<String> = std::fs::read_dir(&history)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        if ids.iter().any(|id| id == text) {
            return Ok(text.to_string());
        }
        if text == "last" {
            let cwd = cwd.context("failed to read the current directory")?;
            for run in Self::list_in(home, Some(cwd))? {
                if Self::open(home, &run.id)?.parent()?.is_none() {
                    return Ok(run.id);
                }
            }
            bail!(
                "no runs in {} (keel runs --all lists every run)",
                cwd.display()
            );
        }
        if text.chars().count() < SHORTEST {
            // What no id could be is `open`'s to refuse.
            return Ok(text.to_string());
        }
        ids.retain(|id| id.starts_with(text) || id.ends_with(text));
        ids.sort();
        match ids.as_slice() {
            [] => Ok(text.to_string()),
            [one] => Ok(one.clone()),
            many => {
                let shown: Vec<&str> = many.iter().rev().take(5).map(String::as_str).collect();
                let more = match many.len() - shown.len() {
                    0 => String::new(),
                    n => format!(", and {n} more"),
                };
                bail!("'{text}' names several runs: {}{more}", shown.join(", "))
            }
        }
    }

    /// Open an existing run directory.
    pub fn open(home: &Path, id: &str) -> Result<Self> {
        // An id is one folder name: `..` or `` would open something else.
        let mut parts = Path::new(id).components();
        let is_name = matches!(
            (parts.next(), parts.next()),
            (Some(std::path::Component::Normal(name)), None) if name == id
        );
        if !is_name {
            bail!("'{id}' is not a run id (keel runs --all lists them)");
        }
        let root = home.join("history").join(id);
        if !root.is_dir() {
            bail!(
                "run '{id}' not found at {} (keel runs --all lists every run)",
                root.display()
            );
        }
        Ok(Self { root })
    }

    /// Take the run's exclusive flock (non-blocking). Fails with
    /// "run '<id>' already in progress" when another instance holds it.
    pub fn try_lock(&self) -> Result<LockGuard> {
        self.lock_if_free()?.ok_or_else(|| {
            let id = self.run_id();
            anyhow::anyhow!("run '{id}' already in progress")
        })
    }

    /// `try_lock` for a caller that goes on without the lock: `None` when
    /// another instance holds it. Any other failure to lock is an error.
    pub fn lock_if_free(&self) -> Result<Option<LockGuard>> {
        let path = self.root.join("lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        // `is_advancing` holds the lock for an instant: worth another try.
        let mut locked = fs2::FileExt::try_lock_exclusive(&file);
        for _ in 0..3 {
            if locked.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            locked = fs2::FileExt::try_lock_exclusive(&file);
        }
        match locked {
            Ok(()) => {
                // No process of keel writes the run now: an event line a
                // crash cut short is dropped before anything is appended
                // after it (an append would otherwise glue the next event
                // onto it).
                self.repair_torn_tail()?;
                Ok(Some(LockGuard { file }))
            }
            Err(e) if e.kind() == fs2::lock_contended_error().kind() => Ok(None),
            Err(e) => Err(e).with_context(|| format!("failed to lock {}", path.display())),
        }
    }

    /// Whether a keel holds the run's lock now. Writes nothing.
    fn is_advancing(&self) -> bool {
        let Ok(file) = std::fs::File::open(self.root.join("lock")) else {
            return false;
        };
        fs2::FileExt::try_lock_shared(&file)
            .is_err_and(|e| e.kind() == fs2::lock_contended_error().kind())
    }

    /// `status` as a person should read it: a `Running` nobody advances is
    /// `Interrupted`.
    pub(crate) fn shown_status(&self, status: RunStatus) -> RunStatus {
        match status {
            RunStatus::Running if !self.is_advancing() => RunStatus::Interrupted,
            other => other,
        }
    }

    /// Append one event as a JSON line to `events.jsonl`.
    pub fn append(&self, ev: &Event) -> Result<()> {
        let mut value = serde_json::to_value(ev)?;
        value["at"] = serde_json::json!(
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        );
        let mut line = serde_json::to_string(&value)?;
        line.push('\n');
        let path = self.root.join("events.jsonl");
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        file.write_all(line.as_bytes())
            .with_context(|| format!("failed to append to {}", path.display()))?;
        if let Some(observer) = OBSERVER.get() {
            observer(self, ev);
        }
        Ok(())
    }

    /// Rebuild `state.json` from `events.jsonl` (atomic: tmp + rename).
    /// Nothing lives only in `state.json`; this derivation is the whole
    /// content of the file.
    ///
    /// Parallel steps snapshot the same run from their own threads, so the
    /// whole read-derive-rename is serialized in the process: a later
    /// snapshot never lands before an earlier one. The tmp file is named
    /// per process for a snapshot from another one (`keel abort`).
    ///
    /// Step keys are plain `<step>` (no iteration): with loops the step
    /// accumulates attempts/cost across iterations and `exit` is the last
    /// one. `session_id` stays `null` here by design: sessions live in the
    /// step directory (`steps/<step>/sessions`), not in the derived state.
    pub fn snapshot_state(&self) -> Result<()> {
        static SNAPSHOT: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _serial = SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner());
        let timed = self.timed_events()?;

        let Started {
            id,
            workflow,
            launch_dir,
            started_at,
        } = self.run_started(&timed)?;

        let mut status = RunStatus::Running;
        let mut run_cost = None;
        let mut finished_at: Option<chrono::DateTime<chrono::Utc>> = None;
        let mut steps: HashMap<String, StepAcc> = HashMap::new();
        let mut messages: Vec<&str> = Vec::new();
        let mut parent: Option<ParentRef> = None;
        let mut step_cost_total = 0.0f64;

        for (at, ev) in &timed {
            match ev {
                Event::RunStarted { .. } => {}
                Event::StepStarted {
                    step, iteration, ..
                } => {
                    let acc = steps.entry(step.clone()).or_default();
                    // The relaunch after an answer continues the attempt
                    // that asked (spec Q8: asking is not an attempt).
                    if acc.answered.take() != Some(*iteration) {
                        acc.attempts += 1;
                    }
                    acc.iteration = Some(*iteration);
                    if acc.started_at.is_none()
                        && let Some(at) = at
                    {
                        acc.started_at = Some(*at);
                    }
                    // The run is (again) in flight: a run_finished time and
                    // cost no longer hold.
                    finished_at = None;
                    run_cost = None;
                }
                Event::StepFinished {
                    step,
                    iteration,
                    exit,
                    cost_usd,
                    usage,
                } => {
                    let acc = steps.entry(step.clone()).or_default();
                    acc.exit = Some(exit.clone());
                    acc.cost_usd += cost_usd;
                    acc.iteration = Some(*iteration);
                    acc.finished_at = *at;
                    step_cost_total += cost_usd;
                    if let Some(t) = usage.get("totalTokens").and_then(|t| t.as_f64()) {
                        acc.tokens = Some(acc.tokens.unwrap_or(0) + t as u64);
                    }
                }
                Event::RunFinished {
                    status: s,
                    cost_usd,
                } => {
                    status = *s;
                    run_cost = Some(*cost_usd);
                    finished_at = *at;
                }
                Event::RunPaused { reason, .. } => {
                    status = *reason;
                    // A paused run has not ended (it can be resumed).
                    finished_at = None;
                }
                Event::StepQuestion { step, cost_usd, .. } => {
                    // The asking segment's cost counts for the step and
                    // the run; the step is not finished while it waits.
                    let acc = steps.entry(step.clone()).or_default();
                    acc.cost_usd += cost_usd;
                    step_cost_total += cost_usd;
                }
                Event::StepInterrupted {
                    step,
                    cost_usd,
                    usage,
                    ..
                } => {
                    let acc = steps.entry(step.clone()).or_default();
                    acc.cost_usd += cost_usd;
                    step_cost_total += cost_usd;
                    if let Some(t) = usage.get("totalTokens").and_then(|t| t.as_f64()) {
                        acc.tokens = Some(acc.tokens.unwrap_or(0) + t as u64);
                    }
                    run_cost = None;
                }
                Event::StepAnswered {
                    step, iteration, ..
                } => {
                    steps.entry(step.clone()).or_default().answered = Some(*iteration);
                }
                Event::StepInvalidated { step } => {
                    // The step re-runs: drop its accumulated state so the
                    // derived state shows it as not finished.
                    steps.remove(step);
                }
                Event::StepChild { .. } => {}
                Event::StepRetry { .. } | Event::BlockStarted { .. } => {}
                Event::ChildOf {
                    run,
                    step,
                    iteration,
                } => {
                    parent = Some(ParentRef {
                        run: run.clone(),
                        step: step.clone(),
                        iteration: *iteration,
                    });
                }
                Event::StepMessage { text, .. } => messages.push(text),
                Event::ProcStarted { step, pid, .. } => {
                    steps.entry(step.clone()).or_default().alive.push(*pid);
                }
                Event::ProcExited { step, pid } => {
                    if let Some(acc) = steps.get_mut(step)
                        && let Some(pos) = acc.alive.iter().position(|p| p == pid)
                    {
                        acc.alive.remove(pos);
                    }
                }
            }
        }

        let cost_usd = run_cost.unwrap_or(step_cost_total);

        let steps_json: serde_json::Map<String, serde_json::Value> = steps
            .iter()
            .map(|(name, acc)| {
                (
                    name.clone(),
                    serde_json::json!({
                        "exit": acc.exit,
                        "attempts": acc.attempts,
                        "cost_usd": acc.cost_usd,
                        // Sessions live in steps/<step>/sessions, not here.
                        "session_id": serde_json::Value::Null,
                        "iteration": acc.iteration,
                        "started_at": acc.started_at,
                        "finished_at": acc.finished_at,
                        "tokens": acc.tokens,
                        "pid": acc.alive.last().copied(),
                    }),
                )
            })
            .collect();

        let inputs_path = self.root.join("inputs.json");
        let inputs: serde_json::Value = std::fs::read(&inputs_path)
            .with_context(|| format!("failed to read {}", inputs_path.display()))
            .and_then(|bytes| {
                serde_json::from_slice(&bytes)
                    .with_context(|| format!("failed to parse {}", inputs_path.display()))
            })?;

        let parent_json = parent
            .map(|p| serde_json::json!({ "run": p.run, "step": p.step, "iteration": p.iteration }));
        let state = serde_json::json!({
            "id": id,
            "workflow": workflow,
            "launch_dir": launch_dir,
            "status": status,
            "started_at": started_at,
            "finished_at": finished_at,
            "cost_usd": cost_usd,
            "steps": serde_json::Value::Object(steps_json),
            "messages": messages,
            "parent": parent_json,
            "inputs": inputs,
        });

        let tmp = self
            .root
            .join(format!("state.json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string_pretty(&state)?)
            .with_context(|| format!("failed to write {}", tmp.display()))?;
        let dest = self.root.join("state.json");
        std::fs::rename(&tmp, &dest)
            .with_context(|| format!("failed to rename {} into place", tmp.display()))?;
        Ok(())
    }

    /// Cut `events.jsonl` back to its last complete line: the torn write a
    /// crash left (see `timed_events`). Called with the run's lock held,
    /// so no append of this keel races it.
    fn repair_torn_tail(&self) -> Result<()> {
        let path = self.root.join("events.jsonl");
        let Ok(bytes) = std::fs::read(&path) else {
            return Ok(());
        };
        if bytes.is_empty() || bytes.ends_with(b"\n") {
            return Ok(());
        }
        let keep = bytes
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |at| at + 1);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        file.set_len(keep as u64)
            .with_context(|| format!("failed to repair {}", path.display()))
    }

    /// Mark the run aborted (`keel abort`): the keel advancing it, if any,
    /// launches nothing more, records nothing more and kills what it
    /// still starts. Written before any process is signalled.
    pub fn mark_aborted(&self) -> Result<()> {
        let path = self.root.join("aborted");
        std::fs::write(&path, b"").with_context(|| format!("failed to write {}", path.display()))
    }

    /// Whether `keel abort` marked the run while this keel advanced it.
    pub fn is_aborted(&self) -> bool {
        self.root.join("aborted").exists()
    }

    /// Drop the abort mark: a run resumed after an abort advances again.
    pub fn clear_aborted(&self) -> Result<()> {
        match std::fs::remove_file(self.root.join("aborted")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Read `state.json`. Fails (with the path) when no snapshot exists yet:
    /// call `snapshot_state` first.
    pub fn read_state(&self) -> Result<serde_json::Value> {
        let path = self.root.join("state.json");
        let bytes = std::fs::read(&path)
            .with_context(|| format!("no state snapshot at {}", path.display()))?;
        serde_json::from_slice(&bytes)
            .with_context(|| format!("failed to parse {}", path.display()))
    }

    /// Parse every event line with its `at` time (RFC 3339 UTC; `None` when
    /// the line has no `at` or it is not RFC 3339); a corrupt line fails with
    /// its line number.
    pub fn timed_events(&self) -> Result<Vec<(Option<chrono::DateTime<chrono::Utc>>, Event)>> {
        let path = self.root.join("events.jsonl");
        let bytes =
            std::fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
        let text = String::from_utf8_lossy(&bytes);
        // A last line without its line feed is a write a crash cut short
        // (every append ends in one): it never happened. Only that line
        // is forgiven; a corrupt line anywhere else still fails.
        let complete = match text.rfind('\n') {
            Some(at) if !text.ends_with('\n') => &text[..=at],
            None if !text.is_empty() => "",
            _ => &text[..],
        };
        let mut events = Vec::new();
        for (i, line) in complete.lines().enumerate() {
            let n = i + 1;
            if line.trim().is_empty() {
                continue;
            }
            let value: serde_json::Value = serde_json::from_str(line)
                .with_context(|| format!("failed to parse {} line {n}", path.display()))?;
            let at = value
                .get("at")
                .and_then(|at| at.as_str())
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .map(|at| at.with_timezone(&chrono::Utc));
            let ev: Event = serde_json::from_value(value)
                .with_context(|| format!("failed to parse {} line {n}", path.display()))?;
            events.push((at, ev));
        }
        Ok(events)
    }

    /// Parse every event line; a corrupt line fails with its line number.
    pub fn events(&self) -> Result<Vec<Event>> {
        Ok(self.timed_events()?.into_iter().map(|(_, ev)| ev).collect())
    }

    /// The directory the run was launched from (`RunStarted.launch_dir`);
    /// `resume` runs there whatever the current directory is.
    pub fn launch_dir(&self) -> Result<PathBuf> {
        let timed = self.timed_events()?;
        Ok(PathBuf::from(self.run_started(&timed)?.launch_dir))
    }

    /// The fields of the run's `RunStarted` event; a log without one is an
    /// error.
    fn run_started<'e>(
        &self,
        events: &'e [(Option<chrono::DateTime<chrono::Utc>>, Event)],
    ) -> Result<Started<'e>> {
        events
            .iter()
            .find_map(|(_, ev)| match ev {
                Event::RunStarted {
                    id,
                    workflow,
                    launch_dir,
                    started_at,
                } => Some(Started {
                    id,
                    workflow,
                    launch_dir,
                    started_at,
                }),
                _ => None,
            })
            .with_context(|| {
                format!(
                    "events.jsonl at {} has no run_started event",
                    self.root.join("events.jsonl").display()
                )
            })
    }

    /// The run's `artifacts/` directory, created if missing.
    pub fn artifacts(&self) -> PathBuf {
        let dir = self.root.join("artifacts");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// The directory for one step attempt, created if missing.
    ///
    /// Convention: `iteration == 0` means "no loop" and maps to plain
    /// `steps/<step>` (top-level steps without loops); `iteration >= 1`
    /// (a loop iteration) maps to `steps/<step>.<iteration>`.
    pub fn steps_dir(&self, step: &str, iteration: u32) -> PathBuf {
        let name = if iteration == 0 {
            step.to_string()
        } else {
            format!("{step}.{iteration}")
        };
        let dir = self.root.join("steps").join(name);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// List all runs under `<home>/history/`, newest `started_at` first.
    /// Runs interrupted mid-`create` (no `state.json` yet) are skipped.
    /// A `state.json` that does not parse — one written by an older keel —
    /// skips its run too, with one line on stderr.
    pub fn list(home: &Path) -> Result<Vec<RunMeta>> {
        let history = home.join("history");
        if !history.is_dir() {
            return Ok(Vec::new());
        }
        let mut metas = Vec::new();
        for entry in std::fs::read_dir(&history)
            .with_context(|| format!("failed to read {}", history.display()))?
        {
            let entry = entry.with_context(|| format!("failed to read {}", history.display()))?;
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let state_path = entry.path().join("state.json");
            if !state_path.is_file() {
                continue;
            }
            let bytes = std::fs::read(&state_path)
                .with_context(|| format!("failed to read {}", state_path.display()))?;
            match serde_json::from_slice::<RunMeta>(&bytes) {
                Ok(mut meta) => {
                    let store = RunStore { root: entry.path() };
                    meta.status = store.shown_status(meta.status);
                    metas.push(meta);
                }
                Err(err) => eprintln!(
                    "keel: skipping {}: {:#}",
                    state_path.display(),
                    anyhow::anyhow!(err)
                ),
            }
        }
        metas.sort_by_key(|m| std::cmp::Reverse(m.started_at));
        Ok(metas)
    }

    /// Every run (folder None) or the runs launched from `folder`: launch dir
    /// and folder compared canonicalized when both exist, as written
    /// otherwise.
    pub fn list_in(home: &Path, folder: Option<&Path>) -> Result<Vec<RunMeta>> {
        let runs = Self::list(home)?;
        let Some(folder) = folder else {
            return Ok(runs);
        };
        // The folder resolves once; each run's launch dir resolves on its
        // own (only a launch dir that exists canonicalizes).
        let real = folder.canonicalize().ok();
        Ok(runs
            .into_iter()
            .filter(|m| same_launch_dir(folder, real.as_deref(), m.launch_dir.as_deref()))
            .collect())
    }

    /// The run id: the name of the run's directory.
    pub fn run_id(&self) -> String {
        self.root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// The run's `child_of` — the last one, as `snapshot_state` writes it —
    /// when it has one.
    pub fn parent(&self) -> Result<Option<ParentRef>> {
        Ok(self.events()?.into_iter().rev().find_map(|ev| match ev {
            Event::ChildOf {
                run,
                step,
                iteration,
            } => Some(ParentRef {
                run,
                step,
                iteration,
            }),
            _ => None,
        }))
    }

    /// The run the step's execution `(step, iteration)` created: its last
    /// `step_child` after the step's last `step_invalidated`.
    pub fn child_run(&self, step: &str, iteration: u32) -> Result<Option<String>> {
        let mut child = None;
        for ev in self.events()? {
            match ev {
                Event::StepChild {
                    step: s,
                    iteration: i,
                    run,
                } if s == step && i == iteration => {
                    child = Some(run);
                }
                Event::StepInvalidated { step: s } if s == step => child = None,
                _ => {}
            }
        }
        Ok(child)
    }

    /// `(step, run)` of every `step_child` whose `(step, iteration)` has no
    /// later `step_finished` and whose step has no later
    /// `step_invalidated`, in event order.
    pub fn open_children(&self) -> Result<Vec<(String, String)>> {
        let mut children: Vec<(String, u32, String)> = Vec::new();
        for ev in self.events()? {
            match ev {
                Event::StepChild {
                    step,
                    iteration,
                    run,
                } => {
                    children.retain(|(s, i, _)| s != &step || i != &iteration);
                    children.push((step, iteration, run));
                }
                Event::StepFinished {
                    step, iteration, ..
                } => {
                    children.retain(|(s, i, _)| s != &step || i != &iteration);
                }
                Event::StepInvalidated { step } => {
                    children.retain(|(s, _, _)| s != &step);
                }
                _ => {}
            }
        }
        Ok(children.into_iter().map(|(s, _, r)| (s, r)).collect())
    }

    /// Every open child with where it stands: `(step, run, status)`; `status`
    /// is `None` when the child's `state.json` cannot be read.
    pub fn open_children_status(&self) -> Result<Vec<(String, String, Option<RunStatus>)>> {
        Ok(self
            .open_children()?
            .into_iter()
            .map(|(step, run)| {
                let child = self.sibling(&run);
                let status = child.status().map(|s| child.shown_status(s));
                (step, run, status)
            })
            .collect())
    }

    /// `(step, run)` of every `step_child`, in event order: the children of
    /// finished and invalidated steps too.
    pub fn children(&self) -> Result<Vec<(String, String)>> {
        Ok(self
            .events()?
            .into_iter()
            .filter_map(|ev| match ev {
                Event::StepChild { step, run, .. } => Some((step, run)),
                _ => None,
            })
            .collect())
    }

    /// The workflow the run runs, as its `state.json` names it.
    pub(crate) fn workflow(&self) -> Option<String> {
        Some(self.read_state().ok()?["workflow"].as_str()?.to_string())
    }

    /// The run's status as its `state.json` holds it; `None` when it
    /// cannot be read.
    pub(crate) fn status(&self) -> Option<RunStatus> {
        serde_json::from_value(self.read_state().ok()?["status"].take()).ok()
    }

    /// The store of run `run` under the same `history/`.
    pub fn sibling(&self, run: &str) -> RunStore {
        RunStore {
            root: self.root.with_file_name(run),
        }
    }
}

#[derive(Debug)]
pub struct LockGuard {
    file: std::fs::File,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

/// Per-step accumulator while deriving state from events.
#[derive(Default)]
struct StepAcc {
    exit: Option<String>,
    attempts: u32,
    cost_usd: f64,
    iteration: Option<u32>,
    started_at: Option<chrono::DateTime<chrono::Utc>>,
    finished_at: Option<chrono::DateTime<chrono::Utc>>,
    tokens: Option<u64>,
    alive: Vec<u32>,
    /// The iteration of a `StepAnswered` no `StepStarted` has followed yet.
    answered: Option<u32>,
}

/// Recursively copy `src` into `dest` (created if missing), following
/// symlinks so a linked node folder is frozen as its content. A directory
/// that leads back into one being copied, or into `dest` itself, is a
/// symlink cycle and an error naming the path, never an endless copy.
fn copy_dir_recursive(src: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)
        .with_context(|| format!("failed to create {}", dest.display()))?;
    let dest_real = canonical(dest)?;
    let mut open = vec![canonical(src)?];
    copy_tree(src, dest, &dest_real, &mut open)
}

/// One level of [`copy_dir_recursive`]; `open` holds the real paths of the
/// directories being copied, from the root down to `src`.
fn copy_tree(src: &Path, dest: &Path, dest_real: &Path, open: &mut Vec<PathBuf>) -> Result<()> {
    std::fs::create_dir_all(dest)
        .with_context(|| format!("failed to create {}", dest.display()))?;
    for entry in
        std::fs::read_dir(src).with_context(|| format!("failed to read {}", src.display()))?
    {
        let entry = entry.with_context(|| format!("failed to read {}", src.display()))?;
        let path = entry.path();
        let to = dest.join(entry.file_name());
        if path.is_dir() {
            let real = canonical(&path)?;
            if open.contains(&real) || real.starts_with(dest_real) {
                bail!(
                    "{} is a symlink cycle: it leads back into {}",
                    path.display(),
                    real.display()
                );
            }
            open.push(real);
            copy_tree(&path, &to, dest_real, open)?;
            open.pop();
        } else {
            std::fs::copy(&path, &to).with_context(|| {
                format!("failed to copy {} to {}", path.display(), to.display())
            })?;
            // Read-only: the copy is what the run executes, not a place an
            // agent's `write`/`edit` may change. (Its folders stay
            // writable, so the run's history can still be deleted.)
            let mut perms = std::fs::metadata(&to)
                .with_context(|| format!("failed to stat {}", to.display()))?
                .permissions();
            perms.set_readonly(true);
            std::fs::set_permissions(&to, perms)
                .with_context(|| format!("failed to protect {}", to.display()))?;
        }
    }
    Ok(())
}

fn canonical(path: &Path) -> Result<PathBuf> {
    path.canonicalize()
        .with_context(|| format!("failed to resolve {}", path.display()))
}

/// Whether `launch_dir` is `folder`: canonicalized when both exist (the
/// folder's canonical form arrives as `real`, resolved once), compared as
/// written otherwise. A run without a launch dir matches no folder.
fn same_launch_dir(folder: &Path, real: Option<&Path>, launch_dir: Option<&str>) -> bool {
    let Some(launch_dir) = launch_dir else {
        return false;
    };
    let written = Path::new(launch_dir);
    match (real, written.canonicalize()) {
        (Some(a), Ok(b)) => a == b,
        _ => folder == written,
    }
}
