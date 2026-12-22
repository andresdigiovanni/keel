//! `keel runs`: the runs of a folder (or every run), as a table and as JSON.

mod common;

use chrono::{Local, TimeZone, Utc};
use common::{TempDir, new_store, write_node, write_script_node};
use keel::commands::Format;
use keel::commands::graph::Options;
use keel::commands::run::run_workflow;
use keel::commands::runs::{render_run, render_runs};
use keel::commands::summary::runs_list;
use keel::loader::load_workflow_dir;
use keel::run_store::{RunMeta, RunStatus, RunStore};
use std::path::Path;

const PLAIN: Options = Options {
    color: false,
    unicode: false,
};

/// Runs a one-step script workflow `name` launched from `launch`; its id.
fn run_from(home: &Path, launch: &Path, name: &str) -> String {
    std::fs::create_dir_all(launch).unwrap();
    let wf = home.join("workflows").join(name);
    std::fs::create_dir_all(&wf).unwrap();
    std::fs::write(wf.join("workflow.yaml"), "steps:\n  - id: a\n    uses: a\n").unwrap();
    write_script_node(&wf, "a", "true", "");
    let lw = load_workflow_dir(&wf, None).unwrap();
    run_workflow(&lw, launch, home, vec![], None, Format::Json)
        .unwrap()
        .run_id
}

fn meta(
    id: &str,
    status: RunStatus,
    start: i64,
    secs: Option<i64>,
    cost: f64,
    launch: Option<&str>,
) -> RunMeta {
    let started_at = Utc.timestamp_opt(start, 0).unwrap();
    RunMeta {
        id: id.into(),
        workflow: "implement".into(),
        status,
        started_at,
        cost_usd: cost,
        launch_dir: launch.map(str::to_string),
        finished_at: secs.map(|s| started_at + chrono::Duration::seconds(s)),
    }
}

fn local(start: i64) -> String {
    Local
        .timestamp_opt(start, 0)
        .unwrap()
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

#[test]
fn runs_lists_only_the_folder_s_runs_and_all_lists_every_one() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let (here, there) = (tmp.as_ref().join("here"), tmp.as_ref().join("there"));
    let mine = run_from(&home, &here, "w1");
    run_from(&home, &there, "w2");
    let ids = |f: Option<&Path>| -> Vec<String> {
        RunStore::list_in(&home, f)
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect()
    };
    assert_eq!(ids(Some(&here)), vec![mine.clone()]);
    assert_eq!(ids(None).len(), 2);
    let list = runs_list(&home, Some(&here)).unwrap();
    let items = list.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["run_id"], serde_json::json!(mine));
    assert!(items[0]["launch_dir"].as_str().is_some());
    assert!(items[0]["duration_ms"].as_i64().is_some(), "{}", items[0]);

    // The recorded values, read from the run's state.json: the launch dir
    // as written and the duration as finished_at - started_at.
    let state: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(home.join("history").join(&mine).join("state.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(items[0]["launch_dir"], state["launch_dir"]);
    assert_eq!(
        items[0]["duration_ms"],
        serde_json::json!(
            (parse_ms(state["finished_at"].as_str().unwrap())
                - parse_ms(state["started_at"].as_str().unwrap()))
            .num_milliseconds()
        )
    );
}

/// A state.json timestamp (`2026-12-11T15:33:15.031Z`) as a DateTime.
fn parse_ms(ts: &str) -> chrono::DateTime<Utc> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .unwrap()
        .with_timezone(&Utc)
}

/// The folder filter resolves the folder it is given: through `..`, a
/// symlink, or the written path of a launch dir that no longer exists.
#[test]
fn list_in_resolves_the_folder_it_is_given() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let (here, there) = (tmp.as_ref().join("here"), tmp.as_ref().join("there"));
    let mine = run_from(&home, &here, "w1");
    run_from(&home, &there, "w2");
    let ids = |f: Option<&Path>| -> Vec<String> {
        RunStore::list_in(&home, f)
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect()
    };
    // Through `..` and back: a different spelling of `here`.
    let detour = here.join("..").join("here");
    assert_ne!(detour, here, "the detour is a different path");
    assert_eq!(ids(Some(&detour)), vec![mine.clone()]);

    // Through a symlink to `here` (a different path resolving to it).
    #[cfg(unix)]
    {
        let link = tmp.as_ref().join("link");
        std::os::unix::fs::symlink(&here, &link).unwrap();
        assert_eq!(ids(Some(&link)), vec![mine.clone()]);
    }

    // A launch dir that no longer exists: matched by the same written
    // path, not by another.
    std::fs::remove_dir_all(&here).unwrap();
    assert_eq!(ids(Some(&here)), vec![mine.clone()]);
    assert_eq!(
        ids(Some(&tmp.as_ref().join("elsewhere"))),
        Vec::<String>::new()
    );
}

/// Color paints the status cell only: the plain text padded around it.
#[test]
fn color_paints_the_status_cell_only() {
    let t = 1_765_000_000;
    let runs = [
        meta("r1", RunStatus::Succeeded, t, Some(65), 0.0252, None),
        meta("r2", RunStatus::WaitingInput, t - 3600, None, 0.0432, None),
    ];
    let out = render_runs(
        &runs,
        false,
        Path::new("/w"),
        Options {
            color: true,
            unicode: false,
        },
    );
    let mut lines = out.lines();
    let header = lines.next().unwrap();
    // The header and the total line stay plain.
    assert!(!header.contains('\x1b'), "{out}");
    assert!(!out.ends_with("\x1b[0m\n"), "{out}");
    // Each status cell is wrapped in its tone's codes, with the padding
    // the plain layout gave it (waiting_input and waiting_human are the
    // widest statuses, so succeeded is padded to them plus the two
    // separator spaces).
    let row1 = lines.next().unwrap();
    let expected = format!(
        "r1   implement  \x1b[32msucceeded\x1b[0m{}  ",
        " ".repeat("waiting_input".len() - "succeeded".len())
    );
    assert!(row1.starts_with(&expected), "{out}");
    let row2 = lines.next().unwrap();
    assert!(
        row2.starts_with("r2   implement  \x1b[33mwaiting_input\x1b[0m  "),
        "{out}"
    );
}

