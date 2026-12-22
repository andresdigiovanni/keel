use super::Format;
use super::run::{RunResult, execute_quiet};
use crate::loader::LoadedWorkflow;
use crate::run_store::{Event, RunStore};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Continue an interrupted or paused run: the frozen workflow copy,
/// planner recovery from events, and the same report/exit-code contract
/// as `run` (`execute`) — a child left `succeeded` continues its parent,
/// and the code is that of the outermost run that advanced.
pub fn resume_workflow(
    home: &Path,
    run_id: &str,
    from: Option<&str>,
    cost_limit: Option<f64>,
    pi_bin: Option<&Path>,
    format: Format,
) -> Result<RunResult> {
    let (result, summary) = resume_quiet(home, run_id, from, cost_limit, pi_bin, format)?;
    if let Some(s) = &summary {
        super::summary::print_json(s)?;
    }
    Ok(result)
}

/// `resume_workflow` with only the JSON document deferred — the text
/// report is printed here; same return as `execute_quiet`.
pub(crate) fn resume_quiet(
    home: &Path,
    run_id: &str,
    from: Option<&str>,
    cost_limit: Option<f64>,
    pi_bin: Option<&Path>,
    format: Format,
) -> Result<(RunResult, Option<serde_json::Value>)> {
    let store = RunStore::open(home, run_id)?;
    let _guard = store.try_lock()?;
    let (lw, launch_dir) = load_frozen(&store)?;
    // The lock is ours: no keel advances the run, so an abort mark is an
    // earlier abort's, and the resumed run advances again.
    store.clear_aborted()?;
    // Before `--from` drops the steps the interrupted executions belong to.
    crate::recovery::recover(&store)?;

    // `--from <step>`: invalidate that step and every transitive dependent
    // (append-only events; recovery ignores their earlier finishes).
    if let Some(from) = from {
        if !lw.def.steps.iter().any(|s| s.id == from) {
            anyhow::bail!("step '{from}' not found in workflow '{}'", lw.name);
        }
        let mut queue = vec![from.to_string()];
        let mut seen = std::collections::BTreeSet::new();
        while let Some(step) = queue.pop() {
            if !seen.insert(step.clone()) {
                continue;
            }
            let _ = store.append(&Event::StepInvalidated { step: step.clone() });
            for s in &lw.def.steps {
                if s.needs.iter().any(|n| n == &step) {
                    queue.push(s.id.clone());
                }
                if let Some(body) = s.body() {
                    // A loop's or foreach's body steps belong to it:
                    // invalidating it re-runs its body from the start.
                    if step == s.id {
                        for b in body {
                            queue.push(b.id.clone());
                        }
                    }
                    for b in body {
                        if b.needs.iter().any(|n| n == &step) {
                            queue.push(b.id.clone());
                        }
                    }
                }
            }
        }
        store.snapshot_state()?;
    }

    // Budget: the workflow's own limit, raised to `--cost-limit` when given.
    let cost = match cost_limit {
        Some(limit) if limit > lw.def.limits.cost_usd => limit,
        _ => lw.def.limits.cost_usd,
    };

    execute_quiet(&lw, &store, &launch_dir, cost, home, pi_bin, format)
}

/// What continuing a locked run needs, checked before anything is
/// appended to it: its launch directory and its frozen workflow copy.
/// Shared by `resume` and `approve`/`reject`; the copy's validation
/// issues go to stderr.
pub(crate) fn load_frozen(store: &RunStore) -> Result<(LoadedWorkflow, PathBuf)> {
    let run_id = store.run_id();

    // Steps run in the launch directory, wherever resume is called from.
    // A run that recorded none, or whose directory is gone, is refused
    // untouched.
    let launch_dir = store.launch_dir()?;
    if !launch_dir.is_dir() {
        anyhow::bail!(
            "run '{run_id}' was launched from {}, which no longer exists; recreate it to resume",
            launch_dir.display()
        );
    }

    // The frozen copy: resume never loads the live workflow folder (spec).
    let lw = crate::loader::load_workflow_dir(
        &store.root.join("workflow"),
        Some(store.workflow().as_deref().unwrap_or(&run_id)),
    )
    .context("failed to load the run's workflow copy")?;

    // A copy the current keel cannot run (e.g. frozen in an older node
    // layout) is refused before anything is appended to the run.
    // The MCP server check reads only pi's config file, so resume runs it
    // too; only `keel run` with a test pi_bin skips it (spec).
    // The copy's `workflow:` steps resolve in the run's frozen copies
    // of the workflows it calls (spec: resume validates the frozen copy
    // resolving calls in history/<run>/workflows/).
    let issues = crate::validate::validate_wf(
        &lw,
        None,
        Some(&crate::keel_home::pi_mcp()),
        &crate::loader::WorkflowSource::frozen(&store.root),
    );
    if !issues.is_empty() {
        for issue in &issues {
            eprintln!("{issue}");
        }
        anyhow::bail!(
            "{} validation issue(s) in the workflow copy of run '{run_id}'",
            issues.len()
        );
    }
    Ok((lw, launch_dir))
}

/// CLI wrapper: resolves $KEEL_HOME and delegates.
pub fn cmd_resume(
    run_id: &str,
    from: Option<String>,
    cost_limit: Option<f64>,
    pi_bin: Option<PathBuf>,
    format: Format,
) -> Result<i32> {
    let home = crate::keel_home::keel_home()?;
    let result = resume_workflow(
        &home,
        run_id,
        from.as_deref(),
        cost_limit,
        pi_bin.as_deref(),
        format,
    )?;
    Ok(result.code)
}
