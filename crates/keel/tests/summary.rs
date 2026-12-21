//! `--format json`: the run summary object and the runs list, built from
//! the stored run, and the binary printing only that object.

mod common;

use common::{TempDir, make_executable, write_node, write_script_node};
use keel::commands::Format;
use keel::commands::run::run_workflow;
use keel::commands::summary::{run_summary, runs_list};
use keel::loader::load_workflow_dir;
use keel::run_store::RunStore;
use serde_json::json;
use std::path::{Path, PathBuf};

/// `$KEEL_HOME/workflows/gated`: `prep` (a json script printing {"n": 1})
/// then the approval `gate` with exits [done, rework].
fn gate_wf(home: &Path) -> PathBuf {
    let wf = home.join("workflows").join("gated");
    std::fs::create_dir_all(&wf).unwrap();
    std::fs::write(
        wf.join("workflow.yaml"),
        "steps:\n  - id: prep\n    uses: prep\n  - id: gate\n    uses: gate\n    needs: [prep]\n",
    )
    .unwrap();
    write_script_node(
        &wf,
        "prep",
        "echo '{\"n\": 1}'",
        "output_format: json\noutput_schema: { type: object }\n",
    );
    write_node(
        &wf,
        "gate",
        "---\ntype: approval\nexits: [done, rework]\n---\nCheck prep.\n",
    );
    wf
}

#[test]
fn run_summary_reports_steps_outputs_and_awaiting_approvals() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let lw = load_workflow_dir(&gate_wf(&home), None).unwrap();
    let result = run_workflow(&lw, &launch, &home, vec![], None, Format::Json).unwrap();
    assert_eq!(result.code, 2);

    let store = RunStore::open(&home, &result.run_id).unwrap();
    let s = run_summary(&store, &lw).unwrap();
    assert_eq!(s["run_id"], json!(result.run_id));
    assert_eq!(s["workflow"], json!("gated"));
    assert_eq!(s["status"], json!("waiting_input"));
    assert_eq!(s["run_dir"], json!(store.root.display().to_string()));
    assert_eq!(
        s["artifacts"],
        json!(store.artifacts().display().to_string())
    );
    assert_eq!(s["steps"]["prep"]["exit"], json!("done"));
    assert_eq!(s["steps"]["prep"]["iteration"], json!(0));
    assert_eq!(s["steps"]["prep"]["output"], json!({ "n": 1 }));
    // The loader trims the end of a node body (loader.rs, split_frontmatter).
    assert_eq!(
        s["awaiting"],
        json!([{ "step": "gate", "kind": "approval", "message": "Check prep.", "exits": ["done", "rework"] }])
    );
}

#[test]
fn run_summary_has_no_awaiting_steps_once_the_run_succeeded() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = home.join("workflows").join("plain");
    std::fs::create_dir_all(&wf).unwrap();
    std::fs::write(wf.join("workflow.yaml"), "steps:\n  - id: a\n    uses: a\n").unwrap();
    write_script_node(&wf, "a", "true", "");
    let lw = load_workflow_dir(&wf, None).unwrap();
    let result = run_workflow(&lw, &launch, &home, vec![], None, Format::Json).unwrap();
    assert_eq!(result.code, 0);

    let s = run_summary(&RunStore::open(&home, &result.run_id).unwrap(), &lw).unwrap();
    assert_eq!(s["status"], json!("succeeded"));
    assert_eq!(s["awaiting"], json!([]));
    assert_eq!(
        s["steps"]["a"]["output"],
        json!({ "stdout": "", "stderr": "" })
    );
}

#[test]
fn runs_list_is_empty_without_runs() {
    let tmp = TempDir::new();
    assert_eq!(runs_list(tmp.as_ref(), None).unwrap(), json!([]));
}

#[test]
fn runs_list_has_one_entry_per_run() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let lw = load_workflow_dir(&gate_wf(&home), None).unwrap();
    let result = run_workflow(&lw, &launch, &home, vec![], None, Format::Json).unwrap();

    let list = runs_list(&home, None).unwrap();
    let runs = list.as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["run_id"], json!(result.run_id));
    assert_eq!(runs[0]["workflow"], json!("gated"));
    assert_eq!(runs[0]["status"], json!("waiting_input"));
    assert!(
        runs[0]["started_at"]
            .as_str()
            .is_some_and(|t| t.contains('T')),
        "{list}"
    );
    assert!(runs[0]["cost_usd"].is_number(), "{list}");
    // An unfinished run (waiting_input) has no duration; its launch
    // dir is the one recorded in state.json.
    assert_eq!(runs[0]["duration_ms"], json!(null));
    let state: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(home.join("history").join(&result.run_id).join("state.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(runs[0]["launch_dir"], state["launch_dir"]);
}

#[test]
fn keel_run_format_json_prints_only_the_summary() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    gate_wf(&home);
    let pi = tmp.as_ref().join("pi");
    std::fs::write(&pi, "#!/bin/sh\necho 1.7.0\n").unwrap();
    make_executable(&pi);

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["run", "gated", "--format", "json", "--pi-bin"])
        .arg(&pi)
        .env("KEEL_HOME", &home)
        .current_dir(&launch)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout is one JSON document");
    assert_eq!(s["status"], json!("waiting_input"));
    assert_eq!(s["awaiting"][0]["step"], json!("gate"));
}

