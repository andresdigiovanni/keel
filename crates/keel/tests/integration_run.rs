use common::{TempDir, copy_dir, edit_file, fake_pi, fixture, session_of};
use keel::commands::Format;
use keel::commands::run::{cli_inputs, cmd_run, run_workflow};
use keel::loader::load_workflow_dir;
use keel::run_store::{Event, RunStatus, RunStore};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

#[test]
fn run_end_to_end_with_fake_pi() {
    let (tmp, wf_dir) = fixture("loopdemo");
    let home = tmp.as_ref().join("home");
    let pi = fake_pi(&tmp.as_ref().join("bin"), false);

    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let result = run_workflow(
        &lw,
        wf_dir.as_path(),
        &home,
        vec![("ticket".into(), "KEEL-9".into())],
        Some(&pi),
        Format::Text,
    )
    .unwrap();

    assert_eq!(result.status, RunStatus::Succeeded, "status");
    assert_eq!(result.code, 0, "exit code");

    let store = RunStore::open(&home, &result.run_id).unwrap();
    let state = store.read_state().unwrap();
    assert_eq!(state["steps"]["t"]["exit"], json!("done"));
    assert_eq!(state["steps"]["a"]["exit"], json!("done"));
    assert_eq!(state["steps"]["build"]["exit"], json!("done"));
    assert_eq!(state["steps"]["after"]["exit"], json!("done"));

    // The agent step submitted {word: hi} via the fake pi.
    let a_out = store.steps_dir("a", 0).join("output.json");
    let a: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(a_out).unwrap()).unwrap();
    assert_eq!(a["word"], json!("hi"));

    // The loop ran marker twice: first creates marker (101→retry), second
    // passes (done). iter ran twice — the fake pi logged both, in one
    // session (session: continue).
    let log = std::fs::read_to_string(tmp.as_ref().join("bin/pi.log")).unwrap();
    let iters: Vec<&str> = log.lines().filter(|l| l.contains("Iterate")).collect();
    assert_eq!(iters.len(), 2, "iter ran twice");
    assert_eq!(
        session_of(iters[1]),
        session_of(iters[0]),
        "second iter invocation continues the session"
    );

    // v finished done on iteration 2.
    let events = store.events().unwrap();
    assert!(events.iter().any(|e| matches!(
        e,
        Event::StepFinished { step, iteration: 2, exit, .. }
            if step == "v" && exit == "done"
    )));

    // Summary line mentions the run id and total cost.
    // (cmd_run prints it; here we check the store's total.)
    assert!(state["cost_usd"].as_f64().unwrap() >= 0.02);
}

#[test]
fn run_missing_required_input_fails() {
    let (tmp, wf_dir) = fixture("loopdemo");
    let home = tmp.as_ref().join("home");
    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let err = run_workflow(
        &lw,
        wf_dir.as_path(),
        &home,
        vec![],
        Some(&pi),
        Format::Text,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("missing required input 'ticket'"),
        "err: {err}"
    );
}

/// The `minimal` fixture as `$KEEL_HOME/workflows/minimal`, with
/// `extra_inputs` added under its `ticket` input; returns the temp dir,
/// `$KEEL_HOME` and a fake pi that only answers `--version`: these runs
/// stop before any step.
fn cli_home(extra_inputs: &str) -> (TempDir, PathBuf, PathBuf) {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let wf = home.join("workflows").join("minimal");
    copy_dir(&common::fixture_src("minimal"), &wf);
    edit_file(&wf, "workflow.yaml", |y| {
        y.replace(
            "  ticket: { type: string }\n",
            &format!("  ticket: {{ type: string, description: the ticket }}\n{extra_inputs}"),
        )
    });
    let pi = tmp.as_ref().join("pi");
    std::fs::write(&pi, "#!/bin/sh\necho 1.7.0\n").unwrap();
    common::make_executable(&pi);
    (tmp, home, pi)
}

