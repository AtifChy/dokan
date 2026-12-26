use std::{
    ffi::OsString,
    io::{self, Write},
};

use clap::{CommandFactory, Parser};
use clap_complete::{Generator, Shell};
mod nushell;

use crate::{
    cli::{Cli, Command, CompletionShell},
    error::CliError,
};

/// Generate shell bindings from the same command tree used for parsing.
pub(crate) fn write_script(shell: CompletionShell, output: &mut dyn Write) -> Result<(), CliError> {
    let mut command = Cli::command();
    command.build();
    match shell {
        CompletionShell::PowerShell => powershell(&command, output)?,
        CompletionShell::Nushell => nushell::write(&command, output)?,
    }
    output.flush()?;
    Ok(())
}

/// Retain Clap's native completer as the fallback for commands and options.
fn powershell(command: &clap::Command, output: &mut dyn Write) -> io::Result<()> {
    let mut script = Vec::new();
    Shell::PowerShell.try_generate(command, &mut script)?;
    let script = String::from_utf8(script).map_err(io::Error::other)?;
    let registration = "Register-ArgumentCompleter -Native -CommandName 'dokan' -ScriptBlock {";
    let (before, after) = script
        .split_once(registration)
        .ok_or_else(|| io::Error::other("Unexpected PowerShell completion script"))?;
    writeln!(output, "{before}$dokanStaticCompleter = {{{after}")?;
    output.write_all(include_bytes!("powershell.ps1"))
}

#[derive(Parser)]
#[command(disable_help_flag = true)]
struct Request {
    index: usize,
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    words: Vec<OsString>,
}

/// Let Clap decide whether the active token is a package, preserving later options.
fn context(mut request: Request) -> Option<(Cli, String)> {
    let mut marker = String::from("__dokan_cursor");
    while request.words.iter().any(|word| word == marker.as_str()) {
        marker.push('_');
    }
    let current = std::mem::replace(request.words.get_mut(request.index)?, marker.clone().into());
    let current = current.into_string().ok()?;
    if current.starts_with('-') {
        return None;
    }
    let mut cli =
        Cli::try_parse_from(std::iter::once(OsString::from("dokan")).chain(request.words)).ok()?;
    let apps = match cli.command.as_mut()? {
        Command::Install(args) => &mut args.apps,
        Command::Uninstall(args) => &mut args.apps,
        Command::Search { query, .. } if query.as_ref() == Some(&marker) => {
            return Some((cli, current));
        }
        _ => return None,
    };
    let position = apps.iter().position(|app| app == marker.as_str())?;
    apps.remove(position);
    Some((cli, current))
}

/// Answer only the shell protocol. Invalid input must never run the underlying command.
pub(crate) fn respond(args: impl Iterator<Item = OsString>, output: &mut dyn Write) {
    let Some((_cli, _current)) = Request::try_parse_from(args).ok().and_then(context) else {
        let _ = writeln!(output, "__dokan_fallback");
        return;
    };
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    /// Keep both sides of the cursor and let ordinary option values fall through.
    #[test]
    fn parses_context_without_dispatch() {
        let parse = |args: &[&str]| context(Request::try_parse_from(args).unwrap());
        let (cli, current) = parse(&[
            "__complete",
            "2",
            "uninstall",
            "git",
            "ri",
            "-g",
            "--root",
            "a b",
        ])
        .unwrap();
        assert_eq!(current, "ri");
        assert_eq!(cli.root.unwrap(), std::path::Path::new("a b"));
        let Some(Command::Uninstall(args)) = cli.command else {
            panic!()
        };
        assert!(args.global);
        assert_eq!(args.apps, ["git"]);
        assert!(parse(&["__complete", "3", "--root=a", "install", "git", ""]).is_some());
        assert!(parse(&["__complete", "1", "search", "git"]).is_some());
        assert!(parse(&["__complete", "2", "install", "--arch", ""]).is_none());
        assert!(parse(&["__complete", "2", "install", "--root", ""]).is_none());
        assert!(parse(&["__complete", "1", "install", "--"]).is_none());
    }

    /// Preserve output errors from either generator without panicking.
    #[test]
    fn completion_write_errors_use_cli_broken_pipe_policy() {
        struct ClosedPipe;

        impl Write for ClosedPipe {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        for shell in [CompletionShell::PowerShell, CompletionShell::Nushell] {
            let error = write_script(shell, &mut ClosedPipe).unwrap_err();
            assert!(error.is_broken_pipe());
        }
    }
}
