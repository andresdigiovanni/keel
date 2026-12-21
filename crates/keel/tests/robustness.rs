//! The keel binary under conditions a run meets outside the happy path: an
//! abort from another process, a stderr nobody reads, a script that reads
//! stdin, a live workflow folder edited mid-run, an event log a crash cut
//! short.

use common::{TempDir, make_executable};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

mod common;

/// A launch folder with a project `.keel/`, a `$KEEL_HOME` and a fake pi
/// that only answers `--version` (no agent node runs here).
struct Project {
    _tmp: TempDir,
    launch: PathBuf,
    home: PathBuf,
    pi: PathBuf,
}

impl Project {
    fn new() -> Self {
        let tmp = TempDir::new();
        let launch = tmp.as_ref().join("launch");
        let home = tmp.as_ref().join("home");
        std::fs::create_dir_all(launch.join(".keel/workflows")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let pi = tmp.as_ref().join("pi");
        std::fs::write(&pi, "#!/bin/sh\necho 1.7.0\n").unwrap();
        make_executable(&pi);
        Project {
            _tmp: tmp,
            launch,
            home,
            pi,
        }
    }

    /// A workflow of the project: `workflow.yaml` and one script node per
    /// `(name, script)`, each mapping exit 0 to `done`.
    fn workflow(&self, name: &str, yaml: &str, scripts: &[(&str, &str)]) -> PathBuf {
        let dir = self.launch.join(".keel/workflows").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("workflow.yaml"), yaml).unwrap();
        for (node, script) in scripts {
            let node_dir = dir.join("nodes").join(node);
            std::fs::create_dir_all(&node_dir).unwrap();
            std::fs::write(
                node_dir.join("NODE.md"),
                "---\ntype: script\nscript: run.sh\n---\n",
            )
            .unwrap();
            std::fs::write(node_dir.join("run.sh"), script).unwrap();
        }
        dir
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_keel"));
        cmd.args(args)
            .env("KEEL_HOME", &self.home)
            .current_dir(&self.launch);
        cmd
    }

    /// `keel run <wf>`, spawned with the given stdio.
    fn spawn_run(&self, wf: &str, stdin: Stdio, stderr: Stdio) -> Child {
        self.command(&["run", wf, "--pi-bin", self.pi.to_str().unwrap()])
            .stdin(stdin)
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn()
            .unwrap()
    }

