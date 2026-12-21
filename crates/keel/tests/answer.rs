//! `keel answer <run> [<step>] (-m <text> | --option <n>)`: answering a
//! parked question records the `StepAnswered`, relaunches the step in its
//! session and continues the run to the end.

mod common;

use common::{TempDir, make_executable, session_of, write_node, write_script_node};
use keel::commands::Format;
use keel::commands::answer::cmd_answer;
use keel::commands::run::run_workflow;
use keel::commands::summary::run_summary;
use keel::loader::load_workflow_dir;
use keel::run_store::{Event, RunStatus, RunStore};
use std::path::{Path, PathBuf};

/// A fake pi that answers `--version` (the binary's `keel run` checks
/// it), asks `Which db?` (with `options`) on the agent calls whose
/// 1-based number matches the shell `case` pattern `asks_on` (`1`,
/// `1|2`), and submits `done` on every other. Each invocation is logged
/// as ONE line: the relaunch prompt spans several lines (spec,
/// "Relanzamiento"), so newlines collapse to spaces to keep one line per
/// invocation.
fn asking_pi(dir: &Path, options: &str, asks_on: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("pi");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 1.7.0; exit 0;; esac\nprintf '%s\\n' \"$(echo \"$*\" | tr '\\n' ' ')\" >> \"{log}\"\nn=$(($(cat \"{count}\" 2>/dev/null || echo 0) + 1)); echo \"$n\" > \"{count}\"\ncase \"$n\" in {asks_on}) printf '%s' '{{\"question\":\"Which db?\"{options}}}' > \"$KEEL_QUESTION\"; exit 0;; esac\nprintf '%s' '{{\"exit\":\"done\",\"output\":{{}}}}' > \"$KEEL_RESULT\"\n",
            log = dir.join("pi.log").display(),
            count = dir.join("calls").display(),
        ),
    )
    .unwrap();
    make_executable(&path);
    path
}

/// The asking agent node every test workflow uses.
const ASKING_NODE: &str = "---\ntype: agent\ninputs: {}\nask: true\n---\nPick a database.\n";

/// A workflow `wf` in `$KEEL_HOME/workflows`, so the binary finds it,
/// driven by the binary from a `launch` directory with [`asking_pi`].
struct Cli {
    _tmp: TempDir,
    home: PathBuf,
    launch: PathBuf,
    pi: PathBuf,
    log: PathBuf,
}

impl Cli {
    /// `steps_yaml` under `steps:`; `ASKING_NODE` as node `work`, plus
    /// whatever `nodes` writes into the workflow folder.
    fn new(steps_yaml: &str, asks_on: &str, nodes: impl FnOnce(&Path)) -> Self {
        let tmp = TempDir::new();
        let home = tmp.as_ref().join("home");
        let wf = home.join("workflows").join("wf");
        std::fs::create_dir_all(&wf).unwrap();
        std::fs::write(
            wf.join("workflow.yaml"),
            format!("defaults:\n  model: anthropic/claude-haiku-4-5\n{steps_yaml}"),
        )
        .unwrap();
        write_node(&wf, "work", ASKING_NODE);
        nodes(&wf);
        let launch = tmp.as_ref().join("launch");
        std::fs::create_dir_all(&launch).unwrap();
        let pi = asking_pi(&tmp.as_ref().join("bin"), "", asks_on);
        let log = tmp.as_ref().join("bin/pi.log");
        Self {
            _tmp: tmp,
            home,
            launch,
            pi,
            log,
        }
    }

    /// `keel <args> --pi-bin <pi>` as the binary; stdin is not a TTY, so
    /// questions and approvals park instead of prompting.
    fn keel(&self, args: &[&str]) -> std::process::Output {
        std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .arg("--pi-bin")
            .arg(&self.pi)
            .env("KEEL_HOME", &self.home)
            .current_dir(&self.launch)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    }

    /// `keel run wf` as the binary: (its stderr, the run id).
    fn run(&self) -> (String, String) {
        let out = self.keel(&["run", "wf"]);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
        let run_id = run_id_of(&stderr);
        (stderr, run_id)
    }

    fn store(&self, run_id: &str) -> RunStore {
        RunStore::open(&self.home, run_id).unwrap()
    }
}

/// The iterations of `step`'s `StepStarted` events, in order.
fn started_iterations(store: &RunStore, step: &str) -> Vec<u32> {
    store
        .events()
        .unwrap()
        .iter()
        .filter_map(|ev| match ev {
            Event::StepStarted {
                step: s, iteration, ..
            } if s == step => Some(*iteration),
            _ => None,
        })
        .collect()
}

