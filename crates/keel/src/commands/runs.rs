use super::Format;
use super::render::{
    Cell, Glyphs, Options, Row, Tone, glyphs, paint, print_rows, stdout_options, step_glyph,
    tree_rows,
};
use super::stop::{last_stop, limit_option, reason, resume_command};
use super::summary::{print_json, run_summary, runs_list};
use crate::keel_home::keel_home;
use crate::loader::LoadedWorkflow;
use crate::model::{NodeDef, StepDef};
use crate::run_store::{Event, RunMeta, RunStatus, RunStore};
use anyhow::{Context, Result};
use chrono::Local;
use serde_json::Value;
use std::fmt::Write;
use std::path::Path;

/// `keel runs [--all]`: the current folder's runs, or every run with `--all`
/// — a table (id, workflow, status, started, duration, cost, launch dir with
/// `--all`) with a total, or the JSON list with `Format::Json`.
pub fn cmd_runs(all: bool, format: Format) -> Result<i32> {
    let home = keel_home()?;
    // The folder is read only without --all: `keel runs --all` works from
    // a directory that no longer exists.
    let cwd = (!all)
        .then(|| std::env::current_dir().context("failed to read the current directory"))
        .transpose()?;
    let folder = cwd.as_deref();
    if format == Format::Json {
        print_json(&runs_list(&home, folder)?)?;
        return Ok(0);
    }
    super::print_out(&render_runs(
        &RunStore::list_in(&home, folder)?,
        all,
        cwd.as_deref().unwrap_or(Path::new(".")),
        stdout_options(),
    ))?;
    Ok(0)
}

/// The runs table: a header, one row per run (id, workflow, status, local
/// started, duration or `-`, cost; launch dir or `-` with `all`), every
/// column left-aligned to its widest cell, then a blank line and the count
/// and total cost. No runs: where to find them (`--all` lists every run).
pub fn render_runs(runs: &[RunMeta], all: bool, cwd: &Path, opts: Options) -> String {
    if runs.is_empty() {
        return match all {
            false => format!(
                "no runs in {} (keel runs --all lists every run)\n",
                cwd.display()
            ),
            true => "no runs\n".to_string(),
        };
    }
    let rows: Vec<Vec<String>> = runs
        .iter()
        .map(|m| {
            let mut row = vec![
                m.id.clone(),
                m.workflow.clone(),
                status_text(m.status).to_string(),
                m.started_at
                    .with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string(),
                m.finished_at
                    .map(|f| fmt_duration((f - m.started_at).num_milliseconds()))
                    .unwrap_or_else(|| "-".to_string()),
                fmt_cost(m.cost_usd),
            ];
            if all {
                row.push(m.launch_dir.clone().unwrap_or_else(|| "-".to_string()));
            }
            row
        })
        .collect();
    let mut header: Vec<String> = ["RUN", "WORKFLOW", "STATUS", "STARTED", "DURATION", "COST"]
        .into_iter()
        .map(str::to_string)
        .collect();
    if all {
        header.push("LAUNCH DIR".to_string());
    }
    let widths: Vec<usize> = (0..header.len())
        .map(|c| {
            rows.iter()
                .map(|r| r[c].chars().count())
                .chain([header[c].chars().count()])
                .max()
                .unwrap_or(0)
        })
        .collect();

    let mut out = String::new();
    write_row(&mut out, &header, &widths, None, false);
    for (row, m) in rows.iter().zip(runs) {
        write_row(
            &mut out,
            row,
            &widths,
            Some(status_tone(m.status)),
            opts.color,
        );
    }
    let n = runs.len();
    let total: f64 = runs.iter().map(|m| m.cost_usd).sum();
    let _ = writeln!(
        out,
        "\n{} run{}, {}",
        n,
        if n == 1 { "" } else { "s" },
        fmt_cost(total)
    );
    if runs.iter().any(|m| m.status == RunStatus::Interrupted) {
        out.push_str("continue an interrupted run with keel resume <run>\n");
    }
    out
}