    /// The one run of the history.
    fn run_dir(&self) -> PathBuf {
        let mut runs: Vec<PathBuf> = std::fs::read_dir(self.home.join("history"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(runs.len(), 1, "one run: {runs:?}");
        runs.pop().unwrap()
    }
}

/// Wait for `child` at most `limit`; a child still running is killed and
/// the test fails: keel hung.
fn wait_or_fail(child: &mut Child, limit: Duration, what: &str) -> i32 {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code().unwrap_or(-1);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{what}: keel still running after {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn events(run: &Path) -> String {
    std::fs::read_to_string(run.join("events.jsonl")).unwrap()
}

#[test]
fn an_abort_stops_the_keel_that_advances_the_run() {
    // s1 runs until the abort kills it; s2 would run on s1's `failed` —
    // it must not: the aborted run launches nothing more.
    let p = Project::new();
    p.workflow(
        "ab",
        "steps:\n  - id: s1\n    uses: slow\n  - id: s2\n    uses: after\n    needs: [s1]\n    when: steps.s1.exit == 'failed'\n",
        &[
            ("slow", "sleep 30\n"),
            ("after", "touch \"$KEEL_WORKDIR/after-ran\"\n"),
        ],
    );
    let mut keel = p.spawn_run("ab", Stdio::null(), Stdio::null());

    // Until s1's process is recorded.
    let deadline = Instant::now() + Duration::from_secs(10);
    let run = loop {
        let started = std::fs::read_dir(p.home.join("history"))
            .ok()
            .and_then(|mut d| d.next())
            .map(|e| e.unwrap().path())
            .filter(|run| {
                std::fs::read_to_string(run.join("events.jsonl"))
                    .is_ok_and(|ev| ev.contains("proc_started"))
            });
        if let Some(run) = started {
            break run;
        }
        assert!(Instant::now() < deadline, "s1 never started");
        std::thread::sleep(Duration::from_millis(20));
    };
    let id = run.file_name().unwrap().to_str().unwrap().to_string();
    let abort = p.command(&["abort", &id]).output().unwrap();
    assert!(abort.status.success(), "{abort:?}");

    let code = wait_or_fail(&mut keel, Duration::from_secs(15), "abort");
    assert_eq!(code, 1, "an aborted run exits 1");
    assert!(
        !p.launch.join("after-ran").exists(),
        "s2 ran after the abort"
    );
    let log = events(&run);
    assert!(
        !log.contains("\"status\":\"succeeded\""),
        "the run must not end succeeded: {log}"
    );
    assert!(
        !log.contains("\"step\":\"s1\",\"type\":\"step_finished\"")
            && !log.contains("\"step\":\"s2\""),
        "nothing is recorded after the abort: {log}"
    );
    let state = std::fs::read_to_string(run.join("state.json")).unwrap();
    assert!(state.contains("\"status\": \"aborted\""), "{state}");
}

#[test]
fn a_run_whose_stderr_nobody_reads_does_not_hang() {
    // The step fails before it runs (its workdir does not exist), which
    // writes the error to stderr from a worker thread: a closed pipe there
    // must not stop the worker from reporting.
    let p = Project::new();
    p.workflow(
        "ep",
        "steps:\n  - id: a\n    uses: p\n    workdir: \"no-such-dir\"\n",
        &[("p", "true\n")],
    );
    let mut keel = p.spawn_run("ep", Stdio::null(), Stdio::piped());
    drop(keel.stderr.take());
    let code = wait_or_fail(&mut keel, Duration::from_secs(20), "closed stderr");
    assert_eq!(code, 2, "the failed step parks the run for a human");
}

#[test]
fn a_script_reads_no_stdin_of_keel() {
    let p = Project::new();
    p.workflow(
        "rd",
        "steps:\n  - id: r\n    uses: r\n",
        &[("r", "if read x; then echo \"got:$x\"; else echo eof; fi\n")],
    );
    let mut keel = p.spawn_run("rd", Stdio::piped(), Stdio::null());
    // A line on keel's stdin, which stays open: a script that inherited it
    // would read the line (or wait for one).
    let mut stdin = keel.stdin.take().unwrap();
    stdin.write_all(b"hola\n").unwrap();
    let code = wait_or_fail(&mut keel, Duration::from_secs(20), "stdin");
    drop(stdin);
    assert_eq!(code, 0);
    let out = std::fs::read_to_string(p.run_dir().join("steps/r/attempt-1.out")).unwrap();
    assert_eq!(out.trim(), "eof");
}

#[test]
fn a_run_executes_its_frozen_copy_not_the_live_folder() {
    // w edits the live folder's x/run.sh, as an agent working in the
    // project could: x still runs what the run froze.
    let p = Project::new();
    p.workflow(
        "lv",
        "steps:\n  - id: w\n    uses: w\n  - id: x\n    uses: x\n    needs: [w]\n",
        &[
            (
                "w",
                "echo 'echo EDITED' > \"$KEEL_WORKDIR/.keel/workflows/lv/nodes/x/run.sh\"\n",
            ),
            ("x", "echo ORIGINAL\n"),
        ],
    );
    let mut keel = p.spawn_run("lv", Stdio::null(), Stdio::null());
    assert_eq!(wait_or_fail(&mut keel, Duration::from_secs(20), "lv"), 0);
    let run = p.run_dir();
    let out = std::fs::read_to_string(run.join("steps/x/attempt-1.out")).unwrap();
    assert_eq!(out.trim(), "ORIGINAL");
    // The copy itself is read-only.
    let script = run.join("workflow/nodes/x/run.sh");
    assert!(std::fs::metadata(&script).unwrap().permissions().readonly());
}

#[test]
fn a_torn_last_event_line_leaves_the_run_readable_and_resumable() {
    let p = Project::new();
    p.workflow(
        "tn",
        "steps:\n  - id: a\n    uses: a\n  - id: b\n    uses: a\n    needs: [a]\n",
        &[("a", "true\n")],
    );
    let mut keel = p.spawn_run("tn", Stdio::null(), Stdio::null());
    assert_eq!(wait_or_fail(&mut keel, Duration::from_secs(20), "tn"), 0);
    let run = p.run_dir();
    let id = run.file_name().unwrap().to_str().unwrap().to_string();
    // What a crash mid-append leaves: half a line, no line feed.
    let mut log = std::fs::OpenOptions::new()
        .append(true)
        .open(run.join("events.jsonl"))
        .unwrap();
    log.write_all(br#"{"at":"2026-12-21T08:52:23.771Z","attempt":1,"iter"#)
        .unwrap();
    drop(log);

    let show = p.command(&["runs-show", &id]).output().unwrap();
    assert!(show.status.success(), "{show:?}");

    let resume = p
        .command(&[
            "resume",
            &id,
            "--from",
            "b",
            "--pi-bin",
            p.pi.to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(resume.status.code(), Some(0), "{resume:?}");
    // The torn line is gone, every line parses.
    for line in events(&run).lines() {
        serde_json::from_str::<serde_json::Value>(line).expect(line);
    }
}