struct Asked {
    _tmp: TempDir,
    home: PathBuf,
    run_id: String,
    pi: PathBuf,
    log: PathBuf,
}

fn asked(options: &str) -> Asked {
    let tmp = TempDir::new();
    let wf = tmp.as_ref().join("wf");
    std::fs::create_dir_all(&wf).unwrap();
    std::fs::write(
        wf.join("workflow.yaml"),
        "defaults:\n  model: anthropic/claude-haiku-4-5\nsteps:\n  - id: work\n    uses: work\n",
    )
    .unwrap();
    write_node(&wf, "work", ASKING_NODE);
    let pi = asking_pi(&tmp.as_ref().join("bin"), options, "1");
    let home = tmp.as_ref().join("home");
    let lw = load_workflow_dir(&wf, None).unwrap();
    let first = run_workflow(&lw, &wf, &home, vec![], Some(&pi), Format::Text).unwrap();
    assert_eq!(first.status, RunStatus::WaitingInput);
    let log = tmp.as_ref().join("bin/pi.log");
    Asked {
        _tmp: tmp,
        home,
        run_id: first.run_id,
        pi,
        log,
    }
}

#[test]
fn an_answer_continues_the_step_in_its_session() {
    let a = asked("");
    let code = cmd_answer(
        &a.home,
        &a.run_id,
        None,
        Some("use pg".into()),
        None,
        Some(&a.pi),
        Format::Text,
    )
    .unwrap();
    assert_eq!(code, 0);
    let log = std::fs::read_to_string(&a.log).unwrap();
    let calls: Vec<&str> = log.lines().collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(session_of(calls[1]), session_of(calls[0]));
    assert!(
        calls[1].contains("The person answered your question:"),
        "{}",
        calls[1]
    );
    assert!(calls[1].contains("use pg"), "{}", calls[1]);
    let state = RunStore::open(&a.home, &a.run_id)
        .unwrap()
        .read_state()
        .unwrap();
    assert_eq!(state["status"], serde_json::json!("succeeded"));
}

#[test]
fn option_picks_the_offered_answer() {
    let a = asked(",\"options\":[\"pg\",\"sqlite\"]");
    cmd_answer(
        &a.home,
        &a.run_id,
        Some("work".into()),
        None,
        Some(2),
        Some(&a.pi),
        Format::Text,
    )
    .unwrap();
    let log = std::fs::read_to_string(&a.log).unwrap();
    assert!(log.lines().nth(1).unwrap().contains("sqlite"));
}

/// The number of events `a`'s run holds.
fn event_count(a: &Asked) -> usize {
    RunStore::open(&a.home, &a.run_id)
        .unwrap()
        .events()
        .unwrap()
        .len()
}

#[test]
fn an_option_out_of_range_is_refused_and_nothing_is_written() {
    let a = asked(",\"options\":[\"pg\",\"sqlite\"]");
    let before = event_count(&a);
    let err = cmd_answer(
        &a.home,
        &a.run_id,
        None,
        None,
        Some(3),
        Some(&a.pi),
        Format::Text,
    )
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "option 3 is out of range: step 'work' offers 2 options"
    );
    let state = RunStore::open(&a.home, &a.run_id)
        .unwrap()
        .read_state()
        .unwrap();
    assert_eq!(state["status"], serde_json::json!("waiting_input"));
    assert_eq!(event_count(&a), before);
}

#[test]
fn option_zero_is_out_of_range() {
    let a = asked(",\"options\":[\"pg\",\"sqlite\"]");
    let err = cmd_answer(
        &a.home,
        &a.run_id,
        None,
        None,
        Some(0),
        Some(&a.pi),
        Format::Text,
    )
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "option 0 is out of range: step 'work' offers 2 options"
    );
}

#[test]
fn option_without_options_is_refused_and_nothing_is_written() {
    let a = asked("");
    let before = event_count(&a);
    let err = cmd_answer(
        &a.home,
        &a.run_id,
        None,
        None,
        Some(1),
        Some(&a.pi),
        Format::Text,
    )
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "step 'work' asked without options; answer with -m"
    );
    assert_eq!(event_count(&a), before);
}

