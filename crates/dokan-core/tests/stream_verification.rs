use std::{
    error::Error as _,
    io::{self, Cursor, Read},
};

use dokan_core::{
    Architecture, ArtifactVerification, ArtifactVerifier, DigestAlgorithm, LoadedManifest,
    UnverifiedReason, VerificationError, VerificationOutcome, VerificationPolicy, verify_reader,
};

const ALGORITHMS: [DigestAlgorithm; 4] = [
    DigestAlgorithm::Md5,
    DigestAlgorithm::Sha1,
    DigestAlgorithm::Sha256,
    DigestAlgorithm::Sha512,
];

fn requirement(sample: &str, algorithm: DigestAlgorithm) -> ArtifactVerification {
    let vectors: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/stream-digests.json")).unwrap();
    let hash = format!(
        "{}:{}",
        algorithm,
        vectors[sample][algorithm.as_str()].as_str().unwrap()
    );
    VerificationPolicy::Check
        .for_artifact("1", Some(&hash))
        .unwrap()
}

fn assert_verified(outcome: VerificationOutcome, algorithm: DigestAlgorithm, count: u64) {
    assert_eq!(outcome.bytes_processed(), count);
    assert_eq!(
        outcome,
        VerificationOutcome::Verified {
            algorithm,
            bytes_processed: count
        }
    );
}

#[test]
fn empty_stream_matches_known_vectors_for_every_algorithm() {
    for algorithm in ALGORITHMS {
        let requirement = requirement("empty", algorithm);
        assert_verified(
            ArtifactVerifier::new(&requirement, 0).finish().unwrap(),
            algorithm,
            0,
        );
        assert_verified(
            verify_reader(&mut io::empty(), &requirement, 0).unwrap(),
            algorithm,
            0,
        );
    }
}

#[test]
fn abc_vectors_match_one_byte_updates_and_empty_chunks() {
    for algorithm in ALGORITHMS {
        let requirement = requirement("abc", algorithm);
        let mut verifier = ArtifactVerifier::new(&requirement, 3);
        for byte in b"abc" {
            verifier.update(&[]).unwrap();
            verifier.update(&[*byte]).unwrap();
        }
        verifier.update(&[]).unwrap();
        assert_eq!(verifier.bytes_processed(), 3);
        assert_verified(verifier.finish().unwrap(), algorithm, 3);
    }
}

#[test]
fn million_byte_vectors_reuse_a_small_input_buffer() {
    let chunk = [b'a'; 1000];
    for algorithm in ALGORITHMS {
        let requirement = requirement("million_a", algorithm);
        let mut verifier = ArtifactVerifier::new(&requirement, 1_000_000);
        for _ in 0..1000 {
            verifier.update(&chunk).unwrap();
        }
        assert_verified(verifier.finish().unwrap(), algorithm, 1_000_000);
        let mut reader = io::repeat(b'a').take(1_000_000);
        assert_verified(
            verify_reader(&mut reader, &requirement, 1_000_000).unwrap(),
            algorithm,
            1_000_000,
        );
    }
}

#[test]
fn binary_vectors_match_across_block_and_padding_boundaries() {
    let binary: Vec<u8> = (0..=255).cycle().take(256 * 33).chain(0..17).collect();
    for algorithm in ALGORITHMS {
        let requirement = requirement("binary", algorithm);
        for size in [
            1, 2, 7, 55, 56, 63, 64, 65, 111, 112, 127, 128, 129, 4096, 65536,
        ] {
            let mut verifier = ArtifactVerifier::new(&requirement, binary.len() as u64);
            for chunk in binary.chunks(size) {
                verifier.update(chunk).unwrap();
            }
            assert_verified(verifier.finish().unwrap(), algorithm, binary.len() as u64);
        }
    }
}

#[test]
fn corruption_truncation_and_extra_data_are_mismatches_for_every_algorithm() {
    for algorithm in ALGORITHMS {
        for bytes in [b"abd".as_slice(), b"ab", b"abcd"] {
            let requirement = requirement("abc", algorithm);
            let error = verify_reader(&mut Cursor::new(bytes), &requirement, 100).unwrap_err();
            match error {
                VerificationError::DigestMismatch { expected, actual } => {
                    assert_eq!(Some(&expected), requirement.expected_digest());
                    assert!(actual.starts_with(&format!("{algorithm}:")));
                    assert_ne!(actual, expected.to_string());
                    assert_eq!(
                        actual
                            .parse::<dokan_core::ExpectedDigest>()
                            .unwrap()
                            .algorithm(),
                        algorithm
                    );
                }
                other => panic!("expected mismatch, got {other:?}"),
            }
        }
    }
}

