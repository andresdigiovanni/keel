//! `keel graph <workflow>`: a header (name, file, inputs, step counts,
//! models, workdir), the workflow's steps ordered by their `needs`, and a
//! legend. Each step is numbered by its wave (1 + the deepest wave among its
//! `needs`): a step starts only after the earlier waves it needs, and steps
//! sharing a number do not depend on each other. Whether they overlap is the
//! planner's call (loops run one at a time, writer agents never overlap).
//! A loop's or foreach's body hangs under it as a tree, numbered
//! `<step>.<wave>`. On a terminal the output has color (unless `NO_COLOR` is
//! set or `TERM` is `dumb`) and, with a UTF-8 locale, Unicode glyphs; piped,
//! it has ASCII glyphs and no color.

use super::render::{
    Cell, Glyphs, Row, Tone, glyphs, paint, print_rows, stdout_options, step_glyph, tree_rows,
};
use crate::keel_home::keel_home;
use crate::loader::{LoadedWorkflow, find_project_keel, load_workflow};
use crate::model::{NodeDef, SessionPolicy, StepDef, resolve_step};
use anyhow::Result;
use std::collections::BTreeMap;
use std::fmt::Write;

pub use super::render::Options;

/// Print the graph of the workflow `name` (project `.keel/workflows/`
/// first, then `$KEEL_HOME/workflows/`). Returns the process exit code.
pub fn cmd_graph(name: &str) -> Result<i32> {
    let home = keel_home()?;
    let project_root = find_project_keel(&std::env::current_dir()?);
    let lw = load_workflow(name, project_root.as_deref(), &home)?;
    let options = stdout_options();
    super::print_out(&render_graph(&lw, options)?)?;
    Ok(0)
}

/// What the header and legend count while the rows are built.
#[derive(Default)]
struct Tally {
    agents: usize,
    scripts: usize,
    approvals: usize,
    workflows: usize,
    unknown: usize,
    loops: usize,
    foreach: usize,
    models: BTreeMap<String, usize>,
}

/// The header, one row per step (waves in order, declaration order within
/// a wave, bodies as a tree under their step) and the legend. A duplicate
/// step id, a need naming no step of its scope, or a `needs` cycle is an
/// error.
pub fn render_graph(lw: &LoadedWorkflow, opts: Options) -> Result<String> {
    let g = glyphs(opts);
    let mut tally = Tally::default();
    let rows = tree_rows(&lw.def.steps, g, &mut |step| {
        build_row(lw, step, g, &mut tally)
    })?;

    let mut out = String::new();
    header(lw, &tally, g, opts.color, &mut out);
    out.push('\n');
    print_rows(&rows, opts.color, &mut out);

    let legend = legend(
        &tally,
        rows.iter().any(|(_, r)| !r.cells[0].text.is_empty()),
        rows.iter().any(|(_, r)| r.note.is_some()),
        g,
        opts.color,
    );
    if !legend.is_empty() {
        out.push('\n');
        out.push_str(&legend);
    }
    Ok(out)
}

/// One step's row: glyph and tone by kind, the needs it enters from (and
/// on which exits), its exits and its model.
fn build_row(lw: &LoadedWorkflow, step: &StepDef, g: &Glyphs, tally: &mut Tally) -> Row {
    let (incoming, when) = incoming(step, g);
    let mut row = Row {
        glyph: g.unknown,
        tone: Tone::Red,
        id: step.id.clone(),
        cells: Vec::new(),
        note: when.map(|w| format!("when: {w}")),
    };
    let mut outgoing = String::new();
    let mut meta = Vec::new();
    match (&step.loop_, &step.foreach) {
        (Some(l), _) => {
            tally.loops += 1;
            (row.glyph, row.tone) = (g.loop_, Tone::Yellow);
            let until = compact_until(&l.until, &l.steps);
            outgoing = format!("loop {}{} until {until}", g.at_most, l.max_iterations);
        }
        (None, Some(f)) => {
            tally.foreach += 1;
            (row.glyph, row.tone) = (g.foreach, Tone::Yellow);
            outgoing = format!("foreach over {}", f.items);
        }
        (None, None) => {
            if let Some(name) = &step.workflow {
                tally.workflows += 1;
                (row.glyph, row.tone) = step_glyph(step, None, g);
                meta.push(format!("(workflow {name})"));
            } else {
                let node = lw.nodes.get(&step.uses);
                (row.glyph, row.tone) = step_glyph(step, node, g);
                match node {
                    Some(NodeDef::Agent(_)) => tally.agents += 1,
                    Some(NodeDef::Script(_)) => tally.scripts += 1,
                    Some(NodeDef::Approval(_)) => tally.approvals += 1,
                    None => tally.unknown += 1,
                }
                let exits = node.map(NodeDef::exits).unwrap_or_default();
                if !exits.is_empty() {
                    outgoing = format!("{}{}", g.to, exits.join(" | "));
                }
                // A model that does not resolve is validate's to report.
                if let Some(node @ NodeDef::Agent(_)) = node
                    && let Ok(resolved) = resolve_step(node, &step.overrides, &lw.def.defaults)
                {
                    let model = short_model(&resolved.model).to_string();
                    meta.push(match &resolved.thinking {
                        Some(thinking) => format!("{model} ({thinking})"),
                        None => model.clone(),
                    });
                    *tally.models.entry(model).or_default() += 1;
                }
            }
        }
    }
    if step.session == Some(SessionPolicy::Continue) {
        meta.push("session: continue".to_string());
    }
    let mut meta = meta.join(", ");
    // The node, when the id does not already name it or it is missing.
    // A workflow step names the workflow it calls, not a node.
    if step.workflow.is_none()
        && step.body().is_none()
        && (step.uses != step.id || !lw.nodes.contains_key(&step.uses))
    {
        meta = format!("({}) {}", step.uses, meta).trim_end().to_string();
    }
    row.cells = vec![
        Cell {
            text: incoming,
            tone: Tone::Plain,
        },
        Cell {
            text: outgoing,
            tone: Tone::Dim,
        },
        Cell {
            text: meta,
            tone: Tone::Dim,
        },
    ];
    row
}

