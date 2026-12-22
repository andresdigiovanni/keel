//! The live progress renderer (spec 2026-12-18-progress-ux, "En vivo:
//! mecánica"): a running step's line updates in place — no heartbeats.
//! The buffer tests drive `Progress` with synthetic instants (no sleeps,
//! no terminal); the one end-to-end runs under `script(1)` like
//! `tests/exec_ask.rs`, with a fake pi that starts a tool every 300 ms.

mod common;

use common::{TempDir, make_executable, write_node, write_script_node};
use keel::commands::progress::{Progress, frame_diff, write_frame};
use keel::run_store::{Event, RunStore};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// A terminal's rows and cursor: what the escapes keel writes do to
/// them — `\r` to column 0, `\n` one row down, `\x1b[<n>A`/`B` up and
/// down, `\x1b[2K` the row's text gone. The final state a screen holds.
struct Screen {
    rows: Vec<String>,
    row: usize,
    col: usize,
}

impl Screen {
    /// A screen holding `rows`, the cursor below them at column 0.
    fn below(rows: Vec<String>) -> Self {
        Self {
            row: rows.len(),
            rows,
            col: 0,
        }
    }

    /// A blank screen, the cursor at its first row.
    fn blank() -> Self {
        Self {
            rows: Vec::new(),
            row: 0,
            col: 0,
        }
    }

    fn hold(&mut self, row: usize) {
        while self.rows.len() <= row {
            self.rows.push(String::new());
        }
    }

    fn feed(&mut self, text: &str) {
        let mut chars = text.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\r' => self.col = 0,
                '\n' => {
                    self.row += 1;
                    self.hold(self.row);
                }
                '\x1b' => {
                    // `\x1b[<n><letter>`; the digits may be empty (n = 1).
                    if chars.next() == Some('[') {
                        let mut digits = String::new();
                        while matches!(chars.clone().next(), Some(d) if d.is_ascii_digit()) {
                            digits.push(chars.next().unwrap());
                        }
                        match chars.next() {
                            Some('A') => {
                                self.row = self.row.saturating_sub(digits.parse().unwrap_or(1))
                            }
                            Some('B') => {
                                self.row += digits.parse().unwrap_or(1);
                                self.hold(self.row);
                            }
                            Some('K') => {
                                self.hold(self.row);
                                self.rows[self.row].clear();
                            }
                            _ => {}
                        }
                    }
                }
                ch => {
                    self.hold(self.row);
                    let mut cells: Vec<char> = self.rows[self.row].chars().collect();
                    while cells.len() < self.col {
                        cells.push(' ');
                    }
                    if cells.len() > self.col {
                        cells.truncate(self.col);
                    }
                    cells.push(ch);
                    self.rows[self.row] = cells.into_iter().collect();
                    self.col += 1;
                }
            }
        }
    }
}

/// The rows the terminal holds after `cmds` — [`frame_diff`]'s orders —
/// starting from `prev` with the cursor below it: the screen the
/// commands leave.
fn screen_after(prev: Vec<String>, cmds: &[String]) -> Vec<String> {
    // The stream as write_frame sends it: the row-returning `\r` it
    // adds before each row is part of what the screen does.
    let mut buf: Vec<u8> = Vec::new();
    write_frame(&mut buf, cmds).unwrap();
    let mut screen = Screen::below(prev);
    screen.feed(&String::from_utf8_lossy(&buf));
    screen.rows
}

/// The final screen state of a typescript: every row the terminal holds
/// after the bytes it recorded.
fn screen_of(bytes: &[u8]) -> Vec<String> {
    let mut screen = Screen::blank();
    screen.feed(&String::from_utf8_lossy(bytes));
    screen.rows
}

/// A run store whose frozen workflow holds two top-level steps, `tick`
/// and `tock` — all the tree placement below needs — plus the helpers
/// that build its events. The events are appended to the store before
/// the feed (the renderer reads the log back for a step's container).
fn fixture_steps() -> (TempDir, RunStore) {
    let tmp = TempDir::new();
    let store = RunStore {
        root: tmp.as_ref().join("history").join("r"),
    };
    std::fs::create_dir_all(store.root.join("workflow").join("nodes")).unwrap();
    std::fs::write(
        store.root.join("workflow").join("workflow.yaml"),
        "steps:\n  - id: tick\n    uses: tick\n  - id: tock\n    uses: tock\n",
    )
    .unwrap();
    store
        .append(&Event::RunStarted {
            id: "r".into(),
            workflow: "wf".into(),
            launch_dir: tmp.as_ref().display().to_string(),
            started_at: chrono::Utc::now(),
        })
        .unwrap();
    (tmp, store)
}

fn started_step(step: &str) -> Event {
    Event::StepStarted {
        step: step.into(),
        iteration: 0,
        attempt: 1,
        session: None,
        model: None,
        thinking: None,
    }
}

fn finished(step: &str, exit: &str) -> Event {
    Event::StepFinished {
        step: step.into(),
        iteration: 0,
        exit: exit.into(),
        cost_usd: 0.0,
        usage: serde_json::Value::Null,
    }
}

/// A live `Progress` (a terminal on stderr), its clock unset: the first
/// event it sees fixes t0.
fn live() -> Progress {
    Progress::with_live(false, true)
}

#[test]
fn a_running_step_updates_its_duration_in_place() {
    // The frame the live renderer holds: the frozen lines (what already
    // printed and never moves) plus the running steps' lines, each with
    // the duration as of `now` — the clock column stays at when the step
    // started. A step that keeps running changes only its own line from
    // one second to the next: the frame diff redraws it in place, up one
    // line, clear, write, down one line.
    let (tmp, store) = fixture_steps();
    let t0 = Instant::now();
    let mut p = live();
    p.lines(&store, &started_step("tick"), t0);
    let prev = p.render(t0 + Duration::from_secs(10));
    assert_eq!(
        prev,
        vec![" 0:00  ▸ tick · 10s".to_string()],
        "the running step carries its duration as of now, clocked at its start"
    );
    let next = p.render(t0 + Duration::from_secs(11));
    assert_eq!(next, vec![" 0:00  ▸ tick · 11s".to_string()]);
    assert_eq!(
        frame_diff(&prev, &next),
        vec![
            "\x1b[1A".to_string(),
            "\x1b[2K".to_string(),
            " 0:00  ▸ tick · 11s".to_string(),
            "\x1b[1B".to_string(),
        ],
        "only the changed line is redrawn, in place"
    );
    drop(tmp);
}

