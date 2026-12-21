use keel::exec_ask::parse_answer;
use keel::exec_ask::prompt_answer;
use keel::exec_pi::Question;

fn opts() -> Vec<String> {
    vec!["pg".into(), "sqlite".into()]
}

#[test]
fn a_number_picks_an_offered_option() {
    assert_eq!(parse_answer("2\n", &opts()), Some("sqlite".into()));
}

#[test]
fn a_number_outside_the_options_asks_again() {
    assert_eq!(parse_answer("3\n", &opts()), None);
    assert_eq!(parse_answer("0\n", &opts()), None);
}

#[test]
fn without_options_a_number_is_the_answer() {
    assert_eq!(parse_answer(" 3 \n", &[]), Some("3".into()));
}

#[test]
fn text_is_the_answer_trimmed_and_an_empty_line_asks_again() {
    assert_eq!(
        parse_answer("  use mysql \n", &opts()),
        Some("use mysql".into())
    );
    assert_eq!(parse_answer("   \n", &opts()), None);
}

#[test]
fn without_a_terminal_nothing_is_asked() {
    // cargo test captures stdout: never a TTY here.
    let q = Question {
        question: "Which db?".into(),
        options: opts(),
    };
    assert_eq!(prompt_answer(&q).unwrap(), None);
}

#[test]
fn a_negative_number_asks_again() {
    assert_eq!(parse_answer("-1\n", &opts()), None);
}

#[test]
fn a_number_with_a_plus_sign_picks_an_offered_option() {
    assert_eq!(parse_answer("+2\n", &opts()), Some("sqlite".into()));
}

#[test]
fn a_number_too_large_to_hold_asks_again() {
    assert_eq!(parse_answer("99999999999999999999\n", &opts()), None);
}

#[test]
fn the_prompt_goes_to_stderr_when_stdout_is_not_a_tty() {
    // The helper runs under script(1): stdin/stderr are a TTY, stdout is a
    // file. A prompt on stderr answers and exits 0; a prompt that needs
    // stdout parks instead (exit 7).
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel-tty-prompt")).status();
    let status = out.expect("run tty helper");
    assert_eq!(
        status.code(),
        Some(0),
        "the answer prompt did not come from stderr (0 = prompted, 7 = parked, 1 = error)"
    );
}

#[test]
fn the_approval_prompt_goes_to_stderr_when_stdout_is_not_a_tty() {
    // Same shape as the answer prompt: script(1) gives stdin/stderr a TTY,
    // stdout is a file. Exit 0: approved (prompted); 7: parked.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel-tty-approve")).status();
    let status = out.expect("run tty helper");
    assert_eq!(
        status.code(),
        Some(0),
        "the approval prompt did not come from stderr (0 = prompted, 7 = parked, 1 = error)"
    );
}
