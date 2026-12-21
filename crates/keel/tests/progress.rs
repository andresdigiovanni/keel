//! The progress lines `keel run` prints on stderr: the clock each one
//! starts with, an agent step's model and thinking, a retry's attempt
//! and reason, loop and foreach bounds, a failed step's error (redacted)
//! and an agent's question with its options.

mod common;

use common::{TempDir, make_executable, write_node, write_script_node};
use keel::run_store::RunStore;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The progress lines without their clock column: a line that starts
/// with a clock (` 1:05  `) drops it; a continuation line (a question's
/// options, a failed step's error) has none to drop.
fn unclocked(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .map(|l| {
            // Leading spaces, then the clock: digits and colons only,
            // followed by the two spaces before the text.
            let spaces = l.len() - l.trim_start_matches(' ').len();
            let rest = &l[spaces..];
            let Some(at) = rest.find("  ") else {
                return l.to_string();
            };
            let clock = &rest[..at];
            let colons = clock.matches(':').count();
            let is_clock =
                (1..=2).contains(&colons) && clock.chars().all(|c| c.is_ascii_digit() || c == ':');
            if is_clock {
                l[spaces + at + 2..].to_string()
            } else {
                l.to_string()
            }
        })
        .collect()
}

/// Run the keel binary in `launch` with `$KEEL_HOME` = `home`.
fn keel(home: &Path, launch: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(args)
        .env("KEEL_HOME", home)
        .current_dir(launch)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap()
}

/// A fake pi that only answers `--version` (no agent node runs).
fn version_only_pi(dir: &Path) -> PathBuf {
    let pi = dir.join("pi");
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(&pi, "#!/bin/sh\necho 1.7.0\n").unwrap();
    make_executable(&pi);
    pi
}

/// The stderr and stdout of `keel run <wf>` in `launch`, after checking it
/// exited `code`.
fn run_text(home: &Path, launch: &Path, pi: &Path, wf: &str, code: i32) -> (String, String) {
    let out = keel(home, launch, &["run", wf, "--pi-bin", pi.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(code), "{stdout}{stderr}");
    (stderr, stdout)
}

/// A temp `home` and `launch` pair for one test.
fn home_and_launch(tmp: &TempDir) -> (PathBuf, PathBuf) {
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&launch).unwrap();
    (home, launch)
}

/// A fake pi that answers `--version` and, as an agent, reports 1500
/// tokens priced at `cost` dollars (0: a model pi has no pricing for),
/// then submits `done`.
fn agent_pi(dir: &Path, cost: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("pi");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 1.7.0; exit 0;; esac\n\
             sleep 3\n\
             echo '{{\"type\":\"message_end\",\"message\":{{\"role\":\"assistant\",\"usage\":{{\"totalTokens\":1500,\"cost\":{{\"total\":{cost}}}}}}}}}'\n\
             printf '%s' '{{\"exit\":\"done\",\"output\":{{}}}}' > \"$KEEL_RESULT\"\n"
        ),
    )
    .unwrap();
    make_executable(&path);
    path
}

/// `$KEEL_HOME/workflows/agent`: one agent step `work`, the workflow's
/// defaults fixing its model and `thinking`.
fn agent_wf(home: &Path, thinking: &str) -> PathBuf {
    let wf = common::write_workflow(
        home,
        "agent",
        format!(
            "defaults:\n  model: anthropic/claude-haiku-4-5\n  thinking: {thinking}\nresult: work\nsteps:\n  - id: work\n    uses: work\n"
        )
        .as_str(),
    );
    write_node(&wf, "work", "---\ntype: agent\ninputs: {}\n---\nWork.\n");
    wf
}

/// `keel run agent` with `thinking` in the defaults: (stderr, stdout).
fn run_agent_wf_with_thinking(thinking: &str) -> (String, String) {
    let tmp = TempDir::new();
    let (home, launch) = home_and_launch(&tmp);
    agent_wf(&home, thinking);
    std::fs::create_dir_all(tmp.as_ref().join("a")).unwrap();
    let pi = agent_pi(&tmp.as_ref().join("a"), "0");
    run_text(&home, &launch, &pi, "agent", 0)
}

/// A fake pi that submits nothing on its first agent call (the run ends
/// without calling keel_submit), then submits `done` on every later one:
/// `common::fake_pi(dir, true)` behind a `--version` guard.
fn failing_first_pi(dir: &Path) -> PathBuf {
    // The fake lives in its own folder: it would otherwise write itself
    // over the wrapper.
    let fake = common::fake_pi(&dir.join("fake"), true);
    std::fs::create_dir_all(dir).unwrap();
    let wrapper = dir.join("pi");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 1.7.0; exit 0;; esac\nexec \"{}\" \"$@\"\n",
            fake.display()
        ),
    )
    .unwrap();
    make_executable(&wrapper);
    wrapper
}

/// `keel run agent` with a pi that ends its first attempt without
/// submitting: (stderr, stdout).
fn run_agent_wf_failing_first() -> (String, String) {
    let tmp = TempDir::new();
    let (home, launch) = home_and_launch(&tmp);
    agent_wf(&home, "off");
    let pi = failing_first_pi(&tmp.as_ref().join("bin"));
    run_text(&home, &launch, &pi, "agent", 0)
}

