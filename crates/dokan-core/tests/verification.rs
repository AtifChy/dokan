use dokan_core::{
    ArtifactVerification, DigestAlgorithm, DigestParseError, ExpectedDigest, UnverifiedReason,
    VerificationPolicy,
};

#[test]
fn default_policy_requires_checking_each_supplied_supported_digest() {
    assert_eq!(VerificationPolicy::default(), VerificationPolicy::Check);
    for (name, size, algorithm) in [
        ("md5", 16, DigestAlgorithm::Md5),
        ("sha1", 20, DigestAlgorithm::Sha1),
        ("sha256", 32, DigestAlgorithm::Sha256),
        ("sha512", 64, DigestAlgorithm::Sha512),
    ] {
        let hash = format!("{name}:{}", "ab".repeat(size));
        let requirement = VerificationPolicy::Check
            .for_artifact("1.0", Some(&hash))
            .unwrap();
        let expected = requirement.expected_digest().unwrap();
        assert_eq!(expected.algorithm(), algorithm);
        assert_eq!(expected.as_bytes(), vec![0xab; size]);
        assert_eq!(requirement.unverified_reason(), None);
    }
}

#[test]
fn missing_hash_is_an_explicit_unverified_reason() {
    let requirement = VerificationPolicy::Check.for_artifact("1.0", None).unwrap();
    assert_eq!(
        requirement,
        ArtifactVerification::Unverified {
            reason: UnverifiedReason::MissingHash
        }
    );
    assert_eq!(requirement.expected_digest(), None);
    assert_eq!(
        requirement.unverified_reason(),
        Some(UnverifiedReason::MissingHash)
    );
}

#[test]
fn supplied_malformed_hashes_fail_instead_of_becoming_missing() {
    for hash in ["not-a-digest", "skip", "none", "sha256:abc", "sha384:abc"] {
        assert!(
            VerificationPolicy::Check
                .for_artifact("1.0", Some(hash))
                .is_err()
        );
    }
    assert!(
        matches!(VerificationPolicy::Check.for_artifact("1.0", Some("sha384:abc")),
        Err(DigestParseError::UnsupportedAlgorithm { algorithm }) if algorithm == "sha384")
    );
}

#[test]
fn nightly_is_exact_ascii_case_insensitive_and_does_not_interpret_hashes() {
    for version in ["nightly", "NIGHTLY", "Nightly"] {
        for hash in [None, Some("malformed"), Some("sha384:bad")] {
            assert_eq!(
                VerificationPolicy::Check
                    .for_artifact(version, hash)
                    .unwrap(),
                ArtifactVerification::Unverified {
                    reason: UnverifiedReason::Nightly
                }
            );
        }
        let valid = "ab".repeat(32);
        assert_eq!(
            VerificationPolicy::Check
                .for_artifact(version, Some(&valid))
                .unwrap(),
            ArtifactVerification::Unverified {
                reason: UnverifiedReason::Nightly
            }
        );
    }
    for version in [
        "nightly-20261022",
        "nightly.1",
        "latest",
        "nightly ",
        "pre-nightly",
    ] {
        assert!(
            VerificationPolicy::Check
                .for_artifact(version, Some("bad"))
                .is_err()
        );
    }
}

#[test]
fn explicit_skip_takes_precedence_over_nightly_and_missing_hash_reasons() {
    for version in ["1", "nightly", "NIGHTLY"] {
        for hash in [None, Some("bad"), Some("sha384:bad")] {
            let requirement = VerificationPolicy::Skip
                .for_artifact(version, hash)
                .unwrap();
            assert_eq!(
                requirement,
                ArtifactVerification::Unverified {
                    reason: UnverifiedReason::ExplicitSkip,
                }
            );
            assert_eq!(requirement.expected_digest(), None);
        }
    }
}

#[test]
fn json_describes_intent_with_expected_bytes_or_a_bypass_reason() {
    let requirement = ArtifactVerification::Verify {
        expected: ExpectedDigest::Sha256([0xab; 32]),
    };
    let json = serde_json::to_value(requirement).unwrap();
    assert_eq!(json["mode"], "verify");
    assert_eq!(json["expected"], format!("sha256:{}", "ab".repeat(32)));
    assert!(json.get("reason").is_none());
    for (reason, text) in [
        (UnverifiedReason::MissingHash, "missing_hash"),
        (UnverifiedReason::Nightly, "nightly"),
        (UnverifiedReason::ExplicitSkip, "explicit_skip"),
    ] {
        let json = serde_json::to_value(ArtifactVerification::Unverified { reason }).unwrap();
        assert_eq!(json["mode"], "unverified");
        assert_eq!(json["reason"], text);
        assert!(json.get("expected").is_none());
    }
}