/// The model id without its provider: `anthropic/claude-haiku-4-5` shows as
/// `claude-haiku-4-5`.
fn short_model(model: &str) -> &str {
    model.split_once('/').map_or(model, |(_, id)| id)
}

/// The incoming column and the `when` left to print under the row. A `when`
/// that is only `steps.<need>.exit == '<exit>'` terms joined by `or`,
/// naming every need and nothing else, becomes `need=exit | …`; when it
/// equals the default of a single need (`exit == 'done'`), the bare need.
/// Any other `when` keeps the bare needs and is printed as written.
fn incoming(step: &StepDef, g: &Glyphs) -> (String, Option<String>) {
    let bare = || {
        if step.needs.is_empty() {
            String::new()
        } else {
            format!("{}{}", g.from, step.needs.join(", "))
        }
    };
    let Some(when) = &step.when else {
        return (bare(), None);
    };
    let Some(terms) = exit_terms(when) else {
        return (bare(), Some(when.clone()));
    };
    let covers = terms.iter().all(|(id, _)| step.needs.contains(id))
        && step
            .needs
            .iter()
            .all(|need| terms.iter().any(|(id, _)| id == need));
    if !covers {
        return (bare(), Some(when.clone()));
    }
    if step.needs.len() == 1 && terms.len() == 1 && terms[0].1 == "done" {
        return (bare(), None);
    }
    (format!("{}{}", g.from, join_terms(&terms)), None)
}

/// A loop's `until` as `step=exit | …` when it is only exit terms on steps
/// of its body; otherwise as written.
fn compact_until(until: &str, body: &[StepDef]) -> String {
    match exit_terms(until) {
        Some(terms) if terms.iter().all(|(id, _)| body.iter().any(|s| &s.id == id)) => {
            join_terms(&terms)
        }
        _ => until.to_string(),
    }
}

fn join_terms(terms: &[(String, String)]) -> String {
    terms
        .iter()
        .map(|(id, exit)| format!("{id}={exit}"))
        .collect::<Vec<_>>()
        .join(" | ")
}

/// `(step, exit)` for each term when `expr` is only `steps.<id>.exit ==
/// '<exit>'` terms (either quote) joined by `or`; None for anything else.
fn exit_terms(expr: &str) -> Option<Vec<(String, String)>> {
    split_or(expr).into_iter().map(exit_term).collect()
}

/// `expr` split at each ` or ` outside a quoted string.
fn split_or(expr: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut quote: Option<char> = None;
    let mut start = 0;
    let mut chars = expr.char_indices();
    while let Some((i, c)) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if expr[i..].starts_with(" or ") => {
                parts.push(&expr[start..i]);
                start = i + " or ".len();
                // `i` is the leading space; skip the other three characters.
                chars.nth(2);
            }
            None => {}
        }
    }
    parts.push(&expr[start..]);
    parts
}

/// One `steps.<id>.exit == '<exit>'` term, the id bare or bracketed as
/// `template::step_ref` reads it (`steps.[` is a syntax error, not a term).
fn exit_term(term: &str) -> Option<(String, String)> {
    let rest = term.trim().strip_prefix("steps")?;
    if !rest.starts_with(['.', '[']) || rest.starts_with(".[") {
        return None;
    }
    let (id, after) = crate::template::step_ref(crate::template::strip_sep(rest))?;
    if id.is_empty() {
        return None;
    }
    let literal = after
        .strip_prefix(".exit")?
        .trim_start()
        .strip_prefix("==")?
        .trim();
    let quote = literal.chars().next().filter(|q| *q == '\'' || *q == '"')?;
    let exit = literal.strip_prefix(quote)?.strip_suffix(quote)?;
    (!exit.contains(quote)).then(|| (id, exit.to_string()))
}

