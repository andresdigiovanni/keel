//! `keel --help` and each command's `--help` document every command and
//! every argument, plus where keel keeps its state and its exit codes.

fn help(args: &[&str]) -> String {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(args)
        .output()
        .expect("run keel");
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const COMMANDS: [&str; 11] = [
    "validate",
    "graph",
    "run",
    "approve",
    "reject",
    "answer",
    "resume",
    "abort",
    "runs",
    "runs-show",
    "workflows",
];

#[test]
fn the_top_level_help_lists_every_command_keel_home_and_the_exit_codes() {
    let top = help(&["--help"]);
    for c in COMMANDS {
        assert!(top.contains(&format!("  {c} ")), "{c} missing from:\n{top}");
    }
    assert!(top.contains("KEEL_HOME"), "{top}");
    assert!(
        top.contains("waiting_input") && top.contains("waiting_human"),
        "{top}"
    );
}

#[test]
fn run_help_shows_an_input_example_and_where_to_find_a_workflows_inputs() {
    let text = help(&["run", "--help"]);
    assert!(text.contains("keel run demo -i ticket="), "{text}");
    assert!(text.contains("keel workflows <NAME>"), "{text}");
}

#[test]
fn every_positional_argument_has_a_description() {
    for c in COMMANDS {
        let text = help(&[c, "--help"]);
        let args = text
            .split("Arguments:")
            .nth(1)
            .map(|a| a.split("Options:").next().unwrap_or(""));
        for line in args.unwrap_or("").lines().filter(|l| !l.trim().is_empty()) {
            let (name, desc) = line
                .trim()
                .split_once(char::is_whitespace)
                .unwrap_or((line.trim(), ""));
            assert!(
                !desc.trim().is_empty(),
                "keel {c}: argument {name} has no description:\n{text}"
            );
        }
    }
}