/// The status as its serde name (`waiting_input`), the spelling the
/// JSON documents use.
fn status_text(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Interrupted => "interrupted",
        RunStatus::WaitingInput => "waiting_input",
        RunStatus::WaitingHuman => "waiting_human",
        RunStatus::Succeeded => "succeeded",
        RunStatus::Aborted => "aborted",
    }
}

/// The tone of a status: succeeded green, aborted red, waiting_* yellow,
/// running cyan.
fn status_tone(status: RunStatus) -> Tone {
    match status {
        RunStatus::Succeeded => Tone::Green,
        RunStatus::Aborted => Tone::Red,
        RunStatus::WaitingInput | RunStatus::WaitingHuman | RunStatus::Interrupted => Tone::Yellow,
        RunStatus::Running => Tone::Cyan,
    }
}

/// One table row: every cell left-aligned to its column's width, two
/// spaces between columns, the last column not padded. On a data row
/// (`tone` set) the status cell — column 2, never the last — is painted
/// in it.
fn write_row(
    out: &mut String,
    cells: &[String],
    widths: &[usize],
    tone: Option<Tone>,
    color: bool,
) {
    for (c, cell) in cells.iter().enumerate() {
        if c > 0 {
            out.push_str("  ");
        }
        if c + 1 < cells.len() {
            let pad = " ".repeat(widths[c].saturating_sub(cell.chars().count()));
            match (c, tone) {
                (2, Some(tone)) => paint(out, cell, tone, color),
                _ => out.push_str(cell),
            }
            out.push_str(&pad);
        } else {
            out.push_str(cell);
        }
    }
    out.push('\n');
}

/// A duration in milliseconds as `0s`…`59s`, `1m00s`…`59m59s`, then
/// `1h05m`.
pub(crate) fn fmt_duration(ms: i64) -> String {
    let s = ms / 1000;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}h{:02}m", s / 3600, s % 3600 / 60)
    }
}
/// `keel runs show <run>`: the run's header, its steps drawn as `keel
/// graph` draws them (exit, cost, tokens, duration, iterations), the
/// session directories, and what the run waits for or why it stopped; or
/// the run summary with `Format::Json`.
pub fn cmd_runs_show(run_id: &str, format: Format) -> Result<i32> {
    let home = keel_home()?;
    let store = RunStore::open(&home, run_id)?;
    let lw = crate::loader::load_workflow_dir(&store.root.join("workflow"), Some(run_id))?;
    if format == Format::Json {
        print_json(&run_summary(&store, &lw)?)?;
        return Ok(0);
    }
    super::print_out(&render_run(&store, &lw, stdout_options())?)?;
    Ok(0)
}