/// `keel run minimal <args> --pi-bin <pi>` with no TTY: (exit code, stderr).
fn keel_run(home: &Path, pi: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut all = vec!["run", "minimal"];
    all.extend_from_slice(args);
    all.push("--pi-bin");
    all.push(pi.to_str().unwrap());
    keel(home, &all)
}

/// `keel <args>` from `home` as `$KEEL_HOME`, with no TTY: (exit code, stderr).
fn keel(home: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(args)
        .env("KEEL_HOME", home)
        .current_dir(home)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

const MINIMAL_USAGE: &str = "\n\nUsage:\n  keel run minimal -i ticket=<string>\n\n\
                             Inputs:\n  ticket  string  required  the ticket\n";

#[test]
fn run_off_a_terminal_without_a_required_input_names_it_and_shows_the_usage() {
    let (_tmp, home, pi) = cli_home("");

    let (code, stderr) = keel_run(&home, &pi, &[]);

    assert_eq!(code, Some(1), "{stderr}");
    assert_eq!(
        stderr,
        format!("keel: minimal needs the input 'ticket' (no default){MINIMAL_USAGE}")
    );
    assert!(!home.join("history").exists(), "no run was created");
}

#[test]
fn run_names_every_missing_input_at_once() {
    let (_tmp, home, pi) =
        cli_home("  area: { type: string }\n  size: { type: string, default: m }\n");

    let (code, stderr) = keel_run(&home, &pi, &[]);

    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.starts_with(
            "keel: minimal needs the inputs 'area', 'ticket' (no default)\n\n\
             Usage:\n  keel run minimal -i area=<string> -i ticket=<string> [-i size=<string>]\n"
        ),
        "{stderr}"
    );
}

#[test]
fn run_with_an_unknown_input_names_it_and_shows_the_usage() {
    let (_tmp, home, pi) = cli_home("");

    let (code, stderr) = keel_run(&home, &pi, &["-i", "ticket=A-1", "-i", "tiket=A-1"]);

    assert_eq!(code, Some(1), "{stderr}");
    assert_eq!(
        stderr,
        format!("keel: minimal has no input 'tiket'{MINIMAL_USAGE}")
    );
}

#[test]
fn run_with_an_input_passed_as_a_flag_shows_the_command_with_i() {
    let (_tmp, home, pi) = cli_home("");

    for args in [&["--ticket", "A 1"][..], &["--ticket=A 1"][..]] {
        let (code, stderr) = keel_run(&home, &pi, args);

        assert_eq!(code, Some(1), "{args:?}: {stderr}");
        assert_eq!(
            stderr,
            format!(
                "keel: inputs are passed with -i KEY=VALUE, not as flags:\n  \
                 keel run minimal -i ticket='A 1'{MINIMAL_USAGE}"
            ),
            "{args:?}"
        );
    }
}

#[test]
fn run_keeps_its_own_options_in_the_command_it_suggests_wherever_they_were() {
    let (_tmp, home, pi) = cli_home("  area: { type: string }\n");
    let suggested = "\n  keel run minimal -i area=x -i ticket=A-1 --format json\n";

    for args in [
        &["-i", "area=x", "--ticket", "A-1", "--format", "json"][..],
        &["--format", "json", "--ticket", "A-1", "-i", "area=x"][..],
        &["--ticket", "A-1", "-iarea=x", "--format=json"][..],
    ] {
        let (_, stderr) = keel_run(&home, &pi, args);
        assert!(stderr.contains(suggested), "{args:?}: {stderr}");
    }
}

#[test]
fn run_suggests_values_a_shell_takes_back_unchanged() {
    let (_tmp, home, pi) = cli_home("  area: { type: string }\n  offset: { type: string }\n");

    let (_, stderr) = keel_run(
        &home,
        &pi,
        &[
            "-i",
            "area=two words",
            "--ticket",
            "say \"hi\" for $5 `id` it's",
            "--offset",
            "-5",
        ],
    );

    assert!(
        stderr.contains(
            "\n  keel run minimal -i area='two words' \
             -i ticket='say \"hi\" for $5 `id` it'\\''s' -i offset=-5\n"
        ),
        "{stderr}"
    );
}

