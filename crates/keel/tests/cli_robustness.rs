//! The keel binary under what goes wrong around a run: a killed keel and what
//! it leaves behind (processes, agent cost, transcripts), inputs too big or of
//! the wrong type, ids that are none, a stdout nobody reads.

mod common;

use common::{TempDir, make_executable, new_store, write_node, write_script_node};
use keel::commands::abort::abort_run;
use keel::run_store::Event;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// A home, a project with the workflow `wf` and a fake pi.
struct Bench {
    dir: TempDir,
}

impl Bench {
    /// `steps` is the `steps:` list of `wf`; `pi` what the fake pi does once
    /// started for an attempt.
    fn new(steps: &str, pi: &str) -> Self {
        let bench = Self {
            dir: TempDir::new(),
        };
        std::fs::create_dir_all(bench.wf()).unwrap();
        std::fs::write(
            bench.wf().join("workflow.yaml"),
            format!("defaults: {{ model: anthropic/m }}\nsteps:\n{steps}"),
        )
        .unwrap();
        std::fs::write(
            bench.path("pi"),
            format!("#!/bin/sh\ncase \"$1\" in --version) echo 1.7.0; exit 0;; esac\n{pi}\n"),
        )
        .unwrap();
        make_executable(&bench.path("pi"));
        bench
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.as_ref().join(name)
    }

    fn wf(&self) -> PathBuf {
        self.path("proj/.keel/workflows/wf")
    }

    fn keel(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_keel"));
        command
            .args(args)
            .current_dir(self.path("proj"))
            .env("KEEL_HOME", self.path("home"))
            .env("T", self.dir.as_ref())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if matches!(args[0], "run" | "resume") {
            command.arg("--pi-bin").arg(self.path("pi"));
        }
        command
    }

    fn output(&self, args: &[&str]) -> Output {
        self.keel(args).output().unwrap()
    }

    fn run_id(&self) -> String {
        let mut runs = std::fs::read_dir(self.path("home/history")).unwrap();
        let run = runs.next().expect("a run").unwrap();
        run.file_name().into_string().unwrap()
    }

    fn run_dir(&self) -> PathBuf {
        self.path("home/history").join(self.run_id())
    }

    fn state(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.run_dir().join("state.json")).unwrap()).unwrap()
    }

    /// The lines of `$T/<name>`: a pid per copy of the step started.
    fn pids(&self, name: &str) -> Vec<u32> {
        std::fs::read_to_string(self.path(name))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.parse().ok())
            .collect()
    }
}

