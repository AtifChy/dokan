use std::process::ExitCode;

use clap::{CommandFactory, Parser};

use crate::{
    cli::{Cli, Command},
    error::CliError,
};

mod cli;
mod commands;
mod completions;
mod error;
mod info;
mod logging;
mod root;
mod scope;
mod table;
pub(crate) use dokan_terminal as progress;

/// Render unreported errors and preserve failure status after per-package reporting.
fn main() -> ExitCode {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("__complete")) {
        completions::respond(std::env::args_os().skip(1), &mut std::io::stdout().lock());
        return ExitCode::SUCCESS;
    }
    let cli = Cli::parse();
    let result = run(cli);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.is_broken_pipe() => ExitCode::SUCCESS,
        Err(CliError::Partial { .. }) => ExitCode::FAILURE,
        Err(CliError::DownloadFailures { .. }) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Dispatch script generation without setting up terminal progress or logging.
fn run(cli: Cli) -> Result<(), CliError> {
    if let Some(Command::SelfUpdate(args)) = cli.command {
        if cli.root.is_some() {
            return Err(CliError::UnsupportedOption("--root with self-update"));
        }
        return commands::self_update(args);
    }
    if let Some(Command::Completions { shell }) = cli.command {
        return completions::write_script(shell, &mut std::io::stdout().lock());
    }
    let progress = if uses_configured_progress(cli.command.as_ref()) {
        progress::Progress::with_header_gap(root::header_gap(cli.root.clone()))?
    } else {
        progress::Progress::new()?
    };
    logging::init(&progress)?;
    tracing::debug!("Running command...");
    match cli.command {
        None => {
            Cli::command().print_help()?;
            Ok(())
        }
        Some(Command::Bucket(args)) => commands::bucket(cli.root, args, progress),
        Some(Command::Cache(args)) => commands::cache(cli.root, args, &progress),
        Some(Command::Checkup(args)) => commands::checkup(cli.root, args, cli.powershell),
        Some(Command::Cleanup(args)) => commands::cleanup(cli.root, args, &progress),
        Some(Command::Config(args)) => commands::config(cli.root, args),
        Some(Command::Create { url }) => commands::create(&url),
        Some(Command::Search { query, json }) => commands::search(cli.root, query, json),
        Some(Command::Shim(args)) => commands::shim(cli.root, args),
        Some(Command::Status(args)) => commands::status(cli.root, args, &progress),
        Some(Command::Hold(args)) => commands::hold(cli.root, args, true),
        Some(Command::Unhold(args)) => commands::hold(cli.root, args, false),
        Some(Command::Info(args)) => commands::info(cli.root, args),
        Some(Command::Cat(args)) => commands::cat(cli.root, args),
        Some(Command::Depends(args)) => commands::depends(cli.root, args),
        Some(Command::Download(args)) => commands::download(cli.root, args, &progress),
        Some(Command::Home(args)) => commands::home(cli.root, args),
        Some(Command::Export(args)) => commands::export(cli.root, args),
        Some(Command::Import { scoopfile }) => {
            commands::import(cli.root, scoopfile, cli.powershell, &progress)
        }
        Some(Command::Install(args)) => {
            commands::install(cli.root, args, cli.powershell, &progress)
        }
        Some(Command::List { query }) => commands::list(cli.root, query),
        Some(Command::Prefix(args)) => commands::prefix(cli.root, args),
        Some(Command::Reset(args)) => commands::reset(cli.root, args),
        Some(Command::Which { command }) => commands::which(cli.root, &command),
        Some(Command::Uninstall(args)) => {
            commands::uninstall(cli.root, args, cli.powershell, &progress)
        }
        Some(Command::Update(args)) => commands::update(cli.root, args, cli.powershell, &progress),
        Some(_) => Err(CliError::CommandNotImplemented),
    }
}

/// Only commands that render progress consult the selected root's preferences.
fn uses_configured_progress(command: Option<&Command>) -> bool {
    matches!(
        command,
        Some(
            Command::Bucket(_)
                | Command::Cache(_)
                | Command::Cleanup(_)
                | Command::Download(_)
                | Command::Import { .. }
                | Command::Install(_)
                | Command::Status(_)
                | Command::Uninstall(_)
                | Command::Update(_)
        )
    )
}