#[test]
fn a_new_step_appends_below_and_only_that_line_moves() {
    // A second step starts while the first runs: its line prints as a
    // new row at the cursor (the terminal is already there) and the
    // first's row does not move — then, a second later, both rows'
    // durations tick and both redraw where they are.
    let (tmp, store) = fixture_steps();
    let t0 = Instant::now();
    let mut p = live();
    p.lines(&store, &started_step("tick"), t0);
    let prev = p.render(t0 + Duration::from_secs(10));
    p.lines(&store, &started_step("tock"), t0 + Duration::from_secs(10));
    let with_tock = p.render(t0 + Duration::from_secs(10));
    assert_eq!(
        with_tock,
        vec![
            " 0:00  ▸ tick · 10s".to_string(),
            " 0:10  ▸ tock · 0s".to_string(),
        ]
    );
    assert_eq!(
        frame_diff(&prev, &with_tock),
        vec![" 0:10  ▸ tock · 0s\n".to_string()],
        "a new row prints at the cursor, one \\n its row"
    );
    let next = p.render(t0 + Duration::from_secs(11));
    assert_eq!(
        next,
        vec![
            " 0:00  ▸ tick · 11s".to_string(),
            " 0:10  ▸ tock · 1s".to_string(),
        ]
    );
    assert_eq!(
        frame_diff(&with_tock, &next),
        vec![
            "\x1b[1A".to_string(),
            "\x1b[2K".to_string(),
            " 0:10  ▸ tock · 1s".to_string(),
            "\x1b[1B".to_string(),
            "\x1b[2A".to_string(),
            "\x1b[2K".to_string(),
            " 0:00  ▸ tick · 11s".to_string(),
            "\x1b[2B".to_string(),
        ],
        "both rows redraw in place, the lower first"
    );
    drop(tmp);
}

#[test]
fn a_step_under_two_seconds_lives_its_flash_and_is_gone() {
    // A step that starts and ends within 2 s (exit ok) freezes no end
    // line: its ▸ appears in the frames while it runs and the frame
    // compacts when it ends — the flash the terminal user sees (spec,
    // "Un paso <2 s en vivo": se dibuja y se elimina al acabar).
    let (tmp, store) = fixture_steps();
    let t0 = Instant::now();
    let mut p = live();
    p.lines(&store, &started_step("tick"), t0);
    let flash = p.render(t0 + Duration::from_secs(1));
    assert_eq!(
        flash,
        vec![" 0:00  ▸ tick · 1s".to_string()],
        "while it runs the step has its line"
    );
    p.lines(
        &store,
        &finished("tick", "done"),
        t0 + Duration::from_secs(1),
    );
    let after = p.render(t0 + Duration::from_secs(2));
    assert_eq!(
        after,
        Vec::<String>::new(),
        "a step under 2 s that exited ok leaves no line behind"
    );
    assert_eq!(
        frame_diff(&flash, &after),
        vec!["\x1b[1A".to_string(), "\x1b[2K".to_string()],
        "the frame compacts: the ▸ row is erased, the cursor stays below it"
    );
    drop(tmp);
}

#[test]
fn a_failed_step_freezes_with_its_error_under_it() {
    // A failure freezes however brief (decision 2): the ✗ line carries
    // its first error line inline (spec, "Un paso que falla": `✗ … ·
    // <dur> · <error en la misma línea>`), the whole detail as
    // continuation lines, at the step's indentation + 2.
    let (tmp, store) = fixture_steps();
    std::fs::write(
        store.steps_dir("tick", 0).join("output.json"),
        "{\"error\": \"boom\\nboom again\"}",
    )
    .unwrap();
    let t0 = Instant::now();
    let mut p = live();
    p.lines(&store, &started_step("tick"), t0);
    store.append(&started_step("tick")).unwrap();
    store.append(&finished("tick", "failed")).unwrap();
    p.lines(
        &store,
        &finished("tick", "failed"),
        t0 + Duration::from_secs(3),
    );
    let frame = p.render(t0 + Duration::from_secs(4));
    assert_eq!(
        frame,
        vec![
            " 0:03  ✗ tick · failed · 3s · boom".to_string(),
            "         boom".to_string(),
            "         boom again".to_string(),
        ],
        "the failed step freezes on ✗ with its first error inline and the whole detail under it"
    );
    drop(tmp);
}

#[test]
fn a_failures_first_error_line_rides_the_end_line_clipped_to_60() {
    // The inline segment is the detail's first line cut to 60
    // characters; the detail under it keeps its own 120.
    let (tmp, store) = fixture_steps();
    let long = format!("{}end", "x".repeat(60));
    std::fs::write(
        store.steps_dir("tick", 0).join("output.json"),
        format!("{{\"error\": \"{long}\\nsecond\"}}"),
    )
    .unwrap();
    let t0 = Instant::now();
    let mut p = live();
    p.lines(&store, &started_step("tick"), t0);
    store.append(&started_step("tick")).unwrap();
    store.append(&finished("tick", "failed")).unwrap();
    p.lines(
        &store,
        &finished("tick", "failed"),
        t0 + Duration::from_secs(3),
    );
    let frame = p.render(t0 + Duration::from_secs(4));
    assert_eq!(
        frame,
        vec![
            format!(" 0:03  ✗ tick · failed · 3s · {}…", "x".repeat(60)),
            format!("         {long}"),
            "         second".to_string(),
        ],
        "60 characters of the first error line inline, the full lines under it"
    );
    drop(tmp);
}

#[test]
fn a_step_that_asks_stops_ticking_and_freezes_its_question() {
    let (tmp, store) = fixture_steps();
    let t0 = Instant::now();
    let mut p = live();
    p.lines(&store, &started_step("tick"), t0);
    store.append(&started_step("tick")).unwrap();
    let question = Event::StepQuestion {
        step: "tick".into(),
        iteration: 0,
        question: "Which db?".into(),
        options: vec!["pg".into(), "sqlite".into()],
        cost_usd: 0.0,
    };
    store.append(&question).unwrap();
    p.lines(&store, &question, t0 + Duration::from_secs(1));
    let frame = p.render(t0 + Duration::from_secs(30));
    assert_eq!(
        frame,
        vec![
            " 0:01  ? tick asks: Which db?".to_string(),
            "         1) pg".to_string(),
            "         2) sqlite".to_string(),
        ],
        "the asking step keeps the clock it asked at, and does not tick"
    );
    // The relaunch after the answer: the step's ▸ is back, from 0
    // again, below the frozen question.
    store.append(&started_step("tick")).unwrap();
    p.lines(&store, &started_step("tick"), t0 + Duration::from_secs(31));
    let resumed = p.render(t0 + Duration::from_secs(31));
    assert_eq!(
        resumed,
        vec![
            " 0:01  ? tick asks: Which db?".to_string(),
            "         1) pg".to_string(),
            "         2) sqlite".to_string(),
            " 0:31  ▸ tick · 1s".to_string(),
        ],
        "the relaunched step's live line is back, below the frozen question, counting what it ran before it asked"
    );
    drop(tmp);
}