/// A fake pi that only answers `--version` (no agent node runs).
fn version_only_pi(dir: &Path) -> PathBuf {
    let pi = dir.join("pi");
    std::fs::write(&pi, "#!/bin/sh\necho 1.7.0\n").unwrap();
    make_executable(&pi);
    pi
}

/// Run the keel binary in `launch` with `$KEEL_HOME` = `home`.
fn keel(home: &Path, launch: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(args)
        .env("KEEL_HOME", home)
        .current_dir(launch)
        .output()
        .unwrap()
}

/// All of stdout as one JSON document.
fn json_stdout(out: &std::process::Output) -> serde_json::Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON document ({e}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

#[test]
fn approve_runs_and_runs_show_format_json_print_only_their_document() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    gate_wf(&home);
    let pi = version_only_pi(tmp.as_ref());
    let pi = pi.to_str().unwrap();

    let run = keel(
        &home,
        &launch,
        &["run", "gated", "--format", "json", "--pi-bin", pi],
    );
    let run_id = json_stdout(&run)["run_id"].as_str().unwrap().to_string();

    // A second run, launched from another folder.
    let other = tmp.as_ref().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let other_run = keel(
        &home,
        &other,
        &["run", "gated", "--format", "json", "--pi-bin", pi],
    );
    let other_id = json_stdout(&other_run)["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    // `keel runs` lists the folder's runs only; `--all` every run.
    let list = json_stdout(&keel(&home, &launch, &["runs", "--format", "json"]));
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["run_id"], json!(run_id));
    let all = json_stdout(&keel(
        &home,
        &launch,
        &["runs", "--all", "--format", "json"],
    ));
    assert_eq!(all.as_array().unwrap().len(), 2, "{all}");

    let text = keel(&home, &launch, &["runs", "--all"]);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.lines().next().unwrap().contains("LAUNCH DIR"),
        "{text}"
    );
    assert!(text.contains(&run_id) && text.contains(&other_id), "{text}");
    // Plain `keel runs` (text) from the first folder: its run only, and
    // no launch dir column.
    let folder_text = keel(&home, &launch, &["runs"]);
    let folder_text = String::from_utf8_lossy(&folder_text.stdout);
    assert!(
        !folder_text.lines().next().unwrap().contains("LAUNCH DIR"),
        "{folder_text}"
    );
    assert!(
        folder_text.contains(&run_id) && !folder_text.contains(&other_id),
        "{folder_text}"
    );

    // An empty folder: exactly the where-to-find message, the path as
    // the binary's current_dir() reports it (canonicalized).
    let empty = tmp.as_ref().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let none = keel(&home, &empty, &["runs"]);
    let none = String::from_utf8_lossy(&none.stdout);
    let shown = empty.canonicalize().unwrap().display().to_string();
    assert_eq!(
        none,
        format!("no runs in {shown} (keel runs --all lists every run)\n")
    );

    let show = keel(&home, &launch, &["runs-show", &run_id, "--format", "json"]);
    assert_eq!(json_stdout(&show)["status"], json!("waiting_input"));

    // Nothing consumes `rework` in this workflow: the run parks for a human.
    let approve = keel(
        &home,
        &launch,
        &["approve", &run_id, "--exit", "rework", "--format", "json"],
    );
    assert_eq!(
        approve.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&approve.stderr)
    );
    let s = json_stdout(&approve);
    assert_eq!(s["status"], json!("waiting_human"));
    assert_eq!(s["steps"]["gate"]["exit"], json!("rework"));
}

#[test]
fn reject_and_resume_format_json_print_only_their_document() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = gate_wf(&home);
    write_node(&wf, "gate", "---\ntype: approval\n---\nCheck prep.\n");
    let pi = version_only_pi(tmp.as_ref());
    let pi = pi.to_str().unwrap();

    let run = keel(
        &home,
        &launch,
        &["run", "gated", "--format", "json", "--pi-bin", pi],
    );
    let run_id = json_stdout(&run)["run_id"].as_str().unwrap().to_string();

    let reject = keel(&home, &launch, &["reject", &run_id, "--format", "json"]);
    assert_eq!(
        json_stdout(&reject)["steps"]["gate"]["exit"],
        json!("rejected")
    );

    let resume = keel(
        &home,
        &launch,
        &[
            "resume", &run_id, "--from", "prep", "--format", "json", "--pi-bin", pi,
        ],
    );
    assert_eq!(json_stdout(&resume)["status"], json!("waiting_input"));
}