/// One run as `runs show` draws it: a header (id, status, cost, workflow,
/// start, duration, inputs, launch dir, run dir), its steps as `keel
/// graph` draws them with the exit, cost, tokens, duration and iterations
/// each step recorded, the session directories, and a block for what the
/// run waits for (an approval, with the decide command) or why it stopped
/// (the failed steps' error tails, with the resume command). Errors as
/// `tree_rows`.
pub fn render_run(store: &RunStore, lw: &LoadedWorkflow, opts: Options) -> Result<String> {
    let state = store.read_state()?;
    // Iteration counts and failed executions read from the events, not the
    // derived state: a parallel foreach finishes out of order, so the
    // state's per-step `iteration` (the last event's) undercounts.
    let timed = store.timed_events()?;
    let events = Events::from(&timed);
    let g = glyphs(opts);
    let id = state["id"].as_str().unwrap_or_default().to_string();
    let status: RunStatus =
        serde_json::from_value(state["status"].clone()).unwrap_or(RunStatus::Running);
    let status = store.shown_status(status);

    let mut out = String::new();
    out.push_str(&id);
    out.push_str("  ");
    paint(
        &mut out,
        status_text(status),
        status_tone(status),
        opts.color,
    );
    let cost = state["cost_usd"].as_f64().unwrap_or(0.0);
    let _ = writeln!(out, "  {}", fmt_cost(cost));

    let started = timestamp(state.get("started_at"));
    let mut lines: Vec<(&str, String)> = vec![
        (
            "workflow",
            state["workflow"].as_str().unwrap_or(&lw.name).to_string(),
        ),
        (
            "started",
            started
                .map(|s| {
                    s.with_timezone(&Local)
                        .format("%Y-%m-%d %H:%M:%S")
                        .to_string()
                })
                .unwrap_or_else(|| "-".to_string()),
        ),
    ];
    if let (Some(finished), Some(started)) = (timestamp(state.get("finished_at")), started) {
        lines.push((
            "duration",
            fmt_duration((finished - started).num_milliseconds()),
        ));
    }
    if let Some(inputs) = state["inputs"].as_object()
        && !inputs.is_empty()
    {
        let inputs: Vec<String> = inputs
            .iter()
            .map(|(name, value)| format!("{name} = {value}"))
            .collect();
        lines.push(("inputs", inputs.join(", ")));
    }
    if let Some(launch) = state["launch_dir"].as_str() {
        lines.push(("launch", launch.to_string()));
    }
    lines.push(("dir", store.root.display().to_string()));
    let width = lines
        .iter()
        .map(|(key, _)| key.chars().count())
        .max()
        .unwrap_or(0);
    for (key, value) in lines {
        out.push_str("  ");
        paint(&mut out, &format!("{key:<width$}"), Tone::Dim, opts.color);
        let _ = writeln!(out, "  {value}");
    }
    out.push('\n');

    // `tree_rows` calls `build` in print order: the order the rows appear
    // in is the order the step ids are collected in, each loop's or
    // foreach's body right after it.
    let mut order: Vec<String> = Vec::new();
    let rows = tree_rows(&lw.def.steps, g, &mut |step| {
        order.push(step.id.clone());
        run_row(&state, &events, lw, step, g)
    })?;
    print_rows(&rows, opts.color, &mut out);

    let sessions: Vec<String> = order
        .iter()
        .filter_map(|id| {
            let rel = format!("steps/{id}/sessions");
            store.root.join(&rel).is_dir().then_some(rel)
        })
        .collect();
    if !sessions.is_empty() {
        out.push('\n');
        let _ = writeln!(out, "  sessions  {}", sessions.join(", "));
    }

    let block = match status {
        RunStatus::WaitingInput => input_block(store, lw, &id)?,
        RunStatus::WaitingHuman => {
            // The children the run waits on, then its own failed steps;
            // with neither, it stopped without a failed execution and
            // gets the plain `resume`.
            let stop = last_stop(timed.iter().map(|(_, ev)| ev));
            let mut block = String::new();
            if let Some(stop) = &stop {
                let _ = writeln!(block, "  stopped: {}", reason(stop));
            }
            block.push_str(&input_block(store, lw, &id)?);
            block.push_str(&stop_block(
                &events,
                &order,
                &lw.def.steps,
                &store.root,
                status,
                &id,
                limit_option(stop.as_ref()),
            ));
            // The stop's own command, unless a failed step's says the same.
            if let Some(stop) = &stop {
                let command = format!("    {}", resume_command(stop, lw, &id));
                if !block.lines().any(|l| l == command) {
                    let _ = writeln!(block, "{command}");
                }
            }
            if block.is_empty() {
                let _ = writeln!(block, "  waiting for a human");
                let _ = writeln!(block, "    keel resume {id}");
            }
            block
        }
        RunStatus::Aborted => {
            stop_block(&events, &order, &lw.def.steps, &store.root, status, &id, "")
        }
        RunStatus::Interrupted => format!(
            "  interrupted: keel stopped while it advanced this run\n    keel resume {id}\n"
        ),
        RunStatus::Running | RunStatus::Succeeded => String::new(),
    };
    if !block.is_empty() {
        out.push('\n');
        out.push_str(&block);
    }
    Ok(out)
}

