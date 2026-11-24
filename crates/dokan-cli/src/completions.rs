use std::io::Write;

use clap::CommandFactory;
use clap_complete::{Generator, Shell};
use clap_complete_nushell::Nushell;

use crate::{
    cli::{Cli, CompletionShell},
    error::CliError,
};

/// Write the selected static completion script from the normal Clap metadata.
pub(crate) fn write_script(shell: CompletionShell, output: &mut dyn Write) -> Result<(), CliError> {
    let mut command = Cli::command();
    command.build();
    match shell {
        CompletionShell::PowerShell => Shell::PowerShell.try_generate(&command, output)?,
        CompletionShell::Nushell => Nushell.try_generate(&command, output)?,
    }
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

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