#[test]
fn run_format_json_puts_validation_issues_on_stderr_and_nothing_on_stdout() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = gate_wf(&home);
    std::fs::write(
        wf.join("workflow.yaml"),
        "steps:\n  - id: prep\n    uses: nope\n",
    )
    .unwrap();
    let pi = version_only_pi(tmp.as_ref());

    let out = keel(
        &home,
        &launch,
        &[
            "run",
            "gated",
            "--format",
            "json",
            "--pi-bin",
            pi.to_str().unwrap(),
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(
        out.stdout.is_empty(),
        "stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("uses references unknown node 'nope'"),
        "{stderr}"
    );
}

#[test]
fn the_text_summary_shows_a_parked_approval_as_awaiting() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    gate_wf(&home);
    let pi = version_only_pi(tmp.as_ref());

    let out = keel(
        &home,
        &launch,
        &["run", "gated", "--pi-bin", pi.to_str().unwrap()],
    );
    assert_eq!(
        out.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("\n  waiting     gate\n"), "{stderr}");
    assert!(stderr.contains("\n  continue    keel approve "), "{stderr}");
}

/// The run id after `keel runs-show ` on the summary's `details` line.
fn run_id_in(stderr: &str) -> String {
    stderr
        .lines()
        .find(|l| l.contains("keel runs-show "))
        .and_then(|l| l.split("keel runs-show ").nth(1))
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_default()
        .to_string()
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

/// The stderr and stdout of `keel run <wf>` in `launch`, after checking it
/// exited `code`.
fn run_text(home: &Path, launch: &Path, pi: &Path, wf: &str, code: i32) -> (String, String) {
    let out = keel(home, launch, &["run", wf, "--pi-bin", pi.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(code), "{stdout}{stderr}");
    (stderr, stdout)
}

#[test]
fn progress_names_each_step_on_stderr_as_it_starts_and_ends_leaving_skipped_ones_out() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    shape_wf(&home);
    let pi = version_only_pi(tmp.as_ref());

    let (stderr, stdout) = run_text(&home, &launch, &pi, "shape", 0);

    // Instant steps (<2 s) print nothing: the foreach and loop say when
    // they start and end, and nothing between.
    assert!(stderr.contains("⇉ each · 3 items\n"), "{stderr}");
    assert!(stderr.contains("⟳ again\n"), "{stderr}");
    // `extra` is skipped on iteration 2: no line.
    assert!(!stderr.contains("extra #2"), "{stderr}");
    // Progress is not repeated on stdout as a per-step tree.
    assert!(!stdout.contains("zz-start"), "{stdout}");
}

#[test]
fn the_header_counts_declared_steps_once_skipping_loop_and_foreach_containers() {
    // `shape`: zz-start, item (in each), check and extra (in again's
    // body), write — five script steps; `each` and `again` are
    // containers with no kind of their own.
    let tmp = TempDir::new();
    let (home, launch) = (tmp.as_ref().join("home"), tmp.as_ref().join("launch"));
    std::fs::create_dir_all(&launch).unwrap();
    shape_wf(&home);
    let pi = version_only_pi(tmp.as_ref());

    let (stderr, _) = run_text(&home, &launch, &pi, "shape", 0);

    assert!(
        stderr.contains("\n  5 steps (5 script)\n"),
        "kinds must add up to the count: {stderr}"
    );
}

/// `$KEEL_HOME/workflows/<name>`: the agent steps `steps` declares, all
/// using the one agent node `work`, under `defaults.model`
/// `example/dedicated/org/MDL-5.3-ABCdef`; a step's own `model:` names
/// another.
fn models_wf(home: &Path, name: &str, steps: &str) -> PathBuf {
    let wf = common::write_workflow(
        home,
        name,
        &format!("defaults:\n  model: example/dedicated/org/MDL-5.3-ABCdef\nsteps:\n{steps}"),
    );
    write_node(&wf, "work", "---\ntype: agent\ninputs: {}\n---\nWork.\n");
    wf
}

#[test]
fn the_header_lists_the_runs_distinct_models() {
    // The header is printed before any step runs, so what its line 2
    // says depends on the workflow alone; the agents fail to submit
    // with this pi, which does not matter here.
    let tmp = TempDir::new();
    let (home, launch) = (tmp.as_ref().join("home"), tmp.as_ref().join("launch"));
    std::fs::create_dir_all(&launch).unwrap();
    models_wf(&home, "solo", "  - id: main\n    uses: work\n");
    models_wf(
        &home,
        "pair",
        "  - id: alt\n    uses: work\n    model: anthropic/claude-haiku-4-5\n  - id: main\n    uses: work\n",
    );
    models_wf(
        &home,
        "crowd",
        "  - id: alt\n    uses: work\n    model: anthropic/claude-haiku-4-5\n  - id: main\n    uses: work\n  - id: third\n    uses: work\n    model: openai/gpt-5.3\n",
    );
    let pi = version_only_pi(tmp.as_ref());

    // One model: named alone, shortened to its last segment.
    let (solo, _) = run_text(&home, &launch, &pi, "solo", 2);
    assert!(solo.starts_with("▶ solo · run solo-"), "{solo}");
    assert!(
        solo.contains("\n  1 step (1 agent) · MDL-5.3-ABCdef\n"),
        "{solo}"
    );

    // Two: `defaults.model` first wherever it appeared, then the rest.
    let (pair, _) = run_text(&home, &launch, &pi, "pair", 2);
    assert!(
        pair.contains("\n  2 steps (2 agent) · MDL-5.3-ABCdef + claude-haiku-4-5\n"),
        "{pair}"
    );

    // Past two: the first and how many more.
    let (crowd, _) = run_text(&home, &launch, &pi, "crowd", 2);
    assert!(
        crowd.contains("\n  3 steps (3 agent) · MDL-5.3-ABCdef + 2 more\n"),
        "{crowd}"
    );

    // `--verbose` ends line 2.
    let out = keel(
        &home,
        &launch,
        &["run", "solo", "--verbose", "--pi-bin", pi.to_str().unwrap()],
    );
    let verbose = String::from_utf8_lossy(&out.stderr);
    assert!(
        verbose.contains("\n  1 step (1 agent) · MDL-5.3-ABCdef · verbose\n"),
        "{verbose}"
    );

    // A script-only workflow names no model, `defaults.model` or not:
    // line 2 ends at the kinds.
    let scripts = common::write_workflow(
        &home,
        "scripts",
        "defaults:\n  model: example/dedicated/org/MDL-5.3-ABCdef\nsteps:\n  - id: only\n    uses: ok\n",
    );
    write_script_node(&scripts, "ok", "true", "");
    let (plain, _) = run_text(&home, &launch, &pi, "scripts", 0);
    assert!(
        plain.contains("\n  1 step (1 script)\n"),
        "no agent step, no models segment: {plain}"
    );

    // Every agent overrides the default: the default stays out — line 2
    // names the model the steps actually use.
    models_wf(
        &home,
        "allover",
        "  - id: main\n    uses: work\n    model: anthropic/claude-haiku-4-5\n",
    );
    let (allover, _) = run_text(&home, &launch, &pi, "allover", 2);
    assert!(
        allover.contains("\n  1 step (1 agent) · claude-haiku-4-5\n"),
        "an unused default is not listed: {allover}"
    );
}

#[test]
fn the_summarys_first_line_pins_the_status_duration_and_cost_without_tokens() {
    let tmp = TempDir::new();
    let (home, launch) = (tmp.as_ref().join("home"), tmp.as_ref().join("launch"));
    std::fs::create_dir_all(&launch).unwrap();
    shape_wf(&home);
    let pi = version_only_pi(tmp.as_ref());

    let (stderr, _) = run_text(&home, &launch, &pi, "shape", 0);

    // No tokens: duration, then the cost against its budget.
    let first = stderr
        .lines()
        .find(|l| l.starts_with("✓ succeeded"))
        .expect(&stderr);
    assert!(
        first.starts_with("✓ succeeded · ") && first.ends_with("s · $0.00 of $30.00"),
        "{first}"
    );
    assert!(!first.contains("tok"), "no tokens were spent: {first}");
}

#[test]
fn the_summary_ends_with_status_duration_cost_and_the_artifacts() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    shape_wf(&home);
    let pi = version_only_pi(tmp.as_ref());

    let (stderr, stdout) = run_text(&home, &launch, &pi, "shape", 0);

    assert!(stdout.is_empty(), "{stdout}");
    // The block: separator, status line, steps and artifacts.
    assert!(
        stderr.contains("\n──────────────────────────────────────────────\n✓ succeeded · "),
        "{stderr}"
    );
    let artifacts: Vec<&str> = stderr
        .lines()
        .filter(|l| l.starts_with("  artifacts   "))
        .collect();
    assert_eq!(artifacts.len(), 1, "{stderr}");
    assert!(
        artifacts[0].ends_with("/artifacts/ (report.md)"),
        "{stderr}"
    );
    assert!(
        artifacts[0].contains(home.join("history").to_str().unwrap()),
        "{stderr}"
    );
    assert!(
        stderr.contains("\n  details     keel runs-show shape-"),
        "{stderr}"
    );
    let run_id = run_id_in(&stderr);
    assert!(run_id.starts_with("shape-"), "{stderr}");
}