#[test]
fn run_takes_an_attached_i_value_after_the_name() {
    let (_tmp, home, pi) = cli_home("");

    let (code, stderr) = keel_run(&home, &pi, &["-iticket=A-1"]);

    assert!(
        !stderr.contains("unexpected argument") && !stderr.contains("needs the input"),
        "{code:?}: {stderr}"
    );
    assert!(home.join("history").exists(), "the run started: {stderr}");
}

#[test]
fn a_mistyped_run_option_keeps_clap_s_error_and_its_hint() {
    let (_tmp, home, pi) = cli_home("");

    for args in [
        &["--formt", "json", "-i", "ticket=X"][..],
        &["--version"][..],
    ] {
        let (code, stderr) = keel_run(&home, &pi, args);

        assert_eq!(code, Some(2), "{args:?}: {stderr}");
        assert!(
            stderr.contains("error: unexpected argument '--"),
            "{args:?}: {stderr}"
        );
    }
    let (_, stderr) = keel_run(&home, &pi, &["--formt", "json"]);
    assert!(
        stderr.contains("a similar argument exists: '--format'"),
        "{stderr}"
    );
}

#[test]
fn a_stray_word_wins_over_an_input_passed_as_a_flag() {
    let (_tmp, home, pi) = cli_home("");

    let (code, stderr) = keel_run(&home, &pi, &["--ticket", "A-1", "now"]);

    assert_eq!(code, Some(1), "{stderr}");
    assert_eq!(
        stderr,
        format!("keel: unexpected argument 'now'{MINIMAL_USAGE}")
    );
}

#[test]
fn an_input_passed_as_a_flag_to_an_unknown_workflow_says_it_is_not_found() {
    let (_tmp, home, _pi) = cli_home("");

    let (code, stderr) = keel(&home, &["run", "nope", "--ticket", "x"]);

    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("workflow 'nope' not found"), "{stderr}");
}

#[test]
fn other_commands_keep_clap_s_error_for_an_unknown_option() {
    let (_tmp, home, _pi) = cli_home("");

    let (code, stderr) = keel(&home, &["graph", "minimal", "--ticket", "x"]);

    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("error: unexpected argument '--ticket'"),
        "{stderr}"
    );
}

#[test]
fn run_with_an_extra_word_names_it_and_shows_the_usage() {
    let (_tmp, home, pi) = cli_home("");

    let (code, stderr) = keel_run(&home, &pi, &["-i", "ticket=A-1", "now"]);

    assert_eq!(code, Some(1), "{stderr}");
    assert_eq!(
        stderr,
        format!("keel: unexpected argument 'now'{MINIMAL_USAGE}")
    );
}

#[test]
fn the_prompt_asks_each_missing_input_again_while_its_answer_is_empty() {
    let (_tmp, home, _pi) = cli_home("  area: { type: string }\n  size: { type: string }\n");
    let lw = load_workflow_dir(&home.join("workflows/minimal"), None).unwrap();
    let given = vec![("size".to_string(), "m".to_string())];
    let mut input = std::io::Cursor::new("\n  \nnorth\nA 1\n");
    let mut out = Vec::new();

    let inputs = cli_inputs(&lw, given, Some((&mut input, &mut out))).unwrap();

    assert_eq!(
        inputs,
        vec![
            ("size".to_string(), "m".to_string()),
            ("area".to_string(), "north".to_string()),
            ("ticket".to_string(), "A 1".to_string()),
        ]
    );
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "area (string): area (string): area (string): ticket (string, the ticket): "
    );
}

