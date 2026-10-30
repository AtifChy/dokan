mod bucket;
mod discover;
mod install;
mod integrations;
mod sources;
mod update;

pub(crate) use bucket::bucket;
pub(crate) use discover::{cat, info, search};
pub(crate) use install::{install, list, prefix, uninstall};
pub(crate) use update::update;

use crate::error::CliError;

fn complete(report: Result<(), CliError>, failure: Option<CliError>) -> Result<(), CliError> {
    if let Err(error) = report
        && (!error.is_broken_pipe() || failure.is_none())
    {
        return Err(error);
    }
    failure.map_or(Ok(()), Err)
}
