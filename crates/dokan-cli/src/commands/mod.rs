mod bucket;
mod cache;
mod checkup;
mod cleanup;
mod config;
mod create;
mod discover;
mod download;
mod install;
#[cfg(windows)]
mod powershell;
mod reset;
mod scoopfile;
mod self_update;
mod shim;
mod sources;
mod status;
mod update;

use std::io::{self, Write};

pub(crate) use bucket::bucket;
pub(crate) use cache::cache;
pub(crate) use checkup::checkup;
pub(crate) use cleanup::cleanup;
pub(crate) use config::config;
pub(crate) use create::create;
pub(crate) use discover::{cat, depends, home, info, search};
#[cfg(windows)]
pub(crate) use dokan_core::resolve_global_integration_targets as global_targets;
use dokan_core::{BucketStore, CancellationToken, CatalogLimits};
pub(crate) use download::download;
pub(crate) use install::{
    hold, install, lifecycle_options, list, ordinary_root, prefix, uninstall,
};
pub(crate) use reset::reset;
pub(crate) use scoopfile::{export, import};
pub(crate) use self_update::self_update;
pub(crate) use shim::{shim, which};
pub(crate) use status::status;
pub(crate) use update::update;

use crate::error::CliError;

/// A wildcard selects the entire collection only when it is the sole operand.
fn select_all(apps: &[std::ffi::OsString], all: bool) -> Result<bool, CliError> {
    let wildcard = apps.iter().any(|app| app == "*");
    if (all && !apps.is_empty()) || (wildcard && apps.len() != 1) {
        return Err(dokan_core::InstallError::Options {
            reason: "use '*' or --all separately from app names",
        }
        .into());
    }
    Ok(all || wildcard)
}

/// Resolve an explicit architecture flag or fall back to this binary's compile target.
fn resolve_architecture(
    selected: Option<crate::cli::Architecture>,
) -> Result<dokan_core::Architecture, CliError> {
    match selected {
        Some(value) => Ok(value.into()),
        None => match std::env::consts::ARCH {
            "x86_64" => Ok(dokan_core::Architecture::X64),
            "x86" => Ok(dokan_core::Architecture::X86),
            "aarch64" => Ok(dokan_core::Architecture::Arm64),
            _ => Err(CliError::UnsupportedOption(
                "automatic architecture. Specify --arch explicitly.",
            )),
        },
    }
}

fn complete(report: Result<(), CliError>, failure: Option<CliError>) -> Result<(), CliError> {
    if let Err(error) = report
        && (!error.is_broken_pipe() || failure.is_none())
    {
        return Err(error);
    }
    failure.map_or(Ok(()), Err)
}

/// Refresh one bucket's search index and collect notices for display after indexing.
fn refresh_catalog(
    store: &BucketStore,
    name: &str,
    notify: Option<dokan_core::SearchCacheObserver>,
) -> Vec<String> {
    match store.maintain_search_cache_observed(name, CatalogLimits::default(), notify) {
        Ok(cached) => cached
            .notices
            .into_iter()
            .chain(cached.errors.into_iter().map(|error| error.to_string()))
            .collect(),
        Err(error) => vec![format!(
            "bucket operation succeeded, but search cache refresh failed: {error}"
        )],
    }
}

fn warnings(notices: Vec<String>) -> Result<(), io::Error> {
    let mut stderr = io::stderr().lock();
    for notice in notices {
        writeln!(stderr, "warning: {notice}")?;
    }
    Ok(())
}

/// Keep one warning path for interactive and redirected runs.
pub(super) fn warning(progress: &crate::progress::Progress, text: &str) -> io::Result<()> {
    if progress.enabled() {
        progress.warning(text);
        Ok(())
    } else {
        writeln!(io::stderr().lock(), "warning: {text}")
    }
}

/// Keep one diagnostic path for interactive and redirected runs.
pub(super) fn diagnostic(progress: &crate::progress::Progress, text: &str) -> io::Result<()> {
    if progress.enabled() {
        progress.error(text);
        Ok(())
    } else {
        writeln!(io::stderr().lock(), "{text}")
    }
}

/// Route bucket and package check errors through the terminal coordinator when active.
fn write_check_error(
    progress: &crate::progress::Progress,
    stderr: &mut impl Write,
    name: &str,
    error: &str,
) -> io::Result<()> {
    if progress.enabled() {
        progress.error(&format!("error: {name}: {error}"));
        Ok(())
    } else {
        writeln!(stderr, "error: {name}: {error}")
    }
}

/// Report one interruption line when Ctrl-C cancelled work in this run.
pub(super) fn report_cancelled(
    progress: &crate::progress::Progress,
    cancelled: bool,
) -> io::Result<()> {
    if cancelled {
        diagnostic(progress, "error: operation cancelled")
    } else {
        Ok(())
    }
}

/// Build the CLI's current-thread Tokio runtime with I/O, timers, and signals enabled.
pub(super) fn build_runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

/// Run blocking work with Ctrl-C cancellation routed through the active progress mode.
pub(super) fn run_blocking_cancellable<T, F>(
    progress: &crate::progress::Progress,
    cancelling: &'static str,
    work: F,
) -> Result<T, CliError>
where
    T: Send + 'static,
    F: FnOnce(CancellationToken) -> Result<T, CliError> + Send + 'static,
{
    let runtime = build_runtime()?;
    let cancel = CancellationToken::new();
    runtime.block_on(async {
        let token = cancel.clone();
        let cancellation_progress = progress.clone();
        let signal = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                token.cancel();
                let _ = cancellation_notice(&cancellation_progress, cancelling);
            }
        });
        let result = tokio::task::spawn_blocking(move || work(cancel)).await;
        signal.abort();
        let _ = signal.await;
        result
    })?
}

/// Acknowledge cancellation immediately in the active output mode.
pub(super) fn cancellation_notice(
    progress: &crate::progress::Progress,
    heading: &str,
) -> io::Result<()> {
    if progress.enabled() {
        progress.show_pending_fetches();
        progress.live_mark_batches_cancelling();
        progress.heading(heading);
        Ok(())
    } else {
        writeln!(io::stderr().lock(), "error: operation cancelled")
    }
}
