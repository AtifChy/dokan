//! Expected recipe digests, not computed hashes or verification results.

use core::fmt;
use std::str::FromStr;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DigestAlgorithm {
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl DigestAlgorithm {
    pub fn as_str(self) -> &'static str {
        match self {
            DigestAlgorithm::Md5 => "md5",
            DigestAlgorithm::Sha1 => "sha1",
            DigestAlgorithm::Sha256 => "sha256",
            DigestAlgorithm::Sha512 => "sha512",
        }
    }

    pub fn byte_len(self) -> usize {
        match self {
            DigestAlgorithm::Md5 => 16,
            DigestAlgorithm::Sha1 => 20,
            DigestAlgorithm::Sha256 => 32,
            DigestAlgorithm::Sha512 => 64,
        }
    }
}

impl fmt::Display for DigestAlgorithm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DigestAlgorithm {
    type Err = DigestParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        [Self::Md5, Self::Sha1, Self::Sha256, Self::Sha512]
            .into_iter()
            .find(|algo| s.eq_ignore_ascii_case(algo.as_str()))
            .ok_or_else(|| DigestParseError::UnsupportedAlgorithm {
                algorithm: s.to_owned(),
            })
    }
}

/// Algorithm-specific arrays make a digest with the wrong byte length impossible.
/// Successful parsing allocates no heap storage. Legacy algorithms are represented
/// for recipe compatibility; accepting one is not a verification/security policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedDigest {
    Md5([u8; 16]),
    Sha1([u8; 20]),
    Sha256([u8; 32]),
    Sha512([u8; 64]),
}

impl ExpectedDigest {
    pub fn algorithm(&self) -> DigestAlgorithm {
        match self {
            Self::Md5(_) => DigestAlgorithm::Md5,
            Self::Sha1(_) => DigestAlgorithm::Sha1,
            Self::Sha256(_) => DigestAlgorithm::Sha256,
            Self::Sha512(_) => DigestAlgorithm::Sha512,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Md5(bytes) => bytes,
            Self::Sha1(bytes) => bytes,
            Self::Sha256(bytes) => bytes,
            Self::Sha512(bytes) => bytes,
        }
    }
}

impl FromStr for ExpectedDigest {
    type Err = DigestParseError;

    /// Bare hex means SHA-256. Prefixes and hexadecimal digits are ASCII
    /// case-insensitive. Whitespace, separators, and extra prefixes are rejected.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (algorithm, hex) = match s.split_once(':') {
            Some((prefix, hex)) => (prefix.parse()?, hex),
            None => (DigestAlgorithm::Sha256, s),
        };

        let expected = algorithm.byte_len() * 2;
        if hex.len() != expected {
            return Err(DigestParseError::InvalidLength {
                algorithm,
                expected,
                actual: hex.len(),
            });
        }

        match algorithm {
            DigestAlgorithm::Md5 => decode_hex(hex).map(Self::Md5),
            DigestAlgorithm::Sha1 => decode_hex(hex).map(Self::Sha1),
            DigestAlgorithm::Sha256 => decode_hex(hex).map(Self::Sha256),
            DigestAlgorithm::Sha512 => decode_hex(hex).map(Self::Sha512),
        }
    }
}

/// Display is a canonical, reparsable `algorithm:lowercase_hex` string.
impl fmt::Display for ExpectedDigest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:", self.algorithm())?;
        for byte in self.as_bytes() {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

// Keep hashes as JSON strings; do not expose array/tag serialization to callers.
impl Serialize for ExpectedDigest {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.collect_str(self)
    }
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum DigestParseError {
    #[error("unsupported digest algorithm '{algorithm}'")]
    UnsupportedAlgorithm { algorithm: String },

    #[error("{algorithm} digest has {actual} encoded bytes; expected {expected} ASCII hex digits")]
    InvalidLength {
        algorithm: DigestAlgorithm,
        expected: usize,
        actual: usize,
    },

    #[error("invalid hexadecimal digest: {0}")]
    InvalidHex(#[from] hex::FromHexError),
}

fn decode_hex<const N: usize>(value: &str) -> Result<[u8; N], DigestParseError> {
    let mut bytes = [0u8; N];
    hex::decode_to_slice(value, &mut bytes)?;
    Ok(bytes)
}