/// A fake pi that answers `--version` and, as an agent, reports 1500
/// tokens priced at `cost` dollars (0: a model pi has no pricing for),
/// then submits `done`.
fn agent_pi(dir: &Path, cost: &str) -> PathBuf {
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

/// `$KEEL_HOME/workflows/<name>`: one agent step `work`.
fn agent_wf(home: &Path, name: &str) -> PathBuf {
    let wf = common::write_workflow(
        home,
        name,
        "defaults:\n  model: anthropic/claude-haiku-4-5\nresult: work\nsteps:\n  - id: work\n    uses: work\n",
    );
    write_node(&wf, "work", "---\ntype: agent\ninputs: {}\n---\nWork.\n");
    wf
}

#[test]
fn a_priced_run_ends_with_its_cost_and_one_under_a_cent_is_not_shown_as_zero() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    agent_wf(&home, "priced");

    std::fs::create_dir_all(tmp.as_ref().join("a")).unwrap();
    let pi = agent_pi(&tmp.as_ref().join("a"), "0.02");
    let (stderr, _) = run_text(&home, &launch, &pi, "priced", 0);
    assert!(stderr.contains(" · 1.5k tok · $0.02\n"), "{stderr}");
    // The cost lands on the summary's first line, against its budget.
    assert!(stderr.contains("1.5k tok · $0.02 of $30.00\n"), "{stderr}");

    std::fs::create_dir_all(tmp.as_ref().join("b")).unwrap();
    let pi = agent_pi(&tmp.as_ref().join("b"), "0.003");
    let (stderr, _) = run_text(&home, &launch, &pi, "priced", 0);
    assert!(stderr.contains(" · 1.5k tok · <$0.01\n"), "{stderr}");
    assert!(stderr.contains("1.5k tok · <$0.01 of $30.00\n"), "{stderr}");
}