#[test]
fn a_multi_line_question_flattens_to_rows_the_screen_can_hold() {
    // A question an agent wrote across lines is one physical row of
    // the frame: a row holding a `\n` wraps in the terminal, counts as
    // one in the frame, and every later up-move undershoots — the
    // screen never re-converges. The question collapses to one line,
    // cut to the frame's width, while a sibling still runs.
    let (tmp, store) = fixture_steps();
    let t0 = Instant::now();
    let mut p = live();
    p.lines(&store, &started_step("tick"), t0);
    p.lines(&store, &started_step("tock"), t0);
    let prev = p.render(t0 + Duration::from_secs(1));
    let question = Event::StepQuestion {
        step: "tick".into(),
        iteration: 0,
        question: "Which\ndb?".into(),
        options: vec!["pg".into(), "sqlite".into()],
        cost_usd: 0.0,
    };
    store.append(&question).unwrap();
    let asked = p.lines(&store, &question, t0 + Duration::from_secs(1));
    assert_eq!(
        asked,
        vec![
            " 0:01  ? tick asks: Which db?".to_string(),
            "         1) pg".to_string(),
            "         2) sqlite".to_string(),
        ],
        "the question collapses to one line — the row a pipe prints too"
    );
    let next = p.render(t0 + Duration::from_secs(1));
    let cmds = frame_diff(&prev, &next);
    let mut screen = screen_after(prev, &cmds);
    screen.truncate(next.len());
    assert_eq!(screen, next, "every frame row is one row the screen holds");
    // The next tick still converges: the sibling ticks below the frozen
    // question and no stale row stays above it.
    let tick = p.render(t0 + Duration::from_secs(2));
    let mut ticked = screen_after(screen, &frame_diff(&next, &tick));
    ticked.truncate(tick.len());
    assert_eq!(ticked, tick, "the next tick leaves no stale row");
    drop(tmp);
}

#[test]
fn a_multi_line_option_flattens_to_one_row() {
    // An option written across lines is one physical row too, the same
    // collapse as the question's.
    let (tmp, store) = fixture_steps();
    let t0 = Instant::now();
    let mut p = live();
    p.lines(&store, &started_step("tick"), t0);
    p.lines(&store, &started_step("tock"), t0);
    let prev = p.render(t0 + Duration::from_secs(1));
    let question = Event::StepQuestion {
        step: "tick".into(),
        iteration: 0,
        question: "Which db?".into(),
        options: vec!["use\npg now".into()],
        cost_usd: 0.0,
    };
    store.append(&question).unwrap();
    p.lines(&store, &question, t0 + Duration::from_secs(1));
    let next = p.render(t0 + Duration::from_secs(1));
    assert_eq!(
        next,
        vec![
            " 0:01  ? tick asks: Which db?".to_string(),
            "         1) use pg now".to_string(),
            " 0:00  ▸ tock · 1s".to_string(),
        ]
    );
    let mut screen = screen_after(prev.clone(), &frame_diff(&prev, &next));
    screen.truncate(next.len());
    assert_eq!(screen, next, "the option row is one row the screen holds");
    drop(tmp);
}

#[test]
fn a_live_line_carries_the_last_started_tool() {
    // The agent's last started tool rides its live line (spec, "Línea
    // de un paso en curso"): the ticker's feed read syncs it, the args
    // clipped to 40 characters without --verbose.
    let (tmp, store) = fixture_steps();
    let t0 = Instant::now();
    let mut p = live();
    let agent_started = Event::StepStarted {
        step: "tick".into(),
        iteration: 0,
        attempt: 1,
        session: None,
        model: Some("x/mod".into()),
        thinking: None,
    };
    store.append(&agent_started).unwrap();
    p.lines(&store, &agent_started, t0);
    // pi writes the attempt file only once it runs, after the start.
    std::fs::write(
        store.steps_dir("tick", 0).join("attempt-1.jsonl"),
        "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg rc\"}}\n",
    )
    .unwrap();
    p.tick(t0 + Duration::from_secs(1));
    assert_eq!(
        p.render(t0 + Duration::from_secs(1)),
        vec![" 0:00  ▸ tick · 1s  bash: rg rc".to_string()],
        "two spaces, the tool's name, its clipped args"
    );
    drop(tmp);
}

#[test]
fn a_live_row_that_freezes_into_several_rows_is_redrawn_in_place() {
    // A question converts one live row into three frozen ones: the diff
    // appends the rows the frame gained, then redraws the row that
    // changed — the ▸ row is REPLACED by the ? row, not left stale
    // above the new ones (the same conversion a failure's error rows
    // make).
    let (tmp, store) = fixture_steps();
    let t0 = Instant::now();
    let mut p = live();
    p.lines(&store, &started_step("tick"), t0);
    let prev = p.render(t0 + Duration::from_secs(1));
    assert_eq!(prev, vec![" 0:00  ▸ tick · 1s".to_string()]);
    let question = Event::StepQuestion {
        step: "tick".into(),
        iteration: 0,
        question: "Which db?".into(),
        options: vec!["pg".into(), "sqlite".into()],
        cost_usd: 0.0,
    };
    store.append(&question).unwrap();
    p.lines(&store, &question, t0 + Duration::from_secs(1));
    let next = p.render(t0 + Duration::from_secs(1));
    assert_eq!(
        next,
        vec![
            " 0:01  ? tick asks: Which db?".to_string(),
            "         1) pg".to_string(),
            "         2) sqlite".to_string(),
        ]
    );
    let cmds = frame_diff(&prev, &next);
    assert_eq!(
        cmds,
        vec![
            "         1) pg\n".to_string(),
            "         2) sqlite\n".to_string(),
            "\x1b[3A".to_string(),
            "\x1b[2K".to_string(),
            " 0:01  ? tick asks: Which db?".to_string(),
            "\x1b[3B".to_string(),
        ],
        "the new rows print at the cursor, the changed row redraws in place"
    );
    let mut screen = screen_after(prev, &cmds);
    screen.truncate(next.len());
    assert_eq!(
        screen, next,
        "the commands bring the screen from prev to next"
    );
    drop(tmp);
}