/// Every status shows as its serde name, painted in its tone.
#[test]
fn every_status_shows_its_serde_name_in_its_tone() {
    let t = 1_765_000_000;
    for (status, code) in [
        (RunStatus::Succeeded, 32),
        (RunStatus::Aborted, 31),
        (RunStatus::WaitingInput, 33),
        (RunStatus::WaitingHuman, 33),
        (RunStatus::Running, 36),
    ] {
        let name = serde_json::to_value(status).unwrap();
        let name = name.as_str().unwrap();
        let runs = [meta("r", status, t, None, 0.0, None)];
        let out = render_runs(&runs, false, Path::new("/w"), PLAIN);
        let row: Vec<&str> = out.lines().nth(1).unwrap().split_whitespace().collect();
        assert_eq!(row[2], name, "{out}");
        let out = render_runs(
            &runs,
            false,
            Path::new("/w"),
            Options {
                color: true,
                unicode: false,
            },
        );
        let row = out.lines().nth(1).unwrap();
        assert!(
            row.starts_with(&format!("r    implement  \x1b[{code}m{name}\x1b[0m")),
            "{out:?}"
        );
    }
}

#[test]
fn the_table_aligns_columns_with_local_time_duration_and_a_total() {
    let t = 1_765_000_000;
    let runs = [
        meta(
            "implement-1",
            RunStatus::Succeeded,
            t,
            Some(65),
            0.0252,
            Some("/w"),
        ),
        meta(
            "implement-22",
            RunStatus::WaitingInput,
            t - 3600,
            None,
            0.0432,
            Some("/w"),
        ),
    ];
    let w1 = local(t);
    let w2 = local(t - 3600);
    assert_eq!(
        render_runs(&runs, false, Path::new("/w"), PLAIN),
        format!(
            "\
RUN           WORKFLOW   STATUS         STARTED           DURATION  COST
implement-1   implement  succeeded      {w1}  1m05s     $0.03
implement-22  implement  waiting_input  {w2}  -         $0.04

2 runs, $0.07
"
        )
    );
}

#[test]
fn all_adds_the_launch_dir_column() {
    let t = 1_765_000_000;
    let runs = [
        meta("r", RunStatus::Aborted, t, Some(3725), 1.0, None),
        meta("r-long", RunStatus::Aborted, t, Some(3725), 1.0, Some("/w")),
    ];
    let out = render_runs(&runs, true, Path::new("/w"), PLAIN);
    let header = out.lines().next().unwrap();
    assert!(header.ends_with("COST   LAUNCH DIR"), "{out}");
    let mut lines = out.lines();
    lines.next();
    let row: Vec<&str> = lines.next().unwrap().split_whitespace().collect();
    assert_eq!(row[row.len() - 3..], ["1h02m", "$1.00", "-"], "{out}");
    // A recorded launch dir shows in the column.
    let row: Vec<&str> = lines.next().unwrap().split_whitespace().collect();
    assert_eq!(row[row.len() - 1], "/w", "{out}");
    assert!(out.ends_with("\n2 runs, $2.00\n"), "{out}");
}

#[test]
fn durations_read_as_seconds_then_minutes_then_hours() {
    let t = 1_765_000_000;
    for (secs, shown) in [
        (0, "0s"),
        (59, "59s"),
        (60, "1m00s"),
        (3599, "59m59s"),
        (3600, "1h00m"),
    ] {
        let out = render_runs(
            &[meta("r", RunStatus::Succeeded, t, Some(secs), 0.0, None)],
            false,
            Path::new("/w"),
            PLAIN,
        );
        let row: Vec<&str> = out.lines().nth(1).unwrap().split_whitespace().collect();
        assert_eq!(row[row.len() - 2], shown, "{secs}s: {out}");
    }
}

/// One run: the footer counts it singular, with its cost.
#[test]
fn a_single_run_ends_with_the_count_and_its_cost() {
    let t = 1_765_000_000;
    let out = render_runs(
        &[meta("r", RunStatus::Succeeded, t, Some(65), 0.0252, None)],
        false,
        Path::new("/w"),
        PLAIN,
    );
    assert!(out.ends_with("\n\n1 run, $0.03\n"), "{out}");
}

#[test]
fn no_runs_says_where_and_how_to_see_every_run() {
    assert_eq!(
        render_runs(&[], false, Path::new("/w"), PLAIN),
        "no runs in /w (keel runs --all lists every run)\n"
    );
    assert_eq!(render_runs(&[], true, Path::new("/w"), PLAIN), "no runs\n");
}

/// A run whose state.json has no `launch_dir`: left out by a folder
/// filter, included when every run is listed.
#[test]
fn a_run_without_a_launch_dir_needs_no_folder() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    let mine = run_from(&home, &launch, "w1");
    let ids = |f: Option<&Path>| -> Vec<String> {
        RunStore::list_in(&home, f)
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect()
    };
    assert_eq!(ids(Some(&launch)), vec![mine.clone()]);

    // The same state.json without `launch_dir`: matched by no folder,
    // still listed with every run.
    let state_path = home.join("history").join(&mine).join("state.json");
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
    let mut bare = state.clone();
    bare.as_object_mut().unwrap().remove("launch_dir");
    std::fs::write(&state_path, serde_json::to_string_pretty(&bare).unwrap()).unwrap();
    assert_eq!(ids(Some(&launch)), Vec::<String>::new());
    assert_eq!(ids(None), vec![mine]);
}

