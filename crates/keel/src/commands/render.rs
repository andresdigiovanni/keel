//! The terminal drawing `keel graph` and the runs display share: the
//! terminal options (color on a terminal unless `NO_COLOR` is set or `TERM`
//! is `dumb`, Unicode with a UTF-8 locale, piped neither), the glyph sets,
//! the tones and the painting. The step tree and its column layout are
//! drawn by both `keel graph` and runs-show; the runs list table draws
//! its own columns.

use crate::model::{NodeDef, StepDef};
use crate::validate::{describe_cycle, describe_unknown_need, find_cycle};
use anyhow::{Result, bail};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write;
use std::io::{IsTerminal, stdout};

/// The [`Options`] of stdout: [`terminal_options`] on whether stdout is a
/// terminal and on the environment.
pub(crate) fn stdout_options() -> Options {
    terminal_options(stdout().is_terminal(), |name| std::env::var_os(name))
}

/// On a terminal: color unless `NO_COLOR` is non-empty or `TERM` is `dumb`,
/// and Unicode unless the effective locale (the first of `LC_ALL`,
/// `LC_CTYPE`, `LANG` set and non-empty; none counts as UTF-8) is not
/// UTF-8. Off a terminal: neither. `var` reads an environment variable;
/// a value that is not UTF-8 still counts as set.
pub(crate) fn terminal_options(tty: bool, var: impl Fn(&str) -> Option<OsString>) -> Options {
    let no_color = var("NO_COLOR").is_some_and(|v| !v.is_empty());
    let dumb = var("TERM").is_some_and(|t| t == "dumb");
    let utf8 = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|name| var(name).filter(|v| !v.is_empty()))
        .is_none_or(|locale| {
            let locale = locale.to_string_lossy().to_ascii_lowercase();
            locale.contains("utf-8") || locale.contains("utf8")
        });
    Options {
        color: tty && !no_color && !dumb,
        unicode: tty && utf8,
    }
}

/// How a rendering draws.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// ANSI colors (SGR escapes only).
    pub color: bool,
    /// Unicode glyphs, arrows and tree lines instead of ASCII.
    pub unicode: bool,
}

/// The glyphs of one drawing: one per step kind and one per connector.
pub(crate) struct Glyphs {
    pub(crate) agent: &'static str,
    pub(crate) script: &'static str,
    pub(crate) approval: &'static str,
    pub(crate) loop_: &'static str,
    pub(crate) foreach: &'static str,
    /// A step that runs another workflow as a linked run of its own.
    pub(crate) workflow: &'static str,
    /// A step whose node the workflow does not define.
    pub(crate) unknown: &'static str,
    pub(crate) from: &'static str,
    pub(crate) to: &'static str,
    pub(crate) at_most: &'static str,
    pub(crate) times: &'static str,
    pub(crate) tee: &'static str,
    pub(crate) elbow: &'static str,
    pub(crate) bar: &'static str,
    pub(crate) gap: &'static str,
}

const ASCII: Glyphs = Glyphs {
    agent: "*",
    script: "$",
    approval: "!",
    loop_: "@",
    foreach: "#",
    workflow: "W",
    unknown: "?",
    from: "<- ",
    to: "-> ",
    at_most: "<=",
    times: "x",
    tee: "|-- ",
    elbow: "`-- ",
    bar: "|   ",
    gap: "    ",
};

const UNICODE: Glyphs = Glyphs {
    agent: "\u{25CF}",
    script: "\u{25CB}",
    approval: "\u{25C6}",
    loop_: "\u{21BA}",
    foreach: "\u{27F3}",
    workflow: "\u{29C9}",
    unknown: "?",
    from: "\u{2190} ",
    to: "\u{2192} ",
    at_most: "\u{2264}",
    times: "\u{00D7}",
    tee: "\u{251C}\u{2500}\u{2500} ",
    elbow: "\u{2514}\u{2500}\u{2500} ",
    bar: "\u{2502}   ",
    gap: "    ",
};

/// The glyphs of `opts`: `UNICODE` when it asks for Unicode, else `ASCII`.
pub(crate) fn glyphs(opts: Options) -> &'static Glyphs {
    if opts.unicode { &UNICODE } else { &ASCII }
}

#[derive(Clone, Copy)]
pub(crate) enum Tone {
    Plain,
    Bold,
    Dim,
    Red,
    Green,
    Yellow,
    Cyan,
}

/// Writes `text` in `tone`, or plain when color is off.
pub(crate) fn paint(out: &mut String, text: &str, tone: Tone, color: bool) {
    let code = match tone {
        Tone::Plain => None,
        Tone::Bold => Some("1"),
        Tone::Dim => Some("2"),
        Tone::Red => Some("31"),
        Tone::Green => Some("32"),
        Tone::Yellow => Some("33"),
        Tone::Cyan => Some("36"),
    };
    match code {
        Some(code) if color && !text.is_empty() => {
            let _ = write!(out, "\x1b[{code}m{text}\x1b[0m");
        }
        _ => out.push_str(text),
    }
}