#[test]
fn a_foreach_of_four_concurrent_items_holds_four_live_rows_under_it() {
    // Criterion 2: four items running at once — four ▸ rows under the
    // ⇉, each ticking its own duration — and each freezes into its ✓
    // with its duration and tokens when it ends.
    let tmp = TempDir::new();
    let store = RunStore {
        root: tmp.as_ref().join("history").join("r"),
    };
    std::fs::create_dir_all(store.root.join("workflow").join("nodes")).unwrap();
    std::fs::write(
        store.root.join("workflow").join("workflow.yaml"),
        "steps:\n  - id: each\n    foreach:\n      items: \"[1, 2, 3, 4]\"\n      steps:\n        - id: item\n          uses: item\n",
    )
    .unwrap();
    store
        .append(&Event::RunStarted {
            id: "r".into(),
            workflow: "wf".into(),
            launch_dir: tmp.as_ref().display().to_string(),
            started_at: chrono::Utc::now(),
        })
        .unwrap();
    let t0 = Instant::now();
    let mut p = live();
    let block = Event::BlockStarted {
        step: "each".into(),
        iteration: 0,
        kind: "foreach".into(),
        items: Some(4),
    };
    store.append(&block).unwrap();
    p.lines(&store, &block, t0);
    for iteration in 1..=4 {
        let started = Event::StepStarted {
            step: "item".into(),
            iteration,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        };
        store.append(&started).unwrap();
        p.lines(&store, &started, t0);
    }
    assert_eq!(
        p.render(t0 + Duration::from_secs(1)),
        vec![
            " 0:00  ⇉ each · 4 items".to_string(),
            " 0:00  │ ▸ item #1 · 1s".to_string(),
            " 0:00  │ ▸ item #2 · 1s".to_string(),
            " 0:00  │ ▸ item #3 · 1s".to_string(),
            " 0:00  │ ▸ item #4 · 1s".to_string(),
        ],
        "four items running at once: four live rows under the foreach's own row"
    );
    for iteration in 1..=4 {
        let finished = Event::StepFinished {
            step: "item".into(),
            iteration,
            exit: "done".into(),
            cost_usd: 0.0,
            usage: serde_json::json!({"totalTokens": 1500}),
        };
        store.append(&finished).unwrap();
        p.lines(&store, &finished, t0 + Duration::from_secs(5));
    }
    assert_eq!(
        p.render(t0 + Duration::from_secs(5)),
        vec![
            " 0:00  ⇉ each · 4 items".to_string(),
            " 0:05  │ ✓ item #1 · 5s · 1.5k tok".to_string(),
            " 0:05  │ ✓ item #2 · 5s · 1.5k tok".to_string(),
            " 0:05  │ ✓ item #3 · 5s · 1.5k tok".to_string(),
            " 0:05  │ ✓ item #4 · 5s · 1.5k tok".to_string(),
        ],
        "each item froze its ✓ with its duration and tokens, under the ⇉"
    );
}

#[test]
fn a_live_row_is_clipped_to_100_columns() {
    // The frame's rows clip at 100 columns plus `…` (the spec's fixed
    // width): a verbose row whose tool args run long ends at exactly
    // 101 characters, the last one the ellipsis.
    let (_tmp, store) = fixture_steps();
    let t0 = Instant::now();
    let mut p = Progress::with_live(true, true);
    let started = Event::StepStarted {
        step: "tick".into(),
        iteration: 0,
        attempt: 1,
        session: None,
        model: Some("x/mod".into()),
        thinking: None,
    };
    store.append(&started).unwrap();
    p.lines(&store, &started, t0);
    std::fs::write(
        store.steps_dir("tick", 0).join("attempt-1.jsonl"),
        format!(
            "{{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{{\"command\":\"{}\"}}}}\n",
            "x".repeat(200)
        ),
    )
    .unwrap();
    p.tick(t0 + Duration::from_secs(1));
    let frame = p.render(t0 + Duration::from_secs(1));
    let row = frame
        .iter()
        .find(|r| r.contains("▸ tick"))
        .expect("the live row");
    assert!(row.starts_with(" 0:00  ▸ tick · 1s  bash: "), "{row}");
    assert_eq!(row.chars().count(), 101, "{row}");
    assert!(row.ends_with('…'), "{row}");
}

#[test]
fn the_pipe_mode_writes_no_ansi_and_no_live_lines() {
    // live=false (a pipe): the frame is the log alone — a running step
    // has no line (decision 5), no ▸ ever, no heartbeat at any tick;
    // its end line prints when it ends, and the diff of a frame against
    // itself writes no ANSI.
    let (tmp, store) = fixture_steps();
    let t0 = Instant::now();
    let mut p = Progress::new(false);
    p.lines(&store, &started_step("tick"), t0);
    for secs in [1, 30, 60] {
        assert!(
            p.tick(t0 + Duration::from_secs(secs)).is_empty(),
            "a pipe prints no heartbeat at {secs}s"
        );
        assert!(
            p.render(t0 + Duration::from_secs(secs)).is_empty(),
            "a pipe holds no live lines at {secs}s"
        );
    }
    store.append(&finished("tick", "done")).unwrap();
    p.lines(
        &store,
        &finished("tick", "done"),
        t0 + Duration::from_secs(61),
    );
    assert_eq!(
        p.render(t0 + Duration::from_secs(61)),
        vec![" 1:01  ✓ tick · 1m01s".to_string()],
        "a pipe sees the step when it ends, never while it runs"
    );
    let frame = vec![" 1:01  ✓ tick · 61s".to_string()];
    assert!(
        frame_diff(&frame, &frame).is_empty(),
        "no redraw commands in a pipe"
    );
    drop(tmp);
}

#[test]
fn a_step_whose_model_differs_from_the_runs_first_names_itself_with_tilde() {
    // Spec decision 4: the header fronts the workflow-resolved
    // `defaults.model` when any step uses it (Task 3's `models_of`
    // rule); the tilde's baseline is that front, not the first model
    // this process happened to see — a cheap-scout-first workflow must
    // not mark the run's primary model as the outlier. An override step
    // starting first carries `~override`; the default-model step
    // carries nothing.
    let (tmp, store) = fixture_steps();
    let t0 = Instant::now();
    let mut p = live();
    // The workflow's front model: the default a step somewhere uses.
    p.set_front_model("a/mod".into());
    let started = |step: &str, model: &str| Event::StepStarted {
        step: step.into(),
        iteration: 0,
        attempt: 1,
        session: None,
        model: Some(model.into()),
        thinking: None,
    };
    p.lines(&store, &started("tick", "b/claude"), t0);
    p.lines(
        &store,
        &started("tock", "a/mod"),
        t0 + Duration::from_secs(5),
    );
    assert_eq!(
        p.render(t0 + Duration::from_secs(10)),
        vec![
            " 0:00  ▸ tick  ~claude · 10s".to_string(),
            " 0:05  ▸ tock · 5s".to_string(),
        ],
        "the override names itself; the default-model step carries nothing"
    );
    // Without a front set (no header printed, or no step uses the
    // default): the first model seen is the baseline.
    let mut p = live();
    p.lines(&store, &started("tick", "b/claude"), t0);
    p.lines(
        &store,
        &started("tock", "a/mod"),
        t0 + Duration::from_secs(5),
    );
    assert_eq!(
        p.render(t0 + Duration::from_secs(10))[1],
        " 0:05  ▸ tock  ~mod · 5s".to_string(),
        "the first model seen is the baseline when no front was set"
    );
    drop(tmp);
}

