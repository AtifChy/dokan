use std::io::{self, Write};

use dokan_core::self_update::{Options, Outcome, run_with_progress};

use crate::{cli::SelfUpdateArgs, error::CliError, progress};

/// Run Dokan's explicit self-update without consulting package buckets or roots.
pub(crate) fn self_update(args: SelfUpdateArgs) -> Result<(), CliError> {
    let executable = std::env::current_exe()?;
    let runtime = super::build_runtime()?;
    let progress = progress::Progress::with_header_gap(crate::root::header_gap(None))?;
    let session = progress.session();
    let outcome = runtime.block_on(run_with_progress(
        &executable,
        env!("CARGO_PKG_VERSION"),
        Options {
            check: args.check,
            force: args.force,
            prerelease: args.prerelease,
            recover: args.recover,
        },
        |event| progress.self_update(event),
    ));
    progress.finish_self_update(outcome.is_ok());
    let message = match outcome? {
        Outcome::Recovered => "Dokan installation verified".to_owned(),
        Outcome::Current => "Dokan is up to date".to_owned(),
        Outcome::Available(version) => format!("Dokan {version} is available"),
        Outcome::Updated(version) => format!("Updated Dokan to {version}"),
    };
    if progress.enabled() {
        session.finish_with(progress::Outcome::SelfUpdate(Some(&message)));
        if let Some(error) = progress.take_output_error() {
            return Err(error.into());
        }
    } else {
        writeln!(io::stdout().lock(), "{message}.")?;
    }
    Ok(())
}
