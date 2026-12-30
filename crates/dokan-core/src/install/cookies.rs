//! Translate manifest cookies into explicit request headers without a persistent cookie jar.
use reqwest::header::{COOKIE, HeaderMap, HeaderValue};

use crate::LoadedManifest;

/// Validate cookie-pairs before transfers and omit cookie contents from errors and diagnostics.
pub(super) fn headers(manifest: &LoadedManifest) -> Result<HeaderMap, super::InstallError> {
    const MAX_COOKIE_BYTES: usize = 16 * 1024;
    let mut headers = HeaderMap::new();
    if let Some(cookies) = &manifest.manifest().cookie {
        let mut header = String::new();
        for (name, value) in cookies {
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
                || !value.bytes().all(
                    |b| matches!(b, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e),
                )
            {
                return Err(super::InstallError::Options {
                    reason: "cookie names and values must form valid HTTP cookie-pairs",
                });
            }
            let separator = if header.is_empty() { 0 } else { 2 };
            let added = separator + name.len() + 1 + value.len();
            if header.len().saturating_add(added) > MAX_COOKIE_BYTES {
                return Err(super::InstallError::Options {
                    reason: "manifest cookies exceed 16 KiB",
                });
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
                HeaderValue::from_str(&header).map_err(|_| super::InstallError::Options {
                    reason: "invalid manifest cookies",
                })?;
            value.set_sensitive(true);
            headers.insert(COOKIE, value);
        }
    }
    Ok(headers)
}
