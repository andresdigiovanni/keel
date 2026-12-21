//! CLI subcommands of keel.
pub mod abort;
pub mod answer;
pub mod approve;
pub mod graph;
pub mod progress;
pub mod render;
pub mod resume;
pub mod run;
pub mod runs;
pub mod summary;
pub mod tool_feed;
pub mod validate;
pub mod workflows;

/// How a command reports: human text, or one JSON document on stdout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    #[default]
    Text,
    Json,
}
