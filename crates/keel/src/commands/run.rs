use super::Format;
use super::stop::{last_stop, reason, resume_command};
use super::summary::{print_json, run_summary};
use super::workflows::{input_description, shown_type, usage_and_inputs};
use crate::keel_home::{keel_home, pi_check, pi_mcp, pi_models};
use crate::loader::{LoadedWorkflow, find_project_keel, load_workflow};
use crate::model::{NodeDef, StepDef};
use crate::planner::{AdvanceOutcome, Budget, PauseReason, advance};
use crate::real_runner::RealRunner;
use crate::run_store::{Event, ParentRef, RunStatus, RunStore, Stop};
use crate::template::RunCtx;
use crate::validate::{validate_called, validate_dir};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

/// What a command that advances a run produced. `run_id` and `status` are
/// the named run's; `code` is the exit code of the outermost run that
/// advanced — a child that succeeds continues its parent — or 2 when the
/// parent could not be continued.
#[derive(Debug)]
pub struct RunResult {
    pub code: i32,
    pub run_id: String,
    pub status: RunStatus,
}

/// Run a workflow end to end: validate, store, planner, summary. Steps run
/// in `cwd` (the launch directory) unless the workflow's `workdir:` says
/// otherwise; `home` is `$KEEL_HOME`; `pi_bin` overrides the pi binary
/// (tests). stdout gets only the run's short result; everything else —
/// validation, header, progress, summary — goes to stderr.
pub fn run_workflow(
    lw: &LoadedWorkflow,
    cwd: &Path,
    home: &Path,
    inputs: Vec<(String, String)>,
    pi_bin: Option<&Path>,
    format: Format,
) -> Result<RunResult> {
    // Workflow inputs: -i values + defaults; required ones must arrive.
    let given = inputs
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    let wf_inputs = resolve_inputs(lw, given)?;

    // Validate the workflow folder (models only against real pi). The MCP
    // server check reads only pi's config file, so it runs with the model
    // check — and both are skipped for a test `pi_bin`.
    let pi_models = if pi_bin.is_none() { pi_models() } else { None };
    let mcp = if pi_bin.is_none() {
        Some(pi_mcp())
    } else {
        None
    };
    let source = crate::loader::WorkflowSource::live(find_project_keel(cwd).as_deref(), home);
    let mut issues = validate_dir(&lw.base_dir, pi_models.as_deref(), mcp.as_ref(), &source);
    if issues.is_empty() {
        // The named workflow's own checks passed; validate what it calls
        // too (spec S5: keel run validates the parent and all its calls).
        issues.extend(validate_called(
            lw,
            pi_models.as_deref(),
            mcp.as_ref(),
            &source,
        ));
    }
    if !issues.is_empty() {
        for issue in &issues {
            eprintln!("{issue}");
        }
        bail!(
            "{} validation issue(s) in workflow '{}'",
            issues.len(),
            lw.name
        );
    }
    let called = crate::calls::called(lw, &source);

    let run_id = new_run_id(&lw.name);

    let store = RunStore::create_calling(
        home,
        &run_id,
        &lw.name,
        &lw.base_dir,
        &called.workflows,
        cwd,
        &wf_inputs,
    )?;
    let _guard = store.try_lock()?;
    // The run advances from its frozen copy, as `resume` does: an edit to
    // the live folder while it runs — a person's, or an agent's in the
    // project's `.keel/` — reaches neither its scripts nor its skills, and
    // the run that resumes later runs what this one ran.
    let mut frozen =
        crate::loader::load_workflow_dir(&store.root.join("workflow"), Some(lw.name.as_str()))
            .context("failed to load the run's workflow copy")?;
    // Its errors still name the file the person edits.
    frozen.base_dir = lw.base_dir.clone();
    execute(
        &frozen,
        &store,
        cwd,
        lw.def.limits.cost_usd,
        home,
        pi_bin,
        format,
    )
}

/// Advance a locked run with the real runner and report it — the per-step
/// summary and the next command when it pauses, or the JSON summary. A run
/// that ends `succeeded` and is a child continues the parent that waits on
/// it, and so on upwards: each run's report follows, or in JSON nests as
/// `parent`. The exit code is that of the outermost run that advanced — 0
/// succeeded, 2 waiting, 1 otherwise — or 2 when the parent could not be
/// continued. Shared by `run`, `approve`/`reject` and `answer`; `resume`
/// shares `execute_quiet`. With `Format::Json` an approval never prompts
/// on the terminal: it parks the run.
pub(crate) fn execute(
    lw: &LoadedWorkflow,
    store: &RunStore,
    launch_dir: &Path,
    cost_usd: f64,
    home: &Path,
    pi_bin: Option<&Path>,
    format: Format,
) -> Result<RunResult> {
    let (result, summary) = execute_quiet(lw, store, launch_dir, cost_usd, home, pi_bin, format)?;
    if let Some(s) = &summary {
        print_json(s)?;
    }
    Ok(result)
}