/// The step rows of a `render_run`, whitespace collapsed, durations dropped
/// (they depend on the clock): between the header and the next blank line.
fn step_rows(out: &str) -> Vec<String> {
    // `45s`, `1m05s`, `1h02m`: starts with a digit, ends in `s` or `m`.
    let is_duration = |t: &str| {
        t.starts_with(|c: char| c.is_ascii_digit())
            && (t.ends_with('s') || t.ends_with('m'))
            && t.chars()
                .all(|c| c.is_ascii_digit() || matches!(c, 'm' | 'h' | 's'))
    };
    out.split("\n\n")
        .nth(1)
        .unwrap()
        .lines()
        .map(|l| {
            l.split_whitespace()
                .filter(|t| !is_duration(t))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn launch_wf(home: &Path, name: &str, yaml: &str) -> std::path::PathBuf {
    let wf = home.join("workflows").join(name);
    std::fs::create_dir_all(&wf).unwrap();
    std::fs::write(wf.join("workflow.yaml"), yaml).unwrap();
    wf
}

#[test]
fn runs_show_draws_the_frozen_workflow_with_exits_and_loop_iterations() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = launch_wf(
        &home,
        "lp",
        "steps:
  - { id: a, uses: s }
  - id: l
    needs: [a]
    loop: { until: \"steps.b.exit == 'done'\", steps: [{ id: b, uses: s }] }
  - { id: skip, uses: s, needs: [a], when: \"steps.a.exit == 'other'\" }
",
    );
    write_script_node(&wf, "s", "true", "exit_codes: { 0: done, 7: other }\n");
    let lw = load_workflow_dir(&wf, None).unwrap();
    let r = run_workflow(&lw, &launch, &home, vec![], None, Format::Json).unwrap();
    let store = RunStore::open(&home, &r.run_id).unwrap();
    let frozen = load_workflow_dir(&store.root.join("workflow"), Some(&r.run_id)).unwrap();
    let out = render_run(&store, &frozen, PLAIN).unwrap();
    assert!(
        out.starts_with(&format!("{}  succeeded  $0.00\n", r.run_id)),
        "{out}"
    );
    assert_eq!(
        step_rows(&out),
        [
            "1 $ a done",
            "2 @ l done 1 iteration",
            "`-- 2.1 $ b done",
            "2 $ skip skipped"
        ],
        "{out}"
    );
}

#[test]
fn runs_show_header_names_workflow_started_inputs_launch_and_dir() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = launch_wf(
        &home,
        "in",
        "inputs:\n  task: { type: string }\nsteps:\n  - { id: a, uses: s }\n",
    );
    write_script_node(&wf, "s", "true", "");
    let lw = load_workflow_dir(&wf, None).unwrap();
    let r = run_workflow(
        &lw,
        &launch,
        &home,
        vec![("task".into(), "x".into())],
        None,
        Format::Json,
    )
    .unwrap();
    let store = RunStore::open(&home, &r.run_id).unwrap();
    let frozen = load_workflow_dir(&store.root.join("workflow"), Some(&r.run_id)).unwrap();
    let out = render_run(&store, &frozen, PLAIN).unwrap();
    let state = store.read_state().unwrap();
    let started = chrono::DateTime::parse_from_rfc3339(state["started_at"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Local)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let header: Vec<&str> = out.split("\n\n").next().unwrap().lines().collect();
    assert_eq!(header[1], "  workflow  in");
    assert_eq!(header[2], format!("  started   {started}"));
    assert!(header[3].starts_with("  duration  "), "{out}");
    assert_eq!(header[4], "  inputs    task = \"x\"");
    assert_eq!(
        header[5],
        format!("  launch    {}", state["launch_dir"].as_str().unwrap())
    );
    assert_eq!(header[6], format!("  dir       {}", store.root.display()));
}

#[test]
fn runs_show_waiting_for_approval_shows_the_message_and_the_approve_command() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = launch_wf(&home, "gated", "steps:\n  - { id: gate, uses: gate }\n");
    write_node(
        &wf,
        "gate",
        "---\ntype: approval\nexits: [done, rework]\n---\nCheck it.\n",
    );
    let lw = load_workflow_dir(&wf, None).unwrap();
    let r = run_workflow(&lw, &launch, &home, vec![], None, Format::Json).unwrap();
    let store = RunStore::open(&home, &r.run_id).unwrap();
    let frozen = load_workflow_dir(&store.root.join("workflow"), Some(&r.run_id)).unwrap();
    let out = render_run(&store, &frozen, PLAIN).unwrap();
    assert!(
        out.ends_with(&format!(
            "\n  waiting for approval: gate\n    Check it.\n    keel approve {} gate  (exits: done | rework)\n",
            r.run_id
        )),
        "{out}"
    );
}

#[test]
fn runs_show_a_failed_step_shows_its_error_tail_and_the_resume_command() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = launch_wf(&home, "boom", "steps:\n  - { id: a, uses: s }\n");
    write_script_node(&wf, "s", "echo one >&2; echo two >&2; exit 7", "");
    let lw = load_workflow_dir(&wf, None).unwrap();
    let r = run_workflow(&lw, &launch, &home, vec![], None, Format::Json).unwrap();
    let store = RunStore::open(&home, &r.run_id).unwrap();
    assert_eq!(store.read_state().unwrap()["status"], "waiting_human");
    let frozen = load_workflow_dir(&store.root.join("workflow"), Some(&r.run_id)).unwrap();
    let out = render_run(&store, &frozen, PLAIN).unwrap();
    let block = out.rsplit("\n\n").next().unwrap();
    assert!(
        block.starts_with(
            "  stopped: 'a' ended 'failed' and no later step handles it\n  a failed: steps/a/attempt-"
        ),
        "{out}"
    );
    assert!(block.contains("\n    one\n    two\n"), "{out}");
    assert!(
        block.ends_with(&format!("    keel resume {} --from a\n", r.run_id)),
        "{out}"
    );
}

#[test]
fn runs_show_prints_cost_and_tokens_of_an_agent_step() {
    use keel::run_store::Event;
    let (_home, store) = new_store("run-tok");
    store
        .append(&Event::StepStarted {
            step: "go".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store
        .append(&Event::StepFinished {
            step: "go".into(),
            iteration: 0,
            exit: "done".into(),
            cost_usd: 0.0172,
            usage: serde_json::json!({ "totalTokens": 12448.0 }),
        })
        .unwrap();
    store.snapshot_state().unwrap();
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-tok")).unwrap();
    let _advancing = store.try_lock().unwrap();
    let out = render_run(&store, &lw, PLAIN).unwrap();
    assert_eq!(step_rows(&out)[0], "1 * go done $0.02 12.4k tok", "{out}");
    assert_eq!(step_rows(&out)[1], "2 ! wrap -", "{out}");
    assert!(!out.contains("sessions"), "{out}");
    std::fs::create_dir_all(store.steps_dir("go", 0).join("sessions")).unwrap();
    let out = render_run(&store, &lw, PLAIN).unwrap();
    assert_eq!(
        out.split("\n\n").nth(2),
        Some("  sessions  steps/go/sessions\n"),
        "{out}"
    );
}

#[test]
fn runs_show_counts_a_foreachs_items_from_the_events() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = launch_wf(
        &home,
        "fan",
        "steps:\n  - id: fan\n    foreach:\n      items: \"['a', 'b', 'c']\"\n      steps:\n        - id: work\n          uses: s\n          with: { item: \"{{ foreach.item }}\" }\n",
    );
    write_script_node(
        &wf,
        "s",
        "case \"$KEEL_INPUT_ITEM\" in a) sleep 1;; esac; exit 0",
        "inputs:\n  item: { type: string }\n",
    );
    let lw = load_workflow_dir(&wf, None).unwrap();
    let r = run_workflow(&lw, &launch, &home, vec![], None, Format::Json).unwrap();
    let store = RunStore::open(&home, &r.run_id).unwrap();
    let frozen = load_workflow_dir(&store.root.join("workflow"), Some(&r.run_id)).unwrap();
    let out = render_run(&store, &frozen, PLAIN).unwrap();
    // The slow item is the first: the last `step_finished` for `work`
    // carries iteration 1, so state.json alone undercounts. The events
    // know all three items ran.
    assert_eq!(
        step_rows(&out),
        ["1 # fan done 3 items", "`-- 1.1 $ work done"],
        "{out}"
    );
}

#[test]
fn runs_show_shows_a_failed_foreach_items_error_tail() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = launch_wf(
        &home,
        "fan2",
        "steps:\n  - id: fan\n    foreach:\n      items: \"['a', 'b']\"\n      steps:\n        - id: work\n          uses: s\n          with: { item: \"{{ foreach.item }}\" }\n",
    );
    write_script_node(
        &wf,
        "s",
        "case \"$KEEL_INPUT_ITEM\" in a) echo boom-a >&2; exit 7;; *) sleep 1;; esac; exit 0",
        "inputs:\n  item: { type: string }\n",
    );
    let lw = load_workflow_dir(&wf, None).unwrap();
    let r = run_workflow(&lw, &launch, &home, vec![], None, Format::Json).unwrap();
    let store = RunStore::open(&home, &r.run_id).unwrap();
    assert_eq!(store.read_state().unwrap()["status"], "waiting_human");
    let frozen = load_workflow_dir(&store.root.join("workflow"), Some(&r.run_id)).unwrap();
    let out = render_run(&store, &frozen, PLAIN).unwrap();
    // Item a failed; item b (the last event for `work`) succeeded, so the
    // run's state alone shows no failure — the tail comes from the
    // per-(step, iteration) reading of the events. The foreach itself has
    // no error file of its own: its failed item is the reason, and resume
    // takes the top-level step that holds the item.
    assert_eq!(
        out.rsplit("\n\n").next().unwrap(),
        format!(
            "  stopped: 'fan' ended 'failed' and no later step handles it\n  work failed: steps/work.1/attempt-1.err\n    boom-a\n    keel resume {} --from fan\n",
            r.run_id
        ),
        "{out}"
    );
    // The printed command is one `keel resume` accepts.
    let from = out.lines().last().unwrap().rsplit(' ').next().unwrap();
    keel::commands::resume::resume_workflow(&home, &r.run_id, Some(from), None, None, Format::Json)
        .unwrap();
}

/// A run whose state.json has no `launch_dir` prints no `launch` line.
#[test]
fn runs_show_header_omits_launch_without_a_launch_dir() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    let id = run_from(&home, &launch, "nolaunch");
    let store = RunStore::open(&home, &id).unwrap();
    let mut state = store.read_state().unwrap();
    state.as_object_mut().unwrap().remove("launch_dir");
    std::fs::write(
        store.root.join("state.json"),
        serde_json::to_string_pretty(&state).unwrap(),
    )
    .unwrap();
    let frozen = load_workflow_dir(&store.root.join("workflow"), Some(&id)).unwrap();
    let out = render_run(&store, &frozen, PLAIN).unwrap();
    let header: Vec<&str> = out.split("\n\n").next().unwrap().lines().collect();
    assert!(!header.iter().any(|l| l.starts_with("  launch")), "{out}");
    assert_eq!(
        header.last().unwrap(),
        &format!("  dir       {}", store.root.display())
    );
}

#[test]
fn runs_show_waiting_human_without_a_failed_step_says_how_to_resume() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let launch = tmp.as_ref().join("launch");
    std::fs::create_dir_all(&launch).unwrap();
    let wf = launch_wf(&home, "parked", "steps:\n  - { id: a, uses: s }\n");
    write_script_node(&wf, "s", "exit 7", "exit_codes: { 0: done, 7: other }\n");
    let lw = load_workflow_dir(&wf, None).unwrap();
    let r = run_workflow(&lw, &launch, &home, vec![], None, Format::Json).unwrap();
    let store = RunStore::open(&home, &r.run_id).unwrap();
    // `other` is a declared exit nothing consumes: the run waits on a
    // human without any failed step execution.
    assert_eq!(store.read_state().unwrap()["status"], "waiting_human");
    let frozen = load_workflow_dir(&store.root.join("workflow"), Some(&r.run_id)).unwrap();
    let out = render_run(&store, &frozen, PLAIN).unwrap();
    assert!(
        out.ends_with(&format!(
            "\n  stopped: 'a' ended 'other' and no later step handles it\n    keel resume {} --from a\n",
            r.run_id
        )),
        "{out}"
    );
}

