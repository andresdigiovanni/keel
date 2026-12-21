//! The live renderer (spec 2026-12-18-progress-ux, "En vivo: mecánica"):
//! each running step holds a line that updates in place — the frozen
//! lines above it never move — so the terminal shows the tree without
//! scrolling and no heartbeat is needed. `render` builds the whole frame
//! from the tree state with synthetic `Instant`s (testable without a
//! terminal); `frame_diff` turns two frames into the ANSI orders that
//! move the cursor, and `write_frame` writes them.

use super::{Progress, StepKey, clip, clocked, step_name};
use crate::commands::runs::fmt_duration;
use crate::redact::redact;
use std::io::Write;
use std::time::{Duration, Instant};

/// A running step's row: when it started (since `t0` — the row's clock
/// column), where it sits in the tree, and its text after the `▸` —
/// `name #n · dur`, then two spaces and `tool: args` when a tool
/// started. Redrawn once a second; everything above the live rows is
/// frozen.
pub(crate) struct LiveLine {
    pub(crate) at: Duration,
    pub(crate) indent: u8,
    pub(crate) text: String,
}

/// One frame of the live renderer: the frozen rows — the log's own
/// lines, which never move once drawn — and, below them, the running
/// steps' rows, the only ones that change from frame to frame.
pub(crate) struct Frame {
    pub(crate) frozen: Vec<String>,
    pub(crate) live: Vec<LiveLine>,
}

impl Progress {
    /// The frame at `now`: the frozen rows (the log's lines) and the
    /// running steps' rows, in the tree's order — the key order of the
    /// steps this process saw, deterministic whatever the timing. A
    /// block's own state is its frozen `⟳`/`⇉` line, not a running
    /// step's row; a step waiting on its question is not running.
    pub(crate) fn frame(&self, now: Instant) -> Frame {
        let Some(t0) = self.t0 else {
            return Frame {
                frozen: Vec::new(),
                live: Vec::new(),
            };
        };
        let live = self
            .steps
            .iter()
            .filter(|(key, state)| {
                state.ended.is_none()
                    && !self.paused.contains(key)
                    && !self.blocks.contains_key(key)
            })
            .map(|(key, state)| LiveLine {
                at: state.started.saturating_duration_since(t0),
                indent: state.depth,
                text: live_text(self, key, state, now),
            })
            .collect();
        Frame {
            frozen: self.log.clone(),
            live,
        }
    }

    /// The frame at `now` as the rows the terminal holds: the frozen
    /// lines, then the running steps' — each row clipped to 100
    /// characters, the spec's fixed width (a row that wrapped would
    /// break the cursor's row arithmetic). In log mode (a pipe) the
    /// frame is the log alone: a pipe prints its lines as they come and
    /// never redraws.
    pub fn render(&self, now: Instant) -> Vec<String> {
        let frame = self.frame(now);
        if !self.live {
            return frame.frozen;
        }
        frame
            .frozen
            .into_iter()
            .chain(frame.live.iter().map(|l| {
                clocked(
                    l.at,
                    &format!("{}{}", "│ ".repeat(l.indent as usize), l.text),
                )
            }))
            .map(|row| clip_width(&row, 100))
            .collect()
    }

    /// The commands that bring the terminal from the frame it holds
    /// drawn to the frame at `now`, recording the new one as drawn.
    /// Only the caller that holds the terminal lock calls it — one that
    /// does not (a prompt owns the terminal) leaves the frame it holds
    /// drawn alone, and the next one to write redraws from there. Log
    /// mode never draws.
    pub(crate) fn redraw(&mut self, now: Instant) -> Vec<String> {
        if !self.live {
            return Vec::new();
        }
        let next = self.render(now);
        let cmds = frame_diff(&self.drawn, &next);
        self.drawn = next;
        cmds
    }
}

