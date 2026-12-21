use anyhow::Result;
use clap::{CommandFactory, Parser, Subcommand};
use keel::commands::{self, Format};
use keel::keel_home;
use std::path::PathBuf;

/// A local workflow engine for AI agents: workflows are YAML + Markdown
/// folders, each node's agent runs on pi, and code routes between nodes.
#[derive(Parser)]
#[command(
    name = "keel",
    version,
    after_help = "Workflows: <project>/.keel/workflows/<name>/ (local, wins) or $KEEL_HOME/workflows/<name>/.\n\
Environment: KEEL_HOME  where keel keeps workflows and run history (default: ~/.keel).\n\
Exit codes of run, resume, approve, reject and answer: 0 succeeded, 2 waiting_input or waiting_human, 1 aborted or error."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Validate workflows statically (graph, templates, exits, models).
    Validate {
        /// Workflow to check; every local and global workflow when omitted.
        name: Option<String>,
    },
    /// Show a workflow's steps in the order they can run.
    Graph {
        /// Workflow name.
        name: String,
    },
    /// List the workflows a name can run from here, with their descriptions.
    Workflows {
        /// A workflow to show in detail: its usage, inputs and an example.
        name: Option<String>,
        /// text, or json: the list, or the one workflow's detail, on stdout.
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// Run a workflow end to end.
    #[command(
        after_help = "Inputs: `keel workflows <NAME>` shows a workflow's usage, its inputs \
and which ones every run must pass.\n\
Example: keel run demo -i ticket=PROJ-123 (one -i per input; quote a value with spaces: -i title=\"Login fails\")"
    )]
    Run {
        /// Workflow name (its folder under .keel/workflows or $KEEL_HOME).
        name: String,
        /// Workflow input as KEY=VALUE (repeatable).
        #[arg(short = 'i', value_name = "KEY=VALUE")]
        inputs: Vec<String>,
        /// Override the pi binary (tests).
        #[arg(long, hide = true)]
        pi_bin: Option<PathBuf>,
        /// Also print a line for each tool an agent starts
        #[arg(long)]
        verbose: bool,
        /// text, or json: one summary object on stdout.
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// Decide a step parked on waiting input: exit done, or the one --exit names.
    Approve {
        /// Run id, as `keel runs` lists it.
        run: String,
        /// The approval step to decide; required when more than one waits.
        step: Option<String>,
        /// Comment for the decision's output (null when omitted).
        #[arg(short, long)]
        message: Option<String>,
        /// The exit to record; one the approval node declares.
        #[arg(long, value_name = "EXIT")]
        exit: Option<String>,
        /// Also print a line for each tool an agent starts
        #[arg(long)]
        verbose: bool,
        /// text, or json: one summary object on stdout.
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// Reject a step parked on waiting input.
    Reject {
        /// Run id, as `keel runs` lists it.
        run: String,
        /// The approval step to decide; required when more than one waits.
        step: Option<String>,
        /// Comment for the decision's output (null when omitted).
        #[arg(short, long)]
        message: Option<String>,
        /// Also print a line for each tool an agent starts
        #[arg(long)]
        verbose: bool,
        /// text, or json: one summary object on stdout.
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// Answer a question an agent asked, then continue the run.
    Answer {
        /// Run id, as `keel runs` lists it.
        run: String,
        /// The asking step; required when more than one waits.
        step: Option<String>,
        /// The answer.
        #[arg(
            short,
            long,
            required_unless_present = "option",
            conflicts_with = "option"
        )]
        message: Option<String>,
        /// Pick the n-th option the question offered (from 1).
        #[arg(long, value_name = "N")]
        option: Option<usize>,
        /// Override the pi binary (tests).
        #[arg(long, hide = true)]
        pi_bin: Option<PathBuf>,
        /// Also print a line for each tool an agent starts
        #[arg(long)]
        verbose: bool,
        /// text, or json: one summary object on stdout.
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// Continue an interrupted or paused run.
    Resume {
        /// Run id, as `keel runs` lists it.
        run: String,
        /// Re-run this step and its dependents.
        #[arg(long)]
        from: Option<String>,
        /// Raise the run's cost limit (USD).
        #[arg(long)]
        cost_limit: Option<f64>,
        /// Override the pi binary (tests).
        #[arg(long, hide = true)]
        pi_bin: Option<PathBuf>,
        /// Also print a line for each tool an agent starts
        #[arg(long)]
        verbose: bool,
        /// text, or json: one summary object on stdout.
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// Kill a run's live processes and mark it aborted.
    Abort {
        /// Run id, as `keel runs` lists it.
        run: String,
    },
    /// List the current folder's runs (every run with --all).
    Runs {
        /// List every run, with the folder it was launched from.
        #[arg(long)]
        all: bool,
        /// text, or json: a list of runs on stdout.
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// Show one run's path, per-step exits, cost and transcripts.
    RunsShow {
        /// Run id, as `keel runs` lists it.
        run: String,
        /// text, or json: one summary object on stdout.
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
}

/// The long options `keel run` declares, as clap defines them.
fn run_options() -> Vec<commands::run::RunOption> {
    let cli = Cli::command();
    let Some(run) = cli.find_subcommand("run") else {
        return Vec::new();
    };
    run.get_arguments()
        .filter_map(|arg| {
            Some(commands::run::RunOption {
                long: arg.get_long()?.to_string(),
                takes_value: arg.get_action().takes_values(),
                hidden: arg.is_hide_set(),
            })
        })
        .collect()
}

fn main() {
    if let Err(err) = run() {
        eprintln!("keel: {err}");
        std::process::exit(1);
    }
}
fn run() -> Result<()> {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            // `keel run <wf> --question x`: say how inputs are passed, with
            // the workflow's usage, instead of clap's generic error.
            let args: Vec<String> = std::env::args_os()
                .skip(1)
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            if e.kind() == clap::error::ErrorKind::UnknownArgument
                && args.first().is_some_and(|a| a == "run")
                && let Some(err) = commands::run::misused_run_error(&args[1..], &run_options())
            {
                return Err(err);
            }
            e.exit()
        }
    };
    let code = match cli.command {
        Command::Validate { name } => commands::validate::cmd_validate(name)?,
        Command::Graph { name } => commands::graph::cmd_graph(&name)?,
        Command::Workflows { name, format } => {
            commands::workflows::cmd_workflows(name.as_deref(), format)?
        }
        Command::Run {
            name,
            inputs,
            pi_bin,
            verbose,
            format,
        } => {
            commands::progress::start(verbose);
            commands::run::cmd_run(&name, inputs, pi_bin, format)?
        }
        Command::Approve {
            run,
            step,
            message,
            exit,
            verbose,
            format,
        } => {
            commands::progress::start(verbose);
            commands::approve::cmd_approve(
                &keel_home::keel_home()?,
                &run,
                step,
                message,
                exit.as_deref().unwrap_or("done"),
                format,
            )?
        }
        Command::Reject {
            run,
            step,
            message,
            verbose,
            format,
        } => {
            commands::progress::start(verbose);
            commands::approve::cmd_approve(
                &keel_home::keel_home()?,
                &run,
                step,
                message,
                "rejected",
                format,
            )?
        }
        Command::Resume {
            run,
            from,
            cost_limit,
            pi_bin,
            verbose,
            format,
        } => {
            commands::progress::start(verbose);
            commands::resume::cmd_resume(&run, from, cost_limit, pi_bin, format)?
        }
        Command::Answer {
            run,
            step,
            message,
            option,
            pi_bin,
            verbose,
            format,
        } => {
            commands::progress::start(verbose);
            commands::answer::cmd_answer(
                &keel_home::keel_home()?,
                &run,
                step,
                message,
                option,
                pi_bin.as_deref(),
                format,
            )?
        }
        Command::Abort { run } => commands::abort::cmd_abort(&run)?,
        Command::Runs { all, format } => commands::runs::cmd_runs(all, format)?,
        Command::RunsShow { run, format } => commands::runs::cmd_runs_show(&run, format)?,
    };
    std::process::exit(code);
}
