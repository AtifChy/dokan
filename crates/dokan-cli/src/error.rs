use std::io;

#[derive(Debug, thiserror::Error)]
pub(crate) enum CliError {
    #[error(transparent)]
    Core(#[from] dokan_core::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("could not serialize inspection output: {0}")]
    Json(#[from] serde_json::Error),
    #[error("This command is not implemented yet. No operation was performed.")]
    CommandNotImplemented,
    #[error("URL resolution is not implemented yet.")]
    UrlResolutionNotImplemented,
    #[error("Bucket resolution is not implemented yet.")]
    BucketResolutionNotImplemented,
}

impl CliError {
    pub(crate) fn is_broken_pipe(&self) -> bool {
        match self {
            Self::Io(error) => error.kind() == io::ErrorKind::BrokenPipe,
            Self::Json(error) => error.io_error_kind() == Some(io::ErrorKind::BrokenPipe),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct FailingWriter(io::ErrorKind);

    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(self.0))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn closed_output_pipes_handled_for_text_and_json() {
        let text = CliError::from(io::Error::from(io::ErrorKind::BrokenPipe));
        assert!(text.is_broken_pipe());

        let json = serde_json::to_writer(FailingWriter(io::ErrorKind::PermissionDenied), &"value")
            .unwrap_err();
        assert!(!CliError::from(json).is_broken_pipe());
        assert!(!CliError::from(io::Error::from(io::ErrorKind::PermissionDenied)).is_broken_pipe());
    }

    #[test]
    fn core_read_errors_are_not_treated_as_closed_output_pipes() {
        let error = dokan_core::Error::ReadManifest {
            path: "manifest.json".into(),
            source: io::Error::from(io::ErrorKind::BrokenPipe),
        };
        assert!(!CliError::from(error).is_broken_pipe());
    }
}