#[test]
fn a_continued_parents_header_replaces_the_front_model_the_child_set() {
    // A parent run continued in-process after its called child (keel
    // approve/answer/resume of the child, then execute_quiet continues
    // the parent): the child's header set `front_model` first, and the
    // parent's own header — the run this process now advances — must
    // replace it. The parent's default-model steps carry no tilde; only
    // a step that differs from the parent's front names itself.
    let (tmp, store) = fixture_steps();
    let t0 = Instant::now();
    let mut p = live();
    // The child's header printed first: its front was the child's own.
    p.set_front_model("x/child-mod".into());
    // Then the parent continued: its header's front replaces it.
    p.set_front_model("a/parent-mod".into());
    let started = |step: &str, model: &str| Event::StepStarted {
        step: step.into(),
        iteration: 0,
        attempt: 1,
        session: None,
        model: Some(model.into()),
        thinking: None,
    };
    p.lines(&store, &started("tick", "a/parent-mod"), t0);
    p.lines(&store, &started("tock", "b/claude"), t0);
    assert_eq!(
        p.render(t0 + Duration::from_secs(5)),
        vec![
            " 0:00  ▸ tick · 5s".to_string(),
            " 0:00  ▸ tock  ~claude · 5s".to_string(),
        ],
        "the parent's default-model step carries no tilde after its own header set the front"
    );
    drop(tmp);
}

#[test]
fn write_frame_writes_the_commands_as_one_stream() {
    // An escape goes out as it is; a line first returns to column 0 —
    // an up move keeps the column it had — and a new row ends with its
    // line feed.
    let mut buf: Vec<u8> = Vec::new();
    write_frame(
        &mut buf,
        &[
            "\x1b[1A".to_string(),
            "\x1b[2K".to_string(),
            "line".to_string(),
            "\x1b[1B".to_string(),
            "row\n".to_string(),
        ],
    )
    .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&buf),
        "\x1b[1A\x1b[2K\rline\x1b[1B\rrow\n"
    );
}

// — Criterion 3 of the spec, measured in a pipe: a research-like run —
// 18 steps, a loop of two iterations, a foreach of five items — stays
// within 25 progress lines (the header and the summary block are not
// progress lines). The fast steps hold the shape; one slow step prints.

#[test]
fn a_research_like_pipe_run_stays_within_25_progress_lines() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&launch).unwrap();
    // 15 quick steps, `spin` (a loop of two `check` iterations), `each`
    // (a foreach of five `item`s) and `hold` (the one step past the
    // <2 s filter): 18 steps.
    let quick = (1..=15)
        .map(|i| format!("  - id: q{i}\n    uses: ok\n"))
        .collect::<String>();
    let needs = "    needs: [q15]\n".to_string();
    let wf = common::write_workflow(
        &home,
        "research",
        format!(
            "steps:\n{quick}\
             \x20 - id: spin\n{needs}    loop:\n      max_iterations: 2\n      until: steps.check.exit == 'done'\n      steps:\n        - id: check\n          uses: flip\n\
             \x20 - id: each\n    needs: [spin]\n    foreach:\n      items: \"[1, 2, 3, 4, 5]\"\n      steps:\n        - id: item\n          uses: ok\n\
             \x20 - id: hold\n    needs: [each]\n    uses: hold\n"
        )
        .as_str(),
    );
    write_script_node(&wf, "ok", "true", "");
    write_script_node(
        &wf,
        "flip",
        "if [ -f flag ]; then exit 0; fi\ntouch flag\nexit 1",
        "exit_codes: { 0: done, 1: again }\n",
    );
    write_script_node(&wf, "hold", "sleep 2", "");
    // A pi fake like `common::fake_pi` behind the `--version` guard the
    // other progress tests use (keel asks for pi's version first).
    let dir = tmp.as_ref().join("bin");
    let pi = dir.join("pi");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        &pi,
        "#!/bin/sh\n[ \"$1\" = --version ] && echo 1.7.0 && exit 0\ntrue\n",
    )
    .unwrap();
    common::make_executable(&pi);
    let pi = &pi;
    // A pipe: no pty anywhere, the run's stderr is captured — log mode.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["run", "research", "--pi-bin", pi.to_str().unwrap()])
        .env("KEEL_HOME", &home)
        .current_dir(&launch)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    // The progress lines: from after the header's blank line to the
    // summary's separator, none of them the summary's own.
    let sep = stderr
        .lines()
        .position(|l| l.starts_with("──"))
        .expect("the summary separator");
    let progress = stderr
        .lines()
        .take(sep)
        .skip_while(|l| !l.is_empty())
        .skip(1)
        .count();
    assert!(
        progress <= 25,
        "a research-like run holds {progress} progress lines in a pipe: {stderr}"
    );
    // And the shape is there: the loop and the foreach, once each, and
    // the one step that ran past 2 s.
    assert!(stderr.contains("⟳ spin ·"), "{stderr}");
    assert!(stderr.contains("⇉ each · 5 items ·"), "{stderr}");
    assert!(stderr.contains("✓ hold ·"), "{stderr}");
    assert!(
        !stderr.contains("▸"),
        "a pipe never draws a running step: {stderr}"
    );
}

// — The end-to-end under script(1): a real pty on stderr, so the live
// renderer runs, and the typescript records every byte it wrote.

/// `$KEEL_HOME/workflows/live`: one agent step `work`, then `again`, a
/// loop of two `check` iterations (each exiting `again` once, then
/// `done`).
fn live_wf(home: &Path) -> PathBuf {
    let wf = common::write_workflow(
        home,
        "live",
        "defaults:\n  model: anthropic/claude-haiku-4-5\n  thinking: off\nsteps:\n  - id: zz-start\n    uses: ok\n  - id: work\n    needs: [zz-start]\n    uses: work\n  - id: again\n    needs: [work]\n    loop:\n      max_iterations: 2\n      until: steps.check.exit == 'done'\n      steps:\n        - id: check\n          uses: flip\n",
    );
    write_script_node(&wf, "ok", "true", "");
    write_script_node(
        &wf,
        "flip",
        "if [ -f flag ]; then exit 0; fi\ntouch flag\nexit 1",
        "exit_codes: { 0: done, 1: again }\n",
    );
    write_node(&wf, "work", "---\ntype: agent\ninputs: {}\n---\nWork.\n");
    wf
}

/// A fake pi that answers `--version` and, as the `work` agent, starts a
/// bash tool every 300 ms (ten of them) before submitting `done`: the
/// ticker reads each one as it lands in the attempt file, and the step
/// runs long enough (3 s) for a tick to catch it past `· 0s`.
fn ticking_pi(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("pi");
    std::fs::write(
        &path,
        concat!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 1.7.0; exit 0;; esac\n",
            "i=1\nwhile [ \"$i\" -le 10 ]; do\n",
            "  echo \"{\\\"type\\\":\\\"tool_execution_start\\\",\\\"toolName\\\":\\\"bash\\\",\\\"args\\\":{\\\"command\\\":\\\"tick $i\\\"}}\"\n",
            "  sleep 0.3\n  i=$((i+1))\ndone\n",
            "echo '{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"usage\":{\"totalTokens\":1500,\"cost\":{\"total\":0.01}}}}'\n",
            "printf '%s' '{\"exit\":\"done\",\"output\":{}}' > \"$KEEL_RESULT\"\n"
        ),
    )
    .unwrap();
    make_executable(&path);
    path
}