/// A run's events.jsonl rewritten from scratch with explicit `at` times,
/// then re-snapshotted: a store whose durations are exact, not the
/// clock's. Its workflow is one script node `s`, drawn by `yaml`.
fn timed_store(home: &Path, id: &str, yaml: &str, lines: &str) -> RunStore {
    let wf = home.join("workflows").join(id);
    std::fs::create_dir_all(wf.join("nodes").join("s")).unwrap();
    std::fs::write(wf.join("workflow.yaml"), yaml).unwrap();
    std::fs::write(
        wf.join("nodes").join("s").join("NODE.md"),
        "---\ntype: script\nscript: run.sh\n---\n",
    )
    .unwrap();
    std::fs::write(wf.join("nodes").join("s").join("run.sh"), "true\n").unwrap();
    let store = RunStore::create(home, id, id, &wf, &wf, &serde_json::json!({})).unwrap();
    std::fs::write(store.root.join("events.jsonl"), lines).unwrap();
    store.snapshot_state().unwrap();
    store
}

#[test]
fn runs_show_durations_come_from_the_event_times() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let store = timed_store(
        &home,
        "run-timed",
        "steps:\n  - id: l\n    loop: { until: \"steps.b.exit == 'done'\", steps: [{ id: b, uses: s }] }\n",
        concat!(
            r#"{"type":"run_started","id":"run-timed","workflow":"timed","launch_dir":"/nowhere","started_at":"2026-12-11T10:00:00Z","at":"2026-12-11T10:00:00.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"b","iteration":1,"attempt":1,"at":"2026-12-11T10:00:10.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"b","iteration":1,"exit":"done","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:25.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"l","iteration":0,"exit":"done","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:30.000Z"}"#,
            "\n",
            r#"{"type":"run_finished","status":"succeeded","cost_usd":0.0,"at":"2026-12-11T10:00:30.000Z"}"#,
            "\n",
        ),
    );
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-timed")).unwrap();
    let out = render_run(&store, &lw, PLAIN).unwrap();
    let rows: Vec<Vec<&str>> = out
        .split("\n\n")
        .nth(1)
        .unwrap()
        .lines()
        .map(|l| l.split_whitespace().collect())
        .collect();
    // The loop runs from its body's first start to its own finish; the
    // body step from its own start to its finish.
    assert!(
        rows.contains(&vec!["1", "@", "l", "done", "20s", "1", "iteration"]),
        "{out}"
    );
    assert!(
        rows.contains(&vec!["`--", "1.1", "$", "b", "done", "15s"]),
        "{out}"
    );
    let header: Vec<&str> = out.split("\n\n").next().unwrap().lines().collect();
    assert_eq!(header[3], "  duration  30s");
}