/// `$KEEL_HOME/workflows/shape`, scripts only: `zz-start`, then `each` (a
/// foreach over three items of `item`), then `again` (a loop whose `check`
/// exits `again` once, then `done`, and whose `extra` runs only on an
/// `again`), then `write`, which writes `report.md` into the artifacts.
fn shape_wf(home: &Path) -> PathBuf {
    let wf = common::write_workflow(
        home,
        "shape",
        "steps:\n\
         \x20 - id: zz-start\n    uses: ok\n\
         \x20 - id: each\n    needs: [zz-start]\n    foreach:\n      items: \"[1, 2, 3]\"\n      steps:\n        - id: item\n          uses: ok\n\
         \x20 - id: again\n    needs: [each]\n    loop:\n      max_iterations: 2\n      until: steps.check.exit == 'done'\n      steps:\n\
         \x20       - id: check\n          uses: flip\n\
         \x20       - id: extra\n          uses: ok\n          needs: [check]\n          when: steps.check.exit == 'again'\n\
         \x20 - id: write\n    uses: write\n    needs: [again]\n    with: { out: \"{{ run.artifacts }}/report.md\" }\n",
    );
    write_script_node(&wf, "ok", "true", "");
    write_script_node(
        &wf,
        "flip",
        "if [ -f flag ]; then exit 0; fi\ntouch flag\nexit 1",
        "exit_codes: { 0: done, 1: again }\n",
    );
    write_script_node(
        &wf,
        "write",
        "echo hi > \"$KEEL_INPUT_OUT\"",
        "inputs:\n  out: { type: string }\n",
    );
    wf
}

/// `keel run shape`: (stderr, stdout).
fn run_shape() -> (String, String) {
    let tmp = TempDir::new();
    let (home, launch) = home_and_launch(&tmp);
    shape_wf(&home);
    let pi = version_only_pi(&tmp.as_ref().join("bin"));
    run_text(&home, &launch, &pi, "shape", 0)
}

/// `keel run broken`, whose single script step `boom` runs `script` and so
/// fails: (stderr, stdout). The run parks on a human (exit 2).
fn run_failing_script(script: &str) -> (String, String) {
    let tmp = TempDir::new();
    let (home, launch) = home_and_launch(&tmp);
    let wf = common::write_workflow(&home, "broken", "steps:\n  - id: boom\n    uses: boom\n");
    write_script_node(&wf, "boom", script, "");
    let pi = version_only_pi(&tmp.as_ref().join("bin"));
    run_text(&home, &launch, &pi, "broken", 2)
}

/// A fake pi that answers `--version`, asks `Which db?` (with `options`)
/// on its first agent call and submits `done` on every other: the run
/// parks (its stdin is not a TTY).
fn asking_pi(dir: &Path, options: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("pi");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 1.7.0; exit 0;; esac\n\
             printf '%s' '{{\"question\":\"Which db?\"{options}}}' > \"$KEEL_QUESTION\"\n"
        ),
    )
    .unwrap();
    make_executable(&path);
    path
}

/// `keel run asking`, whose asking agent step `work` (ask: true) is
/// driven by an [`asking_pi`] with `options`: (stderr, stdout). The run
/// parks on the question (exit 2).
fn run_asking(options: &str) -> (String, String) {
    let tmp = TempDir::new();
    let (home, launch) = home_and_launch(&tmp);
    let wf = common::write_workflow(
        &home,
        "asking",
        "defaults:\n  model: anthropic/claude-haiku-4-5\nsteps:\n  - id: work\n    uses: work\n",
    );
    write_node(
        &wf,
        "work",
        "---\ntype: agent\ninputs: {}\nask: true\n---\nPick.\n",
    );
    let pi = asking_pi(&tmp.as_ref().join("bin"), options);
    run_text(&home, &launch, &pi, "asking", 2)
}

#[test]
fn every_progress_line_starts_with_the_time_since_the_command_started() {
    // A workflow whose single script step sleeps past the 2 s filter, so
    // it prints both its lines clocked ` 0:0x  `; the summary block's
    // status line also carries a glyph, so only the clocked lines (those
    // with a clock column) are checked.
    let tmp = TempDir::new();
    let (home, launch) = home_and_launch(&tmp);
    let wf = common::write_workflow(&home, "one", "steps:\n  - id: zz-start\n    uses: ok\n");
    write_script_node(&wf, "ok", "sleep 3", "");
    let pi = version_only_pi(&tmp.as_ref().join("bin"));
    let (stderr, _) = run_text(&home, &launch, &pi, "one", 0);
    let clocked: Vec<&str> = stderr
        .lines()
        .filter(|l| l.contains('▸') || l.contains('✓'))
        .filter(|l| {
            let trimmed = l.trim_start_matches(' ');
            trimmed.split_once("  ").is_some_and(|(clock, _)| {
                (1..=2).contains(&clock.matches(':').count())
                    && clock.chars().all(|c| c.is_ascii_digit() || c == ':')
            })
        })
        .collect();
    assert!(!clocked.is_empty(), "{stderr}");
    for line in clocked {
        assert!(line.starts_with(" 0:0"), "{line}");
        assert_eq!(&line[5..7], "  ", "{line}");
    }
}