#[test]
fn tokens_a_called_workflow_spent_at_no_cost_count_in_the_callers_summary() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    agent_wf(&home, "inner");
    common::write_workflow(
        &home,
        "outer",
        "steps:\n  - id: call\n    workflow: inner\n",
    );
    let pi = agent_pi(tmp.as_ref(), "0");

    let (stderr, _) = run_text(&home, &launch, &pi, "outer", 0);

    // The called run's steps are named with its workflow, indented under
    // the step that called them; the model is not on the line.
    assert!(stderr.contains("✓ inner › work · "), "{stderr}");
    assert!(stderr.contains("✓ call · "), "{stderr}");
    // The caller's summary counts the called run's tokens; pi priced
    // none of them.
    assert!(
        stderr.contains("1.5k tok · cost n/a of $30.00\n"),
        "{stderr}"
    );
}

#[test]
fn a_run_that_failed_after_its_result_step_shows_the_failure_and_no_result() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = common::write_workflow(
        &home,
        "broken",
        "result: report\nsteps:\n  - id: report\n    uses: report\n    with: { dir: \"{{ run.artifacts }}\" }\n  \
         - id: boom\n    uses: boom\n    needs: [report]\n",
    );
    write_script_node(
        &wf,
        "report",
        "echo hi > \"$KEEL_INPUT_DIR/report.md\"; echo '{\"path\": \"report.md\"}'",
        "inputs:\n  dir: { type: string }\noutput_format: json\noutput_schema: { type: object }\n",
    );
    write_script_node(&wf, "boom", "exit 1", "");
    let pi = version_only_pi(tmp.as_ref());

    let out = keel(
        &home,
        &launch,
        &["run", "broken", "--pi-bin", pi.to_str().unwrap()],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    // An unhandled failure parks the run for a human.
    assert_eq!(out.status.code(), Some(2), "{stdout}");
    assert!(stderr.contains("✗ boom · failed · "), "{stderr}");
    assert!(stdout.is_empty(), "a failed run prints no result: {stdout}");
    assert!(
        stderr.lines().any(|l| l.starts_with("  artifacts   ")),
        "{stderr}"
    );
}

#[test]
fn a_run_goes_on_when_whoever_reads_its_progress_stops_reading() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    shape_wf(&home);
    let pi = version_only_pi(tmp.as_ref());

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["run", "shape", "--pi-bin", pi.to_str().unwrap()])
        .env("KEEL_HOME", &home)
        .current_dir(&launch)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The reader goes away: every progress line meets a closed pipe.
    drop(child.stderr.take());

    assert_eq!(child.wait().unwrap().code(), Some(0));
}