#[test]
fn runs_show_paints_exits_in_their_tones() {
    const COLOR: Options = Options {
        color: true,
        unicode: false,
    };
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let timed = format!(
        concat!(
            r#"{{"type":"run_started","id":"run-toned","workflow":"toned","launch_dir":"/nowhere","started_at":"2026-12-11T10:00:00Z","at":"2026-12-11T10:00:00.000Z"}}"#,
            "\n",
            "{}\n",
            "{}\n",
            "{}\n",
            "{}\n",
            "{}\n",
        ),
        r#"{ "type": "step_finished", "step": "a", "iteration": 0, "exit": "done", "cost_usd": 0.0, "usage": null, "at": "2026-12-11T10:00:01.000Z" }"#,
        r#"{ "type": "step_finished", "step": "f", "iteration": 0, "exit": "failed", "cost_usd": 0.0, "usage": null, "at": "2026-12-11T10:00:02.000Z" }"#,
        r#"{ "type": "step_finished", "step": "x", "iteration": 0, "exit": "exhausted", "cost_usd": 0.0, "usage": null, "at": "2026-12-11T10:00:03.000Z" }"#,
        r#"{ "type": "step_finished", "step": "k", "iteration": 0, "exit": "skipped", "cost_usd": 0.0, "usage": null, "at": "2026-12-11T10:00:04.000Z" }"#,
        r#"{ "type": "run_finished", "status": "succeeded", "cost_usd": 0.0, "at": "2026-12-11T10:00:04.000Z" }"#,
    );
    let store = timed_store(
        &home,
        "run-toned",
        "steps:\n  - { id: a, uses: s }\n  - { id: f, uses: s, needs: [a] }\n  - { id: x, uses: s, needs: [a] }\n  - { id: k, uses: s, needs: [a] }\n",
        &timed,
    );
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-toned")).unwrap();
    let out = render_run(&store, &lw, COLOR).unwrap();
    assert!(out.contains("\x1b[32msucceeded\x1b[0m"), "{out}");
    assert!(out.contains("\x1b[32mdone\x1b[0m"), "{out}");
    assert!(out.contains("\x1b[31mfailed\x1b[0m"), "{out}");
    assert!(out.contains("\x1b[31mexhausted\x1b[0m"), "{out}");
    assert!(out.contains("\x1b[2mskipped\x1b[0m"), "{out}");
    assert!(!render_run(&store, &lw, PLAIN).unwrap().contains('\x1b'));
}

#[test]
fn runs_show_an_aborted_run_names_the_abort_without_a_resume_command() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let store = timed_store(
        &home,
        "run-aborted",
        "steps:\n  - { id: a, uses: s }\n  - { id: e, uses: s, needs: [a] }\n",
        concat!(
            r#"{"type":"run_started","id":"run-aborted","workflow":"stopped","launch_dir":"/nowhere","started_at":"2026-12-11T10:00:00Z","at":"2026-12-11T10:00:00.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"a","iteration":0,"attempt":1,"at":"2026-12-11T10:00:05.000Z"}"#,
            "\n",
            r#"{"type":"step_retry","step":"a","iteration":0,"attempt":9,"reason":"r","at":"2026-12-11T10:00:05.100Z"}"#,
            "\n",
            r#"{"type":"step_retry","step":"a","iteration":0,"attempt":10,"reason":"r","at":"2026-12-11T10:00:05.200Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"a","iteration":0,"exit":"failed","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:06.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"e","iteration":0,"attempt":1,"at":"2026-12-11T10:00:07.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"e","iteration":0,"exit":"exhausted","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:08.000Z"}"#,
            "\n",
            r#"{"type":"run_finished","status":"aborted","cost_usd":0.0,"at":"2026-12-11T10:00:08.000Z"}"#,
            "\n",
        ),
    );
    let a = store.root.join("steps").join("a");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::write(a.join("attempt-9.err"), "stale\n").unwrap();
    std::fs::write(a.join("attempt-10.err"), "l1\nl2\nl3\nl4\nl5\nl6\nl7\n").unwrap();
    let e = store.root.join("steps").join("e");
    std::fs::create_dir_all(&e).unwrap();
    std::fs::write(e.join("attempt-1.err"), "tired\n").unwrap();
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-aborted")).unwrap();
    let out = render_run(&store, &lw, PLAIN).unwrap();
    assert_eq!(
        out.rsplit("\n\n").next().unwrap(),
        "  aborted by keel abort\n  a failed: steps/a/attempt-10.err\n    l3\n    l4\n    l5\n    l6\n    l7\n  e exhausted: steps/e/attempt-1.err\n    tired\n",
        "{out}"
    );
    assert!(!out.contains("keel resume"), "{out}");
}