#[test]
fn the_prompt_gives_up_at_the_end_of_input_with_the_missing_input_error() {
    let (_tmp, home, _pi) = cli_home("");
    let lw = load_workflow_dir(&home.join("workflows/minimal"), None).unwrap();
    let mut input = std::io::Cursor::new("");
    let mut out = Vec::new();

    let err = cli_inputs(&lw, vec![], Some((&mut input, &mut out))).unwrap_err();

    assert_eq!(
        err.to_string(),
        format!(
            "minimal needs the input 'ticket' (no default){}",
            MINIMAL_USAGE.trim_end()
        )
    );
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "ticket (string, the ticket): \n"
    );
}

#[test]
fn run_unhandled_exit_pauses_with_code_2() {
    let (tmp, wf_dir) = fixture("loopdemo");
    // count exits 1 (unmapped) → failed → unhandled → waiting_human.
    std::fs::write(wf_dir.join("nodes/count/run.sh"), "exit 1\n").unwrap();
    let home = tmp.as_ref().join("home");
    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let result = run_workflow(
        &lw,
        wf_dir.as_path(),
        &home,
        vec![("ticket".into(), "KEEL-9".into())],
        Some(&pi),
        Format::Text,
    )
    .unwrap();
    assert_eq!(result.status, RunStatus::WaitingHuman);
    assert_eq!(result.code, 2);
    let store = RunStore::open(&home, &result.run_id).unwrap();
    let events = store.events().unwrap();
    assert!(events.iter().any(|e| matches!(
        e,
        Event::RunPaused {
            reason: RunStatus::WaitingHuman,
            ..
        }
    )));
}

#[test]
fn run_records_the_launch_directory_not_the_workflow_folder() {
    let (tmp, wf_dir) = fixture("loopdemo");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let home = tmp.as_ref().join("home");
    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let result = run_workflow(
        &lw,
        &launch,
        &home,
        vec![("ticket".into(), "KEEL-9".into())],
        Some(&pi),
        Format::Text,
    )
    .unwrap();
    assert_eq!(result.status, RunStatus::Succeeded);
    let store = RunStore::open(&home, &result.run_id).unwrap();
    assert_eq!(store.launch_dir().unwrap(), launch);
    // The marker step touches $KEEL_WORKDIR/marker: steps ran in the launch
    // directory, not in the workflow folder.
    assert!(
        launch.join("marker").is_file(),
        "steps ran in the launch directory"
    );
    assert!(
        !wf_dir.join("marker").exists(),
        "not in the workflow folder"
    );
}

/// The loopdemo fixture with the loop agent's (`i`, node `iter`) body
/// replaced by `body`; runs it and returns (tmp, home, result).
fn run_loopdemo_with_iter_body(body: &str) -> (TempDir, PathBuf, keel::commands::run::RunResult) {
    let (tmp, wf_dir) = fixture("loopdemo");
    common::write_node(
        &wf_dir,
        "iter",
        &format!(
            "---\ntype: agent\ninputs: {{}}\nexits: [done]\noutput_schema: {{ type: object }}\n---\n{body}\n"
        ),
    );
    let home = tmp.as_ref().join("home");
    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let result = run_workflow(
        &lw,
        &wf_dir,
        &home,
        vec![("ticket".into(), "KEEL-9".into())],
        Some(&pi),
        Format::Text,
    )
    .unwrap();
    (tmp, home, result)
}

#[test]
fn a_loop_agent_body_sees_the_loop_context() {
    // The marker step retries once: the body renders on iterations 1 and 2.
    let (tmp, _home, result) = run_loopdemo_with_iter_body("Iteration {{ loop.iteration }}.");
    assert_eq!(result.status, RunStatus::Succeeded);
    let log = std::fs::read_to_string(tmp.as_ref().join("bin/pi.log")).unwrap();
    assert!(
        log.contains("Iteration 1.") && log.contains("Iteration 2."),
        "pi log: {log}"
    );
}