#[test]
fn tokens_spent_at_no_reported_cost_show_the_cost_as_not_available() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    agent_wf(&home, "unpriced");
    let pi = agent_pi(tmp.as_ref(), "0");

    let (stderr, _) = run_text(&home, &launch, &pi, "unpriced", 0);

    // Per step, the tokens; a cost only when pi priced it. The clock
    // column is whatever the run's timing made it (the step sleeps past
    // the 2 s filter; the exact second is not what is being tested).
    let done = stderr
        .lines()
        .find(|l| l.contains("✓ work · "))
        .map(|l| l.split_once("  ").map(|(_, rest)| rest).unwrap_or(l));
    assert!(
        done.is_some_and(|l| l.ends_with("s · 1.5k tok")),
        "{stderr}"
    );
    // `cost n/a` stays on the summary's first line, beside the tokens.
    assert!(
        stderr.contains("1.5k tok · cost n/a of $30.00\n"),
        "{stderr}"
    );
}

#[test]
fn stdout_carries_only_the_result_and_stderr_the_header_and_summary() {
    // The `answered` workflow of a_declared_result_shows_its_short_fields.
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = common::write_workflow(
        &home,
        "answered",
        "result: report\nsteps:\n  - id: report\n    uses: report\n    with: { dir: \"{{ run.artifacts }}\" }\n",
    );
    write_script_node(
        &wf,
        "report",
        "echo hi > \"$KEEL_INPUT_DIR/report.md\"\n\
         printf '{\"path\": \"%s/report.md\", \"report\": \"line 1\\\\nline 2\", \"rounds\": 2}' \"$KEEL_INPUT_DIR\"",
        "inputs:\n  dir: { type: string }\noutput_format: json\noutput_schema: { type: object }\n",
    );
    let pi = version_only_pi(tmp.as_ref());

    let (stderr, stdout) = run_text(&home, &launch, &pi, "answered", 0);

    assert_eq!(stdout, "rounds: 2\n", "{stdout}");
    assert!(stderr.starts_with("▶ answered · run answered-"), "{stderr}");
    assert!(stderr.contains("\n  1 step (1 script)\n"), "{stderr}");
    assert!(
        stderr.contains("\n──────────────────────────────────────────────\n✓ succeeded · "),
        "{stderr}"
    );
    assert!(
        stderr.contains("\n  details     keel runs-show answered-"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("  artifacts   "),
        "a result replaces the artifacts: {stderr}"
    );
}

/// `$KEEL_HOME/workflows/<name>`: one script `write` whose output is the
/// fields `fields` name — `path` an artifacts path, `report` multi-line
/// text — as the workflow's result.
fn result_wf(home: &Path, name: &str, fields: &str) -> PathBuf {
    let wf = common::write_workflow(
        home,
        name,
        "result: write\nsteps:\n  - id: write\n    uses: write\n    with: { dir: \"{{ run.artifacts }}\" }\n",
    );
    write_script_node(
        &wf,
        "write",
        &format!(
            "echo hi > \"$KEEL_INPUT_DIR/report.md\"\n\
             printf '{{\"path\": \"%s/report.md\"{fields}}}' \"$KEEL_INPUT_DIR\""
        ),
        "inputs:\n  dir: { type: string }\noutput_format: json\noutput_schema: { type: object }\n",
    );
    wf
}

#[test]
fn the_summary_first_line_uses_middots_and_names_the_report_path() {
    // The `answered` workflow: its result carries `path`, an artifacts
    // path, which is what the summary's `report` line names.
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    // `research`-style: the path is the only short field; `answered` has
    // `rounds` beside it.
    result_wf(&home, "researched", "");
    result_wf(&home, "answered", ", \"rounds\": 2");
    let pi = version_only_pi(tmp.as_ref());

    let (stderr, stdout) = run_text(&home, &launch, &pi, "answered", 0);

    // The first line reads `·` between its pieces (no tokens: the only
    // step is a script; the priced runs pin the tokens-cost pieces).
    let first = stderr
        .lines()
        .find(|l| l.starts_with("✓ succeeded"))
        .expect(&stderr);
    assert!(
        first.starts_with("✓ succeeded · ") && first.ends_with("s · $0.00 of $30.00"),
        "{first}"
    );
    // `report` names the result's artifacts path, between the slowest
    // step and `details` — never on stdout, which keeps only the short
    // result fields.
    let report: Vec<&str> = stderr
        .lines()
        .filter(|l| l.starts_with("  report      "))
        .collect();
    assert_eq!(report.len(), 1, "{stderr}");
    assert!(report[0].ends_with("/artifacts/report.md"), "{stderr}");
    assert!(
        report[0].contains(home.join("history").to_str().unwrap()),
        "{stderr}"
    );
    // stdout leaves the path out: its place is the summary's `report`
    // line, stdout keeps only the short result's value fields.
    assert_eq!(stdout, "rounds: 2\n", "{stdout}");
    assert!(
        !stdout.contains("path:"),
        "the artifacts path stays off stdout: {stdout}"
    );
    let details = stderr
        .lines()
        .position(|l| l.starts_with("  details     "))
        .expect(&stderr);
    let report_at = stderr
        .lines()
        .position(|l| l.starts_with("  report      "))
        .unwrap();
    assert!(report_at > details, "report sits after details: {stderr}");

    // The research-style result, whose path is the only short field: the
    // path still moves to the summary — the `report` line is there, and
    // the artifacts listing (hidden while a result went to stdout) stays
    // out — stdout is empty, nothing short is left to show.
    let (stderr, stdout) = run_text(&home, &launch, &pi, "researched", 0);
    assert!(stdout.is_empty(), "{stdout}");
    assert!(
        stderr
            .lines()
            .any(|l| l.starts_with("  report      ") && l.ends_with("/artifacts/report.md")),
        "{stderr}"
    );
    assert!(
        !stderr.contains("  artifacts   "),
        "a result went to stdout: {stderr}"
    );
}

/// `$KEEL_HOME/workflows/<name>`: one script whose result's `path` names
/// what `makes` puts under the run's artifacts — a directory (`mkdir`),
/// a file that exists (`file`) or one that never got written (`ghost`).
fn phantom_wf(home: &Path, name: &str, makes: &str) -> PathBuf {
    let wf = common::write_workflow(
        home,
        name,
        "result: write\nsteps:\n  - id: write\n    uses: write\n    with: { dir: \"{{ run.artifacts }}\" }\n",
    );
    write_script_node(
        &wf,
        "write",
        &format!(
            "{makes}\n\
             printf '{{\"path\": \"%s/target\"}}' \"$KEEL_INPUT_DIR\""
        ),
        "inputs:\n  dir: { type: string }\noutput_format: json\noutput_schema: { type: object }\n",
    );
    wf
}

#[test]
fn a_result_path_that_is_not_a_file_stays_on_stdout_and_off_the_report_line() {
    // `is_report` must require a real file: a directory, or a path
    // nothing wrote, is an ordinary short string — stdout keeps it and
    // the summary shows `artifacts`, never `report`.
    let tmp = TempDir::new();
    let (home, launch) = (tmp.as_ref().join("home"), tmp.as_ref().join("launch"));
    std::fs::create_dir_all(&launch).unwrap();
    phantom_wf(&home, "dirpath", "mkdir -p \"$KEEL_INPUT_DIR/target\"");
    phantom_wf(&home, "ghostpath", ":");
    let pi = version_only_pi(tmp.as_ref());

    let (stderr, stdout) = run_text(&home, &launch, &pi, "dirpath", 0);
    assert!(
        stdout.starts_with("path: ") && stdout.contains("/artifacts/target\n"),
        "a directory is an ordinary short value: {stdout}"
    );
    assert!(
        !stderr.contains("  report      "),
        "a directory is no report: {stderr}"
    );

    let (stderr, stdout) = run_text(&home, &launch, &pi, "ghostpath", 0);
    assert!(
        stdout.starts_with("path: ") && stdout.contains("/artifacts/target\n"),
        "an unwritten path is an ordinary short value: {stdout}"
    );
    assert!(
        !stderr.contains("  report      "),
        "nothing was written there: {stderr}"
    );
}

#[test]
fn the_summary_names_the_slowest_and_costliest_steps_and_the_budget() {
    // agent_wf `priced` with limits: { cost_usd: 5 } and agent_pi(dir, "0.02").
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = common::write_workflow(
        &home,
        "priced",
        "defaults:\n  model: anthropic/claude-haiku-4-5\nlimits: { cost_usd: 5 }\nresult: work\nsteps:\n  - id: work\n    uses: work\n",
    );
    write_node(&wf, "work", "---\ntype: agent\ninputs: {}\n---\nWork.\n");
    std::fs::create_dir_all(tmp.as_ref().join("a")).unwrap();
    let pi = agent_pi(&tmp.as_ref().join("a"), "0.02");

    let (stderr, stdout) = run_text(&home, &launch, &pi, "priced", 0);

    assert!(stdout.is_empty(), "no result field is short: {stdout}");
    assert!(stderr.contains("▶ priced · run priced-"), "{stderr}");
    assert!(stderr.contains(" · budget $5.00\n"), "{stderr}");
    assert!(stderr.contains("1.5k tok · $0.02 of $5.00\n"), "{stderr}");
    assert!(stderr.contains("\n  steps       1 ok\n"), "{stderr}");
    assert!(stderr.contains("\n  slowest     work · "), "{stderr}");
    assert!(
        stderr.contains("\n  costliest   work   $0.02\n"),
        "{stderr}"
    );
}

#[test]
fn a_parked_run_lists_what_waits_how_to_continue_and_the_error() {
    // The `broken` workflow (script `boom` exits 1 after `report`).
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = common::write_workflow(
        &home,
        "broken",
        "result: report\nsteps:\n  - id: report\n    uses: report\n    with: { dir: \"{{ run.artifacts }}\" }\n  \
         - id: boom\n    uses: boom\n    needs: [report]\n",
    );
    write_script_node(
        &wf,
        "report",
        "echo hi > \"$KEEL_INPUT_DIR/report.md\"; echo '{\"path\": \"report.md\"}'",
        "inputs:\n  dir: { type: string }\noutput_format: json\noutput_schema: { type: object }\n",
    );
    write_script_node(&wf, "boom", "exit 1", "");
    let pi = version_only_pi(tmp.as_ref());

    let (stderr, stdout) = run_text(&home, &launch, &pi, "broken", 2);

    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("\n■ waiting_human · "), "{stderr}");
    assert!(
        stderr.contains("\n  steps       1 ok · 1 failed\n"),
        "{stderr}"
    );
    assert!(
        stderr.contains("\n  continue    keel resume broken-"),
        "{stderr}"
    );
    assert!(stderr.contains("\n  error       boom failed\n"), "{stderr}");
    assert!(stderr.contains("  artifacts   "), "{stderr}");
}