fn header(lw: &LoadedWorkflow, tally: &Tally, g: &Glyphs, color: bool, out: &mut String) {
    paint(out, &lw.name, Tone::Bold, color);
    out.push_str("  ");
    let path = lw.base_dir.join("workflow.yaml");
    paint(out, &path.display().to_string(), Tone::Dim, color);
    out.push('\n');
    if let Some(description) = &lw.def.description {
        out.push_str("  ");
        let lines: Vec<&str> = description
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        out.push_str(&lines.join(" "));
        out.push('\n');
    }

    let mut lines = Vec::new();
    if !lw.def.inputs.is_empty() {
        let inputs: Vec<String> = lw
            .def
            .inputs
            .iter()
            .map(|(name, field)| {
                let mut text = name.clone();
                if let Some(ty) = field.schema.get("type").and_then(|t| t.as_str()) {
                    let _ = write!(text, ": {ty}");
                }
                if let Some(default) = &field.default {
                    let _ = write!(text, " = {default}");
                }
                text
            })
            .collect();
        lines.push(("inputs", inputs.join(", ")));
    }

    let total = tally.agents + tally.scripts + tally.approvals + tally.workflows + tally.unknown;
    let kinds: Vec<String> = [
        (tally.agents, "agent"),
        (tally.scripts, "script"),
        (tally.approvals, "approval"),
        (tally.workflows, "workflow"),
        (tally.unknown, "unknown node"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, kind)| format!("{n} {kind}"))
    .collect();
    let mut steps = total.to_string();
    if !kinds.is_empty() {
        let _ = write!(steps, " ({})", kinds.join(", "));
    }
    for (n, kind) in [(tally.loops, "loop"), (tally.foreach, "foreach")] {
        if n > 0 {
            let _ = write!(steps, ", {n} {kind}");
        }
    }
    lines.push(("steps", steps));

    if !tally.models.is_empty() {
        let mut by_use: Vec<(&String, &usize)> = tally.models.iter().collect();
        by_use.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let models: Vec<String> = by_use
            .iter()
            .map(|(model, n)| format!("{model} {}{n}", g.times))
            .collect();
        lines.push(("models", models.join(", ")));
    }
    if let Some(workdir) = &lw.def.workdir {
        lines.push(("workdir", workdir.clone()));
    }

    for (key, value) in lines {
        out.push_str("  ");
        paint(out, &format!("{key:<7}  "), Tone::Dim, color);
        out.push_str(&value);
        out.push('\n');
    }
}

/// The glyphs in use and, when any step has needs, how to read the
/// incoming column and the `when:` lines under rows.
fn legend(tally: &Tally, has_incoming: bool, has_when: bool, g: &Glyphs, color: bool) -> String {
    let mut out = String::new();
    let kinds = [
        (tally.agents, g.agent, Tone::Cyan, "agent"),
        (tally.scripts, g.script, Tone::Green, "script"),
        (tally.approvals, g.approval, Tone::Yellow, "approval"),
        (tally.workflows, g.workflow, Tone::Bold, "workflow"),
        (tally.unknown, g.unknown, Tone::Red, "unknown node"),
        (tally.loops, g.loop_, Tone::Yellow, "loop"),
        (tally.foreach, g.foreach, Tone::Yellow, "foreach"),
    ];
    let mut any = false;
    for (n, glyph, tone, name) in kinds {
        if n == 0 {
            continue;
        }
        any = true;
        out.push_str("  ");
        paint(&mut out, glyph, tone, color);
        out.push(' ');
        out.push_str(name);
    }
    if any {
        out.push('\n');
    }
    let f = g.from;
    let mut notation = Vec::new();
    if has_incoming {
        notation.push((format!("{f}a, b"), "runs if every need exits done"));
        notation.push((format!("{f}a=x | b=y"), "runs if a exits x or b exits y"));
    }
    if has_when {
        let meaning = if has_incoming {
            "replaces both: runs if it holds, once its needs end"
        } else {
            "runs if it holds"
        };
        notation.push(("when: <expr>".to_string(), meaning));
    }
    let width = notation
        .iter()
        .map(|(k, _)| k.chars().count())
        .max()
        .unwrap_or(0);
    for (key, meaning) in notation {
        let pad = " ".repeat(width - key.chars().count() + 2);
        let _ = writeln!(out, "  {key}{pad}{meaning}");
    }
    out
}