#[test]
fn a_terminal_run_ticks_the_running_step_in_place_without_heartbeats() {
    // script(1) gives the command a real pty: stderr is a terminal, so
    // the live renderer runs, and the typescript holds every line it
    // wrote — the frozen `▸ work` flashes and the redrawn `✓ work ·`
    // after it. No `… running:` heartbeat anywhere.
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&launch).unwrap();
    live_wf(&home);
    let pi = ticking_pi(&tmp.as_ref().join("bin"));
    let session = tmp.as_ref().join("session");

    // stdin is a pipe held open until the run ends, as in the other
    // script(1) tests: an inherited stdin at EOF (CI's /dev/null) makes
    // BSD script(1) on macOS send ^D into the pty, and keel's terminal
    // input ends before the run draws its frame.
    let inner = "exec 1>/dev/null; exec \"$KEEL\" run live --pi-bin \"$PI\"";
    let mut child = common::script(&session, inner)
        .env("KEEL", env!("CARGO_BIN_EXE_keel"))
        .env("KEEL_HOME", &home)
        .env("PI", &pi)
        .current_dir(&launch)
        .stdin(Stdio::piped())
        .spawn()
        .expect("run script");
    let stdin = child.stdin.take();
    let status = child.wait().expect("wait script");
    drop(stdin);
    assert_eq!(status.code(), Some(0), "the run must succeed");

    // script(1) rides a pty: \r is the carriage the terminal echoes, and
    // the renderer's own \r arrives beside the \n it writes.
    let typescript =
        String::from_utf8_lossy(&std::fs::read(&session).unwrap_or_default()).into_owned();
    let flat = typescript.replace('\r', "");
    // Any second past 0 proves the tick: the ticker sleeps 1 s between
    // draws, so on a loaded machine it drifts and the row can go from
    // `0s` straight to `2s`.
    let ticked = flat.split("▸ work · ").skip(1).any(|row| {
        row.split_once('s')
            .and_then(|(secs, _)| secs.parse::<u64>().ok())
            .is_some_and(|secs| secs >= 1)
    });
    assert!(
        ticked,
        "the running agent step ticked its duration in place: {flat}"
    );
    assert!(
        flat.contains("bash:"),
        "the live line carries the agent's last started tool: {flat}"
    );
    assert!(
        flat.contains("✓ work ·"),
        "the finished agent step froze its end line: {flat}"
    );
    assert!(
        flat.contains("⟳ again"),
        "the loop's start line is in the frame: {flat}"
    );
    assert!(
        !flat.contains("… running"),
        "no heartbeat in a terminal: {flat}"
    );
    // In place, not re-print: the typescript holds the redraw's own
    // escapes — up one row, clear it — a frame re-printed per tick
    // would leave no escape anywhere.
    assert!(
        typescript.contains("\x1b[1A"),
        "the tick moved the cursor up to redraw: {typescript}"
    );
    assert!(
        typescript.contains("\x1b[2K"),
        "the tick cleared the row it redrew: {typescript}"
    );
}

/// `$KEEL_HOME/workflows/gated`: `ok` (instant script), `gate`
/// (approval), `hold` (3 s script — the one step past the <2 s
/// filter).
fn gated_wf(home: &Path) -> PathBuf {
    let wf = common::write_workflow(
        home,
        "gated",
        "steps:\n  - id: zz-start\n    uses: ok\n  - id: gate\n    needs: [zz-start]\n    uses: gate\n  - id: hold\n    needs: [gate]\n    uses: hold\n",
    );
    write_script_node(&wf, "ok", "true", "");
    write_node(
        &wf,
        "gate",
        "---\ntype: approval\nexits: [done, rejected]\n---\nApprove?\n",
    );
    write_script_node(&wf, "hold", "sleep 3", "");
    wf
}

#[test]
fn an_answered_approval_leaves_no_stale_row_and_the_summary_intact() {
    // The approval's message and prompt are the frame's own rows: a
    // raw prompt below the frame left rows `drawn` never recorded —
    // the next redraw landed displaced and the ▸ gate row stayed
    // forever. The final screen state, read from the typescript's
    // bytes: the message row once, the prompt row holding its answer,
    // the gate's ✓ after them, no ▸ gate row, the summary once.
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&launch).unwrap();
    gated_wf(&home);
    let dir = tmp.as_ref().join("bin");
    let pi = dir.join("pi");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        &pi,
        "#!/bin/sh\n[ \"$1\" = --version ] && echo 1.7.0 && exit 0\ntrue\n",
    )
    .unwrap();
    make_executable(&pi);
    let session = tmp.as_ref().join("session");

    let mut child = common::script(
        &session,
        "exec 1>/dev/null; exec \"$KEEL\" run gated --pi-bin \"$PI\"",
    )
    .env("KEEL", env!("CARGO_BIN_EXE_keel"))
    .env("KEEL_HOME", &home)
    .env("PI", &pi)
    .current_dir(&launch)
    .stdin(Stdio::piped())
    .spawn()
    .expect("run script");
    let mut si = child.stdin.take().unwrap();
    // The answer's echo lands beside the prompt only when the terminal
    // is at it: wait for the prompt to appear, then answer.
    for _ in 0..200 {
        let seen =
            String::from_utf8_lossy(&std::fs::read(&session).unwrap_or_default()).into_owned();
        if seen.contains("approve?") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    use std::io::Write as _;
    let _ = si.write_all(b"y\n");
    let _ = si.flush();
    let status = child.wait().expect("wait script");
    drop(si);
    assert_eq!(status.code(), Some(0), "the run must succeed");

    let screen = screen_of(&std::fs::read(&session).unwrap_or_default());
    let text = screen.join("\n");
    assert!(
        !screen.iter().any(|r| r.contains("▸ gate")),
        "the stale live row stayed: {text}"
    );
    assert_eq!(
        screen.iter().filter(|r| r.contains("Approve?")).count(),
        1,
        "the message row is frozen once: {text}"
    );
    assert!(
        screen.iter().any(|r| r.contains("approve? [y/N] > y")),
        "the prompt row holds its answer: {text}"
    );
    let at = |needle: &str| {
        screen
            .iter()
            .position(|r| r.contains(needle))
            .unwrap_or_else(|| panic!("{needle} not on the final screen: {text}"))
    };
    assert!(
        at("Approve?") < at("approve? [y/N] > y"),
        "the message row sits above the prompt: {text}"
    );
    assert!(
        at("approve? [y/N] > y") < at("✓ gate"),
        "the gate's end line follows the prompt row: {text}"
    );
    assert!(
        at("✓ gate") < at("✓ succeeded"),
        "the summary's first line comes last: {text}"
    );
    assert_eq!(
        screen.iter().filter(|r| r.contains("✓ succeeded")).count(),
        1,
        "the summary prints once: {text}"
    );
}
/// `$KEEL_HOME/workflows/asklive`: `probe` (agent, ask) and `sibling`
/// (5 s script) side by side — the sibling still runs while the probe's
/// question is answered on the TTY.
fn asklive_wf(home: &Path) -> PathBuf {
    let wf = common::write_workflow(
        home,
        "asklive",
        "defaults:\n  model: anthropic/claude-haiku-4-5\nsteps:\n  - id: probe\n    uses: probe\n  - id: sibling\n    uses: sibling\n",
    );
    write_node(
        &wf,
        "probe",
        "---\ntype: agent\ninputs: {}\nask: true\n---\nPick.\n",
    );
    write_script_node(&wf, "sibling", "sleep 5", "");
    wf
}

