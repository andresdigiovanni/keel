// Does exec_approval::wait_approval prompt on stderr when stdout is not a
// TTY? Same shape as keel-tty-prompt. Exit 0: approved (prompted); 2:
// rejected (prompted); 7: parked; 1: error.
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--prompt") {
        let home = std::env::temp_dir().join("keel-tty-approve-home");
        let _ = std::fs::remove_dir_all(&home);
        let wf = home.join("wf");
        std::fs::create_dir_all(&wf).expect("mkdir wf");
        std::fs::write(
            wf.join("workflow.yaml"),
            "steps:\n  gate:\n    approval: proceed\n",
        )
        .expect("write wf");
        let root = home.join("runs").join("r1");
        let run = keel::run_store::RunStore::create(
            &home,
            "r1",
            "wf",
            &wf,
            &root,
            &serde_json::json!({}),
        )
        .expect("run store");
        let outcome = keel::exec_approval::wait_approval(
            &run,
            "gate",
            "Proceed?",
            &["done".to_string(), "rejected".to_string()],
            true,
            0,
        )
        .expect("wait_approval");
        match outcome.exit.as_deref() {
            Some("done") => std::process::exit(0),
            Some(_) => std::process::exit(2),
            None => std::process::exit(7),
        }
    }
    let exe = std::env::current_exe().unwrap();
    let out = std::env::temp_dir().join("keel-tty-approve-out");
    let inner = format!("exec 1>{}; exec {} --prompt", out.display(), exe.display());
    // BSD script (macOS) takes the command after the file; util-linux
    // script (Linux) takes it with -c and returns its exit code with -e.
    let mut script = std::process::Command::new("/usr/bin/script");
    if cfg!(target_os = "linux") {
        script
            .args(["-q", "-e", "-c", &inner, "/dev/null"])
            .env("SHELL", "/bin/sh");
    } else {
        script.args(["-q", "/dev/null", "/bin/sh", "-c", &inner]);
    }
    let mut child = script
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("spawn script");
    use std::io::Write;
    let mut si = child.stdin.take().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(500));
    let _ = si.write_all(b"y\n");
    let _ = si.flush();
    let status = child.wait().expect("wait script");
    let _ = si;
    std::process::exit(status.code().unwrap_or(1));
}
