//! Translate manifest cookies into explicit request headers without a persistent cookie jar.
use reqwest::header::{COOKIE, HeaderMap, HeaderValue};

use crate::LoadedManifest;

const MAX_COOKIE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CookieError {
    #[error("cookie names and values must form valid HTTP cookie-pairs")]
    InvalidPair,
    #[error("manifest cookies exceed 16 KiB")]
    TooLarge,
    #[error("invalid manifest cookies")]
    InvalidHeader,
}

/// Build validated Cookie request headers supporting RFC 6265 unquoted and quoted values.
/// Cookie contents are omitted from errors and marked sensitive on the header value.
pub fn manifest_cookie_headers(manifest: &LoadedManifest) -> Result<HeaderMap, CookieError> {
    let mut headers = HeaderMap::new();
    if let Some(cookies) = &manifest.manifest().cookie {
        let mut header = String::new();
        for (name, value) in cookies {
            if !is_valid_cookie_name(name) || !is_valid_cookie_value(value) {
                return Err(CookieError::InvalidPair);
            }
            let separator = if header.is_empty() { 0 } else { 2 };
            let added = separator + name.len() + 1 + value.len();
            if header.len().saturating_add(added) > MAX_COOKIE_BYTES {
                return Err(CookieError::TooLarge);
            }
            if separator != 0 {
                header.push_str("; ");
            }
            header.push_str(name);
            header.push('=');
            header.push_str(value);
        }
        if !header.is_empty() {
            let mut value =
                HeaderValue::from_str(&header).map_err(|_| CookieError::InvalidHeader)?;
            value.set_sensitive(true);
            headers.insert(COOKIE, value);
        }
    }
    Ok(headers)
}

/// Validate cookie-pairs before transfers and omit cookie contents from errors and diagnostics.
pub(super) fn headers(manifest: &LoadedManifest) -> Result<HeaderMap, super::InstallError> {
    manifest_cookie_headers(manifest).map_err(|error| super::InstallError::Options {
        reason: match error {
            CookieError::InvalidPair => "cookie names and values must form valid HTTP cookie-pairs",
            CookieError::TooLarge => "manifest cookies exceed 16 KiB",
            CookieError::InvalidHeader => "invalid manifest cookies",
        },
    })
}

fn is_valid_cookie_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn is_valid_cookie_value(value: &str) -> bool {
    let inner = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(value);
    inner.bytes().all(is_cookie_octet)
}

fn is_cookie_octet(b: u8) -> bool {
    matches!(b, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e)
}