/// A fake pi that answers `--version`, asks `Which db?` (with options)
/// on its first agent call, and submits `done` on the relaunch after
/// the answer.
fn asking_pi(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("pi");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 1.7.0; exit 0;; esac\nn=$(($(cat \"{count}\" 2>/dev/null || echo 0) + 1)); echo \"$n\" > \"{count}\"\ncase \"$n\" in 1) printf '%s' '{{\"question\":\"Which db?\",\"options\":[\"pg\",\"sqlite\"]}}' > \"$KEEL_QUESTION\"; exit 0;; esac\nprintf '%s' '{{\"exit\":\"done\",\"output\":{{}}}}' > \"$KEEL_RESULT\"\n",
            count = dir.join("calls").display(),
        ),
    )
    .unwrap();
    make_executable(&path);
    path
}

#[test]
fn an_answered_question_leaves_no_stale_row_while_a_sibling_runs() {
    // The answer prompt's row is the frame's own (the approval prompt's
    // pattern): `answer > ` written raw below the frame left its echo
    // row never recorded, and the first redraw after the answer landed
    // one row low — the sibling's ▸ row froze stale above its ✓ and
    // stayed on the final screen.
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&launch).unwrap();
    asklive_wf(&home);
    let pi = asking_pi(&tmp.as_ref().join("bin"));
    let session = tmp.as_ref().join("session");

    let mut child = common::script(
        &session,
        "exec 1>/dev/null; exec \"$KEEL\" run asklive --pi-bin \"$PI\"",
    )
    .env("KEEL", env!("CARGO_BIN_EXE_keel"))
    .env("KEEL_HOME", &home)
    .env("PI", &pi)
    .current_dir(&launch)
    .stdin(Stdio::piped())
    .spawn()
    .expect("run script");
    let mut si = child.stdin.take().unwrap();
    // The answer's echo lands beside the prompt only when the terminal
    // is at it: wait for the question to appear, then answer.
    for _ in 0..200 {
        let seen =
            String::from_utf8_lossy(&std::fs::read(&session).unwrap_or_default()).into_owned();
        if seen.contains("Which db?") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    use std::io::Write as _;
    let _ = si.write_all(b"1\n");
    let _ = si.flush();
    let status = child.wait().expect("wait script");
    drop(si);
    assert_eq!(status.code(), Some(0), "the run must succeed");

    let screen = screen_of(&std::fs::read(&session).unwrap_or_default());
    let text = screen.join("\n");
    assert!(
        !screen.iter().any(|r| r.contains("▸ sibling")),
        "the sibling's live row froze stale: {text}"
    );
    assert!(
        !screen.iter().any(|r| r.contains("▸ probe")),
        "the probe's live row froze stale: {text}"
    );
    assert!(
        screen.iter().any(|r| r.contains("answer > 1")),
        "the prompt row holds its answer: {text}"
    );
    assert_eq!(
        screen
            .iter()
            .filter(|r| r.contains("? probe asks: Which db?"))
            .count(),
        1,
        "the question row is frozen once: {text}"
    );
    assert!(
        screen.iter().any(|r| r.contains("✓ sibling")),
        "the sibling's end line is in the frame: {text}"
    );
    assert!(
        screen.iter().any(|r| r.contains("✓ probe")),
        "the probe's end line is in the frame: {text}"
    );
    assert!(
        screen.iter().any(|r| r.contains("✓ succeeded")),
        "the summary's first line comes last: {text}"
    );
}
/// `$KEEL_HOME/workflows/loopgated`: `warm` (instant script), then
/// `again`, a loop of at most two `gate` (approval) iterations, ending
/// when one is decided `done`. Iteration 1 is decided `rejected` by
/// `keel approve` out of process (which parks again on iteration 2);
/// iteration 2's approval is answered on the TTY.
fn loopgated_wf(home: &Path) -> PathBuf {
    let wf = common::write_workflow(
        home,
        "loopgated",
        "steps:\n  - id: warm\n    uses: ok\n  - id: again\n    needs: [warm]\n    loop:\n      max_iterations: 2\n      until: steps.gate.exit == 'done'\n      steps:\n        - id: gate\n          uses: gate\n",
    );
    write_script_node(&wf, "ok", "true", "");
    write_node(
        &wf,
        "gate",
        "---\ntype: approval\nexits: [done, rejected]\n---\nApprove?\n",
    );
    wf
}

#[test]
fn an_answered_loop_body_approval_pauses_its_live_row_at_iteration_2() {
    // The approval's message and prompt rows are the frame's own at
    // every iteration of a loop body, not only iteration 0: iteration
    // 1 parks (answered by `keel approve` out of process), then the
    // resumed run reaches iteration 2's approval and answers it on the
    // TTY. The gate #2 live row must pause with the question — a
    // `▸ gate #2 · 0s` row that kept ticking above the prompt survived
    // onto the final screen. Mirrors
    // `an_answered_approval_leaves_no_stale_row_and_the_summary_intact`.
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&launch).unwrap();
    loopgated_wf(&home);
    let dir = tmp.as_ref().join("bin");
    let pi = dir.join("pi");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        &pi,
        "#!/bin/sh\n[ \"$1\" = --version ] && echo 1.7.0 && exit 0\ntrue\n",
    )
    .unwrap();
    make_executable(&pi);
    let session = tmp.as_ref().join("session");

    // First pass: parks on iteration 1's approval (no TTY answer here).
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["run", "loopgated", "--pi-bin"])
        .arg(&pi)
        .env("KEEL_HOME", &home)
        .current_dir(&launch)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(2), "the first pass parks: {stderr}");
    let run_id = stderr
        .lines()
        .find_map(|l| l.split_once("run ").and_then(|(_, r)| r.split('·').next()))
        .map(str::trim)
        .expect("the header names the run id")
        .to_string();

    // Iteration 1 decided `rejected` out of process: the loop advances
    // and parks again on iteration 2's approval.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["approve", &run_id, "--exit", "rejected"])
        .env("KEEL_HOME", &home)
        .current_dir(&launch)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "iteration 1 rejected parks on iteration 2: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // The resumed run under script(1): iteration 2's approval prompts
    // on the TTY and is answered.
    let inner = format!("exec 1>/dev/null; exec \"$KEEL\" resume {run_id} --pi-bin \"$PI\"");
    let mut child = common::script(&session, &inner)
        .env("KEEL", env!("CARGO_BIN_EXE_keel"))
        .env("KEEL_HOME", &home)
        .env("PI", &pi)
        .current_dir(&launch)
        .stdin(Stdio::piped())
        .spawn()
        .expect("run script");
    let mut si = child.stdin.take().unwrap();
    for _ in 0..200 {
        let seen =
            String::from_utf8_lossy(&std::fs::read(&session).unwrap_or_default()).into_owned();
        if seen.contains("approve?") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    use std::io::Write as _;
    let _ = si.write_all(b"y\n");
    let _ = si.flush();
    let status = child.wait().expect("wait script");
    drop(si);
    assert_eq!(status.code(), Some(0), "the resumed run must succeed");

    // During the question the gate #2 row is out of the frame: no redraw
    // of `▸ gate #2` after the message row — the row paused with the ask
    // (the stream keeps its redraws, whatever the final screen holds).
    let typescript =
        String::from_utf8_lossy(&std::fs::read(&session).unwrap_or_default()).into_owned();
    let flat = typescript.replace('\r', "");
    let ask = flat
        .find("Approve?")
        .expect("the message row is in the stream");
    let after_ask = &flat[ask..];
    assert!(
        !after_ask.contains("▸ gate #2"),
        "the gate #2 live row kept ticking above the prompt: {after_ask}"
    );
    let screen = screen_of(std::fs::read(&session).unwrap_or_default().as_slice());
    let text = screen.join("\n");
    assert!(
        !screen.iter().any(|r| r.contains("▸ gate #2")),
        "the gate #2 live row must pause with the question, not sit above it: {text}"
    );
    assert_eq!(
        screen.iter().filter(|r| r.contains("Approve?")).count(),
        1,
        "the message row is frozen once: {text}"
    );
    assert!(
        screen.iter().any(|r| r.contains("approve? [y/N] > y")),
        "the prompt row holds its answer: {text}"
    );
    assert!(
        screen.iter().any(|r| r.contains("✓ gate #2")),
        "the gate #2 end line is in the frame: {text}"
    );
    assert!(
        screen.iter().any(|r| r.contains("✓ succeeded")),
        "the summary's first line comes last: {text}"
    );
}
/// `$KEEL_HOME/workflows/parentgated`: the child `sub` — an approval
/// `gate`, then the agent `think` with its own model override — and the
/// parent `outer`, which calls `sub` and then runs its own agent `work`
/// on the parent's `defaults.model`.
fn parentgated_wfs(home: &Path) {
    let sub = common::write_workflow(
        home,
        "sub",
        "result: think\nsteps:\n  - id: gate\n    uses: gate\n  - id: think\n    needs: [gate]\n    uses: think\n    model: x/child-mod\n",
    );
    write_node(
        &sub,
        "gate",
        "---\ntype: approval\nexits: [done, rejected]\n---\nApprove?\n",
    );
    write_node(&sub, "think", "---\ntype: agent\ninputs: {}\n---\nThink.\n");
    let outer = common::write_workflow(
        home,
        "outer",
        "defaults:\n  model: a/parent-mod\n  thinking: off\nsteps:\n  - id: call\n    workflow: sub\n  - id: work\n    needs: [call]\n    uses: work\n",
    );
    write_node(&outer, "work", "---\ntype: agent\ninputs: {}\n---\nWork.\n");
}

