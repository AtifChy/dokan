use std::{
    env,
    io::{self, IsTerminal},
};

use tracing_subscriber::{filter::Targets, layer::SubscriberExt};

const FILTER_ENV: &str = "RUST_LOG";

#[derive(Debug, thiserror::Error)]
pub(crate) enum LoggingError {
    #[error("could not read {var}: {0}", var = FILTER_ENV)]
    Environment(#[source] env::VarError),

    #[error("invalid {var}: {0}", var = FILTER_ENV)]
    Filter(#[from] tracing_subscriber::filter::ParseError),

    #[error("could not initialize logging: {0}")]
    Subscriber(#[from] tracing::subscriber::SetGlobalDefaultError),
}

/// Configure diagnostic filtering without changing download progress visibility.
pub(crate) fn init(progress: &crate::progress::Progress) -> Result<(), LoggingError> {
    let filter = match env::var(FILTER_ENV) {
        Ok(value) => value.parse::<Targets>()?,
        Err(env::VarError::NotPresent) => Targets::new(),
        Err(error) => return Err(LoggingError::Environment(error)),
    };

    let subscriber = tracing_subscriber::registry().with(filter).with(
        tracing_subscriber::fmt::layer()
            .with_ansi(io::stderr().is_terminal())
            .with_file(false)
            .with_target(true)
            .with_writer(progress.writer()),
    );

    tracing::subscriber::set_global_default(subscriber)?;
    Ok(())
}