#[test]
fn a_step_that_is_not_asking_is_refused() {
    let a = asked("");
    let err = cmd_answer(
        &a.home,
        &a.run_id,
        Some("nope".into()),
        Some("x".into()),
        None,
        Some(&a.pi),
        Format::Text,
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "step 'nope' is not waiting for an answer");
}

#[test]
fn the_summary_lists_the_question_as_awaiting_input() {
    let a = asked(",\"options\":[\"pg\",\"sqlite\"]");
    let store = RunStore::open(&a.home, &a.run_id).unwrap();
    // The frozen workflow copy under the run dir, as `runs show` loads it
    // (`load_frozen` is not visible from the tests).
    let lw = load_workflow_dir(&store.root.join("workflow"), Some(&a.run_id)).unwrap();
    let s = run_summary(&store, &lw).unwrap();
    assert_eq!(s["status"], serde_json::json!("waiting_input"));
    assert_eq!(
        s["awaiting"],
        serde_json::json!([
            { "step": "work", "kind": "question", "question": "Which db?", "options": ["pg", "sqlite"] }
        ])
    );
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

const ONE_STEP: &str = "steps:\n  - id: work\n    uses: work\n";

#[test]
fn the_text_output_says_how_to_answer() {
    let (stderr, run_id) = Cli::new(ONE_STEP, "1", |_| {}).run();
    assert!(stderr.contains("\n  waiting     work\n"), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "\n  continue    keel answer {run_id} [step] -m <text> | --option <n>\n"
        )),
        "{stderr}"
    );
    assert!(!stderr.contains("keel approve"), "{stderr}");
}

/// `keel runs-show <id>` as the binary, with `$KEEL_HOME` set.
fn keel_runs_show(home: &Path, run_id: &str) -> String {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["runs-show", run_id])
        .env("KEEL_HOME", home)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn runs_show_prints_the_question_and_the_command() {
    let a = asked(",\"options\":[\"pg\",\"sqlite\"]");
    let shown = keel_runs_show(&a.home, &a.run_id);
    assert!(
        shown.contains(&format!(
            "  waiting for an answer: work\n    Which db?\n    1) pg\n    2) sqlite\n    keel answer {} work -m \"…\"\n",
            a.run_id
        )),
        "{shown}"
    );
}

#[test]
fn a_run_not_waiting_for_input_is_refused() {
    let a = asked("");
    cmd_answer(
        &a.home,
        &a.run_id,
        None,
        Some("pg".into()),
        None,
        Some(&a.pi),
        Format::Text,
    )
    .unwrap();
    let err = cmd_answer(
        &a.home,
        &a.run_id,
        None,
        Some("pg".into()),
        None,
        Some(&a.pi),
        Format::Text,
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "run is not waiting for input");
}

/// A loop whose body agent `work` finishes iteration 1 `done`; `verify`
/// exits `retry` once, forcing iteration 2, where `work` asks (pi call 2).
fn loop_asking_in_its_second_iteration() -> Cli {
    Cli::new(
        "steps:\n  - id: build\n    loop:\n      max_iterations: 3\n      until: steps.verify.exit == 'done'\n      steps:\n        - id: work\n          uses: work\n        - id: verify\n          uses: verify\n          needs: [work]\n",
        "2",
        |wf| {
            write_script_node(
                wf,
                "verify",
                "test -f \"$KEEL_WORKDIR/marker\" || { touch \"$KEEL_WORKDIR/marker\"; exit 101; }",
                "exit_codes: { 0: done, 101: retry }\n",
            );
        },
    )
}

#[test]
fn a_step_asking_in_a_later_loop_iteration_is_listed_as_awaiting() {
    let (stderr, _) = loop_asking_in_its_second_iteration().run();
    assert!(stderr.contains("\n  waiting     work\n"), "{stderr}");
}

#[test]
fn answering_a_loop_step_continues_its_iteration_without_parking_again() {
    let cli = loop_asking_in_its_second_iteration();
    let (_, run_id) = cli.run();
    let code = cmd_answer(
        &cli.home,
        &run_id,
        None,
        Some("pg".into()),
        None,
        Some(&cli.pi),
        Format::Text,
    )
    .unwrap();
    assert_eq!(code, 0);
    let store = cli.store(&run_id);
    assert_eq!(store.read_state().unwrap()["status"], "succeeded");
    // Iteration 2 relaunches; no iteration 3 starts.
    assert_eq!(started_iterations(&store, "work"), [1, 2, 2]);
    assert_eq!(started_iterations(&store, "verify"), [1, 2]);
}