/// `execute` with only the JSON document deferred — the text report is
/// printed here. Advances the run and, when it ended `succeeded` and is a
/// child, continues the parent that waits on it. Returns the result and, in
/// JSON format, the run's summary for the caller to print, with `parent` =
/// the parent's summary when the parent was continued, or its `run_id` and
/// the `error` when it could not be.
pub(crate) fn execute_quiet(
    lw: &LoadedWorkflow,
    store: &RunStore,
    launch_dir: &Path,
    cost_usd: f64,
    home: &Path,
    pi_bin: Option<&Path>,
    format: Format,
) -> Result<(RunResult, Option<Value>)> {
    // The header goes to stderr in both formats: it is not part of the
    // JSON document (spec, "Cabecera"; also printed on resume). A stderr
    // nobody reads any more is no reason to stop the run.
    let _ = write!(
        std::io::stderr(),
        "{}",
        header(lw, &store.run_id(), cost_usd, launch_dir)
    );
    // The tilde of a live row names a step whose model differs from the
    // front the header fronts (spec, decision 4) — the front is set
    // here, before any step starts.
    if let Some(model) = front_model(lw) {
        super::progress::set_front_model(model);
    }
    let outcome = advance_run(
        lw,
        store,
        launch_dir,
        cost_usd,
        home,
        pi_bin,
        format == Format::Text && std::io::stdin().is_terminal() && std::io::stderr().is_terminal(),
    )?;
    let run_id = store.run_id();

    let code = match outcome.status {
        RunStatus::Succeeded => 0,
        RunStatus::WaitingInput | RunStatus::WaitingHuman => 2,
        _ => 1,
    };
    let mut result = RunResult {
        code,
        run_id: run_id.clone(),
        status: outcome.status,
    };
    // The text branch's own result, printed below only when this run is
    // the outermost that advanced; the JSON branch's document stays
    // `summary`.
    let mut own_result = None;
    let mut summary = if format == Format::Json {
        Some(run_summary(store, lw)?)
    } else {
        // The steps went by as progress on stderr; the summary block is
        // where the run ended, what it waits on, what to do next, and
        // its result — which alone goes to stdout.
        let state = store.read_state()?;
        let events = store.events()?;
        let (awaiting_approvals, questions) = match outcome.status {
            RunStatus::WaitingInput => (
                super::approve::awaiting_steps(&events)?,
                super::answer::waiting_questions(&events),
            ),
            _ => (Vec::new(), Vec::new()),
        };
        // The child run of each open step, with where it stands.
        let children = match outcome.status {
            RunStatus::WaitingInput | RunStatus::WaitingHuman => store.open_children_status()?,
            _ => Vec::new(),
        };
        let mut awaiting = awaiting_approvals.clone();
        awaiting.extend(questions.iter().map(|q| q.step.clone()));
        awaiting.extend(children.iter().map(|(step, ..)| step.clone()));
        let messages = approval_messages(&awaiting_approvals, &events, &run_id);
        let stop = match outcome.status {
            RunStatus::WaitingHuman => last_stop(events.iter()),
            _ => None,
        };
        // The run's own commands first — the spec's order — then the
        // children it waits on.
        let mut continue_lines = Vec::new();
        if outcome.status == RunStatus::WaitingInput {
            if !awaiting_approvals.is_empty() {
                for step in &awaiting_approvals {
                    // Named only when there is a choice.
                    let named = match awaiting_approvals.len() {
                        1 => String::new(),
                        _ => format!(" {step}"),
                    };
                    let node = lw.def.find_step(step).and_then(|s| lw.nodes.get(&s.uses));
                    if let Some(NodeDef::Approval(a)) = node {
                        continue_lines.extend(a.exits.iter().map(|exit| match exit.as_str() {
                            "done" => format!("keel approve {run_id}{named}"),
                            "rejected" => format!("keel reject {run_id}{named}"),
                            exit => format!("keel approve {run_id}{named} --exit {exit}"),
                        }));
                    }
                }
            }
            if !questions.is_empty() {
                continue_lines.push(format!(
                    "keel answer {run_id} [step] -m <text> | --option <n>"
                ));
            }
        }
        // A run parked on a human says how to resume it — unless its own
        // waiting children are all that parks it (the planner's
        // `waiting_human` exit), which only `runs-show` can move.
        if outcome.status == RunStatus::WaitingHuman
            && !matches!(
                &outcome.paused,
                Some(PauseReason::Human { exit, .. }) if exit == "waiting_human"
            )
        {
            continue_lines.push(match &stop {
                Some(stop) => resume_command(stop, lw, &run_id),
                None => format!("keel resume {run_id} --from <step>"),
            });
        }
        // A waiting child is shown; resuming this run is what moves on
        // one that is not — however many wait on this run, once.
        continue_lines.extend(
            children
                .iter()
                .filter_map(|(_, run, status)| match status {
                    Some(RunStatus::WaitingInput | RunStatus::WaitingHuman) => {
                        Some(format!("keel runs-show {run}"))
                    }
                    _ => None,
                })
                .collect::<Vec<String>>(),
        );
        if children.iter().any(|(_, _, status)| {
            !matches!(
                status,
                Some(RunStatus::WaitingInput | RunStatus::WaitingHuman)
            )
        }) {
            continue_lines.push(format!("keel resume {run_id}"));
        }
        let (result_lines, report) = match outcome.status {
            RunStatus::Succeeded => result_lines(lw, store, &state),
            _ => None,
        }
        .map(|(lines, report)| (Some(lines), report))
        .unwrap_or((None, None));
        // The result exists — and hides the `artifacts` listing — when
        // anything went to stdout or the summary carries its `report`.
        let show_artifacts = result_lines.is_none() && report.is_none();
        let _ = write!(
            std::io::stderr(),
            "{}",
            summary_block(
                store,
                &state,
                &events,
                outcome.status,
                cost_usd,
                &awaiting,
                &messages,
                stop.as_ref(),
                &continue_lines,
                show_artifacts,
                report.as_deref(),
            )
        );
        own_result = result_lines;
        None
    };

    // A child that succeeded continues the parent that waits on it (spec
    // S8): the parent relaunches its `workflow:` step, which finds the
    // child ended and takes its result. The result's code becomes the
    // outermost run's. A parent that could not be continued is reported,
    // not an error: the child's success is already recorded.
    let mut continued = false;
    if outcome.status == RunStatus::Succeeded
        && let Some(parent) = store.parent()?
    {
        let tried = waits_on(store, &parent).and_then(|waits| {
            if !waits {
                return Ok(None);
            }
            if format == Format::Text {
                let _ = writeln!(std::io::stderr(), "continuing run {}", parent.run);
            }
            super::resume::resume_quiet(home, &parent.run, None, None, pi_bin, format).map(Some)
        });
        match tried {
            Ok(None) => {}
            Ok(Some((up, up_summary))) => {
                result.code = up.code;
                continued = true;
                if let (Some(summary), Some(up_summary)) = (summary.as_mut(), up_summary) {
                    summary["parent"] = up_summary;
                }
            }
            Err(e) => {
                result.code = 2;
                match summary.as_mut() {
                    Some(summary) => {
                        summary["parent"] =
                            serde_json::json!({ "run_id": parent.run, "error": format!("{e:#}") });
                    }
                    None => {
                        let _ =
                            writeln!(std::io::stderr(), "run {} not continued: {e:#}", parent.run);
                        let _ = writeln!(
                            std::io::stderr(),
                            "  continue    keel resume {}",
                            parent.run
                        );
                    }
                }
            }
        }
    }
    // Only the outermost run that advanced prints its result: a child
    // whose parent ran on stays silent — the parent's own report says how
    // the whole thing ended — but one that could not be continued, or that
    // has no parent, is itself the outermost (spec, "stdout").
    if let (Some(lines), false) = (own_result, continued) {
        super::print_out(&lines)?;
    }
    Ok((result, summary))
}

