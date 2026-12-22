//! CLI subcommands of keel.
pub mod abort;
pub mod answer;
pub mod approve;
pub mod clean;
pub mod graph;
pub mod init;
pub mod progress;
pub mod render;
pub mod resume;
pub mod run;
pub mod runs;
pub(crate) mod stop;
pub mod summary;
pub mod tool_feed;
pub mod validate;
pub mod workflows;

/// Print a command's output on stdout. A reader that went away
/// (`keel runs | head`) has all it wanted: no error, and no panic as
/// `print!` makes of it.
pub(crate) fn print_out(text: &str) -> anyhow::Result<()> {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}

/// How a command reports: human text, or one JSON document on stdout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    #[default]
    Text,
    Json,
}
