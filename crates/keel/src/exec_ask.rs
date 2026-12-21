//! The answer to an agent's question on the terminal (spec
//! 2026-12-14-keel-ask, "TTY"; 2026-12-18-run-progress, "Prompts": the
//! progress has already printed the question, so the prompt is only
//! `answer > `, on stderr). The prompt's row is the frame's own (the
//! approval prompt's pattern): a raw write below the frame leaves its
//! echo row never recorded, and the next redraw lands one row low.
//! Without a terminal, or on EOF, nothing is answered and the run parks
//! waiting for `keel answer`.

use crate::exec_pi::Question;
use anyhow::Result;
use std::io::{BufRead, IsTerminal, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::Duration;

/// The terminal's one prompt at a time: an approval's prompt (on a worker
/// thread) and a question's (on the coordinator) each hold it from printing
/// until their line is read, so a line typed for one never reaches the
/// other.
static TERMINAL: Mutex<()> = Mutex::new(());

/// How many prompts hold the terminal or wait for it. While one does, the
/// progress printer does not wait for the terminal (see [`lock_for_draw`]).
static PROMPTS: AtomicUsize = AtomicUsize::new(0);

/// Take the terminal; see [`TERMINAL`].
pub(crate) fn lock_terminal() -> MutexGuard<'static, ()> {
    TERMINAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// The terminal, held by a prompt that reads a person's line.
pub(crate) struct PromptGuard {
    _terminal: MutexGuard<'static, ()>,
}

impl Drop for PromptGuard {
    fn drop(&mut self) {
        PROMPTS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Take the terminal for one prompt that waits on a person: counted, so
/// that while it waits — for as long as the person takes — the events
/// other steps append are not held up behind it (see [`lock_for_draw`]).
pub(crate) fn prompt_terminal() -> PromptGuard {
    PROMPTS.fetch_add(1, Ordering::SeqCst);
    PromptGuard {
        _terminal: lock_terminal(),
    }
}

/// The terminal for the progress printer to draw, or `None` while a
/// prompt holds it or waits for it: the printer then keeps its lines for
/// the next draw instead of waiting. Every event of every step goes
/// through the printer as it is appended, so a printer that waited on a
/// prompt would stop the whole run until the person answered. A draw
/// holds the terminal only for an instant: one in progress is waited
/// for.
pub(crate) fn lock_for_draw() -> Option<MutexGuard<'static, ()>> {
    loop {
        match TERMINAL.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => {}
        }
        if PROMPTS.load(Ordering::SeqCst) > 0 {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// What a line read from the person's terminal came to.
pub(crate) enum Read {
    /// A line, its line feed included.
    Line(String),
    /// stdin ended: nobody is there to answer.
    End,
    /// `keel abort` marked the run while the person had not answered.
    Aborted,
}

/// What the stdin reader hands the prompts.
enum Input {
    Line(String),
    End,
    Failed(String),
}

/// The lines typed on stdin, read by one thread for the whole process:
/// a prompt waits on this channel rather than in `read_line` itself, which
/// nothing can interrupt — so a prompt still sees an abort while the
/// person is away. Started by the first prompt; lines typed ahead wait
/// here for the next prompt, as they would in the terminal's own buffer.
fn input() -> &'static Mutex<Receiver<Input>> {
    static INPUT: OnceLock<Mutex<Receiver<Input>>> = OnceLock::new();
    INPUT.get_or_init(|| {
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("keel-stdin".to_string())
            .spawn(move || {
                let stdin = std::io::stdin();
                loop {
                    let mut line = String::new();
                    let read = stdin.lock().read_line(&mut line);
                    let (input, last) = match read {
                        Ok(0) => (Input::End, true),
                        Ok(_) => (Input::Line(line), false),
                        Err(e) => (Input::Failed(e.to_string()), true),
                    };
                    if tx.send(input).is_err() || last {
                        return;
                    }
                }
            })
            .expect("spawn keel-stdin");
        Mutex::new(rx)
    })
}

/// One line the person types, or `Aborted` as soon as `aborted()` holds
/// (checked every 100 ms) — whichever comes first. After stdin ended,
/// every read is `End`.
pub(crate) fn read_line(aborted: &dyn Fn() -> bool) -> Result<Read> {
    let rx = input().lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if aborted() {
            return Ok(Read::Aborted);
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Input::Line(line)) => return Ok(Read::Line(line)),
            Ok(Input::End) | Err(RecvTimeoutError::Disconnected) => return Ok(Read::End),
            Ok(Input::Failed(e)) => anyhow::bail!("failed to read stdin: {e}"),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

pub fn prompt_answer(question: &Question) -> Result<Option<String>> {
    prompt_answer_until(question, &|| false)
}

/// [`prompt_answer`], given up as soon as `aborted()` holds: an abort
/// while the person has not answered answers nothing.
pub fn prompt_answer_until(
    question: &Question,
    aborted: &dyn Fn() -> bool,
) -> Result<Option<String>> {
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        return Ok(None);
    }
    let _terminal = prompt_terminal();
    let mut out = std::io::stderr();
    loop {
        write!(out, "answer > ")?;
        out.flush()?;
        let line = match read_line(aborted)? {
            Read::Line(line) => line,
            Read::End => {
                // EOF: the prompt row still holds its text — record it, so
                // the next redraw starts from where the cursor really is.
                crate::commands::progress::note_row("answer > ".to_string());
                return Ok(None);
            }
            Read::Aborted => {
                // The prompt row ends where the person would have typed:
                // the frame records it, as it records an answer's echo.
                writeln!(out, "aborted")?;
                crate::commands::progress::note_row("answer > aborted".to_string());
                return Ok(None);
            }
        };
        // The prompt row now holds its answer's echo — the frame
        // records it, so the next redraw starts from one row below it.
        // A re-ask (an invalid answer) records its row too: the
        // terminal holds one prompt row per read.
        crate::commands::progress::note_row(format!("answer > {}", line.trim_end()));
        if let Some(answer) = parse_answer(&line, &question.options) {
            return Ok(Some(answer));
        }
    }
}

/// A typed line as an answer: with options, an integer (optional sign,
/// digits) picks option n when 1 ≤ n ≤ their count and otherwise asks
/// again; any other line is the trimmed text, unless empty.
pub fn parse_answer(line: &str, options: &[String]) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    if !options.is_empty() {
        let (negative, digits) = match line.as_bytes()[0] {
            b'-' => (true, &line[1..]),
            b'+' => (false, &line[1..]),
            _ => (false, line),
        };
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            if negative {
                return None;
            }
            // Too large for usize is past the options too.
            return digits
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|i| options.get(i))
                .cloned();
        }
    }
    Some(line.to_string())
}