/// A running step's text after the `▸`: the called run's prefix inside
/// the tree's indent (the order every event line prints), `name #n ·
/// <running duration>` — what it ran before a question stopped it plus
/// the current segment, as its end line will print it — then, when a
/// tool started, two spaces, the tool's short name and its redacted
/// args, clipped (40 characters, 120 with `--verbose`).
fn live_text(p: &Progress, key: &StepKey, state: &super::StepState, now: Instant) -> String {
    let prefix = p.prefixes.get(&key.0).cloned().unwrap_or_default();
    let ran = state.ran + now.saturating_duration_since(state.started);
    // A step whose model differs from the run's front names itself
    // with it (spec, decision 4): `~` + the model's last segment. The
    // front is the header's — `defaults.model` when any step uses it,
    // else the first agent step's — falling back to the first this
    // process saw when the header set none.
    let front = p.front_model.clone().or_else(|| p.models.first().cloned());
    let model = state
        .model
        .as_deref()
        .filter(|m| Some(*m) != front.as_deref())
        .map(|m| format!("  ~{}", m.rsplit('/').next().unwrap_or(m)));
    let mut text = format!(
        "▸ {prefix}{}{} · {}",
        step_name(&key.1, key.2),
        model.unwrap_or_default(),
        fmt_duration(ran.as_millis() as i64)
    );
    if let Some((tool, args)) = &state.last_tool {
        let max = if p.verbose { 120 } else { 40 };
        text.push_str(&format!(
            "  {}: {}",
            short_tool(tool),
            clip(&redact(args), max)
        ));
    }
    text
}

/// A tool's name as the live row shows it (spec, "Línea de un paso en
/// curso"): an mcp tool's server and tool (`mcp__tracker__search` →
/// `tracker: search`; `mcp__vlt__search` is `vault: search`, the
/// spec's human name for the vault), `tool_search` as `tools: search`,
/// anything else as it is.
fn short_tool(name: &str) -> String {
    if name == "tool_search" {
        return "tools: search".to_string();
    }
    name.strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
        .map(|(server, tool)| {
            let server = if server == "vlt" { "vault" } else { server };
            format!("{server}: {tool}")
        })
        .unwrap_or_else(|| name.to_string())
}

/// `s` cut to `max` characters plus `…`, whitespace kept as it is (the
/// clock column is two spaces; `clip` collapses it).
fn clip_width(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut cut: String = s.chars().take(max).collect();
    cut.push('…');
    cut
}

/// The orders that bring a terminal holding `prev` to `next`, as
/// strings: `\x1b[<n>A` up, `\x1b[2K` clear the row, a row's text,
/// `\x1b[<n>B` down. A longer frame prints its new rows at the bottom
/// first (the cursor is already there), then every row that changed is
/// redrawn where it is, bottom-up; a shorter one clears the rows it
/// gave up from the bottom. The cursor starts and ends one row below
/// the frame, at any column — [`write_frame`] returns each row to
/// column 0 before writing it.
pub fn frame_diff(prev: &[String], next: &[String]) -> Vec<String> {
    let mut cmds = Vec::new();
    if next.len() < prev.len() {
        // The rows the frame gave up (a running step's froze or flashed
        // away): clear them, bottom-up, and re-anchor below the shorter
        // frame.
        let gone = prev.len() - next.len();
        cmds.push(format!("\x1b[{gone}A"));
        for _ in 0..gone - 1 {
            cmds.push("\x1b[2K".to_string());
            cmds.push("\x1b[1B".to_string());
        }
        cmds.push("\x1b[2K".to_string());
        if gone > 1 {
            cmds.push(format!("\x1b[{}A", gone - 1));
        }
    } else if next.len() > prev.len() {
        // The rows the frame gained print where the cursor is, below
        // everything: an event line, a step that starts.
        for row in &next[prev.len()..] {
            cmds.push(format!("{row}\n"));
        }
    }
    // The rows both frames hold, redrawn where they changed — bottom-up,
    // so the cursor ends where it started. A row that moved position
    // (a step froze above one that runs) is a changed row like any
    // other; the whole frame converges on `next`.
    for i in (0..prev.len().min(next.len())).rev() {
        if prev[i] != next[i] {
            let up = next.len() - i;
            cmds.push(format!("\x1b[{up}A"));
            cmds.push("\x1b[2K".to_string());
            cmds.push(next[i].clone());
            cmds.push(format!("\x1b[{up}B"));
        }
    }
    cmds
}

/// Write `cmds` — [`frame_diff`]'s orders, and the new rows a longer
/// frame appends — to `out`: an escape goes out as it is; a row returns
/// to column 0 first (`\r`, the up-moves keep the column they had) and
/// a new row ends with its line feed. The whole frame is one flush, so
/// a reader never sees half a row.
pub fn write_frame(out: &mut impl Write, cmds: &[String]) -> std::io::Result<()> {
    for cmd in cmds {
        if cmd.starts_with('\x1b') {
            write!(out, "{cmd}")?;
        } else if let Some(row) = cmd.strip_suffix('\n') {
            write!(out, "\r{row}\n")?;
        } else {
            write!(out, "\r{cmd}")?;
        }
    }
    out.flush()
}