/// Two parallel asking steps `a` and `b`; concurrency 1 launches `a`
/// first, so both ask (pi calls 1 and 2) in that order.
fn two_asking_in_parallel() -> Cli {
    Cli::new(
        "limits: { concurrency: 1 }\nsteps:\n  - id: a\n    uses: work\n  - id: b\n    uses: work\n",
        "1|2",
        |_| {},
    )
}

#[test]
fn several_questions_waiting_need_a_step() {
    let cli = two_asking_in_parallel();
    let (_, run_id) = cli.run();
    let before = cli.store(&run_id).events().unwrap().len();
    let err = cmd_answer(
        &cli.home,
        &run_id,
        None,
        Some("pg".into()),
        None,
        Some(&cli.pi),
        Format::Text,
    )
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "multiple questions waiting: a, b — specify one"
    );
    assert_eq!(cli.store(&run_id).events().unwrap().len(), before);
}

#[test]
fn answering_one_of_two_questions_relaunches_only_that_step() {
    let cli = two_asking_in_parallel();
    let (_, run_id) = cli.run();
    let code = cmd_answer(
        &cli.home,
        &run_id,
        Some("b".into()),
        Some("pg".into()),
        None,
        Some(&cli.pi),
        Format::Text,
    )
    .unwrap();
    // `a` still waits.
    assert_eq!(code, 2);
    let log = std::fs::read_to_string(&cli.log).unwrap();
    let calls: Vec<&str> = log.lines().collect();
    assert_eq!(calls.len(), 3, "{log}");
    // Call 2 was `b` asking; call 3 is `b` relaunched in its session.
    assert_ne!(session_of(calls[0]), session_of(calls[1]));
    assert_eq!(session_of(calls[2]), session_of(calls[1]));
    let store = cli.store(&run_id);
    assert_eq!(started_iterations(&store, "a"), [0]);
    assert_eq!(started_iterations(&store, "b"), [0, 0]);
}

/// An approval `gate` and the asking `work` in parallel: both park.
fn approval_and_question() -> Cli {
    Cli::new(
        "steps:\n  - id: gate\n    uses: gate\n  - id: work\n    uses: work\n",
        "1",
        |wf| {
            write_node(
                wf,
                "gate",
                "---\ntype: approval\ninputs: {}\n---\nCheck it.\n",
            );
        },
    )
}

#[test]
fn awaiting_lists_the_approval_before_the_question() {
    let cli = approval_and_question();
    let (_, run_id) = cli.run();
    let store = cli.store(&run_id);
    let lw = load_workflow_dir(&store.root.join("workflow"), Some(&run_id)).unwrap();
    let s = run_summary(&store, &lw).unwrap();
    let kinds: Vec<(&str, &str)> = s["awaiting"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (a["step"].as_str().unwrap(), a["kind"].as_str().unwrap()))
        .collect();
    assert_eq!(kinds, [("gate", "approval"), ("work", "question")]);
}

#[test]
fn the_text_output_says_how_to_approve_and_how_to_answer() {
    let (stderr, run_id) = approval_and_question().run();
    let approve_at = stderr
        .lines()
        .position(|l| {
            *l == format!(
                "  continue    keel approve {run_id} [step] [--exit <exit>] | keel reject {run_id} [step]"
            )
        })
        .unwrap();
    let answer_at = stderr
        .lines()
        .position(|l| {
            *l == format!("              keel answer {run_id} [step] -m <text> | --option <n>")
        })
        .unwrap();
    assert!(approve_at < answer_at, "approve precedes answer: {stderr}");
}

#[test]
fn answer_is_refused_when_only_an_approval_waits() {
    let cli = approval_and_question();
    let (_, run_id) = cli.run();
    let answer = || {
        cmd_answer(
            &cli.home,
            &run_id,
            None,
            Some("pg".into()),
            None,
            Some(&cli.pi),
            Format::Text,
        )
    };
    // The question is answered; `gate` still waits for its decision.
    assert_eq!(answer().unwrap(), 2);
    assert_eq!(
        answer().unwrap_err().to_string(),
        format!("run '{run_id}' has no questions waiting for an answer")
    );
}

#[test]
fn answer_with_format_json_prints_one_summary_object() {
    let cli = Cli::new(ONE_STEP, "1", |_| {});
    let (_, run_id) = cli.run();
    let out = cli.keel(&["answer", &run_id, "-m", "pg", "--format", "json"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    assert_eq!(doc["status"], "succeeded");
}