#[test]
fn an_agent_steps_end_line_carries_neither_model_nor_thinking() {
    // The model and thinking no longer ride the progress lines (the
    // header, Task 3, lists them): an agent step that runs past 2 s ends
    // with a line that carries neither.
    let (stderr, _) = run_agent_wf_with_thinking("high");
    let lines = unclocked(&stderr);
    let line = lines
        .iter()
        .find(|l| l.starts_with("✓ work"))
        .expect(&stderr);
    assert!(
        !line.contains("claude-haiku") && !line.contains("(high)"),
        "{stderr}"
    );
}

#[test]
fn a_retry_shows_its_attempt_and_reason() {
    // a fake pi that submits nothing on its first call, then submits done
    let (stderr, _) = run_agent_wf_failing_first();
    assert!(
        unclocked(&stderr)
            .contains(&"↺ work  retry 2 — the run ended without calling keel_submit".to_string()),
        "{stderr}"
    );
}

#[test]
fn a_loop_and_a_foreach_say_when_they_start_and_end() {
    let (stderr, _) = run_shape(); // tests/summary.rs's shape_wf
    let lines = unclocked(&stderr);
    assert!(lines.contains(&"⇉ each · 3 items".to_string()), "{stderr}");
    // Instant bodies (<2 s): only the blocks' own end lines print. The
    // end lines carry their duration; the start lines do not.
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("⇉ each · 3 items · ") && *l != "⇉ each · 3 items"),
        "{stderr}"
    );
    assert!(lines.contains(&"⟳ again".to_string()), "{stderr}");
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("⟳ again · ") && *l != "⟳ again"),
        "{stderr}"
    );
}

#[test]
fn a_failed_step_shows_its_error_under_it_without_credentials() {
    // script step `boom`: `echo 'token=abcdefgh123 broke' >&2; exit 1`
    let (stderr, _) = run_failing_script("echo 'token=abcdefgh123 broke' >&2; exit 1");
    let lines = unclocked(&stderr);
    let at = lines
        .iter()
        .position(|l| l.starts_with("✗ boom · failed"))
        .expect(&stderr);
    let under: Vec<&String> = lines[at + 1..]
        .iter()
        .take_while(|l| l.starts_with("         "))
        .collect();
    assert!(
        under.contains(&&"         token=<REDACTED> broke".to_string()),
        "{stderr}"
    );
    assert!(!stderr.contains("abcdefgh123"), "{stderr}");
}

#[test]
fn a_question_shows_in_the_progress_with_its_options() {
    // tests/answer.rs's asking_pi with options ["pg","sqlite"], stdin not a TTY: the run parks
    let (stderr, _) = run_asking(",\"options\":[\"pg\",\"sqlite\"]");
    let lines = unclocked(&stderr);
    let at = lines
        .iter()
        .position(|l| l == "? work asks: Which db?")
        .expect(&stderr);
    assert_eq!(lines[at + 1], "         1) pg");
    assert_eq!(lines[at + 2], "         2) sqlite");
}
/// A fake pi that answers `--version` and, as an agent, starts two tools
/// (bash, read) before submitting `done`.
fn tools_pi(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("pi");
    std::fs::write(
        &path,
        concat!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 1.7.0; exit 0;; esac\n",
            "echo '{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg rc\"}}'\n",
            "echo '{\"type\":\"tool_execution_start\",\"toolName\":\"read\",\"args\":{\"path\":\"a.rs\"}}'\n",
            "sleep 3\n",
            "echo '{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"usage\":{\"totalTokens\":1500,\"cost\":{\"total\":0}}}}'\n",
            "printf '%s' '{\"exit\":\"done\",\"output\":{}}' > \"$KEEL_RESULT\"\n"
        ),
    )
    .unwrap();
    make_executable(&path);
    path
}

/// `keel run agent` with a pi that starts two tools: (stderr, stdout).
/// `verbose` decides the `--verbose` flag — the tools tally prints only
/// with it (spec, decision 3).
fn run_agent_with_tools(verbose: bool) -> (String, String) {
    let tmp = TempDir::new();
    let (home, launch) = home_and_launch(&tmp);
    agent_wf(&home, "off");
    let pi = tools_pi(&tmp.as_ref().join("bin"));
    let mut args = vec!["run", "agent"];
    if verbose {
        args.push("--verbose");
    }
    args.push("--pi-bin");
    args.push(pi.to_str().unwrap());
    let out = keel(&home, &launch, &args);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    (stderr, stdout)
}

#[test]
fn verbose_is_accepted_by_every_command_that_advances_a_run() {
    for cmd in ["run", "resume", "approve", "reject", "answer"] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
            .args([cmd, "--help"])
            .output()
            .unwrap();
        let help = String::from_utf8_lossy(&out.stdout);
        assert!(help.contains("--verbose"), "{cmd}: {help}");
    }
}