#[test]
fn runs_show_prints_tokens_under_a_thousand_plainly() {
    use keel::run_store::Event;
    let (_home, store) = new_store("run-tok2");
    store
        .append(&Event::StepStarted {
            step: "go".into(),
            iteration: 0,
            attempt: 1,
            session: None,
            model: None,
            thinking: None,
        })
        .unwrap();
    store
        .append(&Event::StepFinished {
            step: "go".into(),
            iteration: 0,
            exit: "done".into(),
            cost_usd: 0.0,
            usage: serde_json::json!({ "totalTokens": 850.0 }),
        })
        .unwrap();
    store.snapshot_state().unwrap();
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-tok2")).unwrap();
    let out = render_run(&store, &lw, PLAIN).unwrap();
    assert_eq!(step_rows(&out)[0], "1 * go done 850 tok", "{out}");
}

/// A loop whose 5th iteration failed, re-run with `keel resume --from l`
/// (which invalidates l and its body b) and finished in one iteration.
/// The loop's body exits `retry` until it is `done`.
#[test]
fn runs_show_counts_a_loop_from_its_last_invalidation() {
    use std::fmt::Write;
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let mut lines = String::from(
        r#"{"type":"run_started","id":"run-again","workflow":"again","launch_dir":"/nowhere","started_at":"2026-12-11T10:00:00Z","at":"2026-12-11T10:00:00.000Z"}"#,
    );
    lines.push('\n');
    for it in 1..=5 {
        let exit = if it == 5 { "failed" } else { "retry" };
        let _ = writeln!(
            lines,
            r#"{{"type":"step_started","step":"b","iteration":{it},"attempt":1,"at":"2026-12-11T10:00:0{it}.000Z"}}"#
        );
        let _ = writeln!(
            lines,
            r#"{{"type":"step_finished","step":"b","iteration":{it},"exit":"{exit}","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:0{it}.500Z"}}"#
        );
    }
    lines.push_str(concat!(
        r#"{"type":"run_paused","reason":"waiting_human","at":"2026-12-11T10:00:06.000Z"}"#,
        "\n",
        r#"{"type":"step_invalidated","step":"l","at":"2026-12-11T10:01:00.000Z"}"#,
        "\n",
        r#"{"type":"step_invalidated","step":"b","at":"2026-12-11T10:01:00.000Z"}"#,
        "\n",
        r#"{"type":"step_started","step":"b","iteration":1,"attempt":1,"at":"2026-12-11T10:01:01.000Z"}"#,
        "\n",
        r#"{"type":"step_finished","step":"b","iteration":1,"exit":"done","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:01:02.000Z"}"#,
        "\n",
        r#"{"type":"step_finished","step":"l","iteration":0,"exit":"done","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:01:02.000Z"}"#,
        "\n",
        r#"{"type":"run_finished","status":"succeeded","cost_usd":0.0,"at":"2026-12-11T10:01:02.000Z"}"#,
        "\n",
    ));
    let store = timed_store(
        &home,
        "run-again",
        "steps:\n  - id: l\n    loop: { until: \"steps.b.exit == 'done'\", steps: [{ id: b, uses: s }] }\n",
        &lines,
    );
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-again")).unwrap();
    let out = render_run(&store, &lw, PLAIN).unwrap();
    assert_eq!(
        step_rows(&out),
        ["1 @ l done 1 iteration", "`-- 1.1 $ b done"],
        "{out}"
    );
    assert!(!out.contains("failed"), "{out}");
}

/// A loop body's failure on its 2nd iteration, re-run with `keel resume
/// --from l` (which invalidates l, its body b and its dependent a) and
/// done in one iteration, then a failure of a: only a's failure is still
/// the reason the run waits.
#[test]
fn runs_show_drops_failures_before_their_steps_invalidation() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let store = timed_store(
        &home,
        "run-reinv",
        "steps:\n  - id: l\n    loop: { until: \"steps.b.exit == 'done'\", steps: [{ id: b, uses: s }] }\n  - { id: a, uses: s, needs: [l] }\n",
        concat!(
            r#"{"type":"run_started","id":"run-reinv","workflow":"reinv","launch_dir":"/nowhere","started_at":"2026-12-11T10:00:00Z","at":"2026-12-11T10:00:00.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"b","iteration":1,"attempt":1,"at":"2026-12-11T10:00:01.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"b","iteration":1,"exit":"retry","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:02.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"b","iteration":2,"attempt":1,"at":"2026-12-11T10:00:03.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"b","iteration":2,"exit":"failed","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:04.000Z"}"#,
            "\n",
            r#"{"type":"run_paused","reason":"waiting_human","at":"2026-12-11T10:00:04.000Z"}"#,
            "\n",
            r#"{"type":"step_invalidated","step":"l","at":"2026-12-11T10:01:00.000Z"}"#,
            "\n",
            r#"{"type":"step_invalidated","step":"b","at":"2026-12-11T10:01:00.000Z"}"#,
            "\n",
            r#"{"type":"step_invalidated","step":"a","at":"2026-12-11T10:01:00.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"b","iteration":1,"attempt":1,"at":"2026-12-11T10:01:01.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"b","iteration":1,"exit":"done","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:01:02.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"l","iteration":0,"exit":"done","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:01:02.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"a","iteration":0,"attempt":1,"at":"2026-12-11T10:01:03.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"a","iteration":0,"exit":"failed","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:01:04.000Z"}"#,
            "\n",
            r#"{"type":"run_paused","reason":"waiting_human","at":"2026-12-11T10:01:04.000Z"}"#,
            "\n",
        ),
    );
    for (dir, text) in [("b.2", "old\n"), ("a", "nope\n")] {
        let dir = store.root.join("steps").join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("attempt-1.err"), text).unwrap();
    }
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-reinv")).unwrap();
    let out = render_run(&store, &lw, PLAIN).unwrap();
    assert_eq!(
        out.rsplit("\n\n").next().unwrap(),
        "  a failed: steps/a/attempt-1.err\n    nope\n    keel resume run-reinv --from a\n",
        "{out}"
    );
}