#[test]
fn run_pi_retry_after_failed_first_attempt() {
    let (tmp, wf_dir) = fixture("loopdemo");
    let home = tmp.as_ref().join("home");
    // fail_first: the first agent invocation ends without a submit; the
    // runner retries in the same session and succeeds.
    let pi = fake_pi(&tmp.as_ref().join("bin"), true);
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let result = run_workflow(
        &lw,
        wf_dir.as_path(),
        &home,
        vec![("ticket".into(), "KEEL-9".into())],
        Some(&pi),
        Format::Text,
    )
    .unwrap();
    assert_eq!(result.status, RunStatus::Succeeded, "retry recovered");
    let log = std::fs::read_to_string(tmp.as_ref().join("bin/pi.log")).unwrap();
    // The say step ran twice: the first attempt without a submit, the
    // retry with the "finish the task" prompt (both logged; the retry
    // prompt differs from the rendered body).
    let say_first = log.lines().filter(|l| l.contains("Say something")).count();
    let say_retry = log
        .lines()
        .filter(|l| l.contains("without a valid keel_submit"))
        .count();
    assert_eq!(say_first, 1, "first attempt used the rendered body");
    assert_eq!(say_retry, 1, "retry used the retry prompt");
}

/// Run the `workdir` fixture from a fresh launch directory, after `edit`
/// changes the copied workflow folder; returns (tmp, canonical launch dir,
/// home, result).
fn run_workdir_fixture(
    edit: impl FnOnce(&Path),
) -> (TempDir, PathBuf, PathBuf, keel::commands::run::RunResult) {
    let (tmp, wf_dir) = fixture("workdir");
    edit(&wf_dir);
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let launch = launch.canonicalize().unwrap();
    let home = tmp.as_ref().join("home");
    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let result = run_workflow(&lw, &launch, &home, vec![], Some(&pi), Format::Text).unwrap();
    (tmp, launch, home, result)
}

/// The `say` step's output.json `error`, and whether pi was ever launched.
fn say_error_and_pi_ran(tmp: &TempDir, home: &Path, run_id: &str) -> (String, bool) {
    let store = RunStore::open(home, run_id).unwrap();
    let output: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(store.steps_dir("say", 0).join("output.json")).unwrap(),
    )
    .unwrap();
    let log = std::fs::read_to_string(tmp.as_ref().join("bin/pi.log")).unwrap_or_default();
    (
        output["error"].as_str().unwrap_or_default().to_string(),
        log.contains("Work in"),
    )
}

/// Replace the script of the copied fixture's setup node, keeping its
/// contract (exit codes, JSON output, schema) in the fixture alone.
/// `run` is the shell command as written.
fn set_setup_run(wf_dir: &Path, run: &str) {
    std::fs::write(wf_dir.join("nodes/setup/run.sh"), format!("{run}\n")).unwrap();
}

/// Add an approval step `gate` after `build`, with one input `spec` fed
/// by `spec_template`; the setup output schema gains an optional `note`.
fn add_gate_with_spec(wf: &Path, spec_template: &str) {
    common::write_node(
        wf,
        "gate",
        "---\ntype: approval\ninputs:\n  spec: { type: string }\n---\nReview {{ inputs.spec }}\n",
    );
    edit_file(wf, "nodes/setup/NODE.md", |b| {
        b.replace(
            "properties: { dir: { type: string } }",
            "properties: { dir: { type: string }, note: { type: string } }",
        )
    });
    edit_file(wf, "workflow.yaml", |b| {
        format!(
            "{b}  - id: gate\n    uses: gate\n    needs: [build]\n    with: {{ spec: \"{spec_template}\" }}\n"
        )
    });
}

#[test]
fn steps_after_the_workdir_producer_run_in_the_directory_it_returns() {
    let (tmp, launch, _home, result) = run_workdir_fixture(|_| {});
    assert_eq!(result.status, RunStatus::Succeeded);
    let inner = launch.join("inner");
    // setup ran in the launch dir (it created inner/ there); the loop body
    // after it ran inside inner/.
    assert!(
        inner.join("marker").is_file(),
        "loop body ran in the workdir"
    );
    assert!(
        !launch.join("marker").exists(),
        "nothing ran in the launch dir after setup"
    );
    // The agent's prompt sees run.workdir as the directory it runs in.
    let log = std::fs::read_to_string(tmp.as_ref().join("bin/pi.log")).unwrap();
    assert!(
        log.contains(&format!("Work in {}", inner.display())),
        "pi log: {log}"
    );
}