#[test]
fn a_continued_parents_default_model_step_carries_no_tilde_after_the_child_ran() {
    // The parent continues in-process after the child (approve of the
    // child's approval, then execute_quiet continues the parent): the
    // child's header set the front model first, and the parent's own
    // header must replace it — the parent's default-model agent step
    // renders `▸ … › work · <dur>`, never `~parent-mod`.
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&launch).unwrap();
    parentgated_wfs(&home);
    let dir = tmp.as_ref().join("bin");
    let pi = dir.join("pi");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        &pi,
        "#!/bin/sh\n[ \"$1\" = --version ] && echo 1.7.0 && exit 0\necho '{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"usage\":{\"totalTokens\":1500,\"cost\":{\"total\":0.01}}}}'\nprintf '%s' '{\"exit\":\"done\",\"output\":{}}' > \"$KEEL_RESULT\"\n",
    )
    .unwrap();
    make_executable(&pi);
    // A pipe for the first pass (no TTY answer): parks on the child's
    // approval. The run id comes from the header.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["run", "outer", "--pi-bin"])
        .arg(&pi)
        .env("KEEL_HOME", &home)
        .current_dir(&launch)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(2), "the first pass parks: {stderr}");
    // The child's own run id: the summary's `continue` line names it.
    let child_id = stderr
        .lines()
        .find_map(|l| l.split_once("keel runs-show "))
        .map(|(_, id)| id.trim().to_string())
        .expect("the summary names the child run to resume");

    // The approve continues the child, then the parent, in one process,
    // on a terminal: the typescript holds every live row both runs drew.
    let session = tmp.as_ref().join("session");
    let inner = format!("exec 1>/dev/null; exec \"$KEEL\" approve {child_id}");
    let mut child = common::script(&session, &inner)
        .env("KEEL", env!("CARGO_BIN_EXE_keel"))
        .env("KEEL_HOME", &home)
        .env("PATH", std::path::Path::new(&dir))
        .current_dir(&launch)
        .stdin(Stdio::piped())
        .spawn()
        .expect("run script");
    let status = child.wait().expect("wait script");
    drop(child.stdin.take());
    assert_eq!(status.code(), Some(0), "the approve continues both runs");

    let typescript =
        String::from_utf8_lossy(&std::fs::read(&session).unwrap_or_default()).into_owned();
    let flat = typescript.replace('\r', "");
    let work = flat
        .lines()
        .find(|l| l.contains("▸ work"))
        .expect("the parent's agent step ran live");
    assert!(
        !work.contains("~parent-mod"),
        "the parent's default-model step carries no tilde after its own header: {work}"
    );
}

#[test]
fn the_vault_mcp_tool_shows_its_human_name() {
    // The spec's example (spec 2026-12-18-progress-ux, "Línea de un paso
    // en curso"): `mcp__vlt__search` is `vault: search` — the human
    // name, not the server's normalized one.
    let (tmp, store) = fixture_steps();
    let t0 = Instant::now();
    let mut p = live();
    let started = Event::StepStarted {
        step: "tick".into(),
        iteration: 0,
        attempt: 1,
        session: None,
        model: Some("x/mod".into()),
        thinking: None,
    };
    store.append(&started).unwrap();
    p.lines(&store, &started, t0);
    std::fs::write(
        store.steps_dir("tick", 0).join("attempt-1.jsonl"),
        "{\"type\":\"tool_execution_start\",\"toolName\":\"mcp__vlt__search\",\"args\":{\"query\":\"notes\"}}\n",
    )
    .unwrap();
    p.tick(t0 + Duration::from_secs(1));
    assert_eq!(
        p.render(t0 + Duration::from_secs(1)),
        vec![" 0:00  ▸ tick · 1s  vault: search: notes".to_string()],
        "the vault mcp tool names itself with its human name"
    );
    drop(tmp);
}