/// The wave of each step of one scope: 1 without `needs`, else 1 + the
/// deepest wave among its needs. A duplicate id, a need naming no step of
/// the scope, or a `needs` cycle is an error: such a step has no wave.
pub(crate) fn waves(steps: &[StepDef]) -> Result<Vec<usize>> {
    let mut index: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, step) in steps.iter().enumerate() {
        if index.insert(step.id.as_str(), i).is_some() {
            bail!("duplicate step id '{}'; run keel validate", step.id);
        }
    }
    for step in steps {
        if let Some(need) = step.needs.iter().find(|n| !index.contains_key(n.as_str())) {
            bail!(
                "steps.{}.needs: {}; run keel validate",
                step.id,
                describe_unknown_need(need)
            );
        }
    }
    if let Some(cycle) = find_cycle(steps) {
        bail!("{}; run keel validate", describe_cycle(&cycle));
    }

    fn visit(
        i: usize,
        steps: &[StepDef],
        index: &BTreeMap<&str, usize>,
        waves: &mut [Option<usize>],
    ) -> usize {
        if let Some(w) = waves[i] {
            return w;
        }
        let wave = steps[i]
            .needs
            .iter()
            .map(|need| visit(index[need.as_str()], steps, index, waves) + 1)
            .max()
            .unwrap_or(1);
        waves[i] = Some(wave);
        wave
    }

    let mut waves = vec![None; steps.len()];
    Ok((0..steps.len())
        .map(|i| visit(i, steps, &index, &mut waves))
        .collect())
}

/// The indices of `steps` in wave order (declaration order within a
/// wave), beside each step's wave as `waves` gives it. Errors as `waves`.
pub(crate) fn wave_order(steps: &[StepDef]) -> Result<(Vec<usize>, Vec<usize>)> {
    let waves = waves(steps)?;
    let mut order: Vec<usize> = (0..steps.len()).collect();
    order.sort_by_key(|&i| waves[i]);
    Ok((order, waves))
}

/// One column of a row, in the tone it prints in.
pub(crate) struct Cell {
    pub(crate) text: String,
    pub(crate) tone: Tone,
}

/// One step line before padding and color.
pub(crate) struct Row {
    pub(crate) glyph: &'static str,
    pub(crate) tone: Tone,
    pub(crate) id: String,
    /// Aligned by index across all rows.
    pub(crate) cells: Vec<Cell>,
    /// Printed dim on the next line, at the first cell's column.
    pub(crate) note: Option<String>,
}

/// Rows of `steps` in wave order (declaration order within a wave), each
/// body under its step as a tree, wave labels `<parent>.<wave>`; `build`
/// makes a step's row, the lead (tree lines + label) is returned beside it.
/// Errors as `waves`.
pub(crate) fn tree_rows(
    steps: &[StepDef],
    g: &Glyphs,
    build: &mut dyn FnMut(&StepDef) -> Row,
) -> Result<Vec<(String, Row)>> {
    let mut rows = Vec::new();
    scope(steps, "  ", true, "", g, build, &mut rows)?;
    Ok(rows)
}

fn scope(
    steps: &[StepDef],
    prefix: &str,
    top: bool,
    wave_prefix: &str,
    g: &Glyphs,
    build: &mut dyn FnMut(&StepDef) -> Row,
    rows: &mut Vec<(String, Row)>,
) -> Result<()> {
    let (order, waves) = wave_order(steps)?;
    let labels: Vec<String> = waves.iter().map(|w| format!("{wave_prefix}{w}")).collect();
    let width = labels.iter().map(|l| l.chars().count()).max().unwrap_or(0);

    for (pos, &i) in order.iter().enumerate() {
        let step = &steps[i];
        let (branch, continuation) = match (top, pos + 1 == order.len()) {
            (true, _) => ("", ""),
            (false, true) => (g.elbow, g.gap),
            (false, false) => (g.tee, g.bar),
        };
        // Tree lines and wave label, with the space before the glyph.
        let lead = format!("{prefix}{branch}{:<width$} ", labels[i]);
        rows.push((lead, build(step)));
        if let Some(body) = step.body() {
            let child_prefix = format!("{prefix}{continuation}{}", " ".repeat(width + 1));
            let child_waves = format!("{}.", labels[i]);
            scope(body, &child_prefix, false, &child_waves, g, build, rows)?;
        }
    }
    Ok(())
}