/// `▶ <wf> · run <id> · budget <cost>`, `  <n> steps (<k> agent, …)`
/// (`1 step`) `· <models>` (` · verbose` with `--verbose`), `  in
/// <dir>` when it is not the cwd, then a blank line.
fn header(lw: &LoadedWorkflow, run_id: &str, cost_limit: f64, launch_dir: &Path) -> String {
    let mut out = format!(
        "▶ {} · run {run_id} · budget {}\n",
        lw.name,
        super::runs::fmt_cost(cost_limit)
    );
    // Every declared step, once, loop and foreach bodies included — the
    // containers themselves have no kind, so the kinds add up to the
    // count.
    let mut steps = Vec::new();
    collect_steps(&lw.def.steps, &mut steps);
    let (mut agents, mut scripts, mut approvals, mut workflows) = (0, 0, 0, 0);
    for step in steps.iter().filter(|s| s.body().is_none()) {
        if step.workflow.is_some() {
            workflows += 1;
        } else {
            match lw.nodes.get(&step.uses).map(|n| n.kind()) {
                Some(crate::model::NodeKind::Agent) => agents += 1,
                Some(crate::model::NodeKind::Script) => scripts += 1,
                Some(crate::model::NodeKind::Approval) => approvals += 1,
                None => {}
            }
        }
    }
    let kinds: Vec<String> = [
        (agents, "agent"),
        (scripts, "script"),
        (approvals, "approval"),
        (workflows, "workflow"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, kind)| format!("{n} {kind}"))
    .collect();
    let n = agents + scripts + approvals + workflows;
    let noun = if n == 1 { "step" } else { "steps" };
    let kinds = if kinds.is_empty() {
        String::new()
    } else {
        format!(" ({})", kinds.join(", "))
    };
    // Line 2's tail (spec 2026-12-18-progress-ux, "Cabecera"): the
    // distinct models the agent steps resolve to — the default's first
    // when a step uses it, only their last segment, the first named and
    // the rest counted when they do not fit — and, with `--verbose`, the
    // word itself.
    let mut tail = models_of(lw).map(|models| {
        let shown: Vec<&str> = models
            .iter()
            .map(|m| m.rsplit('/').next().unwrap_or(m))
            .collect();
        if shown.len() > 2 {
            format!(" · {} + {} more", shown[0], shown.len() - 1)
        } else {
            format!(" · {}", shown.join(" + "))
        }
    });
    if crate::commands::progress::is_verbose() {
        tail.get_or_insert_with(String::new).push_str(" · verbose");
    }
    let tail = tail.unwrap_or_default();
    out.push_str(&format!("  {n} {noun}{kinds}{tail}\n"));
    let cwd = std::env::current_dir().ok();
    if let Some(cwd) = cwd
        && cwd != launch_dir
    {
        out.push_str(&format!("  in {}\n", launch_dir.display()));
    }
    out.push('\n');
    out
}

