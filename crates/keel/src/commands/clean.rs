//! `keel runs-clean`: delete old runs that ended. It lists them; only
//! `--yes` deletes.

use super::render::stdout_options;
use super::runs::render_runs;
use crate::keel_home::keel_home;
use crate::run_store::{RunMeta, RunStatus, RunStore};
use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub fn cmd_runs_clean(older_than: u32, all: bool, yes: bool) -> Result<i32> {
    let home = keel_home()?;
    let cwd = (!all)
        .then(|| std::env::current_dir().context("failed to read the current directory"))
        .transpose()?;
    let families = ended_families(&home, cwd.as_deref(), older_than)?;
    if families.is_empty() {
        let place = match &cwd {
            Some(cwd) => format!(" in {} (--all looks everywhere)", cwd.display()),
            None => String::new(),
        };
        super::print_out(&format!(
            "no runs that ended over {older_than} days ago{place}\n"
        ))?;
        return Ok(0);
    }
    if !yes {
        let bytes = families.iter().flatten().map(|m| size(&home, m)).sum();
        let runs: Vec<RunMeta> = families.into_iter().flatten().collect();
        let table = render_runs(
            &runs,
            all,
            cwd.as_deref().unwrap_or(Path::new(".")),
            stdout_options(),
        );
        super::print_out(&format!(
            "{table}\nnothing deleted: --yes deletes these runs ({}), with their outputs, artifacts and transcripts\n",
            fmt_bytes(bytes)
        ))?;
        return Ok(0);
    }

    let (mut deleted, mut freed, mut code) = (0, 0, 0);
    for family in &families {
        let bytes: u64 = family.iter().map(|m| size(&home, m)).sum();
        match delete_family(&home, family) {
            Ok(true) => {
                deleted += family.len();
                freed += bytes;
            }
            Ok(false) => eprintln!("run {} is in use again: kept", family[0].id),
            Err(e) => {
                eprintln!("keel: {e:#}");
                code = 1;
            }
        }
    }
    let noun = if deleted == 1 { "run" } else { "runs" };
    super::print_out(&format!(
        "deleted {deleted} {noun}, freed {}\n",
        fmt_bytes(freed)
    ))?;
    Ok(code)
}

fn ended(status: RunStatus) -> bool {
    matches!(status, RunStatus::Succeeded | RunStatus::Aborted)
}

/// The runs to delete, newest first, each with the runs its `workflow:`
/// steps created, at any depth: they go together, and only when every one
/// ended over `days` days ago. A run whose parent is still there is never
/// taken alone. `folder` limits them to the runs launched from it.
pub fn ended_families(home: &Path, folder: Option<&Path>, days: u32) -> Result<Vec<Vec<RunMeta>>> {
    let cutoff = chrono::Utc::now() - chrono::Duration::days(days.into());
    let here: Option<BTreeSet<String>> = match folder {
        Some(_) => Some(
            RunStore::list_in(home, folder)?
                .into_iter()
                .map(|m| m.id)
                .collect(),
        ),
        None => None,
    };
    let history = home.join("history");
    let runs = RunStore::list(home)?;
    let mut parents: BTreeMap<String, String> = BTreeMap::new();
    for run in &runs {
        let parent = RunStore::open(home, &run.id)?.parent()?;
        if let Some(parent) = parent.filter(|p| history.join(&p.run).is_dir()) {
            parents.insert(run.id.clone(), parent.run);
        }
    }
    let top = |id: &str| {
        let mut at = id;
        // Bounded: a chain of parents is never longer than the runs.
        for _ in 0..=parents.len() {
            match parents.get(at) {
                Some(up) => at = up,
                None => break,
            }
        }
        at.to_string()
    };
    let mut order: Vec<String> = Vec::new();
    let mut families: BTreeMap<String, Vec<RunMeta>> = BTreeMap::new();
    for run in runs {
        let top = top(&run.id);
        let family = families.entry(top.clone()).or_default();
        if run.id == top {
            order.push(top);
            family.insert(0, run);
        } else {
            family.push(run);
        }
    }
    // `order` holds only the tops that can be read: the children of one that
    // cannot stay with it.
    Ok(order
        .into_iter()
        .filter(|top| here.as_ref().is_none_or(|here| here.contains(top)))
        .filter_map(|top| families.remove(&top))
        .filter(|family| {
            family
                .iter()
                .all(|m| ended(m.status) && m.finished_at.unwrap_or(m.started_at) <= cutoff)
        })
        .collect())
}

/// Delete a run and its children, the run last. `false`, with nothing
/// deleted, when a keel took one of them up since they were listed.
fn delete_family(home: &Path, family: &[RunMeta]) -> Result<bool> {
    let mut locks = Vec::new();
    for run in family {
        let store = RunStore::open(home, &run.id)?;
        match store.lock_if_free()? {
            Some(lock) if store.status().is_some_and(ended) => locks.push(lock),
            _ => return Ok(false),
        }
    }
    for run in family.iter().rev() {
        let dir = home.join("history").join(&run.id);
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("failed to delete {}", dir.display()))?;
    }
    Ok(true)
}

/// The bytes of a run's files; links count as links, not as what they name.
fn size(home: &Path, run: &RunMeta) -> u64 {
    fn of(dir: &Path) -> u64 {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| match e.metadata() {
                Ok(m) if m.is_dir() => of(&e.path()),
                Ok(m) => m.len(),
                Err(_) => 0,
            })
            .sum()
    }
    of(&home.join("history").join(&run.id))
}

fn fmt_bytes(bytes: u64) -> String {
    match bytes {
        0..=999_999 => format!("{:.1} kB", bytes as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.1} GB", bytes as f64 / 1e9),
    }
}