#[test]
fn an_agent_step_ends_with_the_tools_it_used() {
    // agent_pi variant that also echoes two tool_execution_start lines (bash, read)
    let (stderr, _) = run_agent_with_tools(true);
    let lines = unclocked(&stderr);
    let done = lines
        .iter()
        .find(|l| l.starts_with("✓ work"))
        .cloned()
        .expect(&stderr);
    assert!(done.ends_with(" · 2 tools: bash×1 read×1"), "{done}");
    assert!(
        lines.contains(&"  · work bash: rg rc".to_string()),
        "{stderr}"
    );
    assert!(
        lines.contains(&"  · work read: a.rs".to_string()),
        "{stderr}"
    );
    // Without --verbose the tally is gone: the line ends at the tokens.
    let (plain, _) = run_agent_with_tools(false);
    let lines = unclocked(&plain);
    let done = lines
        .iter()
        .find(|l| l.starts_with("✓ work"))
        .cloned()
        .expect(&plain);
    assert!(done.ends_with(" · 1.5k tok"), "{done}");
    assert!(!done.contains("tools"), "{done}");
}
/// A fake pi that answers `--version`; as the `work` agent's first pass it
/// starts a bash tool (`OLD`) and asks `Which db?`, as its second pass a
/// read tool and then submits `done`; as the `slow` agent it sleeps two
/// seconds (holding the writers mutex) before submitting `done`.
fn relaunch_pi(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("pi");
    std::fs::write(
        &path,
        concat!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 1.7.0; exit 0;; esac\n",
            "d=$(dirname \"$KEEL_SPEC\")\n",
            "case \"$d\" in */slow) sleep 2; printf '%s' '{\"exit\":\"done\",\"output\":{}}' > \"$KEEL_RESULT\"; exit 0;; esac\n",
            "n=$(($(cat \"$d/calls\" 2>/dev/null || echo 0) + 1)); echo \"$n\" > \"$d/calls\"\n",
            "case \"$n\" in\n",
            "  1) echo '{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"OLD\"}}'\n",
            "     printf '%s' '{\"question\":\"Which db?\"}' > \"$KEEL_QUESTION\";;\n",
            "  *) echo '{\"type\":\"tool_execution_start\",\"toolName\":\"read\",\"args\":{\"path\":\"b.rs\"}}'\n",
            "     sleep 1.2\n",
            "     printf '%s' '{\"exit\":\"done\",\"output\":{}}' > \"$KEEL_RESULT\";;\n",
            "esac\n",
        ),
    )
    .unwrap();
    make_executable(&path);
    path
}

/// The run id after `keel runs-show ` on the summary's `details` line.
fn run_id_of(stderr: &str) -> String {
    stderr
        .lines()
        .find(|l| l.contains("keel runs-show "))
        .and_then(|l| l.split("keel runs-show ").nth(1))
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_default()
        .to_string()
}

/// `keel run agent --verbose`: the end line carries the tools tally.
#[test]
fn a_relaunch_by_keel_answer_does_not_replay_the_earlier_passs_tools() {
    // `keel run` parks on the asking writer `work`, whose first pass left
    // `OLD` in attempt-1.jsonl. `keel answer` relaunches work in a NEW
    // process, and its StepStarted lands while the writer `slow` (pending
    // across the park: `work`'s question held the writer gate) holds the
    // writers mutex — pi rewrites attempt-1.jsonl only once work's turn
    // comes, seconds later. The earlier pass must neither print nor
    // count; only the new pass's read may.
    let tmp = TempDir::new();
    let (home, launch) = home_and_launch(&tmp);
    let wf = common::write_workflow(
        &home,
        "relaunch",
        "limits: { concurrency: 2 }\ndefaults:\n  model: anthropic/claude-haiku-4-5\nresult: work\nsteps:\n  - id: slow\n    uses: slow\n    needs: [x]\n  - id: work\n    uses: work\n  - id: x\n    uses: x\n",
    );
    write_node(
        &wf,
        "slow",
        "---\ntype: agent\ninputs: {}\ntools: [write]\n---\nSlow.\n",
    );
    write_node(
        &wf,
        "work",
        "---\ntype: agent\ninputs: {}\ntools: [write, read]\nask: true\n---\nWork.\n",
    );
    write_script_node(&wf, "x", "sleep 3", "");
    let pi = relaunch_pi(&tmp.as_ref().join("bin"));
    let first = keel(
        &home,
        &launch,
        &["run", "relaunch", "--pi-bin", pi.to_str().unwrap()],
    );
    let stderr = String::from_utf8_lossy(&first.stderr).into_owned();
    assert_eq!(first.status.code(), Some(2), "stderr: {stderr}");
    let run_id = run_id_of(&stderr);
    assert!(!run_id.is_empty(), "{stderr}");

    let out = keel(
        &home,
        &launch,
        &[
            "answer",
            &run_id,
            "-m",
            "pg",
            "--verbose",
            "--pi-bin",
            pi.to_str().unwrap(),
        ],
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {}\nstderr: {stderr}",
        String::from_utf8_lossy(&out.stdout)
    );
    let lines = unclocked(&stderr);
    // A pipe sees a step when it ends, fails or asks — no `▸` line; the
    // answered relaunch keeps its end line however brief.
    assert!(lines.iter().any(|l| l.starts_with("✓ work")), "{stderr}");
    assert!(
        lines.iter().any(|l| l.starts_with("  · work read:")),
        "{stderr}"
    );
    assert!(!stderr.contains("OLD"), "{stderr}");
    let done = lines
        .iter()
        .find(|l| l.starts_with("✓ work"))
        .cloned()
        .expect(&stderr);
    assert!(done.ends_with(" · 1 tool: read×1"), "{done}");
}