/// A loop that ran out of iterations without a failed body execution:
/// the loop itself is the reason, with no error file to point at.
#[test]
fn runs_show_lists_an_exhausted_loop_alone_when_no_body_execution_failed() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let store = timed_store(
        &home,
        "run-exh",
        "steps:\n  - id: l\n    loop: { until: \"steps.b.exit == 'done'\", steps: [{ id: b, uses: s }] }\n",
        concat!(
            r#"{"type":"run_started","id":"run-exh","workflow":"exh","launch_dir":"/nowhere","started_at":"2026-12-11T10:00:00Z","at":"2026-12-11T10:00:00.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"b","iteration":1,"attempt":1,"at":"2026-12-11T10:00:01.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"b","iteration":1,"exit":"retry","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:02.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"b","iteration":2,"attempt":1,"at":"2026-12-11T10:00:03.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"b","iteration":2,"exit":"retry","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:04.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"l","iteration":0,"exit":"exhausted","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:04.000Z"}"#,
            "\n",
            r#"{"type":"run_paused","reason":"waiting_human","at":"2026-12-11T10:00:04.000Z"}"#,
            "\n",
        ),
    );
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-exh")).unwrap();
    let out = render_run(&store, &lw, PLAIN).unwrap();
    assert_eq!(
        out.rsplit("\n\n").next().unwrap(),
        "  l exhausted\n    keel resume run-exh --from l\n",
        "{out}"
    );
}

/// An approval's declared exit other than `rejected` — here `rework` —
/// reads as a decision taken: green.
#[test]
fn runs_show_paints_an_approvals_declared_exit_green() {
    const COLOR: Options = Options {
        color: true,
        unicode: false,
    };
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let wf = launch_wf(&home, "decided", "steps:\n  - { id: gate, uses: gate }\n");
    write_node(
        &wf,
        "gate",
        "---\ntype: approval\nexits: [done, rework]\n---\nCheck it.\n",
    );
    let store = RunStore::create(
        &home,
        "run-decided",
        "decided",
        &wf,
        &wf,
        &serde_json::json!({}),
    )
    .unwrap();
    std::fs::write(
        store.root.join("events.jsonl"),
        concat!(
            r#"{"type":"run_started","id":"run-decided","workflow":"decided","launch_dir":"/nowhere","started_at":"2026-12-11T10:00:00Z","at":"2026-12-11T10:00:00.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"gate","iteration":0,"exit":"rework","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:05.000Z"}"#,
            "\n",
            r#"{"type":"run_finished","status":"succeeded","cost_usd":0.0,"at":"2026-12-11T10:00:05.000Z"}"#,
            "\n",
        ),
    )
    .unwrap();
    store.snapshot_state().unwrap();
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-decided")).unwrap();
    let out = render_run(&store, &lw, COLOR).unwrap();
    assert!(out.contains("\x1b[32mrework\x1b[0m"), "{out}");
}

/// After `keel resume --from a`, a re-run writes only its own attempt
/// files: `attempt-2.err` and `attempt-3.err` left by the earlier
/// execution (a higher attempt number) are not the run's error — the
/// re-run's `attempt-1.err` is, even though its number is lower.
#[test]
fn runs_show_reads_the_error_of_the_current_execution_not_an_earlier_one() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let store = timed_store(
        &home,
        "run-rerun",
        "steps:\n  - { id: a, uses: s }\n",
        concat!(
            r#"{"type":"run_started","id":"run-rerun","workflow":"rerun","launch_dir":"/nowhere","started_at":"2026-12-11T10:00:00Z","at":"2026-12-11T10:00:00.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"a","iteration":0,"attempt":1,"at":"2026-12-11T10:00:01.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"a","iteration":0,"exit":"failed","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:02.000Z"}"#,
            "\n",
            r#"{"type":"run_paused","reason":"waiting_human","at":"2026-12-11T10:00:02.000Z"}"#,
            "\n",
            r#"{"type":"step_invalidated","step":"a","at":"2026-12-11T10:01:00.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"a","iteration":0,"attempt":1,"at":"2026-12-11T10:01:01.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"a","iteration":0,"exit":"exhausted","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:01:02.000Z"}"#,
            "\n",
            r#"{"type":"run_paused","reason":"waiting_human","at":"2026-12-11T10:01:02.000Z"}"#,
            "\n",
        ),
    );
    let dir = store.root.join("steps").join("a");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in [
        ("attempt-1.err", "OLD1\n"),
        ("attempt-2.err", "OLD2\n"),
        ("attempt-3.err", "OLD3\n"),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        // The first execution's files: written after its start, before
        // the re-run's.
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::from(parse_ms(
                "2026-12-11T10:00:01.500Z",
            )))
            .unwrap();
    }
    std::fs::write(dir.join("attempt-1.err"), "NEW timeout\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(dir.join("attempt-1.err"))
        .unwrap()
        .set_modified(std::time::SystemTime::from(parse_ms(
            "2026-12-11T10:01:01.500Z",
        )))
        .unwrap();
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-rerun")).unwrap();
    let out = render_run(&store, &lw, PLAIN).unwrap();
    assert_eq!(
        out.rsplit("\n\n").next().unwrap(),
        "  a exhausted: steps/a/attempt-1.err\n    NEW timeout\n    keel resume run-rerun --from a\n",
        "{out}"
    );
}

/// A step that failed before launching (its inputs rejected, say) never
/// made a steps/<id> directory: the block points at the step directory
/// alone, with the resume command under it.
#[test]
fn runs_show_a_step_failed_before_launching_points_at_its_step_dir() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let store = timed_store(
        &home,
        "run-prepared",
        "steps:\n  - { id: a, uses: s }\n",
        concat!(
            r#"{"type":"run_started","id":"run-prepared","workflow":"prepared","launch_dir":"/nowhere","started_at":"2026-12-11T10:00:00Z","at":"2026-12-11T10:00:00.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"a","iteration":0,"exit":"failed","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:01.000Z"}"#,
            "\n",
            r#"{"type":"run_paused","reason":"waiting_human","at":"2026-12-11T10:00:01.000Z"}"#,
            "\n",
        ),
    );
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-prepared")).unwrap();
    let out = render_run(&store, &lw, PLAIN).unwrap();
    assert_eq!(
        out.rsplit("\n\n").next().unwrap(),
        "  a failed: steps/a\n    keel resume run-prepared --from a\n",
        "{out}"
    );
}