/// One step's row: the glyph and tone of its kind, then the exit it
/// recorded (its tone by the exit), the cost, the tokens, the duration
/// and — for a loop or foreach — how many iterations or items ran. A
/// step with no record (not started, or running) shows `-`.
fn run_row(state: &Value, events: &Events, lw: &LoadedWorkflow, step: &StepDef, g: &Glyphs) -> Row {
    let rec = state["steps"].get(step.id.as_str()).unwrap_or(&Value::Null);
    let (glyph, tone) = step_glyph(step, lw.nodes.get(&step.uses), g);
    let approved: &[String] = match lw.nodes.get(&step.uses) {
        Some(NodeDef::Approval(a)) => &a.exits,
        _ => &[],
    };
    let exit = rec.get("exit").and_then(|e| e.as_str());
    let cost = rec.get("cost_usd").and_then(|c| c.as_f64()).unwrap_or(0.0);
    let tokens = rec.get("tokens").and_then(|t| t.as_u64()).unwrap_or(0);
    Row {
        glyph,
        tone,
        id: step.id.clone(),
        cells: vec![
            Cell {
                text: match exit {
                    Some(e) => e.to_string(),
                    None => "-".to_string(),
                },
                tone: match exit {
                    Some(e) => exit_tone(e, approved),
                    None => Tone::Dim,
                },
            },
            Cell {
                text: if cost > 0.0 {
                    fmt_cost(cost)
                } else {
                    String::new()
                },
                tone: Tone::Dim,
            },
            Cell {
                text: fmt_tokens(tokens),
                tone: Tone::Dim,
            },
            Cell {
                text: step_duration(rec, step, state),
                tone: Tone::Dim,
            },
            Cell {
                text: iterations_text(step, events),
                tone: Tone::Dim,
            },
        ],
        note: None,
    }
}

/// The exits that mean a step failed: `failed`, `failing`, `exhausted`,
/// `rejected`.
pub(crate) fn is_failure_exit(exit: &str) -> bool {
    matches!(exit, "failed" | "failing" | "exhausted" | "rejected")
}

/// The tone of a step's exit: the runtime's failures red, a skip dim,
/// `done` and an approval's declared exits green, anything else plain.
fn exit_tone(exit: &str, approved: &[String]) -> Tone {
    match exit {
        e if is_failure_exit(e) => Tone::Red,
        "skipped" => Tone::Dim,
        "done" => Tone::Green,
        e if approved.iter().any(|a| a == e) => Tone::Green,
        _ => Tone::Plain,
    }
}

/// A cost as `$1.23`, or `<$0.01` for one above zero that two decimals
/// would show as the `$0.00` of a free run.
pub(crate) fn fmt_cost(cost: f64) -> String {
    if cost > 0.0 && cost < 0.005 {
        "<$0.01".to_string()
    } else {
        format!("${cost:.2}")
    }
}

/// Tokens as `850 tok` under a thousand, `12.4k tok` under a million,
/// `1.2M tok` above; nothing when none were recorded.
pub(crate) fn fmt_tokens(tokens: u64) -> String {
    match tokens {
        0 => String::new(),
        1..=999 => format!("{tokens} tok"),
        1_000..=999_999 => format!("{:.1}k tok", tokens as f64 / 1000.0),
        _ => format!("{:.1}M tok", tokens as f64 / 1_000_000.0),
    }
}

