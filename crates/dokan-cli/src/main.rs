use std::process::ExitCode;

use clap::{CommandFactory, Parser};

use crate::{
    cli::{BucketAction, Cli, Command},
    error::CliError,
};

mod cli;
mod commands;
mod error;
mod inspect;
mod logging;
mod progress;
mod root;

/// Render unreported errors and preserve failure status after per-package reporting.
fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = (|| {
        let progress = progress::Progress::new()?;
        logging::init(&progress)?;
        run(cli, &progress)
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.is_broken_pipe() => ExitCode::SUCCESS,
        Err(CliError::Partial { .. }) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Dispatch parsed commands with shared terminal output coordination.
fn run(cli: Cli, progress: &progress::Progress) -> Result<(), CliError> {
    tracing::debug!("Running command...");
    match cli.command {
        None => {
            Cli::command().print_help()?;
            Ok(())
        }
        Some(Command::Bucket(args)) => {
            let label = match &args.action {
                BucketAction::Add { .. } => "Adding bucket",
                BucketAction::List => "Listing buckets",
                BucketAction::Known => "Listing known buckets",
                BucketAction::Rm { .. } => "Removing bucket",
                BucketAction::Update { .. } => "Updating buckets",
            };
            progress.run(label, || commands::bucket(cli.root, args))
        }
        Some(Command::Search { query, json }) => progress.run("Searching buckets", || {
            commands::search(cli.root, query, json)
        }),
        Some(Command::Info(args)) => progress.run("Reading package information", || {
            commands::info(cli.root, args)
        }),
        Some(Command::Cat(args)) => {
            progress.run("Reading manifest", || commands::cat(cli.root, args))
        }
        Some(Command::Install(args)) => commands::install(cli.root, args, progress),
        Some(Command::List { query }) => progress.run("Listing installed packages", || {
            commands::list(cli.root, query)
        }),
        Some(Command::Prefix(args)) => progress.run("Finding package location", || {
            commands::prefix(cli.root, args)
        }),
        Some(Command::Uninstall(args)) => {
            progress.run("Removing packages", || commands::uninstall(cli.root, args))
        }
        Some(Command::Update(args))
            if args.apps.is_empty()
                && !args.global
                && !args.force
                && !args.independent
                && !args.no_cache
                && !args.skip_hash_check
                && !args.quiet
                && !args.all =>
        {
            progress.run("Updating buckets", || commands::refresh(cli.root, None))
        }
        Some(Command::Inspect(args)) => progress.run("Inspecting manifest", || inspect::run(args)),
        Some(_) => Err(CliError::CommandNotImplemented),
    }
}