/// The workflow's front model: the first of [`models_of`] —
/// `defaults.model` when any agent step uses it, else the first agent
/// step's. The tilde of a live row (`progress::live`) names a step whose
/// model differs from it (spec, decision 4); `None` when the workflow
/// has no agent step.
pub(crate) fn front_model(lw: &LoadedWorkflow) -> Option<String> {
    models_of(lw)?.into_iter().next()
}

/// The distinct models `lw`'s agent steps resolve to, in order of first
/// appearance in the graph, `defaults.model` moved to the front when
/// a step uses it (spec, "Cabecera"): what the header's line 2 names. None
/// when no step is an agent's — a default no step uses names nothing.
fn models_of(lw: &LoadedWorkflow) -> Option<Vec<String>> {
    let mut steps = Vec::new();
    collect_steps(&lw.def.steps, &mut steps);
    let default = lw.def.defaults.model.as_ref();
    let mut models: Vec<String> = Vec::new();
    for step in steps
        .iter()
        .filter(|s| s.body().is_none() && s.workflow.is_none())
    {
        if matches!(
            lw.nodes.get(&step.uses).map(|n| n.kind()),
            Some(crate::model::NodeKind::Agent)
        ) && let Some(model) = step
            .overrides
            .model
            .as_ref()
            .or(default)
            .filter(|m| !models.contains(m))
        {
            models.push(model.clone());
        }
    }
    let models = match models.len() {
        0 => return None,
        // The front is the default's when a step somewhere uses it.
        _ if default.is_some_and(|d| models.contains(d)) => {
            let mut front = vec![default.unwrap().clone()];
            front.extend(models.into_iter().filter(|m| Some(m) != default));
            front
        }
        _ => models,
    };
    Some(models)
}

/// Every step of `steps` and, recursively, of every loop and foreach
/// body.
fn collect_steps<'a>(steps: &'a [StepDef], out: &mut Vec<&'a StepDef>) {
    for step in steps {
        out.push(step);
        if let Some(body) = step.body() {
            collect_steps(body, out);
        }
    }
}

/// What each of `steps` asks to approve, its lines after `<step>:` when
/// several wait; a long message is cut, and `keel runs-show` has it whole.
fn approval_messages(steps: &[String], events: &[Event], run_id: &str) -> Vec<String> {
    const SHOWN: usize = 20;
    let mut out = Vec::new();
    for step in steps {
        let message = events.iter().rev().find_map(|ev| match ev {
            Event::StepMessage { step: s, text } if s == step => Some(text.as_str()),
            _ => None,
        });
        if steps.len() > 1 {
            out.push(format!("{step}:"));
        }
        let lines: Vec<&str> = message.unwrap_or_default().trim_end().lines().collect();
        out.extend(lines.iter().take(SHOWN).map(|l| l.to_string()));
        if lines.len() > SHOWN {
            out.push(format!(
                "… {} more lines: keel runs-show {run_id}",
                lines.len() - SHOWN
            ));
        }
    }
    out
}