/// A step's duration: its own `finished_at - started_at`; a loop's or
/// foreach's runs from the earliest `started_at` among its body steps
/// (recursively) to its own `finished_at`. Empty when either end is
/// unknown.
fn step_duration(rec: &Value, step: &StepDef, state: &Value) -> String {
    let finished = timestamp(rec.get("finished_at"));
    let started = if step.body().is_some() {
        let mut body = Vec::new();
        collect_steps(std::slice::from_ref(step), &mut body);
        body.iter()
            .filter_map(|s| state["steps"].get(s.id.as_str()))
            .filter_map(|r| timestamp(r.get("started_at")))
            .min()
    } else {
        timestamp(rec.get("started_at"))
    };
    match (started, finished) {
        (Some(a), Some(b)) => fmt_duration((b - a).num_milliseconds()),
        _ => String::new(),
    }
}

/// `N iteration(s)` for a loop, `N item(s)` for a foreach — N the largest
/// `iteration` its body steps recorded in the events; empty while none
/// ran. The derived state's per-step `iteration` is the last event's,
/// which undercounts a foreach whose items finish out of order.
fn iterations_text(step: &StepDef, events: &Events) -> String {
    let Some(body) = step.body() else {
        return String::new();
    };
    let n = body
        .iter()
        .filter_map(|s| events.max_iteration(&s.id))
        .max()
        .unwrap_or(0);
    if n == 0 {
        String::new()
    } else if step.loop_.is_some() {
        format!("{n} iteration{}", if n == 1 { "" } else { "s" })
    } else {
        format!("{n} item{}", if n == 1 { "" } else { "s" })
    }
}

/// Every step of `steps` and, recursively, of every loop and foreach body.
fn collect_steps<'a>(steps: &'a [StepDef], out: &mut Vec<&'a StepDef>) {
    for step in steps {
        out.push(step);
        if let Some(body) = step.body() {
            collect_steps(body, out);
        }
    }
}

/// A state.json timestamp (`2026-12-11T15:33:15.031Z`) as a DateTime.
pub(crate) fn timestamp(value: Option<&Value>) -> Option<chrono::DateTime<chrono::Utc>> {
    value
        .and_then(|v| v.as_str())
        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        .map(|ts| ts.with_timezone(&chrono::Utc))
}

/// What a parked run waits for: per awaiting item, an approval (its
/// message and the `keel approve` command that decides it), a question
/// (its text, its options and the `keel answer` command) or a child run
/// (its id and the `keel runs-show` command that shows it; for a child
/// that is not waiting, its status and the `keel resume` of this run).
fn input_block(store: &RunStore, lw: &LoadedWorkflow, id: &str) -> Result<String> {
    let mut out = String::new();
    for item in run_summary(store, lw)?["awaiting"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        let step = item["step"].as_str().unwrap_or_default();
        if item["kind"] == "workflow" {
            let run = item["run_id"].as_str().unwrap_or_default();
            match item["status"].as_str() {
                Some("waiting_input" | "waiting_human") => {
                    let _ = writeln!(out, "  waiting on run {run}: {step}");
                    let _ = writeln!(out, "    keel runs-show {run}");
                }
                status => {
                    let status = status.unwrap_or("unreadable");
                    let _ = writeln!(out, "  run {run} is {status}: {step}");
                    let _ = writeln!(out, "    keel resume {id}");
                }
            }
            continue;
        }
        if item["kind"] == "question" {
            let _ = writeln!(out, "  waiting for an answer: {step}");
            for line in item["question"].as_str().unwrap_or_default().lines() {
                let _ = writeln!(out, "    {line}");
            }
            for (i, option) in item["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|o| o.as_str())
                .enumerate()
            {
                let _ = writeln!(out, "    {}) {option}", i + 1);
            }
            let _ = writeln!(out, "    keel answer {id} {step} -m \"…\"");
            continue;
        }
        let _ = writeln!(out, "  waiting for approval: {step}");
        if let Some(message) = item["message"].as_str() {
            for line in message.lines() {
                if line.is_empty() {
                    out.push('\n');
                } else {
                    let _ = writeln!(out, "    {line}");
                }
            }
        }
        let exits: Vec<&str> = item["exits"]
            .as_array()
            .map(|a| a.iter().filter_map(|e| e.as_str()).collect())
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "    keel approve {id} {step}  (exits: {})",
            exits.join(" | ")
        );
    }
    Ok(out)
}