#[test]
fn with_sees_run_workdir_as_the_steps_own_directory() {
    // The fixture's loop body writes its `with: { dir: "{{ run.workdir }}" }`.
    let (_tmp, launch, _home, result) = run_workdir_fixture(|_| {});
    assert_eq!(result.status, RunStatus::Succeeded);
    let inner = launch.join("inner");
    assert_eq!(
        std::fs::read_to_string(inner.join("with-dir")).unwrap(),
        inner.display().to_string()
    );
}

#[test]
fn an_approval_message_sees_run_workdir_as_its_own_directory() {
    let (_tmp, launch, home, result) = run_workdir_fixture(|wf| {
        common::write_node(
            wf,
            "gate",
            "---\ntype: approval\ninputs: {}\n---\nReview {{ run.workdir }}\n",
        );
        edit_file(wf, "workflow.yaml", |b| {
            format!("{b}  - id: gate\n    uses: gate\n    needs: [build]\n")
        });
    });
    assert_eq!(result.status, RunStatus::WaitingInput);
    let store = RunStore::open(&home, &result.run_id).unwrap();
    let message = store
        .events()
        .unwrap()
        .into_iter()
        .find_map(|e| match e {
            Event::StepMessage { step, text } if step == "gate" => Some(text),
            _ => None,
        })
        .expect("gate parked with its message");
    assert_eq!(
        message.trim(),
        format!("Review {}", launch.join("inner").display())
    );
}

#[test]
fn an_approval_message_renders_the_steps_inputs() {
    let (_tmp, launch, home, result) =
        run_workdir_fixture(|wf| add_gate_with_spec(wf, "{{ steps.setup.output.dir }}/spec.md"));
    assert_eq!(result.status, RunStatus::WaitingInput);
    let message = RunStore::open(&home, &result.run_id)
        .unwrap()
        .events()
        .unwrap()
        .into_iter()
        .find_map(|e| match e {
            Event::StepMessage { step, text } if step == "gate" => Some(text),
            _ => None,
        })
        .expect("gate parked with its message");
    assert_eq!(
        message.trim(),
        format!("Review {}/spec.md", launch.join("inner").display())
    );
}

#[test]
fn a_with_that_fails_to_render_at_run_time_fails_the_step() {
    // `note` is declared (validate passes) but setup never outputs it.
    let (tmp, _launch, home, result) =
        run_workdir_fixture(|wf| add_gate_with_spec(wf, "{{ steps.setup.output.note }}"));
    assert_eq!(result.status, RunStatus::WaitingHuman);
    let store = RunStore::open(&home, &result.run_id).unwrap();
    assert_eq!(
        store.read_state().unwrap()["steps"]["gate"]["exit"],
        json!("failed")
    );
    let output: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(store.steps_dir("gate", 0).join("output.json")).unwrap(),
    )
    .unwrap();
    let error = output["error"].as_str().unwrap_or_default();
    let workflow_yaml = tmp.as_ref().join("workdir/workflow.yaml");
    assert!(
        error.starts_with(&format!("{}:steps.gate.with: ", workflow_yaml.display())),
        "error: {error}"
    );
    assert!(
        !store
            .events()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Event::StepMessage { .. })),
        "no approval was asked with an empty message"
    );
}

