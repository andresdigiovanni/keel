//! Why a run parked on a human, and the command that moves it on: the same
//! words in the summary block of `keel run` and in `keel runs-show`.

use super::runs::fmt_cost;
use crate::loader::LoadedWorkflow;
use crate::run_store::{Event, Stop};

/// What the run's last pause says stopped it; `None` when that was no step
/// of its own (a child run that waits on a human), or when an older keel,
/// which recorded no reason, parked it.
pub(crate) fn last_stop<'e>(events: impl DoubleEndedIterator<Item = &'e Event>) -> Option<Stop> {
    events.rev().find_map(|ev| match ev {
        Event::RunPaused { stop, .. } => Some(stop.clone()),
        _ => None,
    })?
}

/// The reason, in one line.
pub(crate) fn reason(stop: &Stop) -> String {
    let step = &stop.step;
    let limit = stop.cost_limit_usd.map(fmt_cost);
    match (stop.exit.as_deref(), limit) {
        (None, None) => format!("'{step}' did not start"),
        (None, Some(limit)) => {
            format!("the run reached its cost limit ({limit}) before '{step}' could start")
        }
        (Some("exhausted"), Some(limit)) => {
            format!("'{step}' ended 'exhausted' and the run reached its cost limit ({limit})")
        }
        (Some(exit), None) => format!("'{step}' ended '{exit}' and no later step handles it"),
        (Some(exit), Some(limit)) => format!(
            "'{step}' ended '{exit}' and no later step handles it; the run also reached its cost limit ({limit})"
        ),
    }
}

/// The `keel resume` that gets past the stop: `--from` the step that ended
/// (the loop or foreach around it, as resume takes top-level steps only),
/// and a higher limit when the run's is spent.
pub(crate) fn resume_command(stop: &Stop, lw: &LoadedWorkflow, id: &str) -> String {
    let mut command = format!("keel resume {id}");
    if stop.exit.is_some() {
        let top = lw.def.steps.iter().find(|s| {
            s.id == stop.step
                || s.body()
                    .is_some_and(|body| body.iter().any(|b| b.id == stop.step))
        });
        command.push_str(" --from ");
        command.push_str(top.map_or(&stop.step, |s| &s.id));
    }
    command.push_str(limit_option(Some(stop)));
    command
}

/// What a `keel resume` needs besides when the run's cost limit is spent.
pub(crate) fn limit_option(stop: Option<&Stop>) -> &'static str {
    match stop.and_then(|s| s.cost_limit_usd) {
        Some(_) => " --cost-limit <usd>",
        None => "",
    }
}
