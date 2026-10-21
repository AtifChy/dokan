use dokan_core::{DigestAlgorithm, DigestParseError, ExpectedDigest};

fn algorithms() -> [(DigestAlgorithm, usize); 4] {
    [
        (DigestAlgorithm::Md5, 16),
        (DigestAlgorithm::Sha1, 20),
        (DigestAlgorithm::Sha256, 32),
        (DigestAlgorithm::Sha512, 64),
    ]
}

#[test]
fn bare_hex_defaults_to_sha256_and_decodes_mixed_case() {
    let input = "0123456789aBcDeF".repeat(4);
    let parsed: ExpectedDigest = input.parse().unwrap();
    assert_eq!(parsed.algorithm(), DigestAlgorithm::Sha256);
    assert_eq!(
        parsed.as_bytes(),
        [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef].repeat(4)
    );
    assert_eq!(parsed, format!("sHa256:{input}").parse().unwrap());
}

#[test]
fn explicit_algorithms_select_correct_lengths_without_inferring_from_length() {
    for (algorithm, length) in algorithms() {
        assert_eq!(algorithm.byte_len(), length);
        let input = format!(
            "{}:{}",
            algorithm.as_str().to_ascii_uppercase(),
            "aB".repeat(length)
        );
        let parsed: ExpectedDigest = input.parse().unwrap();
        assert_eq!(parsed.algorithm(), algorithm);
        assert_eq!(parsed.as_bytes(), vec![0xab; length]);
        if algorithm != DigestAlgorithm::Sha256 {
            assert!(matches!(
                "ab".repeat(length).parse::<ExpectedDigest>(),
                Err(DigestParseError::InvalidLength {
                    algorithm: DigestAlgorithm::Sha256,
                    ..
                })
            ));
        }
    }
}

#[test]
fn every_byte_value_decodes_from_lowercase_and_uppercase_hex() {
    for byte in 0..=u8::MAX {
        for input in [
            format!("{byte:02x}").repeat(32),
            format!("{byte:02X}").repeat(32),
        ] {
            assert_eq!(
                input.parse::<ExpectedDigest>().unwrap(),
                ExpectedDigest::Sha256([byte; 32])
            );
        }
    }
}

#[test]
fn invalid_lengths_report_algorithm_and_encoded_byte_counts() {
    for (algorithm, length) in algorithms() {
        let expected = length * 2;
        for actual in [0, 1, expected - 2, expected - 1, expected + 1, expected + 2] {
            let input = format!("{algorithm}:{}", "a".repeat(actual));
            assert_eq!(
                input.parse::<ExpectedDigest>(),
                Err(DigestParseError::InvalidLength {
                    algorithm,
                    expected,
                    actual,
                })
            );
        }
    }
    assert_eq!(
        "".parse::<ExpectedDigest>(),
        Err(DigestParseError::InvalidLength {
            algorithm: DigestAlgorithm::Sha256,
            expected: 64,
            actual: 0,
        })
    );
    let large = "a".repeat(1_000_000);
    assert!(matches!(
        large.parse::<ExpectedDigest>(),
        Err(DigestParseError::InvalidLength {
            actual: 1_000_000,
            ..
        })
    ));
}

#[test]
fn non_hex_bytes_report_the_exact_payload_offset() {
    for index in 0..64 {
        for bad in *b"gG-_ :\0" {
            let mut hex = vec![b'a'; 64];
            hex[index] = bad;
            let input = format!("sha256:{}", String::from_utf8(hex).unwrap());
            assert_eq!(
                input.parse::<ExpectedDigest>(),
                Err(DigestParseError::InvalidHex(
                    hex::FromHexError::InvalidHexCharacter {
                        c: bad as char,
                        index
                    }
                ))
            );
        }
    }
    let input = format!("{}é", "a".repeat(62));
    let error = input.parse::<ExpectedDigest>().unwrap_err();
    assert!(matches!(
        error,
        DigestParseError::InvalidHex(hex::FromHexError::InvalidHexCharacter { index: 62, .. })
    ));
    assert!(
        std::error::Error::source(&error)
            .unwrap()
            .downcast_ref::<hex::FromHexError>()
            .is_some()
    );
}

#[test]
fn unknown_prefixes_are_errors_and_no_skip_marker_is_interpreted() {
    for prefix in [
        "sha384", "sha-256", "blake3", "", " sha256", "sha256 ", "ſha256",
    ] {
        let input = format!("{prefix}:{}", "a".repeat(64));
        assert_eq!(
            input.parse::<ExpectedDigest>(),
            Err(DigestParseError::UnsupportedAlgorithm {
                algorithm: prefix.to_owned(),
            })
        );
    }
    for input in ["skip", "none", "nightly", "sha256:sha256:abcd", "sha256:"] {
        assert!(input.parse::<ExpectedDigest>().is_err(), "accepted {input}");
    }
}

#[test]
fn whitespace_and_hex_formatting_are_not_silently_repaired() {
    let hex = "a".repeat(64);
    for input in [
        format!(" {hex}"),
        format!("{hex}\n"),
        format!("sha256: {hex}"),
        format!("sha256:{hex} "),
        format!("0x{hex}"),
        format!("{}-{}", &hex[..32], &hex[32..]),
    ] {
        assert!(
            input.parse::<ExpectedDigest>().is_err(),
            "accepted {input:?}"
        );
    }
}

#[test]
fn display_and_json_use_canonical_reparsable_strings() {
    for (algorithm, length) in algorithms() {
        let parsed: ExpectedDigest = format!("{algorithm}:{}", "AB".repeat(length))
            .parse()
            .unwrap();
        let canonical = format!("{algorithm}:{}", "ab".repeat(length));
        assert_eq!(parsed.to_string(), canonical);
        assert_eq!(canonical.parse::<ExpectedDigest>().unwrap(), parsed);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), canonical);
        assert_eq!(serde_json::to_value(algorithm).unwrap(), algorithm.as_str());
    }
}
