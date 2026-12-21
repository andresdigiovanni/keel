// Does exec_ask::prompt_answer prompt on stderr (prints `answer > ` on the
// terminal) even when stdout is not a TTY? Run under `script -q /dev/null`:
// stdin and stderr are then a real TTY pair, stdout redirected to a file.
// Exit 0: it prompted (stderr). Exit 7: it parked (checked stdout).
use keel::exec_pi::Question;
use std::io::IsTerminal;

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--fdcheck") {
        eprintln!(
            "in={} out={} err={}",
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
            std::io::stderr().is_terminal()
        );
        std::process::exit(0);
    }
    if std::env::args().nth(1).as_deref() == Some("--prompt") {
        let q = Question {
            question: "Which db?".into(),
            options: vec!["pg".into(), "mysql".into()],
        };
        match keel::exec_ask::prompt_answer(&q) {
            Ok(Some(_)) => std::process::exit(0),
            Ok(None) => std::process::exit(7),
            Err(_) => std::process::exit(1),
        }
    }
    let exe = std::env::current_exe().unwrap();
    let out = std::env::temp_dir().join("keel-tty-prompt-out");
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
    // Give the prompt time to appear, then answer.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let _ = si.write_all(b"1\n");
    let _ = si.flush();
    let status = child.wait().expect("wait script");
    let leaked = std::fs::read_to_string(&out).unwrap_or_default();
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    if leaked.contains("answer >") {
        std::process::exit(8); // the prompt went to stdout
    }
    std::process::exit(0);
}

#[cfg(not(unix))]
fn main() {}
