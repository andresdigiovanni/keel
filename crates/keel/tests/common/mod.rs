#![allow(dead_code)]

use keel::run_store::RunStore;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// A self-cleaning temp dir under the system temp.
pub struct TempDir(PathBuf);

static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

impl TempDir {
    pub fn new() -> Self {
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("keel-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Recursively copy `src` into `dest` (created if missing), following
/// symlinks like the run store's freeze does.
pub fn copy_dir(src: &Path, dest: &Path) {
    std::fs::create_dir_all(dest).expect("create dest dir");
    for entry in std::fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let to = dest.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), &to).expect("copy file");
        }
    }
}

/// `tests/fixtures/<name>`, absolute: a test changes the process cwd while
/// others run.
pub fn fixture_src(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Copy fixture `name` into a fresh temp dir; returns the dir (keep it
/// alive) and the workflow folder `<dir>/<name>`.
pub fn fixture(name: &str) -> (TempDir, PathBuf) {
    let tmp = TempDir::new();
    let dest = tmp.as_ref().join(name);
    copy_dir(&fixture_src(name), &dest);
    (tmp, dest)
}

/// A fresh copy of the minimal fixture at the root of a temp dir.
pub fn minimal_workflow() -> TempDir {
    let dir = TempDir::new();
    copy_dir(&fixture_src("minimal"), dir.as_ref());
    dir
}

/// The inputs [`new_store`] creates its runs with.
pub fn minimal_inputs() -> Value {
    json!({"ticket": "KEEL-1"})
}

/// A run of the minimal fixture created (snapshot at "running") under a
/// fresh home; the store's files live under the returned home.
pub fn new_store(id: &str) -> (TempDir, RunStore) {
    let home = TempDir::new();
    let wf = minimal_workflow();
    let store = RunStore::create(
        home.as_ref(),
        id,
        "minimal",
        wf.as_ref(),
        wf.as_ref(),
        &minimal_inputs(),
    )
    .expect("create run store");
    (home, store)
}

/// Rewrite `<dir>/<file>` through `edit`.
pub fn edit_file(dir: &Path, file: &str, edit: impl FnOnce(String) -> String) {
    let path = dir.join(file);
    let body =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    std::fs::write(&path, edit(body)).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

/// Make `path` executable (a fake binary).
///
/// A child process replaces the file with a copy. A test that starts a process
/// while another one writes its fake binary inherits the open file for a
/// moment, and running it then fails with "Text file busy". This process never
/// opens the copy for writing, so nothing can inherit it.
pub fn make_executable(path: &Path) {
    let status = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            r#"cp "$1" "$1.new" && chmod 755 "$1.new" && mv -f "$1.new" "$1""#,
            "sh",
        ])
        .arg(path)
        .status()
        .expect("run sh");
    assert!(status.success(), "could not make {path:?} executable");
}

/// Write `<wf_dir>/nodes/<name>/NODE.md` with `contents` (frontmatter and
/// body) and return its path.
pub fn write_node(wf_dir: &Path, name: &str, contents: &str) -> PathBuf {
    let dir = wf_dir.join("nodes").join(name);
    std::fs::create_dir_all(&dir).expect("create node dir");
    let path = dir.join("NODE.md");
    std::fs::write(&path, contents).expect("write NODE.md");
    path
}

/// Write a script node: `run.sh` holding `script`, and a `NODE.md` with
/// `type: script`, `script: run.sh` and the `extra` frontmatter lines
/// (e.g. `"exit_codes: { 0: done }\n"`). Returns the NODE.md path.
pub fn write_script_node(wf_dir: &Path, name: &str, script: &str, extra: &str) -> PathBuf {
    let path = write_node(
        wf_dir,
        name,
        &format!("---\ntype: script\nscript: run.sh\n{extra}---\n"),
    );
    std::fs::write(path.with_file_name("run.sh"), format!("{script}\n")).expect("write run.sh");
    path
}

/// Write `<home>/workflows/<name>/workflow.yaml` holding `yaml`; returns the folder.
pub fn write_workflow(home: &Path, name: &str, yaml: &str) -> PathBuf {
    let wf = home.join("workflows").join(name);
    std::fs::create_dir_all(&wf).expect("create workflow dir");
    std::fs::write(wf.join("workflow.yaml"), yaml).expect("write workflow.yaml");
    wf
}

/// `<home>/workflows/leaf`: input `n` (string), `result: out`. `out` is a json
/// script with exits `done` (0) and `changes` (3): it prints `{"v": "<n>"}`
/// and exits 3 when `n` is `redo`. Returns the folder.
pub fn leaf_workflow(home: &Path) -> PathBuf {
    let wf = write_workflow(
        home,
        "leaf",
        "inputs:\n  n: { type: string }\nresult: out\nsteps:\n  - id: out\n    uses: out\n    with: { n: \"{{ inputs.n }}\" }\n",
    );
    write_script_node(
        &wf,
        "out",
        "echo \"{\\\"v\\\": \\\"$KEEL_INPUT_N\\\"}\"\nif [ \"$KEEL_INPUT_N\" = redo ]; then exit 3; fi",
        "inputs:\n  n: { type: string }\nexit_codes: { 0: done, 3: changes }\noutput_format: json\noutput_schema: { type: object, properties: { v: { type: string } } }\n",
    );
    wf
}

/// The `--session-id` a pi invocation logged by [`fake_pi`] ran with.
#[allow(dead_code)]
pub fn session_of(invocation: &str) -> &str {
    invocation
        .split("--session-id ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("no --session-id in: {invocation}"))
}

/// A fake pi binary: logs every invocation's args, one line each, to
/// `<dir>/pi.log` and writes a valid KEEL_RESULT `{exit: done, output:
/// {word: hi}}` on every call — or none on the first call when
/// `fail_first` is set (a run that ends without submitting).
pub fn fake_pi(dir: &Path, fail_first: bool) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let marker = dir.join("submitted-once");
    let path = dir.join("pi");
    let script = format!(
        r#"#!/bin/sh
echo "$* $(cat)" >> "{log}"
echo '{{"type":"session","version":3,"id":"sess-1"}}'
if [ "{fail_first}" = "1" ] && [ ! -f "{log2}" ]; then
  touch "{log2}"
  echo '{{"type":"message_end","message":{{"role":"assistant","usage":{{"cost":{{"total":0.01}}}}}}}}'
  echo '{{"type":"agent_settled","aborted":false}}'
  exit 0
fi
echo '{{"type":"message_end","message":{{"role":"assistant","usage":{{"cost":{{"total":0.01}}}}}}}}'
echo '{{"type":"agent_settled","aborted":false}}'
printf '%s' '{{"exit":"done","output":{{"word":"hi"}}}}' > "$KEEL_RESULT"
"#,
        log = dir.join("pi.log").display(),
        log2 = marker.display(),
        fail_first = if fail_first { "1" } else { "0" },
    );
    std::fs::write(&path, script).unwrap();
    make_executable(&path);
    path
}

/// `script(1)` running `sh -c <inner>` on a pty, recording the session to
/// `typescript`. BSD script (macOS) takes the command after the file;
/// util-linux script (Linux) takes it with `-c` and needs `-e` to return
/// the command's exit code.
pub fn script(typescript: &Path, inner: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new("/usr/bin/script");
    if cfg!(target_os = "linux") {
        cmd.args(["-q", "-e", "-c", inner])
            .arg(typescript)
            .env("SHELL", "/bin/sh");
    } else {
        cmd.arg("-q").arg(typescript).args(["/bin/sh", "-c", inner]);
    }
    cmd
}
