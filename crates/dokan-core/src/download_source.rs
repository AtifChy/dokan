//! Parse request URLs and choose a validated local download basename.
//! No requests, filesystem operations, or archive classification occur here.

use percent_encoding::percent_decode_str;
use serde::Serialize;
use url::Url;

/// A fragment-free HTTP(S) URL and one validated local basename.
///
/// The initial policy accepts ASCII filenames only, making case-collision checks
/// independent of the host's Unicode/Windows filesystem case tables. Unicode
/// filenames require a later policy extension; callers can use an ASCII #/ rename.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct DownloadSource {
    request_url: Url,
    filename: String,
}

impl DownloadSource {
    pub fn parse(input: &str) -> Result<Self, DownloadSourceError> {
        // URL Standard parsing repairs some input. Reject controls and raw
        // backslashes rather than silently changing their role in a recipe.
        if input.trim() != input || input.bytes().any(|b| b.is_ascii_control() || b == b'\\') {
            return Err(DownloadSourceError::InvalidUrlCharacters);
        }

        let mut request_url = Url::parse(input)?;
        if !matches!(request_url.scheme(), "http" | "https") {
            return Err(DownloadSourceError::UnsupportedScheme {
                scheme: request_url.scheme().to_owned(),
            });
        }
        if !request_url.username().is_empty() || request_url.password().is_some() {
            return Err(DownloadSourceError::CredentialsNotSupported);
        }

        // A literal #/ selects a local name. Other fragments are ignored for
        // naming; none are sent to the server. Query parameters remain intact.
        let candidate = request_url
            .fragment()
            .and_then(|f| f.strip_prefix('/'))
            .or_else(|| {
                request_url
                    .path_segments()
                    .and_then(|mut parts| parts.next_back())
            })
            .filter(|name| !name.is_empty())
            .ok_or(DownloadSourceError::MissingFilename)?;

        // An accepted ASCII byte needs at most three encoded bytes (%XX).
        // Bound the decoding allocation before processing a large candidate.
        if candidate.len() > 3 * 255 {
            return Err(DownloadSourceError::InvalidFilename {
                reason: "encoded filename exceeds the supported length",
            });
        }

        let filename = percent_decode_str(candidate).decode_utf8()?.into_owned();
        validate_filename(&filename)?;
        request_url.set_fragment(None);

        Ok(Self {
            request_url,
            filename,
        })
    }

    pub fn request_url(&self) -> &Url {
        &self.request_url
    }

    pub fn filename(&self) -> &str {
        &self.filename
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadSourceError {
    #[error("URL contains surrounding whitespace, control characters, or raw backslashes")]
    InvalidUrlCharacters,

    #[error("invalid download URL: {0}")]
    InvalidUrl(#[from] url::ParseError),

    #[error("unsupported download scheme '{scheme}'; expected http or https")]
    UnsupportedScheme { scheme: String },

    #[error("credentials embedded in download URLs are not supported")]
    CredentialsNotSupported,

    #[error("URL has no filename; provide a local name with #/filename")]
    MissingFilename,

    #[error("download filename is not valid UTF-8: {0}")]
    InvalidFilenameEncoding(#[from] std::str::Utf8Error),

    #[error("invalid download filename: {reason}")]
    InvalidFilename { reason: &'static str },
}

fn validate_filename(name: &str) -> Result<(), DownloadSourceError> {
    let invalid = |reason| Err(DownloadSourceError::InvalidFilename { reason });

    if name.is_empty() || name.len() > 255 {
        return invalid("filename must be 1-255 ASCII bytes long");
    }
    if !name.is_ascii() {
        return invalid("filename must be ASCII only");
    }
    if name
        .bytes()
        .any(|b| b.is_ascii_control() || b"<>:\"/\\|?*".contains(&b))
    {
        return invalid("filename contains invalid characters");
    }
    if name.ends_with(['.', ' ']) {
        return invalid("filename must not end with a space or period");
    }

    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || (stem.len() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    {
        return invalid("filename stem is reserved on Windows");
    }

    Ok(())
}