#[test]
fn resume_prints_progress_for_the_steps_it_runs_again() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    shape_wf(&home);
    let pi = version_only_pi(tmp.as_ref());
    let out = keel(
        &home,
        &launch,
        &["run", "shape", "--pi-bin", pi.to_str().unwrap()],
    );
    let run_id = run_id_in(&String::from_utf8_lossy(&out.stderr));
    assert!(run_id.starts_with("shape-"), "{}", run_id);

    // `flag` is there now: `check` is done at once.
    let out = keel(
        &home,
        &launch,
        &[
            "resume",
            &run_id,
            "--from",
            "again",
            "--pi-bin",
            pi.to_str().unwrap(),
        ],
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    // The resumed loop and the steps after it run again here: the loop
    // says its end (its body steps are instant, so they print nothing).
    assert!(stderr.contains("⟳ again · "), "{stderr}");
    // `zz-start` ran in the first process: no progress line for it. The
    // summary may still name it (slowest), so scope this to progress lines.
    assert!(
        !stderr
            .lines()
            .any(|l| (l.contains("▸") || l.contains("✓")) && l.contains("zz-start")),
        "{stderr}"
    );
}

/// `$KEEL_HOME/workflows/files`: one script writing `f1`…`f<n>` into the
/// run's artifacts.
fn files_wf(home: &Path) {
    let wf = common::write_workflow(
        home,
        "files",
        "inputs:\n  n: { type: string }\nsteps:\n  - id: write\n    uses: write\n    \
         with: { n: \"{{ inputs.n }}\", dir: \"{{ run.artifacts }}\" }\n",
    );
    write_script_node(
        &wf,
        "write",
        "i=1; while [ $i -le $KEEL_INPUT_N ]; do touch \"$KEEL_INPUT_DIR/f$i\"; i=$((i+1)); done",
        "inputs:\n  n: { type: string }\n  dir: { type: string }\n",
    );
}

#[test]
fn the_artifacts_line_names_up_to_five_files_counts_more_and_is_absent_without_any() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    files_wf(&home);
    let pi = version_only_pi(tmp.as_ref());
    let artifacts_line = |n: &str| {
        let out = keel(
            &home,
            &launch,
            &[
                "run",
                "files",
                "-i",
                &format!("n={n}"),
                "--pi-bin",
                pi.to_str().unwrap(),
            ],
        );
        String::from_utf8_lossy(&out.stderr)
            .lines()
            .find(|l| l.starts_with("  artifacts   "))
            .unwrap_or_default()
            .to_string()
    };

    assert!(artifacts_line("0").is_empty(), "no files, no line");
    assert!(artifacts_line("5").ends_with("/artifacts/ (f1, f2, f3, f4, f5)"));
    assert!(artifacts_line("6").ends_with("/artifacts/ (6 files)"));
}
