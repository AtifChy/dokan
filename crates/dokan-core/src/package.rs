use core::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::Error;

/// A bare package name or an explicit bucket/package request. Paths, URLs, and
/// historical version requests are separate source types and are not parsed here.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PackageSpec {
    bucket: Option<String>,
    name: String,
}

impl PackageSpec {
    pub fn bucket(&self) -> Option<&str> {
        self.bucket.as_deref()
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

impl FromStr for PackageSpec {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let (bucket, name) = match input.split_once('/') {
            Some((bucket, name)) if valid_component(bucket) && valid_component(name) => {
                (Some(bucket.to_ascii_lowercase()), name)
            }
            None if valid_component(input) => (None, input),
            _ => {
                return Err(Error::InvalidPackageSpec {
                    input: input.to_owned(),
                });
            }
        };
        Ok(Self {
            bucket,
            name: name.to_ascii_lowercase(),
        })
    }
}

impl fmt::Display for PackageSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(bucket) = &self.bucket {
            write!(f, "{bucket}/")?;
        }
        f.write_str(&self.name)
    }
}

/// Canonical identifier after resolving a package to a registered bucket.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PackageId {
    pub(crate) bucket: String,
    pub(crate) name: String,
}

impl PackageId {
    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for PackageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.bucket, self.name)
    }
}

// Validate on all platforms using Windows filename contraints, rather than
// allowing a package identifier to become an arbitary path component.
pub(crate) fn valid_component(value: &str) -> bool {
    if value.len() > 250
        || !value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || value.ends_with('.')
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
    {
        return false;
    }
    let stem = value
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}
