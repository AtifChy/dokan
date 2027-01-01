use std::io::{self, Write};

use crate::{cli::SelfUpdateArgs, error::CliError, progress::Progress};

/// Run Dokan's explicit self-update without consulting package buckets or roots.
pub(crate) fn self_update(args: SelfUpdateArgs) -> Result<(), CliError> {
    let executable = std::env::current_exe()?;
    let runtime = super::build_runtime()?;
    let progress = Progress::new()?;
    let outcome = runtime.block_on(dokan_core::self_update::run_with_progress(
        &executable,
        env!("CARGO_PKG_VERSION"),
        dokan_core::self_update::Options {
            check: args.check,
            force: args.force,
            prerelease: args.prerelease,
            recover: args.recover,
        },
        |event| progress.self_update(event),
    ));
    progress.clear_transient();
    let mut stdout = io::stdout().lock();
    match outcome? {
        dokan_core::self_update::Outcome::Recovered => {
            writeln!(stdout, "Dokan installation verified.")
        }
        dokan_core::self_update::Outcome::Current => writeln!(stdout, "Dokan is up to date."),
        dokan_core::self_update::Outcome::Available(version) => {
            writeln!(stdout, "Dokan {version} is available.")
        }
        dokan_core::self_update::Outcome::Updated(version) => {
            writeln!(stdout, "Updated Dokan to {version}.")
        }
    }?;
    Ok(())
}