/// Prints the rows: lead dim, glyph in its tone, id, then each non-empty
/// cell at its column (column 0 at the widest lead+glyph+id + 2; column
/// k+1 at column k + the widest text of column k + 2, or at column k when
/// column k is empty in every row), trailing spaces never printed.
pub(crate) fn print_rows(rows: &[(String, Row)], color: bool, out: &mut String) {
    let columns = rows.iter().map(|(_, r)| r.cells.len()).max().unwrap_or(0);
    let mut at = Vec::with_capacity(columns);
    let mut previous = rows
        .iter()
        .map(|(lead, r)| head_width(lead, r))
        .max()
        .unwrap_or(0)
        + 2;
    for k in 0..columns {
        at.push(previous);
        let widest = rows
            .iter()
            .filter_map(|(_, r)| r.cells.get(k))
            .map(|c| c.text.chars().count())
            .max()
            .filter(|w| *w > 0)
            .map_or(0, |w| w + 2);
        previous += widest;
    }
    let note_at = at.first().copied().unwrap_or_default();
    for (lead, row) in rows {
        paint(out, lead, Tone::Dim, color);
        paint(out, row.glyph, row.tone, color);
        out.push(' ');
        paint(out, &row.id, Tone::Plain, color);
        let mut end = head_width(lead, row);
        for (cell, column) in row.cells.iter().zip(at.iter().copied()) {
            if cell.text.is_empty() {
                continue;
            }
            out.push_str(&" ".repeat(column - end));
            paint(out, &cell.text, cell.tone, color);
            end = column + cell.text.chars().count();
        }
        out.push('\n');
        if let Some(note) = &row.note {
            out.push_str(&" ".repeat(note_at));
            paint(out, note, Tone::Dim, color);
            out.push('\n');
        }
    }
}

fn head_width(lead: &str, row: &Row) -> usize {
    lead.chars().count() + row.glyph.chars().count() + 1 + row.id.chars().count()
}

/// The glyph and tone of a step: workflow, loop / foreach, else its node's
/// kind, else `g.unknown` in red.
pub(crate) fn step_glyph(
    step: &StepDef,
    node: Option<&NodeDef>,
    g: &Glyphs,
) -> (&'static str, Tone) {
    if step.workflow.is_some() {
        return (g.workflow, Tone::Bold);
    }
    match (&step.loop_, &step.foreach) {
        (Some(_), _) => (g.loop_, Tone::Yellow),
        (None, Some(_)) => (g.foreach, Tone::Yellow),
        (None, None) => match node {
            Some(NodeDef::Agent(_)) => (g.agent, Tone::Cyan),
            Some(NodeDef::Script(_)) => (g.script, Tone::Green),
            Some(NodeDef::Approval(_)) => (g.approval, Tone::Yellow),
            None => (g.unknown, Tone::Red),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::terminal_options;
    use std::ffi::OsString;

    /// `(color, unicode)` for a terminal or not, with these variables set.
    fn pick_os(tty: bool, vars: &[(&str, OsString)]) -> (bool, bool) {
        let o = terminal_options(tty, |name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.clone())
        });
        (o.color, o.unicode)
    }

    fn pick(tty: bool, vars: &[(&str, &str)]) -> (bool, bool) {
        let vars: Vec<(&str, OsString)> = vars.iter().map(|(k, v)| (*k, (*v).into())).collect();
        pick_os(tty, &vars)
    }

    #[cfg(unix)]
    #[test]
    fn a_variable_that_is_not_utf8_still_counts_as_set() {
        use std::os::unix::ffi::OsStringExt;
        let raw = || OsString::from_vec(vec![0xff]);
        assert_eq!(pick_os(true, &[("NO_COLOR", raw())]), (false, true));
        // An unreadable LC_ALL still wins over LANG, and it is not UTF-8.
        assert_eq!(
            pick_os(true, &[("LC_ALL", raw()), ("LANG", "en_US.UTF-8".into())]),
            (true, false)
        );
    }

    #[test]
    fn a_pipe_gets_neither_color_nor_unicode() {
        assert_eq!(pick(false, &[]), (false, false));
        assert_eq!(pick(false, &[("LANG", "en_US.UTF-8")]), (false, false));
    }

    #[test]
    fn a_terminal_gets_color_unless_no_color_is_non_empty_or_term_is_dumb() {
        assert_eq!(pick(true, &[]), (true, true));
        assert_eq!(pick(true, &[("NO_COLOR", "1")]), (false, true));
        assert_eq!(pick(true, &[("NO_COLOR", "")]), (true, true));
        assert_eq!(pick(true, &[("TERM", "dumb")]), (false, true));
        assert_eq!(pick(true, &[("TERM", "xterm-256color")]), (true, true));
    }

    #[test]
    fn a_terminal_gets_unicode_only_when_the_effective_locale_is_utf8() {
        assert_eq!(pick(true, &[("LANG", "C")]), (true, false));
        assert_eq!(pick(true, &[("LANG", "en_US.utf8")]), (true, true));
        // LC_ALL, then LC_CTYPE, then LANG: the first one set and non-empty wins.
        assert_eq!(
            pick(true, &[("LANG", "C"), ("LC_CTYPE", "en_US.UTF-8")]),
            (true, true)
        );
        assert_eq!(
            pick(true, &[("LC_ALL", "POSIX"), ("LC_CTYPE", "en_US.UTF-8")]),
            (true, false)
        );
        assert_eq!(pick(true, &[("LC_ALL", ""), ("LANG", "C")]), (true, false));
    }
}