/// A foreach whose body step failed on two items, plus a separate failing
/// top-level step: both item tails, one resume line through the foreach,
/// then the step's tail and its own resume line — one resume line per
/// top-level step involved.
#[test]
fn runs_show_one_resume_line_per_top_level_step() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let store = timed_store(
        &home,
        "run-fans",
        "steps:\n  - id: fan\n    foreach:\n      items: \"['a', 'b']\"\n      steps:\n        - { id: work, uses: s }\n  - { id: b, uses: s, needs: [fan] }\n",
        concat!(
            r#"{"type":"run_started","id":"run-fans","workflow":"fans","launch_dir":"/nowhere","started_at":"2026-12-11T10:00:00Z","at":"2026-12-11T10:00:00.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"work","iteration":1,"attempt":1,"at":"2026-12-11T10:00:01.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"work","iteration":1,"exit":"failed","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:02.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"work","iteration":2,"attempt":1,"at":"2026-12-11T10:00:01.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"work","iteration":2,"exit":"failed","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:02.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"fan","iteration":0,"exit":"exhausted","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:03.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"b","iteration":0,"attempt":1,"at":"2026-12-11T10:00:04.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"b","iteration":0,"exit":"failed","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:05.000Z"}"#,
            "\n",
            r#"{"type":"run_paused","reason":"waiting_human","at":"2026-12-11T10:00:05.000Z"}"#,
            "\n",
        ),
    );
    for (dir, text) in [
        ("work.1", "boom-1\n"),
        ("work.2", "boom-2\n"),
        ("b", "boom-b\n"),
    ] {
        let dir = store.root.join("steps").join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("attempt-1.err"), text).unwrap();
    }
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-fans")).unwrap();
    let out = render_run(&store, &lw, PLAIN).unwrap();
    assert_eq!(
        out.rsplit("\n\n").next().unwrap(),
        concat!(
            "  work failed: steps/work.1/attempt-1.err\n    boom-1\n",
            "  work failed: steps/work.2/attempt-1.err\n    boom-2\n",
            "    keel resume run-fans --from fan\n",
            "  b failed: steps/b/attempt-1.err\n    boom-b\n",
            "    keel resume run-fans --from b\n",
        ),
        "{out}"
    );
}

/// The header keys paint dim like `keel graph`'s, padded to the widest
/// key — the plain run pads to the same width.
#[test]
fn runs_show_paints_header_keys_dim_padded_to_the_widest() {
    const COLOR: Options = Options {
        color: true,
        unicode: false,
    };
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let store = timed_store(
        &home,
        "run-keyed",
        "steps:\n  - { id: a, uses: s }\n",
        concat!(
            r#"{"type":"run_started","id":"run-keyed","workflow":"run-keyed","launch_dir":"/nowhere","started_at":"2026-12-11T10:00:00Z","at":"2026-12-11T10:00:00.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"a","iteration":0,"attempt":1,"at":"2026-12-11T10:00:01.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"a","iteration":0,"exit":"done","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:02.000Z"}"#,
            "\n",
            r#"{"type":"run_finished","status":"succeeded","cost_usd":0.0,"at":"2026-12-11T10:00:02.000Z"}"#,
            "\n",
        ),
    );
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-keyed")).unwrap();
    let out = render_run(&store, &lw, COLOR).unwrap();
    assert!(
        out.contains("\n  \x1b[2mworkflow\x1b[0m  run-keyed"),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "\n  \x1b[2mdir     \x1b[0m  {}",
            store.root.display()
        )),
        "{out}"
    );
    let plain = render_run(&store, &lw, PLAIN).unwrap();
    assert!(plain.contains("\n  workflow  run-keyed"), "{plain}");
    assert!(
        plain.contains(&format!("\n  dir       {}", store.root.display())),
        "{plain}"
    );
    assert!(!plain.contains('\x1b'), "{plain}");
}

/// Every failed iteration of a loop body shows its own error: iteration
/// 1's file was written before iteration 2 started, and is still the
/// error of iteration 1's execution.
#[test]
fn runs_show_reads_each_failed_iterations_own_error() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let store = timed_store(
        &home,
        "run-loop",
        "steps:\n  - id: l\n    loop:\n      max_iterations: 2\n      until: steps.v.exit == 'done'\n      steps:\n        - { id: v, uses: s }\n",
        concat!(
            r#"{"type":"run_started","id":"run-loop","workflow":"loop","launch_dir":"/nowhere","started_at":"2026-12-11T10:00:00Z","at":"2026-12-11T10:00:00.000Z"}"#,
            "\n",
            r#"{"type":"block_started","step":"l","iteration":0,"kind":"loop","at":"2026-12-11T10:00:00.100Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"v","iteration":1,"attempt":1,"at":"2026-12-11T10:00:01.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"v","iteration":1,"exit":"failed","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:02.000Z"}"#,
            "\n",
            r#"{"type":"step_started","step":"v","iteration":2,"attempt":1,"at":"2026-12-11T10:00:03.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"v","iteration":2,"exit":"failed","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:04.000Z"}"#,
            "\n",
            r#"{"type":"step_finished","step":"l","iteration":0,"exit":"exhausted","cost_usd":0.0,"usage":null,"at":"2026-12-11T10:00:04.000Z"}"#,
            "\n",
            r#"{"type":"run_paused","reason":"waiting_human","at":"2026-12-11T10:00:04.000Z"}"#,
            "\n",
        ),
    );
    for (dir, text, at) in [
        ("v.1", "ONE\n", "2026-12-11T10:00:01.500Z"),
        ("v.2", "TWO\n", "2026-12-11T10:00:03.500Z"),
    ] {
        let dir = store.root.join("steps").join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("attempt-1.err");
        std::fs::write(&path, text).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::from(parse_ms(at)))
            .unwrap();
    }
    let lw = load_workflow_dir(&store.root.join("workflow"), Some("run-loop")).unwrap();
    let out = render_run(&store, &lw, PLAIN).unwrap();
    assert!(
        out.contains("  v failed: steps/v.1/attempt-1.err\n    ONE\n"),
        "{out}"
    );
    assert!(
        out.contains("  v failed: steps/v.2/attempt-1.err\n    TWO\n"),
        "{out}"
    );
}