/// Why a stopped run stopped: for each step execution (a step, or one
/// foreach item / loop iteration of it) whose latest exit is `failed` or
/// `exhausted`, in tree order, the newest `attempt-*.err` of its step
/// directory and its last non-empty lines — a loop or foreach without
/// one is listed, as `<step> <exit>` alone, only when none of its body
/// executions is. An aborted run names `keel abort` first. Only a run
/// waiting on a human is told how to resume: once per top-level step
/// involved, from that step (resume takes top-level ids only), with
/// `limit_option` after it. Empty
/// when no execution failed.
fn stop_block(
    events: &Events,
    order: &[String],
    steps: &[StepDef],
    root: &Path,
    status: RunStatus,
    id: &str,
    limit_option: &str,
) -> String {
    let mut out = String::new();
    if status == RunStatus::Aborted {
        out.push_str("  aborted by keel abort\n");
    }
    // `order` is tree order: each top-level step is followed by its body
    // (nesting is rejected by validate, so a body step holds no body).
    let tops = order
        .iter()
        .enumerate()
        .filter_map(|(at, id)| steps.iter().find(|s| &s.id == id).map(|s| (at, s)));
    for (at, top) in tops {
        let container = top.body().is_some();
        let group = &order[at..=at + top.body().map_or(0, <[StepDef]>::len)];
        let mut lines = String::new();
        // A loop's or foreach's executions have no error file of their
        // own: they are the reason only when no body execution is.
        let mut bare = String::new();
        for (k, step) in group.iter().enumerate() {
            for (iteration, exit) in events.failed_executions(step) {
                let dir = if iteration == 0 {
                    format!("steps/{step}")
                } else {
                    format!("steps/{step}.{iteration}")
                };
                let attempt = current_attempt(
                    events.since_invalidated(step).iter().map(|(_, ev)| ev),
                    step,
                    iteration,
                );
                match newest_err(root, &dir, attempt) {
                    Some((name, tail)) => {
                        let _ = writeln!(lines, "  {step} {exit}: {dir}/{name}");
                        for line in tail {
                            let _ = writeln!(lines, "    {line}");
                        }
                    }
                    None if container && k == 0 => {
                        let _ = writeln!(bare, "  {step} {exit}");
                    }
                    // A step that failed before launching has no attempt
                    // files; its `output.json` carries the error.
                    None => {
                        let _ = writeln!(lines, "  {step} {exit}: {dir}");
                    }
                }
            }
        }
        if lines.is_empty() {
            lines = bare;
        }
        if lines.is_empty() {
            continue;
        }
        out.push_str(&lines);
        if status == RunStatus::WaitingHuman {
            let _ = writeln!(out, "    keel resume {id} --from {}{limit_option}", top.id);
        }
    }
    out
}