#[test]
fn mismatch_diagnostics_include_expected_and_computed_values() {
    let requirement = requirement("abc", DigestAlgorithm::Sha256);
    let error = verify_reader(&mut io::empty(), &requirement, 100).unwrap_err();
    assert_eq!(
        error.to_string(),
        concat!(
            "digest mismatch: expected sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad, ",
            "computed sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        )
    );
}

#[test]
fn bypassed_streams_keep_their_reason_and_count_without_claiming_verification() {
    for reason in [
        UnverifiedReason::MissingHash,
        UnverifiedReason::Nightly,
        UnverifiedReason::ExplicitSkip,
    ] {
        let requirement = ArtifactVerification::Unverified { reason };
        let mut verifier = ArtifactVerifier::new(&requirement, 3);
        verifier.update(b"a").unwrap();
        verifier.update(b"bc").unwrap();
        let expected = VerificationOutcome::Unverified {
            reason,
            bytes_processed: 3,
        };
        assert_eq!(verifier.finish().unwrap(), expected);
        assert_eq!(
            verify_reader(&mut Cursor::new(b"abc"), &requirement, 3).unwrap(),
            expected
        );
    }
}

#[test]
fn size_limit_rejects_a_whole_chunk_and_stays_failed_even_if_ignored() {
    for requirement in [
        requirement("abc", DigestAlgorithm::Sha256),
        ArtifactVerification::Unverified {
            reason: UnverifiedReason::ExplicitSkip,
        },
    ] {
        let mut verifier = ArtifactVerifier::new(&requirement, 3);
        verifier.update(b"ab").unwrap();
        assert!(matches!(
            verifier.update(b"cd"),
            Err(VerificationError::SizeLimitExceeded { limit: 3 })
        ));
        assert_eq!(verifier.bytes_processed(), 2);
        assert!(matches!(
            verifier.update(b"c"),
            Err(VerificationError::SizeLimitExceeded { limit: 3 })
        ));
        assert!(matches!(
            verifier.update(b""),
            Err(VerificationError::SizeLimitExceeded { limit: 3 })
        ));
        assert!(matches!(
            verifier.finish(),
            Err(VerificationError::SizeLimitExceeded { limit: 3 })
        ));
    }
}

#[test]
fn zero_limit_rejects_nonempty_input_even_when_checks_are_skipped() {
    let requirement = ArtifactVerification::Unverified {
        reason: UnverifiedReason::ExplicitSkip,
    };
    let mut verifier = ArtifactVerifier::new(&requirement, 0);
    assert!(matches!(
        verifier.update(b"x"),
        Err(VerificationError::SizeLimitExceeded { limit: 0 })
    ));
    assert!(matches!(
        verify_reader(&mut Cursor::new(b"x"), &requirement, 0),
        Err(VerificationError::SizeLimitExceeded { limit: 0 })
    ));
}

#[test]
fn maximum_limit_uses_the_same_streaming_path() {
    let requirement = requirement("abc", DigestAlgorithm::Sha512);
    assert_verified(
        verify_reader(&mut Cursor::new(b"abc"), &requirement, u64::MAX).unwrap(),
        DigestAlgorithm::Sha512,
        3,
    );
}

struct FragmentedReader<'a> {
    remaining: &'a [u8],
    max_chunk: usize,
    interrupt_next: bool,
}

impl Read for FragmentedReader<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.interrupt_next {
            self.interrupt_next = false;
            return Err(io::ErrorKind::Interrupted.into());
        }
        let count = output.len().min(self.max_chunk).min(self.remaining.len());
        output[..count].copy_from_slice(&self.remaining[..count]);
        self.remaining = &self.remaining[count..];
        self.interrupt_next = true;
        Ok(count)
    }
}

#[test]
fn reader_retries_interrupted_calls_and_accepts_short_reads() {
    let requirement = requirement("abc", DigestAlgorithm::Sha256);
    let mut reader = FragmentedReader {
        remaining: b"abc",
        max_chunk: 1,
        interrupt_next: true,
    };
    assert_verified(
        verify_reader(&mut reader, &requirement, 3).unwrap(),
        DigestAlgorithm::Sha256,
        3,
    );
}