fn wait_until(what: &str, holds: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !holds() {
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn kill(signal: &str, pid: u32) {
    let status = Command::new("kill")
        .args([signal, &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

/// Whether `pid` runs: a zombie nobody reaped does not.
fn running(pid: u32) -> bool {
    let out = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&out.stdout).trim().to_string();
    !stat.is_empty() && !stat.starts_with('Z')
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A step that notes its pid and, the first time, never ends.
const HANGS_ONCE: &str = "echo $$ >> \"$T/pids\"\n[ -e \"$T/again\" ] || exec sleep 60";

fn start_hanging_script() -> (Bench, Child) {
    let bench = Bench::new("  - { id: a, uses: a }\n", "exit 1");
    write_script_node(&bench.wf(), "a", HANGS_ONCE, "");
    let keel = bench.keel(&["run", "wf"]).spawn().unwrap();
    wait_until("the script starts and is recorded", || {
        bench.pids("pids").len() == 1
            && std::fs::read_to_string(bench.run_dir().join("events.jsonl"))
                .is_ok_and(|ev| ev.contains("proc_started"))
    });
    (bench, keel)
}

#[test]
fn abort_spares_a_process_that_got_the_pid_of_a_recorded_one() {
    for started in [Some("another boot:1".to_string()), None] {
        let (home, store) = new_store("reused");
        let mut stranger = Command::new("sleep").arg("60").spawn().unwrap();
        store
            .append(&Event::ProcStarted {
                step: "go".into(),
                pid: stranger.id(),
                started,
            })
            .unwrap();
        let killed = abort_run(home.as_ref(), "reused").unwrap();
        let alive = stranger.try_wait().unwrap().is_none();
        stranger.kill().unwrap();
        stranger.wait().unwrap();
        assert_eq!(killed, 0);
        assert!(alive, "abort killed a process keel never started");
    }
}

#[test]
fn sigterm_stops_the_steps_processes_and_leaves_the_step_to_resume() {
    let (bench, mut keel) = start_hanging_script();
    let script = bench.pids("pids")[0];
    kill("-TERM", keel.id());
    assert!(!keel.wait().unwrap().success());
    assert!(!running(script), "the script outlived keel");
    let events = std::fs::read_to_string(bench.run_dir().join("events.jsonl")).unwrap();
    assert!(!events.contains("step_finished"), "{events}");

    std::fs::write(bench.path("again"), "").unwrap();
    let out = bench.output(&["resume", &bench.run_id()]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(bench.state()["steps"]["a"]["exit"], "done");
}

#[test]
fn resume_stops_the_copy_a_killed_keel_left_running() {
    let (bench, mut keel) = start_hanging_script();
    let orphan = bench.pids("pids")[0];
    keel.kill().unwrap();
    keel.wait().unwrap();
    assert!(running(orphan), "SIGKILL leaves the script behind");

    std::fs::write(bench.path("again"), "").unwrap();
    let out = bench.output(&["resume", &bench.run_id()]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(bench.pids("pids").len(), 2, "the step ran again");
    assert!(!running(orphan), "two copies of the step at work");
}

/// Spends 7 USD and 1000 tokens per attempt; the first never ends.
const SPENDS: &str = r#"echo '{"type":"message_end","message":{"role":"assistant","usage":{"totalTokens":1000,"cost":{"total":7}}}}'
echo $$ >> "$T/pids"
[ -e "$T/again" ] || exec sleep 60
printf '{"exit":"done","output":{}}' > "$KEEL_RESULT""#;

fn interrupted_agent() -> Bench {
    let bench = Bench::new("  - { id: a, uses: a }\n", SPENDS);
    write_node(&bench.wf(), "a", "---\ntype: agent\n---\nwork\n");
    let mut keel = bench.keel(&["run", "wf"]).spawn().unwrap();
    wait_until("the agent spends", || bench.pids("pids").len() == 1);
    // SIGKILL: keel gets no chance to record anything.
    keel.kill().unwrap();
    keel.wait().unwrap();
    std::fs::write(bench.path("again"), "").unwrap();
    bench
}

#[test]
fn an_interrupted_attempt_counts_in_the_cost_once_and_keeps_its_transcript() {
    let bench = interrupted_agent();
    let id = bench.run_id();
    let out = bench.output(&["resume", &id]);
    assert!(out.status.success(), "{}", stderr(&out));
    let state = bench.state();
    assert_eq!(state["cost_usd"], 14.0);
    assert_eq!(state["steps"]["a"]["cost_usd"], 14.0);
    assert_eq!(state["steps"]["a"]["tokens"], 2000);
    let step = bench.run_dir().join("steps/a");
    assert!(step.join("earlier-1-attempt-1.jsonl").is_file());
    assert!(step.join("attempt-1.jsonl").is_file());

    // Re-run from the step: one more attempt, nothing charged twice.
    let out = bench.output(&["resume", &id, "--from", "a"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(bench.state()["cost_usd"], 21.0);
    assert!(step.join("earlier-2-attempt-1.jsonl").is_file());
}

#[test]
fn the_interrupted_cost_counts_against_the_runs_limit() {
    let bench = interrupted_agent();
    let yaml = bench.run_dir().join("workflow/workflow.yaml");
    let limited = format!(
        "limits: {{ cost_usd: 5 }}\n{}",
        std::fs::read_to_string(&yaml).unwrap()
    );
    std::fs::remove_file(&yaml).unwrap();
    std::fs::write(&yaml, limited).unwrap();
    let out = bench.output(&["resume", &bench.run_id()]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert_eq!(bench.pids("pids").len(), 1, "launched over the limit");
}

#[test]
fn abort_records_what_the_interrupted_agent_spent() {
    let bench = interrupted_agent();
    let out = bench.output(&["abort", &bench.run_id()]);
    assert!(out.status.success(), "{}", stderr(&out));
    let state = bench.state();
    assert_eq!(state["status"], "aborted");
    assert_eq!(state["cost_usd"], 7.0);
}

/// `a` prints 200 KB, over Linux's 128 KiB for one argument or variable;
/// `b` takes them as its input `x`.
const BIG: &str = "  - { id: a, uses: a }\n  - { id: b, uses: b, needs: [a], with: { x: \"{{ steps.a.output.stdout }}\" } }\n";

#[test]
fn a_prompt_over_the_argument_limit_reaches_the_agent_whole() {
    let bench = Bench::new(
        BIG,
        "cat > \"$T/prompt\"\nprintf '{\"exit\":\"done\",\"output\":{}}' > \"$KEEL_RESULT\"",
    );
    write_script_node(
        &bench.wf(),
        "a",
        "head -c 200000 /dev/zero | tr '\\0' x",
        "",
    );
    write_node(
        &bench.wf(),
        "b",
        "---\ntype: agent\ninputs: { x: { type: string } }\n---\n@log {{ inputs.x }} end\n",
    );
    let out = bench.output(&["run", "wf"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let prompt = std::fs::read_to_string(bench.path("prompt")).unwrap();
    assert_eq!(prompt, format!("@log {} end", "x".repeat(200_000)));
}

#[test]
fn a_script_input_too_big_for_the_environment_fails_the_step_with_the_way_out() {
    let bench = Bench::new(BIG, "exit 1");
    // Over what macOS takes for the whole environment too (1 MiB).
    write_script_node(
        &bench.wf(),
        "a",
        "head -c 2000000 /dev/zero | tr '\\0' x",
        "",
    );
    write_script_node(
        &bench.wf(),
        "b",
        "echo ran",
        "inputs: { x: { type: string } }\n",
    );
    let out = bench.output(&["run", "wf"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let state = bench.state();
    assert_eq!(state["status"], "waiting_human");
    assert_eq!(state["steps"]["b"]["exit"], "failed");
    let output: Value = serde_json::from_slice(
        &std::fs::read(bench.run_dir().join("steps/b/output.json")).unwrap(),
    )
    .unwrap();
    let error = output["error"].as_str().unwrap();
    assert!(error.contains("KEEL_INPUT_X"), "{error}");
    assert!(error.contains("run.artifacts"), "{error}");
}

/// Each file of the README's quick start is a line with its path in
/// backquotes, then a block with the whole file.
#[test]
fn the_readme_quick_start_validates_copied_as_it_is() {
    let readme =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../README.md"))
            .unwrap();
    let tmp = TempDir::new();
    let mut written = 0;
    for part in readme.split("\n`.keel/workflows/fix-tests/").skip(1) {
        let (path, rest) = part
            .split_once("`:\n\n```")
            .expect("a path, then its block");
        let block = rest.split_once('\n').unwrap().1;
        let content = block.split_once("\n```").unwrap().0;
        let file = tmp.as_ref().join("fix-tests").join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, format!("{content}\n")).unwrap();
        written += 1;
    }
    assert_eq!(written, 4);
    let issues = keel::validate::validate_dir(
        &tmp.as_ref().join("fix-tests"),
        None,
        None,
        &keel::loader::WorkflowSource::none(),
    );
    assert!(issues.is_empty(), "{issues:?}");
}

/// The `KEEL_INPUT_X` a script gets for `with: { x: <x> }`, its input
/// declared with `schema`; `o` is a step before it whose output is
/// `{"list": ["it's", "é\n"], "word": "hi"}`. The step's error when it fails.
fn script_input(schema: &str, x: &str) -> Result<String, String> {
    let bench = Bench::new(
        &format!(
            "  - {{ id: o, uses: o }}\n  - {{ id: b, uses: b, needs: [o], with: {{ x: {x} }} }}\n"
        ),
        "exit 1",
    );
    write_script_node(
        &bench.wf(),
        "o",
        r#"printf '%s' '{"list": ["it\u0027s", "é\n"], "word": "hi"}'"#,
        "output_format: json\noutput_schema: { type: object, properties: { list: { type: array }, word: { type: string } } }\n",
    );
    write_script_node(
        &bench.wf(),
        "b",
        "printf '%s' \"$KEEL_INPUT_X\"",
        &format!("inputs: {{ x: {schema} }}\n"),
    );
    let out = bench.output(&["run", "wf"]);
    let text = std::fs::read(bench.run_dir().join("steps/b/output.json"))
        .unwrap_or_else(|_| panic!("{}", stderr(&out)));
    let output: Value = serde_json::from_slice(&text).unwrap();
    match output["error"].as_str() {
        Some(e) => Err(e.to_string()),
        None => Ok(output["stdout"].as_str().unwrap().to_string()),
    }
}

#[test]
fn with_values_reach_the_node_rendered_and_typed() {
    // Templates inside a list are rendered.
    assert_eq!(
        script_input("{ type: array }", "[\"{{ steps.o.output.word }}\", 1]"),
        Ok(r#"["hi",1]"#.to_string())
    );
    // A lone expression passes its value, whatever its text would be.
    assert_eq!(
        script_input("{ type: array }", "\"{{ steps.o.output.list }}\""),
        Ok(r#"["it's","é\n"]"#.to_string())
    );
    let error = script_input("{ type: integer }", "\"{{ steps.o.output.word }}\"").unwrap_err();
    assert!(
        error.contains("steps.b.with.x: \"hi\" is not of type \"integer\""),
        "{error}"
    );
}

#[test]
fn abort_leaves_a_succeeded_run_as_it_is() {
    let bench = Bench::new("  - { id: a, uses: a }\n", "exit 1");
    write_script_node(&bench.wf(), "a", "true", "");
    assert!(bench.output(&["run", "wf"]).status.success());
    let out = bench.output(&["abort", &bench.run_id()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("already succeeded"),
        "{}",
        stderr(&out)
    );
    assert_eq!(bench.state()["status"], "succeeded");
    assert!(!bench.run_dir().join("aborted").exists());
}

#[test]
fn what_is_no_run_id_opens_nothing() {
    let bench = Bench::new("  - { id: a, uses: a }\n", "exit 1");
    std::fs::create_dir_all(bench.path("home/history/r")).unwrap();
    for id in ["..", ".", "", "r/..", "r/", "/tmp"] {
        let out = bench.output(&["abort", id]);
        assert!(
            stderr(&out).contains("is not a run id"),
            "{id}: {}",
            stderr(&out)
        );
    }
    assert!(!bench.path("home/aborted").exists());
    assert!(!bench.path("home/history/aborted").exists());
}

#[test]
fn a_relative_keel_home_serves_steps_that_run_elsewhere() {
    let bench = Bench::new("  - { id: a, uses: a, workdir: sub }\n", "exit 1");
    write_script_node(&bench.wf(), "a", "echo hi > \"$KEEL_ARTIFACTS/f\"", "");
    std::fs::create_dir_all(bench.path("proj/sub")).unwrap();
    let out = bench
        .keel(&["run", "wf"])
        .env("KEEL_HOME", "../home")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(bench.run_dir().join("artifacts/f").is_file());
}

#[test]
fn a_reader_that_went_away_is_no_panic() {
    let bench = Bench::new("  - { id: a, uses: a }\n", "exit 1");
    write_script_node(&bench.wf(), "a", "true", "");
    for args in [
        &["workflows"][..],
        &["graph", "wf"],
        &["runs", "--all"],
        &["runs", "--format", "json"],
    ] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let out = bench.keel(args).stdout(writer).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", stderr(&out));
        assert_eq!(stderr(&out), "", "{args:?}");
    }
}

#[test]
fn a_cost_limit_that_is_no_amount_is_refused() {
    let bench = Bench::new("  - { id: a, uses: a }\n", "exit 1");
    for limit in ["nan", "-3", "inf", "x"] {
        let out = bench.output(&["resume", "r", &format!("--cost-limit={limit}")]);
        assert!(
            stderr(&out).contains("0 or more"),
            "{limit}: {}",
            stderr(&out)
        );
    }
}

#[test]
fn the_tokens_of_every_attempt_are_counted() {
    let bench = Bench::new(
        "  - { id: a, uses: a }\n",
        r#"echo '{"type":"message_end","message":{"role":"assistant","usage":{"totalTokens":1000,"cost":{"total":1}}}}'
if [ -e "$T/again" ]; then printf '{"exit":"done","output":{}}' > "$KEEL_RESULT"; fi
touch "$T/again""#,
    );
    write_node(&bench.wf(), "a", "---\ntype: agent\n---\nwork\n");
    let out = bench.output(&["run", "wf"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(bench.state()["steps"]["a"]["tokens"], 2000);
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_run_stopped_by_an_exit_nobody_handles_names_it_and_the_command() {
    let bench = Bench::new(
        "  - id: l\n    loop:\n      max_iterations: 1\n      until: steps.other.exit == 'failed'\n      steps:\n        - { id: other, uses: ok }\n        - { id: a, uses: a }\n",
        "exit 1",
    );
    write_script_node(&bench.wf(), "ok", "true", "");
    write_script_node(
        &bench.wf(),
        "a",
        "exit 7",
        "exit_codes: { 0: done, 7: changes }\n",
    );
    let out = bench.output(&["run", "wf"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let id = bench.run_id();
    let text = stderr(&out);
    let reason = "'a' ended 'changes' and no later step handles it";
    // Resume takes top-level steps only: the loop, not the step in it.
    let command = format!("keel resume {id} --from l");
    assert!(
        text.contains(&format!("\n  stopped     {reason}\n")),
        "{text}"
    );
    assert!(
        text.contains(&format!("\n  continue    {command}\n")),
        "{text}"
    );

    let shown = stdout(&bench.output(&["runs-show", &id]));
    assert!(
        shown.contains(&format!("\n  stopped: {reason}\n")),
        "{shown}"
    );
    assert!(shown.contains(&format!("\n    {command}\n")), "{shown}");

    let json: Value =
        serde_json::from_slice(&bench.output(&["runs-show", &id, "--format", "json"]).stdout)
            .unwrap();
    assert_eq!(
        json["stopped"],
        serde_json::json!({ "step": "a", "exit": "changes", "cost_limit_usd": null })
    );
}

#[test]
fn a_run_out_of_budget_says_so_and_how_to_raise_the_limit() {
    let bench = Bench::new(
        "  - { id: a, uses: a }\n  - { id: b, uses: b, needs: [a] }\nlimits: { cost_usd: 5 }\n",
        r#"echo '{"type":"message_end","message":{"role":"assistant","usage":{"totalTokens":10,"cost":{"total":7}}}}'
printf '{"exit":"done","output":{}}' > "$KEEL_RESULT""#,
    );
    write_node(&bench.wf(), "a", "---\ntype: agent\n---\nwork\n");
    write_script_node(&bench.wf(), "b", "true", "");
    let out = bench.output(&["run", "wf"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let id = bench.run_id();
    let reason = "the run reached its cost limit ($5.00) before 'b' could start";
    let command = format!("keel resume {id} --cost-limit <usd>");
    let text = stderr(&out);
    assert!(
        text.contains(&format!("\n  stopped     {reason}\n")),
        "{text}"
    );
    assert!(
        text.contains(&format!("\n  continue    {command}\n")),
        "{text}"
    );
    let shown = stdout(&bench.output(&["runs-show", &id]));
    assert!(
        shown.ends_with(&format!("\n  stopped: {reason}\n    {command}\n")),
        "{shown}"
    );

    // The command it names works, and its header names the workflow.
    let out = bench.output(&["resume", &id, "--cost-limit", "20"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stderr(&out).starts_with(&format!("▶ wf · run {id} ")),
        "{}",
        stderr(&out)
    );
}

#[test]
fn a_parked_approval_shows_its_message_and_only_the_commands_it_takes() {
    let bench = Bench::new("  - { id: gate, uses: gate }\n", "exit 1");
    write_node(
        &bench.wf(),
        "gate",
        "---\ntype: approval\nexits: [done, rework]\n---\nDeploy it?\n\nTo production.\n",
    );
    let out = bench.output(&["run", "wf"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let id = bench.run_id();
    let text = stderr(&out);
    let pad = " ".repeat(14);
    assert!(
        text.contains(&format!(
            "\n  waiting     gate\n{pad}Deploy it?\n\n{pad}To production.\n  continue    keel approve {id}\n{pad}keel approve {id} --exit rework\n"
        )),
        "{text}"
    );
    assert!(!text.contains("keel reject"), "{text}");
}

#[test]
fn a_run_no_keel_advances_is_shown_interrupted_with_its_resume() {
    let (bench, mut keel) = start_hanging_script();
    let id = bench.run_id();
    let status = || {
        let out = bench.output(&["runs", "--format", "json"]);
        let runs: Value = serde_json::from_slice(&out.stdout).unwrap();
        runs[0]["status"].as_str().unwrap().to_string()
    };
    assert_eq!(status(), "running");
    keel.kill().unwrap();
    keel.wait().unwrap();
    assert_eq!(status(), "interrupted");
    let table = stdout(&bench.output(&["runs"]));
    assert!(table.contains("  interrupted  "), "{table}");
    assert!(
        table.ends_with("continue an interrupted run with keel resume <run>\n"),
        "{table}"
    );
    let shown = stdout(&bench.output(&["runs-show", &id]));
    assert!(
        shown.ends_with(&format!("    keel resume {id}\n")),
        "{shown}"
    );
    // Stops the script the killed keel left behind.
    assert!(bench.output(&["abort", &id]).status.success());
}

#[test]
fn pi_is_asked_for_only_by_a_workflow_with_agents() {
    let bench = Bench::new("  - { id: a, uses: a }\n", "exit 1");
    // A PATH with a shell and no pi.
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(["run", "wf"])
            .current_dir(bench.path("proj"))
            .env("KEEL_HOME", bench.path("home"))
            .env("PATH", bench.path("bin"))
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    std::fs::create_dir_all(bench.path("bin")).unwrap();
    std::os::unix::fs::symlink("/bin/sh", bench.path("bin/sh")).unwrap();
    write_script_node(&bench.wf(), "a", ":", "");
    let out = run();
    assert!(out.status.success(), "{}", stderr(&out));

    std::fs::remove_dir_all(bench.wf().join("nodes/a")).unwrap();
    write_node(&bench.wf(), "a", "---\ntype: agent\n---\nwork\n");
    let out = run();
    assert_eq!(out.status.code(), Some(1));
    let text = stderr(&out);
    assert!(
        text.contains("pi (>= 1.7.0)") && text.contains("os error"),
        "{text}"
    );
}

/// A finished run made by hand: its id, the days since it ended and the run
/// that created it.
fn old_run(bench: &Bench, id: &str, days: i64, status: &str, parent: Option<&str>) {
    let dir = bench.path("home/history").join(id);
    std::fs::create_dir_all(dir.join("artifacts")).unwrap();
    std::fs::write(dir.join("artifacts/report.md"), "report").unwrap();
    let at = (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();
    let launch = bench.path("proj").canonicalize().unwrap();
    let child_of = parent.map_or(String::new(), |p| {
        format!("{{\"type\":\"child_of\",\"run\":\"{p}\",\"step\":\"s\",\"iteration\":0}}\n")
    });
    std::fs::write(
        dir.join("events.jsonl"),
        format!(
            "{}\n{child_of}",
            serde_json::json!({ "type": "run_started", "id": id, "workflow": "wf", "launch_dir": launch, "started_at": at })
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("state.json"),
        serde_json::json!({ "id": id, "workflow": "wf", "status": status, "started_at": at, "finished_at": at, "cost_usd": 0.0, "launch_dir": launch, "steps": {} })
            .to_string(),
    )
    .unwrap();
}

#[test]
fn a_run_is_named_by_last_or_by_part_of_its_id() {
    let bench = Bench::new("  - { id: a, uses: a }\n", "exit 1");
    old_run(&bench, "wf-20260101-000000-aaaa", 3, "succeeded", None);
    old_run(&bench, "wf-20260102-000000-bbbb", 2, "succeeded", None);
    // The newest of all, but another run's child.
    old_run(
        &bench,
        "sub-20260103-000000-cccc",
        1,
        "succeeded",
        Some("wf-20260102-000000-bbbb"),
    );
    let resolve = |text: &str| {
        keel::run_store::RunStore::resolve(&bench.path("home"), text, Some(&bench.path("proj")))
    };
    for (text, id) in [
        ("last", "wf-20260102-000000-bbbb"),
        ("aaaa", "wf-20260101-000000-aaaa"),
        ("sub-", "sub-20260103-000000-cccc"),
        // Too short to be meant, though only one id ends so.
        ("a", "a"),
    ] {
        assert_eq!(resolve(text).unwrap(), id);
    }
    let several = resolve("wf-2026").unwrap_err().to_string();
    assert_eq!(
        several,
        "'wf-2026' names several runs: wf-20260102-000000-bbbb, wf-20260101-000000-aaaa"
    );
    // Every command that takes a run takes these.
    for args in [
        &["runs-show", "aaaa"][..],
        &["resume", "aaaa"],
        &["approve", "aaaa"],
        &["reject", "aaaa"],
        &["answer", "aaaa", "-m", "x"],
        &["abort", "aaaa"],
    ] {
        let text = stderr(&bench.output(args));
        assert!(
            !text.is_empty() && !text.contains("not found"),
            "{args:?}: {text}"
        );
    }

    let elsewhere = bench
        .keel(&["abort", "last"])
        .current_dir(bench.path("home"))
        .output()
        .unwrap();
    assert!(
        stderr(&elsewhere).contains("no runs in "),
        "{}",
        stderr(&elsewhere)
    );
}

#[test]
fn runs_clean_deletes_only_with_yes_and_only_old_ended_families() {
    let bench = Bench::new("  - { id: a, uses: a }\n", "exit 1");
    old_run(&bench, "old", 40, "succeeded", None);
    old_run(&bench, "old-child", 40, "aborted", Some("old"));
    old_run(&bench, "recent", 5, "succeeded", None);
    old_run(&bench, "waiting", 40, "waiting_human", None);
    // Neither goes without the other.
    old_run(&bench, "waiting-child", 40, "succeeded", Some("waiting"));
    old_run(&bench, "parent", 40, "succeeded", None);
    old_run(&bench, "parent-child", 5, "succeeded", Some("parent"));
    // Its parent is gone: a run of its own.
    old_run(&bench, "orphan", 40, "succeeded", Some("deleted"));
    // A keel holds it.
    old_run(&bench, "busy", 40, "succeeded", None);
    let busy = keel::run_store::RunStore::open(&bench.path("home"), "busy").unwrap();
    let _lock = busy.try_lock().unwrap();
    let left = || {
        let mut ids: Vec<String> = std::fs::read_dir(bench.path("home/history"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        ids.sort();
        ids
    };
    let before = left();

    let preview = stdout(&bench.output(&["runs-clean"]));
    assert!(preview.contains("\n4 runs, "), "{preview}");
    assert!(
        preview.contains("\nnothing deleted: --yes deletes these runs ("),
        "{preview}"
    );
    assert_eq!(left(), before);

    let elsewhere = bench
        .keel(&["runs-clean", "--yes"])
        .current_dir(bench.path("home"))
        .output()
        .unwrap();
    assert!(stdout(&elsewhere).starts_with("no runs that ended over 30 days ago in "));
    assert_eq!(left(), before);

    let out = bench.output(&["runs-clean", "--yes"]);
    assert!(out.status.success());
    assert!(
        stdout(&out).starts_with("deleted 3 runs, freed "),
        "{}",
        stdout(&out)
    );
    assert!(
        stderr(&out).contains("run busy is in use again: kept"),
        "{}",
        stderr(&out)
    );
    assert_eq!(
        left(),
        [
            "busy",
            "parent",
            "parent-child",
            "recent",
            "waiting",
            "waiting-child"
        ]
    );
}

#[test]
fn init_writes_a_workflow_that_validates_and_runs() {
    let bench = Bench::new(
        "  - { id: a, uses: a }\n",
        "cat > \"$T/prompt\"\nprintf '{\"exit\":\"done\",\"output\":{\"answer\":\"a test\"}}' > \"$KEEL_RESULT\"",
    );
    // Under a folder whose .keel is keel's own home, as every project under
    // the home folder is.
    let project = bench.path("user/code/app");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(bench.path("user/.keel")).unwrap();
    let keel = |args: &[&str]| {
        bench
            .keel(args)
            .current_dir(&project)
            .env("KEEL_HOME", bench.path("user/.keel"))
            // No pi, whose models would be asked for.
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap()
    };
    let out = keel(&["init", "demo"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let dir = project.join(".keel/workflows/demo");
    assert!(dir.join("workflow.yaml").is_file());
    assert!(!bench.path("user/.keel/workflows").exists());

    std::fs::write(project.join("notes.txt"), "").unwrap();
    let out = keel(&["validate", "demo"]);
    assert_eq!(stdout(&out), "ok\n");
    let out = keel(&["run", "demo"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "answer: a test\n");
    let prompt = std::fs::read_to_string(bench.path("prompt")).unwrap();
    assert!(prompt.contains("What does this project do?"), "{prompt}");
    assert!(prompt.contains("notes.txt"), "{prompt}");

    // What exists is never written over.
    std::fs::write(dir.join("workflow.yaml"), "mine").unwrap();
    let out = keel(&["init", "demo"]);
    assert!(stderr(&out).contains("already exists"), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(dir.join("workflow.yaml")).unwrap(),
        "mine"
    );
    assert!(stderr(&keel(&["init", "../x"])).contains("invalid workflow name"));
}

#[test]
fn init_takes_a_model_pi_offers() {
    let tmp = TempDir::new();
    let dir = keel::commands::init::init_workflow(
        "demo",
        tmp.as_ref(),
        &tmp.as_ref().join("home"),
        Some(&["other/model".to_string()]),
    )
    .unwrap();
    let yaml = std::fs::read_to_string(dir.join("workflow.yaml")).unwrap();
    assert!(yaml.contains("  model: other/model "), "{yaml}");
}
