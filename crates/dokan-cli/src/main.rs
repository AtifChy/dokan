use std::process::ExitCode;

use clap::{CommandFactory, Parser};

use crate::{
    cli::{Cli, Command},
    error::CliError,
};

mod cli;
mod commands;
mod error;
mod inspect;
mod logging;
mod root;

/// Render unreported errors and preserve failure status after per-package reporting.
fn main() -> ExitCode {
    let cli = Cli::parse();
    match logging::init()
        .map_err(CliError::from)
        .and_then(|()| run(cli))
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.is_broken_pipe() => ExitCode::SUCCESS,
        Err(CliError::Partial { .. }) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), CliError> {
    tracing::debug!("Running command...");
    match cli.command {
        None => {
            Cli::command().print_help()?;
            Ok(())
        }
        Some(Command::Bucket(args)) => commands::bucket(cli.root, args),
        Some(Command::Search { query, json }) => commands::search(cli.root, query, json),
        Some(Command::Info(args)) => commands::info(cli.root, args),
        Some(Command::Cat(args)) => commands::cat(cli.root, args),
        Some(Command::Install(args)) => commands::install(cli.root, args),
        Some(Command::List { query }) => commands::list(cli.root, query),
        Some(Command::Prefix(args)) => commands::prefix(cli.root, args),
        Some(Command::Uninstall(args)) => commands::uninstall(cli.root, args),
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
            commands::refresh(cli.root, None)
        }
        Some(Command::Inspect(args)) => inspect::run(args),
        Some(_) => Err(CliError::CommandNotImplemented),
    }
}