#[test]
fn a_relative_workdir_resolves_against_the_launch_directory() {
    let (_tmp, launch, _home, result) = run_workdir_fixture(|wf| {
        set_setup_run(wf, r#"mkdir -p inner && printf '{"dir":"inner"}'"#);
    });
    assert_eq!(result.status, RunStatus::Succeeded);
    assert!(
        launch.join("inner/marker").is_file(),
        "\"inner\" resolved against the launch dir"
    );
}

#[test]
fn steps_the_workdir_producer_depends_on_run_in_the_launch_directory() {
    // setup needs a loop: the loop's body runs before the workdir exists.
    let (_tmp, launch, _home, result) = run_workdir_fixture(|wf| {
        edit_file(wf, "workflow.yaml", |b| {
            b.replace(
                "  - id: setup\n    uses: setup\n",
                "  - id: prep\n    loop:\n      max_iterations: 1\n      until: steps.pre.exit == 'done'\n      steps:\n        - id: pre\n          uses: touch\n  - id: setup\n    uses: setup\n    needs: [prep]\n",
            )
        });
    });
    assert_eq!(result.status, RunStatus::Succeeded);
    assert!(
        launch.join("marker").is_file(),
        "the body setup depends on ran in the launch dir"
    );
    assert!(launch.join("inner/marker").is_file());
}

#[test]
fn a_skipped_workdir_producer_fails_the_steps_that_need_its_directory() {
    let (tmp, _launch, home, result) = run_workdir_fixture(|wf| {
        edit_file(wf, "workflow.yaml", |b| {
            b.replace(
                "    uses: setup\n",
                "    uses: setup\n    when: \"1 == 2\"\n",
            )
            .replace(
                "    uses: say\n    needs: [setup]\n",
                "    uses: say\n    needs: [setup]\n    when: steps.setup.exit == 'skipped'\n",
            )
        });
    });
    assert_eq!(result.status, RunStatus::WaitingHuman);
    let (error, pi_ran) = say_error_and_pi_ran(&tmp, &home, &result.run_id);
    assert!(error.contains("workdir"), "error: {error}");
    assert!(!pi_ran, "no fallback to the launch dir");
}

#[test]
fn a_workdir_that_does_not_exist_fails_the_step() {
    let (tmp, _launch, home, result) = run_workdir_fixture(|wf| {
        set_setup_run(wf, r#"printf '{"dir":"/nonexistent/keel-workdir"}'"#);
    });
    assert_eq!(result.status, RunStatus::WaitingHuman);
    let state = RunStore::open(&home, &result.run_id)
        .unwrap()
        .read_state()
        .unwrap();
    assert_eq!(state["steps"]["say"]["exit"], json!("failed"));
    let (error, pi_ran) = say_error_and_pi_ran(&tmp, &home, &result.run_id);
    assert!(
        error.contains("workdir")
            && error.contains("/nonexistent/keel-workdir")
            && error.contains("does not exist"),
        "error: {error}"
    );
    assert!(
        !pi_ran,
        "no fallback: the agent was never launched anywhere"
    );
}

#[test]
fn an_empty_workdir_fails_the_step() {
    let (tmp, _launch, home, result) = run_workdir_fixture(|wf| {
        set_setup_run(wf, r#"printf '{"dir":""}'"#);
    });
    assert_eq!(result.status, RunStatus::WaitingHuman);
    let (error, _) = say_error_and_pi_ran(&tmp, &home, &result.run_id);
    assert!(
        error.contains("workdir") && error.contains("empty"),
        "error: {error}"
    );
}

#[test]
fn cmd_run_reports_exit_code_2_on_pause() {
    // cmd_run is the cwd-resolving wrapper; drive it with KEEL_HOME set to
    // a temp home and cwd inside a project .keel. No real pi needed (workflow
    // pauses before any agent step: count fails first). Env mutation is
    // unsafe in edition 2024: this test pins the wrapper's wiring; the
    // pause semantics are covered by run_unhandled_exit_pauses_with_code_2.
    // (Serializing env tests across the whole binary is not worth it here.)
    let (tmp, wf_dir) = fixture("loopdemo");
    std::fs::write(wf_dir.join("nodes/count/run.sh"), "exit 1\n").unwrap();
    let project = tmp.as_ref().join("project");
    std::fs::create_dir_all(project.join(".keel/workflows")).unwrap();
    copy_dir(&wf_dir, &project.join(".keel/workflows/loopdemo"));

    let home = tmp.as_ref().join("home");
    // A stub pi: the version check runs before anything else, and the host
    // may have no pi, or an older one.
    let pi = tmp.as_ref().join("pi");
    std::fs::write(&pi, "#!/bin/sh\necho 1.7.0\n").unwrap();
    common::make_executable(&pi);
    // SAFETY: the only test in this binary touching process env; cargo runs
    // test binaries with default parallelism, so this is a known sharp
    // edge — accepted for one wiring test.
    unsafe {
        std::env::set_var("KEEL_HOME", &home);
    }
    let cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(&project).unwrap();
    let code = cmd_run(
        "loopdemo",
        vec!["ticket=KEEL-9".into()],
        Some(pi),
        Format::Text,
    )
    .unwrap();
    std::env::set_current_dir(cwd).unwrap();
    unsafe {
        std::env::remove_var("KEEL_HOME");
    }
    assert_eq!(code, 2);
}

/// The loopdemo fixture with an extra workflow input `n: { type: integer }`.
fn loopdemo_with_integer_input() -> (common::TempDir, std::path::PathBuf) {
    let (tmp, wf_dir) = fixture("loopdemo");
    common::edit_file(&wf_dir, "workflow.yaml", |b| {
        b.replacen(
            "inputs:\n",
            "inputs:\n  n: { type: integer, default: 1 }\n",
            1,
        )
    });
    (tmp, wf_dir)
}

#[test]
fn a_typed_input_is_read_as_json_and_checked_against_its_schema() {
    let (tmp, wf_dir) = loopdemo_with_integer_input();
    let home = tmp.as_ref().join("home");
    let pi = fake_pi(&tmp.as_ref().join("bin"), false);
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let inputs = vec![
        ("ticket".into(), "KEEL-1".into()),
        ("n".into(), "abc".into()),
    ];
    let err = run_workflow(
        &lw,
        wf_dir.as_path(),
        &home,
        inputs,
        Some(&pi),
        Format::Text,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("workflow.yaml:inputs.n: "), "err: {err}");
    assert!(!home.join("history").exists(), "no run is created");

    let inputs = vec![("ticket".into(), "KEEL-1".into()), ("n".into(), "5".into())];
    let result = run_workflow(
        &lw,
        wf_dir.as_path(),
        &home,
        inputs,
        Some(&pi),
        Format::Text,
    )
    .unwrap();
    let store = keel::run_store::RunStore::open(&home, &result.run_id).unwrap();
    assert_eq!(
        store.read_state().unwrap()["inputs"]["n"],
        serde_json::json!(5)
    );
}

/// A schema with no `type` still reads a string given as JSON: the
/// validation of the schema itself (it must declare a type) reports the
/// input, not `resolve_inputs`' schema check.
#[test]
fn an_input_without_a_declared_type_is_read_as_json_and_rejected_by_validation() {
    let (tmp, wf_dir) = fixture("loopdemo");
    common::edit_file(&wf_dir, "workflow.yaml", |b| {
        b.replacen("inputs:\n", "inputs:\n  n: { enum: [1, 2] }\n", 1)
    });
    let home = tmp.as_ref().join("home");
    let lw = load_workflow_dir(&wf_dir, None).unwrap();
    let err = run_workflow(
        &lw,
        wf_dir.as_path(),
        &home,
        vec![("ticket".into(), "KEEL-1".into()), ("n".into(), "1".into())],
        None,
        Format::Text,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("1 validation issue(s) in workflow 'loopdemo'"),
        "err: {err}"
    );
    assert!(
        !err.contains("workflow.yaml:inputs.n: "),
        "resolve_inputs did not parse the value as JSON: {err}"
    );
    assert!(!home.join("history").exists(), "no run is created");
}