struct FailingReader {
    first: bool,
}

impl Read for FailingReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.first {
            self.first = false;
            output[..2].copy_from_slice(b"ab");
            return Ok(2);
        }
        Err(io::Error::new(
            io::ErrorKind::ConnectionReset,
            "fixture reset",
        ))
    }
}

#[test]
fn read_errors_preserve_source_and_accepted_byte_count_for_checked_and_skipped_input() {
    for requirement in [
        requirement("abc", DigestAlgorithm::Sha256),
        ArtifactVerification::Unverified {
            reason: UnverifiedReason::MissingHash,
        },
    ] {
        let error = verify_reader(&mut FailingReader { first: true }, &requirement, 3).unwrap_err();
        assert_eq!(error.source().unwrap().to_string(), "fixture reset");
        assert!(
            matches!(error, VerificationError::Read { bytes_processed: 2, source } if source.kind() == io::ErrorKind::ConnectionReset)
        );
    }
}

#[test]
fn reader_consumes_at_most_one_byte_beyond_the_cap() {
    let requirement = ArtifactVerification::Unverified {
        reason: UnverifiedReason::MissingHash,
    };
    let mut reader = Cursor::new(b"abcdef".as_slice());
    assert!(matches!(
        verify_reader(&mut reader, &requirement, 3),
        Err(VerificationError::SizeLimitExceeded { limit: 3 })
    ));
    assert_eq!(reader.position(), 4);
}

#[test]
fn reader_starts_at_current_position_and_accepts_dyn_read() {
    let requirement = requirement("abc", DigestAlgorithm::Sha1);
    let mut reader = Cursor::new(b"prefixabc".as_slice());
    reader.set_position(6);
    let erased: &mut dyn Read = &mut reader;
    assert_verified(
        verify_reader(erased, &requirement, 3).unwrap(),
        DigestAlgorithm::Sha1,
        3,
    );
    assert_eq!(reader.position(), 9);
}

#[test]
fn separate_verifiers_can_share_one_requirement_without_sharing_hash_state() {
    let requirement = requirement("abc", DigestAlgorithm::Sha256);
    let mut first = ArtifactVerifier::new(&requirement, 3);
    let mut second = ArtifactVerifier::new(&requirement, 3);
    first.update(b"ab").unwrap();
    second.update(b"a").unwrap();
    first.update(b"c").unwrap();
    second.update(b"bc").unwrap();
    assert_verified(first.finish().unwrap(), DigestAlgorithm::Sha256, 3);
    assert_verified(second.finish().unwrap(), DigestAlgorithm::Sha256, 3);
}

#[test]
fn outcome_json_describes_a_completed_match_or_an_explicit_bypass() {
    let requirement = requirement("abc", DigestAlgorithm::Sha256);
    let verified = verify_reader(&mut Cursor::new(b"abc"), &requirement, 3).unwrap();
    assert_eq!(
        serde_json::to_value(verified).unwrap(),
        serde_json::json!({"status":"verified","algorithm":"sha256","bytes_processed":3})
    );
    let bypass = ArtifactVerification::Unverified {
        reason: UnverifiedReason::Nightly,
    };
    let unverified = verify_reader(&mut Cursor::new(b"abc"), &bypass, 3).unwrap();
    assert_eq!(
        serde_json::to_value(unverified).unwrap(),
        serde_json::json!({"status":"unverified","reason":"nightly","bytes_processed":3})
    );
}

#[test]
fn actual_plan_requirements_feed_the_verifier_without_a_report_round_trip() {
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":"https://example.com/a.zip",
        "hash":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    }"#,
    )
    .unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    assert_verified(
        verify_reader(&mut Cursor::new(b"abc"), &plan.downloads[0].verification, 3).unwrap(),
        DigestAlgorithm::Sha256,
        3,
    );
    let skipped = loaded
        .plan_with_policy(Architecture::X64, VerificationPolicy::Skip)
        .unwrap();
    assert_eq!(
        verify_reader(
            &mut Cursor::new(b"bad"),
            &skipped.downloads[0].verification,
            3
        )
        .unwrap(),
        VerificationOutcome::Unverified {
            reason: UnverifiedReason::ExplicitSkip,
            bytes_processed: 3
        }
    );
}

#[test]
fn verifier_is_send_and_sync_for_future_concurrent_workers() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ArtifactVerifier<'static>>();
}