/// The `attempt-*.err` of `root/<dir>`'s current execution, with its last
/// five non-empty lines: `attempt-<attempt>.err` when the events say which
/// attempt is the current one (see [`current_attempt`]) — a step dir can
/// hold the higher-numbered files of an earlier execution a resume or an
/// answer relaunched —, else the highest attempt number.
///
/// Read from the events, not from file times: a file's modification time
/// comes from a coarse clock that can lag the event's own by milliseconds,
/// so a file the current attempt wrote right after its start could pass
/// for an earlier execution's.
pub(crate) fn newest_err(
    root: &Path,
    dir: &str,
    attempt: Option<u32>,
) -> Option<(String, Vec<String>)> {
    let newest = match attempt {
        Some(n) => {
            let name = format!("attempt-{n}.err");
            root.join(dir).join(&name).is_file().then_some(name)?
        }
        None => std::fs::read_dir(root.join(dir))
            .ok()?
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.strip_prefix("attempt-")
                    .and_then(|n| n.strip_suffix(".err"))
                    .and_then(|n| n.parse::<u32>().ok())
                    .map(|n| (n, format!("attempt-{n}.err")))
            })
            .max_by_key(|(n, _)| *n)
            .map(|(_, name)| name)?,
    };
    let text = std::fs::read_to_string(root.join(dir).join(&newest)).ok()?;
    let mut tail: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let at = tail.len().saturating_sub(5);
    tail.drain(..at);
    Some((newest, tail.into_iter().map(str::to_string).collect()))
}

/// The attempt the current execution of `(step, iteration)` is on: 1 at
/// its last `step_started` — every launch (a resume's, an answer's) starts
/// its attempts from 1 and rewrites their files —, then the highest
/// `step_retry` after it. `None` when it never started. Callers pass the
/// events from the step's last invalidation on.
pub(crate) fn current_attempt<'e>(
    events: impl IntoIterator<Item = &'e Event>,
    step: &str,
    iteration: u32,
) -> Option<u32> {
    let mut attempt = None;
    for ev in events {
        match ev {
            Event::StepStarted {
                step: s,
                iteration: it,
                ..
            } if s == step && *it == iteration => attempt = Some(1),
            Event::StepRetry {
                step: s,
                iteration: it,
                attempt: n,
                ..
            } if s == step && *it == iteration => {
                attempt = attempt.map(|a: u32| a.max(*n));
            }
            _ => {}
        }
    }
    attempt
}

/// What the run's events say about its steps' executions, indexed for
/// the questions `runs show` asks: the highest `iteration` a body step
/// recorded, and the (step, iteration) executions that ended `failed` or
/// `exhausted`. A step's events before its last `step_invalidated` (a
/// `keel resume --from`) do not count, as in the derived state.
struct Events<'e> {
    timed: &'e [(Option<chrono::DateTime<chrono::Utc>>, Event)],
}

impl<'e> Events<'e> {
    fn from(timed: &'e [(Option<chrono::DateTime<chrono::Utc>>, Event)]) -> Self {
        Self { timed }
    }

    /// The events after `step`'s last `step_invalidated`; all of them when
    /// it was never invalidated.
    fn since_invalidated(
        &self,
        step: &str,
    ) -> &'e [(Option<chrono::DateTime<chrono::Utc>>, Event)] {
        let from = crate::run_store::invalidation_cutoff(self.timed.iter().map(|(_, ev)| ev), step);
        &self.timed[from..]
    }

    /// The highest `iteration` any `step_started`/`step_finished` of `step`
    /// carries.
    fn max_iteration(&self, step: &str) -> Option<u32> {
        self.since_invalidated(step)
            .iter()
            .filter_map(|(_, ev)| match ev {
                Event::StepStarted {
                    step: s, iteration, ..
                } if s == step => Some(*iteration),
                Event::StepFinished {
                    step: s, iteration, ..
                } if s == step => Some(*iteration),
                _ => None,
            })
            .max()
    }

    /// The `(iteration, exit)` of each execution of `step` whose LATEST
    /// `step_finished` is `failed` or `exhausted`, in first-recorded order.
    /// An execution is one `(step, iteration)` pair: a top-level step is
    /// its plain `steps/<step>` dir, a loop iteration or foreach item is
    /// `steps/<step>.<n>`.
    fn failed_executions(&self, step: &str) -> Vec<(u32, &'e str)> {
        crate::run_store::latest_exits(self.since_invalidated(step).iter().map(|(_, ev)| ev), step)
            .into_iter()
            .filter(|(_, exit)| matches!(*exit, "failed" | "exhausted"))
            .collect()
    }
}