// — The step tree: loops, foreach, called workflows and instant steps
// (spec 2026-12-18-progress-ux, "Árbol de progreso"), tested against the
// renderer itself with synthetic durations: no binary, no sleeps. The
// events are appended to the store before the feed (the renderer reads
// them back to resolve a step's container), and the feed returns the
// lines the pipe would print, clock included.

use keel::commands::progress::Progress;
use keel::run_store::Event;

/// A run store whose frozen workflow `followup{gaps}` (a loop whose body
/// runs `gaps` over two iterations), `fix` (a plain step), and
/// `again{more{code}}` (a loop whose body holds a foreach) is all the
/// parent resolution the tree needs.
fn fixture_tree() -> (TempDir, RunStore) {
    let tmp = TempDir::new();
    let root = tmp.as_ref().join("history").join("r");
    let wf = root.join("workflow");
    std::fs::create_dir_all(wf.join("nodes")).unwrap();
    std::fs::write(
        wf.join("workflow.yaml"),
        "steps:\n\
         \x20 - id: followup\n    loop:\n      max_iterations: 2\n      until: steps.gaps.exit == 'done'\n      steps:\n        - id: gaps\n          uses: gaps\n\
         \x20 - id: fix\n    needs: [followup]\n    uses: fix\n\
         \x20 - id: again\n    needs: [fix]\n    loop:\n      max_iterations: 1\n      until: steps.check.exit == 'done'\n      steps:\n\
         \x20       - id: check\n          uses: check\n\
         \x20       - id: more\n          needs: [check]\n          foreach:\n            items: \"[1, 2, 3, 4, 5]\"\n            steps:\n              - id: code\n                uses: code\n",
    )
    .unwrap();
    let store = RunStore { root };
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

/// A `Progress` for the log renderer, its clock unset: the first event it
/// sees fixes t0.
fn progress() -> Progress {
    Progress::new(false)
}

fn started_block(step: &str, iter: u32, items: Option<u32>) -> Event {
    let kind = match items {
        Some(_) => "foreach",
        None => "loop",
    };
    Event::BlockStarted {
        step: step.into(),
        iteration: iter,
        kind: kind.into(),
        items,
    }
}

fn started_step(step: &str, iter: u32) -> Event {
    Event::StepStarted {
        step: step.into(),
        iteration: iter,
        attempt: 1,
        session: None,
        model: None,
        thinking: None,
    }
}

fn finished(step: &str, iter: u32, exit: &str) -> Event {
    Event::StepFinished {
        step: step.into(),
        iteration: iter,
        exit: exit.into(),
        cost_usd: 0.0,
        usage: serde_json::Value::Null,
    }
}

/// Feed `evs` — `(store, event, seconds since t0)` — appending each event
/// to its own run's store (the renderer reads the log back for a step's
/// container and its run's callers) and then to the renderer: the lines
/// the pipe prints, in order.
fn feed(p: &mut Progress, evs: &[(&RunStore, Event, u64)]) -> Vec<String> {
    let t0 = Instant::now();
    evs.iter()
        .map(|(store, ev, at)| {
            store.append(ev).unwrap();
            (store, ev, t0 + Duration::from_secs(*at))
        })
        .flat_map(|(store, ev, at)| p.lines(store, ev, at))
        .collect()
}

#[test]
fn a_loops_body_indents_under_it_and_the_finish_line_carries_the_loops_duration() {
    let (tmp, store) = fixture_tree();
    let mut p = progress();
    let lines = feed(
        &mut p,
        &[
            (&store, started_block("followup", 0, None), 0),
            (&store, started_step("gaps", 1), 0),
            (&store, finished("gaps", 1, "done"), 1),
            // The second iteration: 2 s long, so it prints.
            (&store, started_step("gaps", 2), 60),
            (&store, finished("gaps", 2, "done"), 62),
            (&store, finished("followup", 0, "done"), 120),
        ],
    );
    assert_eq!(
        lines,
        vec![
            " 0:00  ⟳ followup".to_string(),
            " 1:02  │ ✓ gaps #2 · 2s".to_string(),
            " 2:00  ⟳ followup · 2m00s".to_string(),
        ],
        "a <2 s done prints nothing; the body indents one level; the loop's end carries its whole duration"
    );
    drop(tmp);
}

#[test]
fn an_instant_step_prints_no_line_but_a_failure_instant_does() {
    let (tmp, store) = fixture_tree();
    let mut p = progress();
    let lines = feed(
        &mut p,
        &[
            (&store, started_block("followup", 0, None), 0),
            (&store, started_step("gaps", 1), 0),
            (&store, finished("gaps", 1, "failed"), 0),
            (&store, finished("followup", 0, "done"), 0),
        ],
    );
    assert_eq!(
        lines,
        vec![
            " 0:00  ⟳ followup".to_string(),
            " 0:00  │ ✗ gaps #1 · failed · 0s".to_string(),
            " 0:00  ⟳ followup · 0s".to_string(),
        ],
        "an instant done prints nothing; an instant failure prints its ✗"
    );
    // A failed step shows its error under its line, indented with it.
    std::fs::create_dir_all(store.steps_dir("gaps", 1)).unwrap();
    std::fs::write(
        store.steps_dir("gaps", 1).join("output.json"),
        "{\"error\": \"no gaps left\"}",
    )
    .unwrap();
    let mut p = progress();
    let lines = feed(
        &mut p,
        &[
            (&store, started_block("followup", 0, None), 0),
            (&store, started_step("gaps", 1), 0),
            (&store, finished("gaps", 1, "failed"), 0),
            (&store, finished("followup", 0, "done"), 0),
        ],
    );
    assert_eq!(
        lines[1..],
        vec![
            " 0:00  │ ✗ gaps #1 · failed · 0s · no gaps left".to_string(),
            "       │   no gaps left".to_string(),
            " 0:00  ⟳ followup · 0s".to_string(),
        ],
        "the error rides its step's end line and follows its indentation"
    );
    drop(tmp);
}

#[test]
fn a_foreach_prints_its_items_indented_one_more_level() {
    let (tmp, store) = fixture_tree();
    let mut p = progress();
    let lines = feed(
        &mut p,
        &[
            (&store, started_block("again", 0, None), 0),
            (&store, started_step("check", 1), 0),
            (&store, finished("check", 1, "done"), 3),
            (&store, started_block("more", 1, Some(5)), 4),
            (&store, started_step("code", 1), 4),
            (&store, started_step("code", 2), 4),
            (&store, finished("code", 1, "done"), 200),
            (&store, finished("code", 2, "done"), 200),
            (&store, finished("more", 1, "done"), 200),
            (&store, finished("again", 0, "done"), 200),
        ],
    );
    assert_eq!(
        lines,
        vec![
            " 0:00  ⟳ again".to_string(),
            " 0:03  │ ✓ check #1 · 3s".to_string(),
            " 0:04  │ ⇉ more #1 · 5 items".to_string(),
            " 3:20  │ │ ✓ code #1 · 3m16s".to_string(),
            " 3:20  │ │ ✓ code #2 · 3m16s".to_string(),
            " 3:20  │ ⇉ more #1 · 5 items · 3m16s".to_string(),
            " 3:20  ⟳ again · 3m20s".to_string(),
        ],
        "a foreach inside a loop indents a level more; its end repeats the item count and carries the foreach's duration; the loop's end carries its own"
    );
    drop(tmp);
}

#[test]
fn a_loop_that_ends_without_its_condition_says_exhausted_in_its_end_line() {
    // The loop's body exits `done` twice but `until` never holds: the
    // loop ends `exhausted`, and its end line says so.
    let (tmp, store) = fixture_tree();
    let mut p = progress();
    let lines = feed(
        &mut p,
        &[
            (&store, started_block("followup", 0, None), 0),
            (&store, started_step("gaps", 1), 0),
            (&store, finished("gaps", 1, "done"), 3),
            (&store, started_step("gaps", 2), 60),
            (&store, finished("gaps", 2, "done"), 63),
            (&store, finished("followup", 0, "exhausted"), 120),
        ],
    );
    assert_eq!(
        lines,
        vec![
            " 0:00  ⟳ followup".to_string(),
            " 0:03  │ ✓ gaps #1 · 3s".to_string(),
            " 1:03  │ ✓ gaps #2 · 3s".to_string(),
            " 2:00  ⟳ followup · exhausted · 2m00s".to_string(),
        ],
        "a block that ends without `done` names its exit in its end line"
    );
    drop(tmp);
}

#[test]
fn a_loop_that_fails_shows_its_error_under_a_failure_end_line() {
    // `until` fails to evaluate: the loop step fails with the error in
    // its own `output.json`, and its end line is a `✗` with the error
    // under it, like any failed step.
    let (tmp, store) = fixture_tree();
    std::fs::create_dir_all(store.steps_dir("followup", 0)).unwrap();
    std::fs::write(
        store.steps_dir("followup", 0).join("output.json"),
        "{\"error\": \"until: 'done' is not a boolean\"}",
    )
    .unwrap();
    let mut p = progress();
    let lines = feed(
        &mut p,
        &[
            (&store, started_block("followup", 0, None), 0),
            (&store, started_step("gaps", 1), 0),
            (&store, finished("gaps", 1, "done"), 3),
            (&store, finished("followup", 0, "failed"), 4),
        ],
    );
    assert_eq!(
        lines,
        vec![
            " 0:00  ⟳ followup".to_string(),
            " 0:03  │ ✓ gaps #1 · 3s".to_string(),
            " 0:04  ✗ followup · failed · 4s · until: 'done' is not a boolean".to_string(),
            "         until: 'done' is not a boolean".to_string(),
        ],
        "a failed block ends with ✗ and its error under it"
    );
    drop(tmp);
}

#[test]
fn a_foreach_that_fails_shows_the_failure_in_its_end_line() {
    // A foreach whose body failed ends `failed` (an item left an exit
    // nothing consumed): its end line says so.
    let (tmp, store) = fixture_tree();
    let mut p = progress();
    let lines = feed(
        &mut p,
        &[
            (&store, started_block("more", 1, Some(5)), 0),
            (&store, started_step("code", 1), 0),
            (&store, finished("code", 1, "failed"), 3),
            (&store, finished("more", 1, "failed"), 3),
        ],
    );
    assert_eq!(
        lines,
        vec![
            " 0:00  │ ⇉ more #1 · 5 items".to_string(),
            " 0:03  │ │ ✗ code #1 · failed · 3s".to_string(),
            " 0:03  │ ✗ more #1 · 5 items · failed · 3s".to_string(),
        ],
        "a failed foreach names its exit and keeps its item count"
    );
    drop(tmp);
}

#[test]
fn an_approved_gate_decided_by_another_process_prints_its_done_line() {
    // `keel approve` decides the gate in a new process — no StepStarted
    // of it was ever seen there — so unlike `keel reject` (which prints
    // its `✗` however brief, a failure always prints), the <2 s filter
    // used to swallow its `✓` entirely: a `done` for a step this process
    // never saw start prints its line, without a duration.
    let tmp = TempDir::new();
    let (home, launch) = home_and_launch(&tmp);
    let wf = common::write_workflow(
        &home,
        "gated",
        "steps:\n  - id: gate\n    uses: gate\n  - id: on_yes\n    uses: yes\n    needs: [gate]\n    when: steps.gate.exit == 'done'\n",
    );
    write_node(
        &wf,
        "gate",
        "---\ntype: approval\nexits: [done, rejected]\n---\nApprove?\n",
    );
    write_script_node(&wf, "yes", "true", "exit_codes: { 0: done }\n");
    let pi = version_only_pi(&tmp.as_ref().join("bin"));
    let (stderr, _) = run_text(&home, &launch, &pi, "gated", 2);
    let run_id = run_id_of(&stderr);

    let out = keel(&home, &launch, &["approve", &run_id]);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    let lines = unclocked(&stderr);
    // The decided gate prints its line — `✓ gate` exactly: a `done`, no
    // duration (none may be invented for a step that ran in another
    // process) — and the step the gate then let run prints its own.
    assert!(
        lines.contains(&"✓ gate".to_string()),
        "the approved gate prints its done line: {stderr}"
    );
    assert!(
        !lines.iter().any(|l| l.starts_with("✓ gate ·")),
        "no duration segment after the exit: {stderr}"
    );
    assert!(
        !lines.contains(&"✓ gate done".to_string()),
        "the exit `done` does not name itself: {stderr}"
    );
}

#[test]
fn resume_in_a_terminal_prints_the_start_line_of_the_steps_it_runs_again() {
    // The live mode is chosen by stderr being a terminal, whatever the
    // command (spec: "Sin TTY en stderr al arrancar: log compacto"): a
    // `keel resume` in a terminal draws the `▸` start line of the step
    // it runs again, like `keel run`. The helper runs under script(1)
    // (tests/exec_ask.rs's pattern): stderr is a real TTY, stdout and
    // the file stderr is redirected to are not.
    let tmp = TempDir::new();
    let (home, launch) = home_and_launch(&tmp);
    let wf = common::write_workflow(&home, "one", "steps:\n  - id: zz-start\n    uses: ok\n");
    write_script_node(&wf, "ok", "sleep 3", "");
    let pi = version_only_pi(&tmp.as_ref().join("bin"));
    let first = keel(
        &home,
        &launch,
        &["run", "one", "--pi-bin", pi.to_str().unwrap()],
    );
    let stderr = String::from_utf8_lossy(&first.stderr).into_owned();
    assert_eq!(first.status.code(), Some(0), "{stderr}");
    let run_id = run_id_of(&stderr);

    // script(1) gives the command a real pty and writes the session —
    // stderr's lines included — to the typescript; stdout goes to
    // /dev/null so only stderr rides the pty.
    let session = tmp.as_ref().join("resume-session");
    let inner = format!(
        "exec 1>/dev/null; exec \"$KEEL\" resume {} --from zz-start --pi-bin \"$PI\"",
        run_id
    );
    let status = common::script(&session, &inner)
        .env("KEEL", env!("CARGO_BIN_EXE_keel"))
        .env("KEEL_HOME", &home)
        .env("PI", pi)
        .current_dir(&launch)
        .status()
        .expect("run script");
    assert_eq!(status.code(), Some(0), "the resume must succeed");
    let stderr = String::from_utf8_lossy(&std::fs::read(&session).unwrap_or_default()).into_owned();
    assert!(
        stderr.contains("▸ zz-start"),
        "a terminal resume prints the start line of the step it runs again: {stderr}"
    );
}

#[test]
fn a_rejected_approval_decided_by_another_process_prints_no_duration() {
    // `keel reject` records the decision in a new process: no
    // `StepStarted` of the gate was ever seen there, so its line has
    // no duration segment.
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = common::write_workflow(
        &home,
        "gated",
        "steps:\n  - id: gate\n    uses: gate\n  - id: on_no\n    uses: no\n    needs: [gate]\n    when: steps.gate.exit == 'rejected'\n",
    );
    write_node(
        &wf,
        "gate",
        "---\ntype: approval\nexits: [done, rejected]\n---\nApprove?\n",
    );
    write_script_node(&wf, "no", "true", "exit_codes: { 0: done }\n");
    let pi = version_only_pi(&tmp.as_ref().join("bin"));
    let (stderr, _) = run_text(&home, &launch, &pi, "gated", 2);
    let run_id = run_id_of(&stderr);

    let out = keel(&home, &launch, &["reject", &run_id]);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    let decided = stderr
        .lines()
        .find(|l| l.ends_with("✗ gate · rejected"))
        .expect(&stderr);
    assert!(
        decided.contains("✗ gate · rejected"),
        "the decided step's line carries no duration: {stderr}"
    );
    assert!(
        !stderr.contains("✗ gate · rejected ·"),
        "no duration segment after the exit: {stderr}"
    );
}

#[test]
fn a_step_of_a_called_workflow_indents_under_its_call() {
    let (tmp, store) = fixture_tree();
    // A child run `inner` whose `work` step the parent's `fix` called:
    // `inner › work` indents under the step that called it.
    let child = store.sibling("inner");
    std::fs::create_dir_all(child.root.join("workflow").join("nodes")).unwrap();
    std::fs::write(
        child.root.join("workflow").join("workflow.yaml"),
        "steps:\n  - id: work\n    uses: work\n",
    )
    .unwrap();
    let child_started = Event::RunStarted {
        id: "inner".into(),
        workflow: "inner".into(),
        launch_dir: tmp.as_ref().display().to_string(),
        started_at: chrono::Utc::now(),
    };
    let child_of = Event::ChildOf {
        run: "r".into(),
        step: "fix".into(),
        iteration: 0,
    };
    let mut p = progress();
    let lines = feed(
        &mut p,
        &[
            (&store, started_step("fix", 0), 0),
            (
                &store,
                Event::StepChild {
                    step: "fix".into(),
                    iteration: 0,
                    run: "inner".into(),
                },
                1,
            ),
            (&child, child_started, 1),
            (&child, child_of, 1),
            (&child, started_step("work", 0), 1),
            (&child, finished("work", 0, "done"), 5),
            (&store, finished("fix", 0, "done"), 6),
        ],
    );
    assert_eq!(
        lines,
        vec![
            " 0:05  │ ✓ inner › work · 4s".to_string(),
            " 0:06  ✓ fix · 6s".to_string(),
        ],
        "the called run's steps indent under the step that called them, with their workflow's prefix"
    );
    drop(tmp);
}

// — Pipe mode: no heartbeats, and the tools tally stays behind
// --verbose (spec 2026-12-18-progress-ux, decisions 3 and 5): the ticker
// keeps reading the feeds — the live renderer (Task 4) draws from them —
// but a pipe sees only events.

#[test]
fn in_pipe_mode_the_heartbeat_is_gone() {
    let (tmp, store) = fixture_tree();
    let mut p = progress();
    // A step still running 120 s after it started, its attempt file
    // growing: nothing a pipe may print, at any tick.
    let t0 = Instant::now();
    let started = Event::StepStarted {
        step: "fix".into(),
        iteration: 0,
        attempt: 1,
        session: None,
        model: Some("x/mod".into()),
        thinking: None,
    };
    store.append(&started).unwrap();
    p.lines(&store, &started, t0);
    std::fs::create_dir_all(store.steps_dir("fix", 0)).unwrap();
    std::fs::write(
        store.steps_dir("fix", 0).join("attempt-1.jsonl"),
        "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg rc\"}}\n",
    )
    .unwrap();
    for secs in [29, 30, 60, 90, 120] {
        assert!(
            p.tick(t0 + Duration::from_secs(secs)).is_empty(),
            "a pipe prints no heartbeat at {secs}s"
        );
    }
    drop(tmp);
}

#[test]
fn a_finish_line_without_verbose_ends_at_the_tokens() {
    let (tmp, store) = fixture_tree();
    // A step that runs 124 s and spends 646.9k tokens: without
    // --verbose its end line ends at the tokens; with it, the tools
    // tally follows. The same events both times, only the flag differs.
    std::fs::create_dir_all(store.steps_dir("fix", 0)).unwrap();
    let attempt = concat!(
        "{\"type\":\"tool_execution_start\",\"toolName\":\"bash\",\"args\":{\"command\":\"rg rc\"}}\n",
        "{\"type\":\"tool_execution_start\",\"toolName\":\"grep\",\"args\":{\"pattern\":\"rc\"}}\n",
    );
    for verbose in [false, true] {
        let mut p = Progress::new(verbose);
        let t0 = Instant::now();
        let started = Event::StepStarted {
            step: "fix".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: Some("x/mod".into()),
            thinking: None,
        };
        store.append(&started).unwrap();
        p.lines(&store, &started, t0);
        // pi writes the attempt file only once it runs, after the start.
        std::fs::write(store.steps_dir("fix", 0).join("attempt-1.jsonl"), attempt).unwrap();
        let done = p.lines(
            &store,
            &Event::StepFinished {
                step: "fix".into(),
                iteration: 0,
                exit: "done".into(),
                cost_usd: 0.0,
                usage: serde_json::json!({"totalTokens": 646900}),
            },
            t0 + Duration::from_secs(124),
        );
        // In verbose the finish call prints the tools the ticker never
        // saw (the per-tool lines), then the end line.
        let end = done
            .iter()
            .find(|l| l.contains("✓ fix"))
            .cloned()
            .unwrap_or_else(|| panic!("{done:?}"));
        assert_eq!(
            end,
            if verbose {
                " 2:04  ✓ fix · 2m04s · 646.9k tok · 2 tools: bash×1 grep×1".to_string()
            } else {
                " 2:04  ✓ fix · 2m04s · 646.9k tok".to_string()
            },
            "the tools tally prints only with --verbose"
        );
    }
    drop(tmp);
}