/// The spec's summary block, from the separator to the last label:
/// `<glyph> <status> · <duration> · <tokens> · <cost> of <limit>` (spec
/// 2026-12-18-progress-ux, "Bloque de resumen"), then `steps` (ok ·
/// retried · failed), `slowest`, `costliest`, `waiting` (with the approvals'
/// `messages`), `stopped` (why it waits on a human), `continue`,
/// `artifacts` (when nothing went to stdout), `details`, `report` (when
/// a short result went to stdout) and `error`.
#[allow(clippy::too_many_arguments)]
fn summary_block(
    store: &RunStore,
    state: &Value,
    events: &[Event],
    status: RunStatus,
    cost_limit: f64,
    awaiting: &[String],
    messages: &[String],
    stop: Option<&Stop>,
    continue_lines: &[String],
    show_artifacts: bool,
    report: Option<&Path>,
) -> String {
    let label = |name: &str| format!("  {name:<12}");
    let (glyph, word) = match status {
        RunStatus::Succeeded => ("✓", "succeeded"),
        RunStatus::Aborted => ("✗", "aborted"),
        RunStatus::WaitingInput => ("?", "waiting_input"),
        RunStatus::WaitingHuman => ("■", "waiting_human"),
        RunStatus::Running => ("…", "running"),
        RunStatus::Interrupted => ("…", "interrupted"),
    };
    let mut first = format!("{glyph} {word}");
    let started = super::runs::timestamp(state.get("started_at"));
    let finished = super::runs::timestamp(state.get("finished_at"));
    if let (Some(started), Some(finished)) = (started, finished) {
        first.push_str(" · ");
        first.push_str(&super::runs::fmt_duration(
            (finished - started).num_milliseconds(),
        ));
    }
    let tokens = run_tokens(state);
    if tokens > 0 {
        first.push_str(" · ");
        first.push_str(&super::runs::fmt_tokens(tokens));
    }
    let cost = state["cost_usd"].as_f64().unwrap_or(0.0);
    first.push_str(" · ");
    if cost == 0.0 && tokens > 0 {
        first.push_str("cost n/a");
    } else {
        first.push_str(&super::runs::fmt_cost(cost));
    }
    first.push_str(&format!(" of {}", super::runs::fmt_cost(cost_limit)));

    let steps = state["steps"].as_object().into_iter().flatten();
    let mut ok = 0;
    let mut failed = 0;
    for (_, rec) in steps {
        match rec["exit"].as_str() {
            Some(exit) if exit != "skipped" && !super::runs::is_failure_exit(exit) => ok += 1,
            Some(exit) if super::runs::is_failure_exit(exit) => failed += 1,
            _ => {}
        }
    }
    let retried: std::collections::BTreeSet<&str> = events
        .iter()
        .filter_map(|ev| match ev {
            Event::StepRetry { step, .. } => Some(step.as_str()),
            _ => None,
        })
        .collect();
    let mut steps_line = format!("{ok} ok");
    if !retried.is_empty() {
        steps_line.push_str(&format!(" · {} retried", retried.len()));
    }
    if failed > 0 {
        steps_line.push_str(&format!(" · {failed} failed"));
    }

    let mut lines = vec![
        String::new(),
        "──────────────────────────────────────────────".to_string(),
        first,
        format!("{}{}", label("steps"), steps_line),
    ];
    // The step with the largest finished_at - started_at.
    let slowest = state["steps"].as_object().and_then(|steps| {
        steps
            .iter()
            .filter_map(|(id, rec)| {
                let dur = super::runs::timestamp(rec.get("started_at"))
                    .zip(super::runs::timestamp(rec.get("finished_at")))
                    .map(|(a, b)| (b - a).num_milliseconds());
                Some((id, dur?))
            })
            .max_by_key(|(_, ms)| *ms)
    });
    if let Some((id, ms)) = slowest {
        lines.push(format!(
            "{}{} · {}",
            label("slowest"),
            id,
            super::runs::fmt_duration(ms)
        ));
    }
    let costliest = state["steps"].as_object().and_then(|steps| {
        steps
            .iter()
            .filter_map(|(id, rec)| {
                let cost = rec["cost_usd"].as_f64()?;
                (cost > 0.0).then_some((id, cost))
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
    });
    if let Some((id, cost)) = costliest {
        lines.push(format!(
            "{}{}   {}",
            label("costliest"),
            id,
            super::runs::fmt_cost(cost)
        ));
    }
    if !awaiting.is_empty() {
        lines.push(format!("{}{}", label("waiting"), awaiting.join(", ")));
        for line in messages {
            lines.push(format!("{}{line}", " ".repeat(14)).trim_end().to_string());
        }
    }
    if let Some(stop) = stop {
        lines.push(format!("{}{}", label("stopped"), reason(stop)));
    }
    for (i, line) in continue_lines.iter().enumerate() {
        let prefix = if i == 0 {
            label("continue")
        } else {
            " ".repeat(14)
        };
        lines.push(format!("{prefix}{line}"));
    }
    if show_artifacts && let Some(line) = artifacts_summary(&store.artifacts()) {
        lines.push(format!("{}{}", label("artifacts"), line));
    }
    lines.push(format!(
        "{}keel runs-show {}",
        label("details"),
        state["id"].as_str().unwrap_or_default()
    ));
    // The result's artifacts path, when its short fields went to stdout:
    // the `path:` that stdout carried alone before (spec, "Bloque de
    // resumen") — the summary names where the report lives.
    if let Some(path) = report {
        lines.push(format!("{}{}", label("report"), path.display()));
    }
    // The first step that finished with a failure exit, in events order.
    if matches!(status, RunStatus::Aborted | RunStatus::WaitingHuman) {
        let failed = events.iter().find_map(|ev| match ev {
            Event::StepFinished {
                step,
                iteration,
                exit,
                ..
            } if super::runs::is_failure_exit(exit) => {
                Some((step.clone(), *iteration, exit.clone()))
            }
            _ => None,
        });
        if let Some((step, iteration, exit)) = failed {
            let text = super::progress::failure_lines(store, &step, iteration)
                .into_iter()
                .next()
                .unwrap_or_default();
            let error = if text.is_empty() {
                format!("{step} {exit}")
            } else {
                format!("{step} {exit}: {text}")
            };
            lines.push(format!("{}{}", label("error"), error));
        }
    }
    lines.push(String::new());
    lines.join("\n")
}

/// The tokens a run's steps spent, from its `state.json`: a step that
/// called another workflow counts the tokens of that run.
pub(crate) fn run_tokens(state: &Value) -> u64 {
    state["steps"]
        .as_object()
        .map(|steps| steps.values().filter_map(|s| s["tokens"].as_u64()).sum())
        .unwrap_or(0)
}

/// The run's result, from the output of the step its workflow's `result:`
/// names, when that step ran: each short field as `<key>: <value>`, a
/// short scalar alone. Short is a number, a boolean or a one-line string
/// of at most 200 characters; a report's full text is left to the file.
/// None when there is nothing short to show. The summary block's `report`
/// names where the result lives when it went to stdout: the short string
/// under the run's artifacts directory (its `path`, typically), which
/// stdout then leaves out — the file's place is the summary, its value
/// stdout's (spec 2026-12-18-progress-ux, "Bloque de resumen").
fn result_lines(
    lw: &LoadedWorkflow,
    store: &RunStore,
    state: &Value,
) -> Option<(String, Option<PathBuf>)> {
    let step = lw.def.result.as_deref()?;
    if state["steps"][step]["exit"].as_str()? == "skipped" {
        return None;
    }
    let body = std::fs::read_to_string(store.steps_dir(step, 0).join("output.json")).ok()?;
    let output: Value = serde_json::from_str(&body).ok()?;
    let short = |value: &Value| match value {
        Value::String(s) if !s.contains('\n') && s.chars().count() <= 200 => Some(s.clone()),
        Value::Number(_) | Value::Bool(_) => Some(value.to_string()),
        _ => None,
    };
    let artifacts = store.artifacts();
    // The short string naming a file directly under the run's artifacts:
    // the report, whose place is the summary's `report` line, not
    // stdout.
    let report = match &output {
        Value::Object(fields) => fields
            .iter()
            .find(|(_, value)| short(value).is_some_and(|v| is_report(&v, &artifacts)))
            .map(|(key, value)| {
                (
                    key.as_str(),
                    PathBuf::from(value.as_str().unwrap_or_default()),
                )
            }),
        _ => None,
    };
    match &output {
        Value::Object(fields) => {
            let lines: String = fields
                .iter()
                .filter(|(key, _)| report.as_ref().is_none_or(|(k, _)| *k != key.as_str()))
                .filter_map(|(key, value)| Some(format!("{key}: {}\n", short(value)?)))
                .collect();
            // The report alone is a result too: nothing short stays for
            // stdout, but the summary's `report` line carries it.
            (report.is_some() || !lines.is_empty()).then_some((lines, report.map(|(_, path)| path)))
        }
        value => short(value).map(|s| (format!("{s}\n"), report.map(|(_, path)| path))),
    }
}

/// Whether `path` names a file directly under `artifacts` — a report the
/// summary's `report` line can name. A directory, or a path nothing
/// wrote, is an ordinary short value: stdout keeps it.
fn is_report(path: &str, artifacts: &Path) -> bool {
    Path::new(path)
        .strip_prefix(artifacts)
        .is_ok_and(|rest| rest.parent() == Some(Path::new("")))
        && Path::new(path).is_file()
}

/// `<dir>/ (<names>)` for a run whose artifacts folder holds anything:
/// its entries by name, or how many past five. None when it is empty or
/// missing.
fn artifacts_summary(dir: &Path) -> Option<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
        .collect();
    if names.is_empty() {
        return None;
    }
    names.sort();
    let listed = match names.len() {
        n if n > 5 => format!("{n} files"),
        _ => names.join(", "),
    };
    Some(format!("{}/ ({listed})", dir.display()))
}

/// Whether the parent of run `child` still waits on it: this run is an
/// open child of the parent's step (no `resume --from` replaced it and the
/// step has not taken its result) and the parent has not ended.
fn waits_on(child: &RunStore, parent: &ParentRef) -> Result<bool> {
    let up = child.sibling(&parent.run);
    let id = child.run_id();
    let open = up.open_children()?;
    if !open
        .iter()
        .any(|(step, run)| step == &parent.step && run == &id)
    {
        return Ok(false);
    }
    let state = up.read_state()?;
    Ok(state["status"] != "succeeded" && state["status"] != "aborted")
}

/// Advance a locked run with the real runner; each step's progress goes
/// to stderr (`progress`), nothing to stdout.
pub(crate) fn advance_run(
    lw: &LoadedWorkflow,
    store: &RunStore,
    launch_dir: &Path,
    cost_usd: f64,
    home: &Path,
    pi_bin: Option<&Path>,
    interactive: bool,
) -> Result<AdvanceOutcome> {
    crate::recovery::recover(store)?;
    let run_ctx = RunCtx {
        id: store.run_id(),
        artifacts: store.artifacts(),
        workdir: launch_dir.to_path_buf(),
    };
    let runner = RealRunner {
        home: home.to_path_buf(),
        run_root: store.root.clone(),
        pi_bin: pi_bin.map(Path::to_path_buf),
        interactive,
    };
    let budget = Budget {
        cost_usd: Some(cost_usd),
        concurrency: lw.def.limits.concurrency,
    };
    advance(lw, store, &runner, &run_ctx, &budget)
}

/// The CLI wrapper: resolves cwd and $KEEL_HOME, loads the workflow, checks
/// the command line's inputs and delegates to `run_workflow`.
pub fn cmd_run(
    name: &str,
    inputs: Vec<String>,
    pi_bin: Option<PathBuf>,
    format: Format,
) -> Result<i32> {
    let (lw, home, cwd) = locate(name)?;
    let source = crate::loader::WorkflowSource::live(find_project_keel(&cwd).as_deref(), &home);
    if has_agents(&lw)
        || crate::calls::called(&lw, &source)
            .workflows
            .values()
            .any(has_agents)
    {
        pi_check(pi_bin.as_deref())?;
    }
    let parsed: Vec<(String, String)> = inputs
        .iter()
        .map(|kv| match kv.split_once('=') {
            Some((k, v)) => Ok((k.to_string(), v.to_string())),
            None => bail!("invalid input '{kv}', expected KEY=VALUE"),
        })
        .collect::<Result<_>>()?;
    // Only text output on a terminal asks: a JSON caller reads stdout.
    let terminal = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    let parsed = if format == Format::Text && terminal {
        cli_inputs(
            &lw,
            parsed,
            Some((&mut std::io::stdin().lock(), &mut std::io::stderr())),
        )?
    } else {
        cli_inputs(&lw, parsed, None)?
    };
    let result = run_workflow(&lw, &cwd, &home, parsed, pi_bin.as_deref(), format)?;
    Ok(result.code)
}

/// Whether the workflow holds an agent node, which needs pi.
fn has_agents(lw: &LoadedWorkflow) -> bool {
    lw.nodes.values().any(|n| matches!(n, NodeDef::Agent(_)))
}

/// The workflow `keel run <name>` runs from the current folder, with
/// `$KEEL_HOME` and that folder.
fn locate(name: &str) -> Result<(LoadedWorkflow, PathBuf, PathBuf)> {
    let home = keel_home()?;
    let cwd = std::env::current_dir().context("failed to read the current directory")?;
    let lw = load_workflow(name, find_project_keel(&cwd).as_deref(), &home)?;
    Ok((lw, home, cwd))
}

/// What a command-line input error ends with: the workflow's `Usage:` and
/// `Inputs:`, as `keel workflows <name>` shows them.
fn usage_block(lw: &LoadedWorkflow) -> String {
    let block = usage_and_inputs(&lw.name, &lw.def.inputs);
    format!("\n\n{}", block.trim_end())
}

/// A long option of `keel run`, as clap declares it.
pub struct RunOption {
    pub long: String,
    pub takes_value: bool,
    pub hidden: bool,
}

/// `value` as one shell word: as it is when it holds only characters no
/// shell treats specially, else in single quotes.
fn shell_word(value: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./:@%+,=".contains(c);
    if !value.is_empty() && value.chars().all(plain) {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// `-i key=<value as a shell word>`.
fn input_arg(kv: &str) -> String {
    match kv.split_once('=') {
        Some((key, value)) => format!(" -i {key}={}", shell_word(value)),
        None => format!(" -i {}", shell_word(kv)),
    }
}

/// The error for a `keel run` command line clap refused (`args` are the
/// words after `run`, `options` the long options `run` declares), when it
/// names a workflow: a word that is neither an option nor the name is
/// unexpected; otherwise each `--key value` or `--key=value` whose key is
/// one of the workflow's inputs becomes `-i key=value` in the command it
/// suggests, beside the `-i` inputs and the visible options given. Both end
/// with the workflow's usage. None when no workflow is named, or a `--key`
/// is neither an option nor an input (a typo clap can hint at), or nothing
/// explains the refusal: clap's own error stands.
pub fn misused_run_error(args: &[String], options: &[RunOption]) -> Option<anyhow::Error> {
    let is_option = |w: &String| w.starts_with("--") || w.starts_with("-i");
    let (mut name, mut inputs, mut flags, mut strays) = (None, Vec::new(), Vec::new(), Vec::new());
    let mut own = String::new();
    let mut words = args.iter().peekable();
    while let Some(word) = words.next() {
        if word == "-i" {
            inputs.extend(words.next().cloned());
        } else if let Some(kv) = word.strip_prefix("-i") {
            inputs.push(kv.strip_prefix('=').unwrap_or(kv).to_string());
        } else if let Some(flag) = word.strip_prefix("--").filter(|f| !f.is_empty()) {
            let (key, inline) = match flag.split_once('=') {
                Some((key, value)) => (key, Some(value.to_string())),
                None => (flag, None),
            };
            let option = options.iter().find(|o| o.long == key);
            let value = match inline {
                Some(value) => Some(value),
                None if option.is_none_or(|o| o.takes_value) => {
                    words.next_if(|w| !is_option(w)).cloned()
                }
                None => None,
            };
            match option {
                Some(o) if o.hidden => {}
                Some(_) => {
                    own.push_str(&format!(" --{key}"));
                    if let Some(value) = value {
                        own.push_str(&format!(" {}", shell_word(&value)));
                    }
                }
                None => flags.push((key, value.unwrap_or_default())),
            }
        } else if name.is_none() && !word.starts_with('-') {
            name = Some(word);
        } else {
            strays.push(word);
        }
    }
    let lw = match locate(name?) {
        Ok((lw, _, _)) => lw,
        Err(e) => return Some(e),
    };
    if let Some(word) = strays.first() {
        return Some(anyhow!("unexpected argument '{word}'{}", usage_block(&lw)));
    }
    if flags.is_empty()
        || flags
            .iter()
            .any(|(key, _)| !lw.def.inputs.contains_key(*key))
    {
        return None;
    }
    let mut command = format!("keel run {}", lw.name);
    for kv in &inputs {
        command.push_str(&input_arg(kv));
    }
    for (key, value) in &flags {
        command.push_str(&input_arg(&format!("{key}={value}")));
    }
    command.push_str(&own);
    Some(anyhow!(
        "inputs are passed with -i KEY=VALUE, not as flags:\n  {command}{}",
        usage_block(&lw)
    ))
}

/// The `-i` inputs of `keel run` checked against the workflow's: a name it
/// does not declare is an error; the required ones missing are asked for
/// through `prompt` (a terminal's input and stderr) when given, else (or at
/// the end of its input) an error naming every one. Both errors end with
/// the workflow's usage.
pub fn cli_inputs(
    lw: &LoadedWorkflow,
    mut given: Vec<(String, String)>,
    prompt: Option<(&mut dyn BufRead, &mut dyn Write)>,
) -> Result<Vec<(String, String)>> {
    if let Some((unknown, _)) = given.iter().find(|(k, _)| !lw.def.inputs.contains_key(k)) {
        bail!("{} has no input '{unknown}'{}", lw.name, usage_block(lw));
    }
    let missing: Vec<String> = lw
        .def
        .inputs
        .iter()
        .filter(|(name, field)| field.default.is_none() && !given.iter().any(|(k, _)| k == *name))
        .map(|(name, _)| name.clone())
        .collect();
    if missing.is_empty() {
        return Ok(given);
    }
    if let Some((input, out)) = prompt {
        if let Some(answers) = prompt_inputs(lw, &missing, input, out)? {
            given.extend(answers);
            return Ok(given);
        }
        // End the unanswered prompt's line: the error follows on stderr.
        writeln!(out)?;
    }
    let names: Vec<String> = missing.iter().map(|n| format!("'{n}'")).collect();
    let noun = if missing.len() == 1 {
        "input"
    } else {
        "inputs"
    };
    bail!(
        "{} needs the {noun} {} (no default){}",
        lw.name,
        names.join(", "),
        usage_block(lw)
    )
}

/// Asks on `out` for each input of `missing`, `<name> (<type>): ` or
/// `<name> (<type>, <description>): `, and reads its answer, one line of
/// `input`; an empty answer asks again. None at the end of `input`.
fn prompt_inputs(
    lw: &LoadedWorkflow,
    missing: &[String],
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<Option<Vec<(String, String)>>> {
    let mut answers = Vec::new();
    for name in missing {
        let field = &lw.def.inputs[name];
        let label = match input_description(field) {
            Some(about) => format!("{name} ({}, {about}): ", shown_type(field)),
            None => format!("{name} ({}): ", shown_type(field)),
        };
        loop {
            write!(out, "{label}")?;
            out.flush()?;
            let mut line = String::new();
            if input.read_line(&mut line)? == 0 {
                return Ok(None);
            }
            let answer = line.trim_end_matches(['\r', '\n']);
            if !answer.trim().is_empty() {
                answers.push((name.clone(), answer.to_string()));
                break;
            }
        }
    }
    Ok(Some(answers))
}

/// The inputs a run of `lw` starts with: `given` plus the declared defaults.
/// A string given for an input whose schema is not `type: string` is read as
/// JSON, falling back to the string; an unknown name, a missing required
/// input or a value its schema rejects is an error.
pub(crate) fn resolve_inputs(
    lw: &LoadedWorkflow,
    given: serde_json::Map<String, Value>,
) -> Result<Value> {
    let wf_file = lw.base_dir.join("workflow.yaml");
    let mut obj = serde_json::Map::new();
    for (k, v) in given {
        let Some(field) = lw.def.inputs.get(&k) else {
            bail!(
                "unknown input '{k}' for workflow '{}' ({}:inputs)",
                lw.name,
                wf_file.display()
            );
        };
        let value = match (&v, field.schema.get("type").and_then(Value::as_str)) {
            (Value::String(s), Some(t)) if t != "string" => {
                serde_json::from_str(s).unwrap_or(Value::String(s.clone()))
            }
            (Value::String(s), None) => serde_json::from_str(s).unwrap_or(Value::String(s.clone())),
            _ => v,
        };
        obj.insert(k, value);
    }
    for (name, field) in &lw.def.inputs {
        if !obj.contains_key(name) {
            match &field.default {
                Some(d) => {
                    obj.insert(name.clone(), d.clone());
                }
                None => bail!(
                    "missing required input '{name}' for workflow '{}' ({}:inputs)",
                    lw.name,
                    wf_file.display()
                ),
            }
        }
        if let Err(e) = jsonschema::validate(&field.schema, &obj[name]) {
            bail!("{}:inputs.{name}: {e}", wf_file.display());
        }
    }
    Ok(Value::Object(obj))
}

/// `<workflow>-<YYYYMMDD-HHMMSS>-<4 hex>`. The hex digits count up from a
/// random start, so runs this process creates at once never share an id
/// (digits off the clock did: macOS's ticks in microseconds).
pub(crate) fn new_run_id(workflow: &str) -> String {
    use std::hash::{BuildHasher, Hasher, RandomState};
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: LazyLock<AtomicU16> =
        LazyLock::new(|| AtomicU16::new(RandomState::new().build_hasher().finish() as u16));
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    format!(
        "{workflow}-{stamp}-{:04x}",
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

pub(crate) fn status_word(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Interrupted => "interrupted",
        RunStatus::WaitingInput => "waiting_input",
        RunStatus::WaitingHuman => "waiting_human",
        RunStatus::Succeeded => "succeeded",
        RunStatus::Aborted => "aborted",
    }
}

#[cfg(test)]
mod tests {
    use super::new_run_id;

    #[test]
    fn run_ids_made_at_once_are_all_different() {
        let ids: Vec<String> = std::thread::scope(|s| {
            let make = || (0..5000).map(|_| new_run_id("wf")).collect::<Vec<_>>();
            let all: Vec<_> = (0..4).map(|_| s.spawn(make)).collect();
            all.into_iter().flat_map(|t| t.join().unwrap()).collect()
        });
        let different: std::collections::BTreeSet<&String> = ids.iter().collect();
        assert_eq!(different.len(), ids.len());
    }
}
