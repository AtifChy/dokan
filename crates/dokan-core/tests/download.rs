#[path = "support/download_server.rs"]
mod download_server;

use std::{sync::atomic::Ordering, time::Duration};

use dokan_core::{
    Architecture, CancellationToken, DownloadError, DownloadOptions, DownloadRequest,
    DownloadSetupError, DownloadState, Downloader, LoadedManifest, ProxyPolicy, UnverifiedReason,
    VerificationError, VerificationOutcome, VerificationPolicy,
    download_headers::{AUTHORIZATION, COOKIE, HeaderValue},
};
use download_server::Server;
use sha2::{Digest, Sha256};

const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn options() -> DownloadOptions {
    DownloadOptions {
        proxy: ProxyPolicy::Disabled,
        artifact_timeout: Duration::from_secs(10),
        ..Default::default()
    }
}

fn manifest(urls: &[String], hashes: Option<&[&str]>) -> LoadedManifest {
    let mut document = serde_json::json!({"version":"1", "url": urls});
    if let Some(hashes) = hashes {
        document["hash"] = serde_json::json!(hashes);
    }
    LoadedManifest::from_slice("test", &serde_json::to_vec(&document).unwrap()).unwrap()
}

fn count_files(root: &std::path::Path) -> usize {
    std::fs::read_dir(root).unwrap().count()
}

#[tokio::test]
async fn large_artifact_fetches_two_ranges_concurrently_and_verifies_ordered_bytes() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let payload = download_server::large_payload();
    let digest = hex::encode(Sha256::digest(&payload));
    let manifest = manifest(&[server.url("/large-hold")], Some(&[&digest]));
    let plan = manifest.plan(Architecture::X64).unwrap();
    let requests = [DownloadRequest::new(&plan.downloads[0])];
    let mut downloader = Downloader::new(DownloadOptions {
        max_total_bytes: payload.len() as u64,
        ..options()
    })
    .unwrap();
    let states = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = states.clone();
    downloader.set_observer(Some(std::sync::Arc::new(move |event| {
        observed.lock().unwrap().push(event.state);
    })));

    let cancel = CancellationToken::new();
    let (results, ()) = tokio::join!(
        downloader.download_batch(&requests, root.path(), &cancel),
        async {
            server.wait_started(3).await;
            assert_eq!(server.state.peak.load(Ordering::SeqCst), 2);
            server.release();
        }
    );
    let results = results.unwrap();
    let artifact = results[0].result.as_ref().unwrap();
    assert_eq!(std::fs::read(artifact.path()).unwrap(), payload);
    assert!(matches!(
        artifact.verification(),
        VerificationOutcome::Verified { .. }
    ));
    let states = states.lock().unwrap();
    assert!(
        matches!(states.as_slice(), [DownloadState::Started, DownloadState::ReceivingSegments { .. }, .., DownloadState::ReceivingSegments { segments }, DownloadState::Complete] if segments.as_slice().len() == 2 && segments.as_slice().iter().all(|segment| segment.bytes == segment.total))
    );
}

#[tokio::test]
async fn large_artifact_caps_parallel_ranges_at_five_and_verifies_the_assembled_file() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let payload = download_server::largest_payload();
    let digest = hex::encode(Sha256::digest(&payload));
    let manifest = manifest(&[server.url("/large-five")], Some(&[&digest]));
    let plan = manifest.plan(Architecture::X64).unwrap();
    let requests = [DownloadRequest::new(&plan.downloads[0])];
    let mut downloader = Downloader::new(options()).unwrap();
    let cancel = CancellationToken::new();
    let (results, ()) = tokio::join!(
        downloader.download_batch(&requests, root.path(), &cancel),
        async {
            server.wait_started(6).await;
            assert_eq!(server.state.peak.load(Ordering::SeqCst), 5);
            server.release();
        }
    );
    let results = results.unwrap();
    let artifact = results[0].result.as_ref().unwrap();
    assert_eq!(
        artifact.verification().bytes_processed(),
        payload.len() as u64
    );
    assert!(matches!(
        artifact.verification(),
        VerificationOutcome::Verified { .. }
    ));
    let records = server.state.records.lock().unwrap();
    assert_eq!(
        records
            .iter()
            .filter(|(_, headers)| headers.contains_key("range"))
            .count(),
        5
    );
}

#[tokio::test]
async fn configured_segment_limit_controls_range_count_or_disables_splitting() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let payload = download_server::largest_payload();
    let digest = hex::encode(Sha256::digest(&payload));
    let first_manifest = manifest(&[server.url("/large-five")], Some(&[&digest]));
    let plan = first_manifest.plan(Architecture::X64).unwrap();
    let requests = [DownloadRequest::new(&plan.downloads[0])];
    let mut downloader = Downloader::new(DownloadOptions {
        max_segments: 2,
        max_total_bytes: payload.len() as u64,
        ..options()
    })
    .unwrap();
    let cancel = CancellationToken::new();
    let (results, ()) = tokio::join!(
        downloader.download_batch(&requests, root.path(), &cancel),
        async {
            server.wait_started(3).await;
            assert_eq!(server.state.peak.load(Ordering::SeqCst), 2);
            server.release();
        }
    );
    let results = results.unwrap();
    assert_eq!(
        std::fs::read(results[0].result.as_ref().unwrap().path()).unwrap(),
        payload.as_ref()
    );
    {
        let records = server.state.records.lock().unwrap();
        assert_eq!(
            records
                .iter()
                .filter(|(_, headers)| headers.contains_key("range"))
                .count(),
            2
        );
    }

    let server = Server::start().await;
    let single_manifest = manifest(&[server.url("/large-five")], Some(&[&digest]));
    let plan = single_manifest.plan(Architecture::X64).unwrap();
    let requests = [DownloadRequest::new(&plan.downloads[0])];
    let results = Downloader::new(DownloadOptions {
        max_segments: 1,
        max_total_bytes: payload.len() as u64,
        ..options()
    })
    .unwrap()
    .download_batch(&requests, root.path(), &CancellationToken::new())
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(results[0].result.as_ref().unwrap().path()).unwrap(),
        payload.as_ref()
    );
    {
        let records = server.state.records.lock().unwrap();
        assert_eq!(records.len(), 1);
        assert!(!records[0].1.contains_key("range"));
    }

    let server = Server::start().await;
    let six_manifest = manifest(&[server.url("/large-five")], Some(&[&digest]));
    let plan = six_manifest.plan(Architecture::X64).unwrap();
    let requests = [DownloadRequest::new(&plan.downloads[0])];
    let mut downloader = Downloader::new(DownloadOptions {
        max_segments: 6,
        max_requests_per_host: 6,
        max_total_bytes: payload.len() as u64,
        ..options()
    })
    .unwrap();
    let states = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = states.clone();
    downloader.set_observer(Some(std::sync::Arc::new(move |event| {
        observed.lock().unwrap().push(event.state);
    })));
    let cancel = CancellationToken::new();
    let (results, ()) = tokio::join!(
        downloader.download_batch(&requests, root.path(), &cancel),
        async {
            server.wait_started(7).await;
            assert_eq!(server.state.peak.load(Ordering::SeqCst), 6);
            server.release();
        }
    );
    let results = results.unwrap();
    assert_eq!(
        std::fs::read(results[0].result.as_ref().unwrap().path()).unwrap(),
        payload.as_ref()
    );
    {
        let records = server.state.records.lock().unwrap();
        assert_eq!(
            records
                .iter()
                .filter(|(_, headers)| headers.contains_key("range"))
                .count(),
            6
        );
    }
    let states = states.lock().unwrap();
    assert!(
        matches!(
            states.as_slice(),
            [
                DownloadState::Started,
                DownloadState::ReceivingSegments { .. },
                ..,
                DownloadState::ReceivingSegments { segments },
                DownloadState::Complete
            ] if segments.as_slice().len() == 6
                && segments
                    .as_slice()
                    .iter()
                    .all(|segment| segment.bytes == segment.total)
        ),
        "{states:?}"
    );
}

#[tokio::test]
async fn threshold_uses_one_request_and_ignored_ranges_fall_back_cleanly() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[server.url("/large-threshold"), server.url("/large-ignore")],
        None,
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let requests: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let results = Downloader::new(options())
        .unwrap()
        .download_batch(&requests, root.path(), &CancellationToken::new())
        .await
        .unwrap();
    let payload = download_server::large_payload();
    for (index, expected) in [&payload[..payload.len() - 1], &payload[..]]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            std::fs::read(results[index].result.as_ref().unwrap().path()).unwrap(),
            expected
        );
    }
    let records = server.state.records.lock().unwrap();
    assert_eq!(
        records
            .iter()
            .filter(|(path, _)| path == "/large-threshold")
            .count(),
        1
    );
    assert_eq!(
        records
            .iter()
            .filter(|(path, headers)| path == "/large-ignore" && !headers.contains_key("range"))
            .count(),
        2
    );
    assert!(
        records
            .iter()
            .any(|(path, headers)| path == "/large-ignore" && headers.contains_key("range"))
    );
    assert_eq!(count_files(root.path()), 2);
}

#[tokio::test]
async fn malformed_ranges_and_cancellation_leave_no_segmented_files() {
    for path in ["/large-bad-range", "/large-hold"] {
        let server = Server::start().await;
        let root = tempfile::tempdir().unwrap();
        let manifest = manifest(&[server.url(path)], None);
        let plan = manifest.plan(Architecture::X64).unwrap();
        let requests = [DownloadRequest::new(&plan.downloads[0])];
        let mut downloader = Downloader::new(options()).unwrap();
        let cancel = CancellationToken::new();
        let (results, ()) = tokio::join!(
            downloader.download_batch(&requests, root.path(), &cancel),
            async {
                if path == "/large-hold" {
                    server.wait_started(3).await;
                    cancel.cancel();
                }
            }
        );
        let results = results.unwrap();
        if path == "/large-hold" {
            assert!(matches!(results[0].result, Err(DownloadError::Cancelled)));
        } else {
            assert!(matches!(
                results[0].result,
                Err(DownloadError::Response {
                    reason: "Content-Range does not match the requested bytes"
                })
            ));
        }
        assert_eq!(count_files(root.path()), 0);
    }
}

#[tokio::test]
async fn segmented_failures_keep_independent_results_and_respect_the_shared_budget() {
    let payload_size = download_server::LARGE_BYTES as u64;
    for budget in [payload_size, payload_size + 3] {
        let server = Server::start().await;
        let root = tempfile::tempdir().unwrap();
        let manifest = manifest(
            &[server.url("/large-hold"), server.url("/ordinary")],
            Some(&[ABC, ABC]),
        );
        let plan = manifest.plan(Architecture::X64).unwrap();
        let requests: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
        let mut downloader = Downloader::new(DownloadOptions {
            max_total_bytes: budget,
            ..options()
        })
        .unwrap();
        let ordinary_done = std::sync::Arc::new(tokio::sync::Notify::new());
        let signal = ordinary_done.clone();
        downloader.set_observer(Some(std::sync::Arc::new(move |event| {
            if event.index == 1 && event.state == DownloadState::Complete {
                signal.notify_one();
            }
        })));
        let cancel = CancellationToken::new();
        let (results, ()) = tokio::join!(
            downloader.download_batch(&requests, root.path(), &cancel),
            async {
                tokio::time::timeout(Duration::from_secs(5), ordinary_done.notified())
                    .await
                    .unwrap();
                server.release();
            }
        );
        let results = results.unwrap();
        let failure = results[0].result.as_ref().unwrap_err();
        if budget == payload_size {
            assert!(matches!(failure, DownloadError::TotalBytes { .. }));
        } else {
            assert!(matches!(
                failure,
                DownloadError::Verification(VerificationError::DigestMismatch { .. })
            ));
        }
        let independent = results[1].result.as_ref().unwrap();
        assert_eq!(std::fs::read(independent.path()).unwrap(), b"abc");
        assert_eq!(count_files(root.path()), 1);
    }
}

#[tokio::test]
async fn streams_checked_artifacts_to_unique_owned_files_and_cleans_up_on_drop() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[server.url("/first"), server.url("/second#/renamed.zip")],
        Some(&[ABC, ABC]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let requests: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let mut downloader = Downloader::new(options()).unwrap();
    let results = downloader
        .download_batch(&requests, root.path(), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(results.len(), 2);
    for (index, result) in results.iter().enumerate() {
        assert_eq!(result.index, index);
        let artifact = result.result.as_ref().unwrap();
        assert_eq!(std::fs::read(artifact.path()).unwrap(), b"abc");
        assert!(
            artifact
                .path()
                .starts_with(root.path().canonicalize().unwrap())
        );
        assert!(matches!(
            artifact.verification(),
            VerificationOutcome::Verified {
                bytes_processed: 3,
                ..
            }
        ));
    }
    assert_eq!(
        results[1].result.as_ref().unwrap().filename(),
        "renamed.zip"
    );
    assert_ne!(
        results[0].result.as_ref().unwrap().path(),
        results[1].result.as_ref().unwrap().path()
    );
    assert_eq!(server.headers_for("/second")["accept-encoding"], "identity");
    assert_eq!(count_files(root.path()), 2);
    drop(results);
    assert_eq!(count_files(root.path()), 0);
}

#[tokio::test]
async fn failures_do_not_cancel_independent_downloads_or_drop_completed_work() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[
            server.url("/bad"),
            server.url("/status"),
            server.url("/good"),
        ],
        Some(&[ABC, ABC, ABC]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let requests: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let results = Downloader::new(options())
        .unwrap()
        .download_batch(&requests, root.path(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(
        results[0].result,
        Err(DownloadError::Verification(
            VerificationError::DigestMismatch { .. }
        ))
    ));
    assert!(matches!(
        results[1].result,
        Err(DownloadError::Status { code: 503 })
    ));
    assert!(results[2].result.is_ok());
    assert_eq!(server.state.started.load(Ordering::SeqCst), 3);
    assert_eq!(count_files(root.path()), 1);
    drop(results);
    assert_eq!(count_files(root.path()), 0);
}

#[tokio::test]
async fn global_and_host_limits_each_bound_concurrency() {
    for (files, host) in [(2, 8), (8, 2)] {
        let server = Server::start().await;
        let root = tempfile::tempdir().unwrap();
        let manifest = manifest(
            &(0..5)
                .map(|i| server.url(&format!("/hold-{i}")))
                .collect::<Vec<_>>(),
            Some(&[ABC; 5]),
        );
        let plan = manifest.plan(Architecture::X64).unwrap();
        let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
        let mut downloader = Downloader::new(DownloadOptions {
            max_active_files: files,
            max_requests_per_host: host,
            ..options()
        })
        .unwrap();
        let cancel = CancellationToken::new();
        let run = downloader.download_batch(&jobs, root.path(), &cancel);
        let control = async {
            server.wait_started(2).await;
            assert!(
                tokio::time::timeout(Duration::from_millis(80), server.wait_started(3))
                    .await
                    .is_err()
            );
            server.release();
        };
        let (results, ()) = tokio::join!(run, control);
        assert!(results.unwrap().iter().all(|result| result.result.is_ok()));
        assert_eq!(server.state.peak.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test]
async fn saturated_host_does_not_reserve_slots_needed_by_another_host() {
    let first = Server::start().await;
    let second = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[
            first.url("/hold-first"),
            first.url("/hold-second"),
            second.other_host_url("/good"),
        ],
        Some(&[ABC; 3]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let mut downloader = Downloader::new(DownloadOptions {
        max_active_files: 2,
        max_requests_per_host: 1,
        ..options()
    })
    .unwrap();
    let cancel = CancellationToken::new();
    let (results, ()) = tokio::join!(
        downloader.download_batch(&jobs, root.path(), &cancel),
        async {
            first.wait_started(1).await;
            second.wait_started(1).await;
            assert_eq!(first.state.started.load(Ordering::SeqCst), 1);
            first.release();
        }
    );
    assert!(results.unwrap().iter().all(|result| result.result.is_ok()));
}

#[tokio::test]
async fn results_retain_input_order_when_a_later_artifact_finishes_first() {
    let slow = Server::start().await;
    let fast = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[slow.url("/hold-slow"), fast.url("/fast")],
        Some(&[ABC; 2]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let mut downloader = Downloader::new(options()).unwrap();
    let cancel = CancellationToken::new();
    let (results, ()) = tokio::join!(
        downloader.download_batch(&jobs, root.path(), &cancel),
        async {
            fast.wait_started(1).await;
            slow.wait_started(1).await;
            slow.release();
        }
    );
    let results = results.unwrap();
    assert_eq!(results.iter().map(|r| r.index).collect::<Vec<_>>(), [0, 1]);
    assert_eq!(results[0].result.as_ref().unwrap().filename(), "hold-slow");
    assert_eq!(results[1].result.as_ref().unwrap().filename(), "fast");
}

#[tokio::test]
async fn same_origin_redirect_preserves_headers_and_original_local_name() {
    let server = Server::start().await;
    server.redirect("/start", "/final?token=example#ignored");
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(&[server.url("/start#/original.zip")], Some(&[ABC]));
    let plan = manifest.plan(Architecture::X64).unwrap();
    let mut request = DownloadRequest::new(&plan.downloads[0]);
    request
        .headers
        .insert(AUTHORIZATION, HeaderValue::from_static("Bearer fixture"));
    request
        .headers
        .insert(COOKIE, HeaderValue::from_static("session=fixture"));
    let results = Downloader::new(options())
        .unwrap()
        .download_batch(&[request], root.path(), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        results[0].result.as_ref().unwrap().filename(),
        "original.zip"
    );
    assert_eq!(
        server.headers_for("/final")[AUTHORIZATION],
        "Bearer fixture"
    );
    assert_eq!(server.headers_for("/final")[COOKIE], "session=fixture");
}

#[tokio::test]
async fn cross_origin_redirect_drops_all_custom_headers_even_if_it_returns_to_origin() {
    let server = Server::start().await;
    server.redirect("/start", &server.other_host_url("/middle"));
    server.redirect("/middle", &server.url("/final"));
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(&[server.url("/start")], Some(&[ABC]));
    let plan = manifest.plan(Architecture::X64).unwrap();
    let mut request = DownloadRequest::new(&plan.downloads[0]);
    request
        .headers
        .insert(AUTHORIZATION, HeaderValue::from_static("Bearer fixture"));
    request
        .headers
        .insert(COOKIE, HeaderValue::from_static("session=fixture"));
    request
        .headers
        .insert("x-custom", HeaderValue::from_static("private"));
    let results = Downloader::new(options())
        .unwrap()
        .download_batch(&[request], root.path(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(results[0].result.is_ok());
    for path in ["/middle", "/final"] {
        let headers = server.headers_for(path);
        for name in ["authorization", "cookie", "x-custom"] {
            assert!(!headers.contains_key(name));
        }
    }
}

#[tokio::test]
async fn redirects_reenter_the_destination_hosts_request_budget() {
    let server = Server::start().await;
    server.redirect("/start", &server.other_host_url("/hold-redirected"));
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[
            server.other_host_url("/hold-existing"),
            server.url("/start"),
        ],
        Some(&[ABC; 2]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let mut downloader = Downloader::new(DownloadOptions {
        max_requests_per_host: 1,
        ..options()
    })
    .unwrap();
    let cancel = CancellationToken::new();
    let (results, ()) = tokio::join!(
        downloader.download_batch(&jobs, root.path(), &cancel),
        async {
            server.wait_started(2).await;
            assert!(
                tokio::time::timeout(Duration::from_millis(80), server.wait_started(3))
                    .await
                    .is_err()
            );
            server.release();
        }
    );
    assert!(results.unwrap().iter().all(|result| result.result.is_ok()));
    assert_eq!(server.state.started.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn redirect_loops_and_unsupported_targets_fail_only_their_artifacts() {
    let server = Server::start().await;
    server.redirect("/loop", "/loop");
    server.redirect("/ftp", "ftp://example.test/file.zip");
    server.redirect("/credentials", "http://user:password@example.test/file.zip");
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[
            server.url("/loop"),
            server.url("/ftp"),
            server.url("/credentials"),
            server.url("/good"),
        ],
        Some(&[ABC; 4]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let results = Downloader::new(DownloadOptions {
        max_redirects: 2,
        ..options()
    })
    .unwrap()
    .download_batch(&jobs, root.path(), &CancellationToken::new())
    .await
    .unwrap();
    assert!(
        results[..3]
            .iter()
            .all(|r| matches!(r.result, Err(DownloadError::Redirect { .. })))
    );
    assert!(results[3].result.is_ok());
    assert_eq!(server.state.started.load(Ordering::SeqCst), 6);
}

#[tokio::test]
async fn unsolicited_partial_and_encoded_responses_are_rejected_before_file_creation() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[
            server.url("/partial"),
            server.url("/range-on-200"),
            server.url("/encoded"),
        ],
        None,
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let results = Downloader::new(options())
        .unwrap()
        .download_batch(&jobs, root.path(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(
        results[0].result,
        Err(DownloadError::Status { code: 206 })
    ));
    assert!(
        results[1..]
            .iter()
            .all(|r| matches!(r.result, Err(DownloadError::Response { .. })))
    );
    assert_eq!(count_files(root.path()), 0);
}

#[tokio::test]
async fn chunked_bodies_are_checked_without_content_length_and_enforce_actual_bytes() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(&[server.url("/chunked")], Some(&[ABC]));
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs = [DownloadRequest::new(&plan.downloads[0])];
    let results = Downloader::new(options())
        .unwrap()
        .download_batch(&jobs, root.path(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(results[0].result.is_ok());
    drop(results);
    let results = Downloader::new(DownloadOptions {
        max_artifact_bytes: 2,
        ..options()
    })
    .unwrap()
    .download_batch(&jobs, root.path(), &CancellationToken::new())
    .await
    .unwrap();
    assert!(matches!(
        results[0].result,
        Err(DownloadError::Verification(
            VerificationError::SizeLimitExceeded { limit: 2 }
        ))
    ));
    assert_eq!(count_files(root.path()), 0);
}

#[tokio::test]
async fn advertised_size_over_the_limit_is_rejected_and_empty_input_can_still_succeed() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[server.url("/good"), server.url("/empty")],
        Some(&[ABC, EMPTY]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let results = Downloader::new(DownloadOptions {
        max_artifact_bytes: 0,
        max_total_bytes: 0,
        ..options()
    })
    .unwrap()
    .download_batch(&jobs, root.path(), &CancellationToken::new())
    .await
    .unwrap();
    assert!(matches!(
        results[0].result,
        Err(DownloadError::Verification(
            VerificationError::SizeLimitExceeded { limit: 0 }
        ))
    ));
    assert_eq!(
        results[1]
            .result
            .as_ref()
            .unwrap()
            .verification()
            .bytes_processed(),
        0
    );
}

#[tokio::test]
async fn total_body_budget_is_not_refunded_after_a_failed_digest_check() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[
            server.url("/bad"),
            server.url("/good"),
            server.url("/empty"),
        ],
        Some(&[ABC, ABC, EMPTY]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let results = Downloader::new(DownloadOptions {
        max_active_files: 1,
        max_total_bytes: 3,
        ..options()
    })
    .unwrap()
    .download_batch(&jobs, root.path(), &CancellationToken::new())
    .await
    .unwrap();
    assert!(matches!(
        results[0].result,
        Err(DownloadError::Verification(
            VerificationError::DigestMismatch { .. }
        ))
    ));
    assert!(matches!(
        results[1].result,
        Err(DownloadError::TotalBytes { limit: 3 })
    ));
    assert!(results[2].result.is_ok());
    assert_eq!(count_files(root.path()), 1);
}

#[tokio::test]
async fn truncated_transfer_cannot_succeed_even_with_explicit_hash_skip() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[server.url("/truncated?token=private"), server.url("/good")],
        None,
    );
    let plan = manifest
        .plan_with_policy(Architecture::X64, VerificationPolicy::Skip)
        .unwrap();
    let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let results = Downloader::new(options())
        .unwrap()
        .download_batch(&jobs, root.path(), &CancellationToken::new())
        .await
        .unwrap();
    let error = results[0].result.as_ref().unwrap_err();
    assert!(matches!(error, DownloadError::Http(source) if source.url().is_none()));
    assert!(!error.to_string().contains("private"));
    assert!(matches!(
        results[1].result.as_ref().unwrap().verification(),
        VerificationOutcome::Unverified {
            reason: UnverifiedReason::ExplicitSkip,
            bytes_processed: 3
        }
    ));
    assert_eq!(count_files(root.path()), 1);
}

#[tokio::test]
async fn missing_hash_stays_explicitly_unverified_after_a_successful_transfer() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(&[server.url("/good")], None);
    let plan = manifest.plan(Architecture::X64).unwrap();
    let results = Downloader::new(options())
        .unwrap()
        .download_batch(
            &[DownloadRequest::new(&plan.downloads[0])],
            root.path(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(matches!(
        results[0].result.as_ref().unwrap().verification(),
        VerificationOutcome::Unverified {
            reason: UnverifiedReason::MissingHash,
            bytes_processed: 3
        }
    ));
}

#[tokio::test]
async fn cancellation_stops_active_and_queued_jobs_without_publishing_files() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[server.url("/hold-first"), server.url("/queued")],
        Some(&[ABC; 2]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let mut downloader = Downloader::new(DownloadOptions {
        max_active_files: 1,
        ..options()
    })
    .unwrap();
    let cancel = CancellationToken::new();
    let (results, ()) = tokio::join!(
        downloader.download_batch(&jobs, root.path(), &cancel),
        async {
            server.wait_started(1).await;
            cancel.cancel();
        }
    );
    assert!(
        results
            .unwrap()
            .iter()
            .all(|r| matches!(r.result, Err(DownloadError::Cancelled)))
    );
    assert_eq!(server.state.started.load(Ordering::SeqCst), 1);
    assert_eq!(count_files(root.path()), 0);
}

#[tokio::test]
async fn cancellation_during_body_read_closes_and_removes_the_partial_file() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(&[server.url("/body-hold")], Some(&[ABC]));
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs = [DownloadRequest::new(&plan.downloads[0])];
    let mut downloader = Downloader::new(options()).unwrap();
    let cancel = CancellationToken::new();
    let (results, ()) = tokio::join!(
        downloader.download_batch(&jobs, root.path(), &cancel),
        async {
            server.wait_started(1).await;
            tokio::time::timeout(Duration::from_secs(5), async {
                while count_files(root.path()) == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            cancel.cancel();
        }
    );
    assert!(matches!(
        results.unwrap()[0].result,
        Err(DownloadError::Cancelled)
    ));
    assert_eq!(count_files(root.path()), 0);
}

#[tokio::test]
async fn read_timeouts_reject_stalled_headers_and_bodies() {
    for path in ["/hold-timeout", "/body-hold"] {
        let server = Server::start().await;
        let root = tempfile::tempdir().unwrap();
        let manifest = manifest(&[server.url(path)], Some(&[ABC]));
        let plan = manifest.plan(Architecture::X64).unwrap();
        let jobs = [DownloadRequest::new(&plan.downloads[0])];
        let mut downloader = Downloader::new(DownloadOptions {
            read_timeout: Duration::from_millis(80),
            ..options()
        })
        .unwrap();
        let results = tokio::time::timeout(
            Duration::from_secs(5),
            downloader.download_batch(&jobs, root.path(), &CancellationToken::new()),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            matches!(&results[0].result, Err(DownloadError::Http(source)) if source.is_timeout())
        );
        assert_eq!(count_files(root.path()), 0);
    }
}

#[tokio::test]
async fn artifact_network_deadline_is_not_reset_on_each_redirect() {
    let server = Server::start().await;
    server.redirect("/slow-hop", "/slow-hop");
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(&[server.url("/slow-hop")], Some(&[ABC]));
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs = [DownloadRequest::new(&plan.downloads[0])];
    let mut downloader = Downloader::new(DownloadOptions {
        max_redirects: 100,
        artifact_timeout: Duration::from_millis(120),
        ..options()
    })
    .unwrap();
    let results = tokio::time::timeout(
        Duration::from_secs(2),
        downloader.download_batch(&jobs, root.path(), &CancellationToken::new()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        matches!(&results[0].result, Err(DownloadError::Deadline))
            || matches!(&results[0].result, Err(DownloadError::Http(source)) if source.is_timeout())
    );
    assert!(server.state.started.load(Ordering::SeqCst) <= 4);
}

#[tokio::test]
async fn invalid_custom_headers_are_local_errors_and_valid_jobs_still_run() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[server.url("/invalid"), server.url("/good")],
        Some(&[ABC; 2]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let mut jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    jobs[0]
        .headers
        .insert("range", HeaderValue::from_static("bytes=0-1"));
    let results = Downloader::new(options())
        .unwrap()
        .download_batch(&jobs, root.path(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(
        results[0].result,
        Err(DownloadError::Headers { .. })
    ));
    assert!(results[1].result.is_ok());
    assert_eq!(server.state.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn setup_limits_and_directory_errors_make_no_requests() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[server.url("/first"), server.url("/second")],
        Some(&[ABC; 2]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let error = Downloader::new(DownloadOptions {
        max_artifacts: 1,
        ..options()
    })
    .unwrap()
    .download_batch(&jobs, root.path(), &CancellationToken::new())
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        DownloadSetupError::TooManyArtifacts {
            actual: 2,
            limit: 1
        }
    ));
    let error = Downloader::new(options())
        .unwrap()
        .download_batch(
            &jobs,
            &root.path().join("missing"),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, DownloadSetupError::Directory { .. }));
    assert_eq!(server.state.started.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn empty_or_precancelled_batches_do_not_need_a_directory() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing");
    let mut downloader = Downloader::new(options()).unwrap();
    assert!(
        downloader
            .download_batch(&[], &missing, &CancellationToken::new())
            .await
            .unwrap()
            .is_empty()
    );
    let manifest = manifest(&[server.url("/good")], Some(&[ABC]));
    let plan = manifest.plan(Architecture::X64).unwrap();
    let token = CancellationToken::new();
    token.cancel();
    let results = downloader
        .download_batch(
            &[DownloadRequest::new(&plan.downloads[0])],
            &missing,
            &token,
        )
        .await
        .unwrap();
    assert!(matches!(results[0].result, Err(DownloadError::Cancelled)));
    assert_eq!(server.state.started.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn temporary_ownership_can_be_transferred_and_client_reused_for_another_batch() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(&[server.url("/good")], Some(&[ABC]));
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs = [DownloadRequest::new(&plan.downloads[0])];
    let mut downloader = Downloader::new(DownloadOptions {
        max_total_bytes: 3,
        ..options()
    })
    .unwrap();
    for _ in 0..2 {
        let mut results = downloader
            .download_batch(&jobs, root.path(), &CancellationToken::new())
            .await
            .unwrap();
        let path = results.remove(0).result.unwrap().into_temp_path();
        drop(results);
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        path.close().unwrap();
        assert_eq!(count_files(root.path()), 0);
    }
}

#[test]
fn zero_concurrency_and_timeouts_are_rejected_before_client_construction() {
    let mut invalid = Vec::new();
    for field in 0..3 {
        let mut config = options();
        match field {
            0 => config.max_active_files = 0,
            1 => config.max_requests_per_host = 0,
            _ => config.max_artifacts = 0,
        }
        invalid.push(config);
    }
    for field in 0..3 {
        let mut config = options();
        match field {
            0 => config.connect_timeout = Duration::ZERO,
            1 => config.read_timeout = Duration::ZERO,
            _ => config.artifact_timeout = Duration::ZERO,
        }
        invalid.push(config);
    }
    for max_segments in [0, 17] {
        let mut config = options();
        config.max_segments = max_segments;
        invalid.push(config);
    }
    for field in 0..3 {
        let mut config = options();
        match field {
            0 => config.connect_timeout = Duration::MAX,
            1 => config.read_timeout = Duration::MAX,
            _ => config.artifact_timeout = Duration::MAX,
        }
        invalid.push(config);
    }
    for config in invalid {
        assert!(matches!(
            Downloader::new(config),
            Err(DownloadSetupError::InvalidOptions { .. })
        ));
    }
}

#[tokio::test]
async fn explicit_cancellation_retains_an_already_completed_artifact() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[server.url("/good"), server.url("/body-hold")],
        Some(&[ABC; 2]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let mut downloader = Downloader::new(DownloadOptions {
        max_active_files: 1,
        ..options()
    })
    .unwrap();
    let cancel = CancellationToken::new();
    let (results, ()) = tokio::join!(
        downloader.download_batch(&jobs, root.path(), &cancel),
        async {
            // With one slot, request two can start only after result zero is stored.
            server.wait_started(2).await;
            cancel.cancel();
        }
    );
    let results = results.unwrap();
    assert_eq!(
        std::fs::read(results[0].result.as_ref().unwrap().path()).unwrap(),
        b"abc"
    );
    assert!(matches!(results[1].result, Err(DownloadError::Cancelled)));
    assert_eq!(count_files(root.path()), 1);
    drop(results);
    assert_eq!(count_files(root.path()), 0);
}

#[tokio::test]
async fn equal_basenames_from_separate_package_plans_get_distinct_files() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let first = manifest(&[server.url("/first#/same.zip")], Some(&[ABC]));
    let second = manifest(&[server.url("/second#/same.zip")], Some(&[ABC]));
    let first_plan = first.plan(Architecture::X64).unwrap();
    let second_plan = second.plan(Architecture::X64).unwrap();
    let jobs = [
        DownloadRequest::new(&first_plan.downloads[0]),
        DownloadRequest::new(&second_plan.downloads[0]),
    ];
    let results = Downloader::new(options())
        .unwrap()
        .download_batch(&jobs, root.path(), &CancellationToken::new())
        .await
        .unwrap();
    let first = results[0].result.as_ref().unwrap();
    let second = results[1].result.as_ref().unwrap();
    assert_eq!(first.filename(), "same.zip");
    assert_eq!(second.filename(), "same.zip");
    assert_ne!(first.path(), second.path());
    assert_eq!(
        std::fs::read(first.path()).unwrap(),
        std::fs::read(second.path()).unwrap()
    );
}

#[tokio::test]
async fn concurrent_downloads_share_one_total_body_budget() {
    let server = Server::start().await;
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest(
        &[server.url("/first"), server.url("/second")],
        Some(&[ABC; 2]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let results = Downloader::new(DownloadOptions {
        max_total_bytes: 3,
        ..options()
    })
    .unwrap()
    .download_batch(&jobs, root.path(), &CancellationToken::new())
    .await
    .unwrap();
    assert_eq!(results.iter().filter(|r| r.result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r.result, Err(DownloadError::TotalBytes { limit: 3 })))
            .count(),
        1
    );
    assert_eq!(count_files(root.path()), 1);
}

#[tokio::test]
async fn custom_user_agent_validation_and_safe_transient_retries() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use axum::{
        Router,
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::get,
    };

    assert!(
        Downloader::new(DownloadOptions {
            user_agent: Some("   ".into()),
            ..options()
        })
        .is_err()
    );
    assert!(
        Downloader::new(DownloadOptions {
            max_retries: 4,
            ..options()
        })
        .is_err()
    );
    assert!(
        Downloader::new(DownloadOptions {
            proxy: ProxyPolicy::Disabled,
            proxy_url: Some("http://127.0.0.1:8080".into()),
            ..options()
        })
        .is_err()
    );
    assert!(
        Downloader::new(DownloadOptions {
            proxy: ProxyPolicy::System,
            proxy_url: Some("ftp://127.0.0.1:8080".into()),
            ..options()
        })
        .is_err()
    );

    #[derive(Clone)]
    struct AppState {
        transient_hits: Arc<AtomicUsize>,
        bad_hash_hits: Arc<AtomicUsize>,
        seen_agent: Arc<std::sync::Mutex<Option<String>>>,
    }
    let state = AppState {
        transient_hits: Arc::new(AtomicUsize::new(0)),
        bad_hash_hits: Arc::new(AtomicUsize::new(0)),
        seen_agent: Arc::new(std::sync::Mutex::new(None)),
    };
    let app = Router::new()
        .route(
            "/flaky",
            get(|State(s): State<AppState>, headers: HeaderMap| async move {
                *s.seen_agent.lock().unwrap() = headers
                    .get(axum::http::header::USER_AGENT)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let hit = s.transient_hits.fetch_add(1, Ordering::SeqCst);
                if hit == 0 {
                    (StatusCode::SERVICE_UNAVAILABLE, "temporary".to_owned())
                } else {
                    (StatusCode::OK, "abc".to_owned())
                }
            }),
        )
        .route(
            "/mismatch",
            get(|State(s): State<AppState>| async move {
                s.bad_hash_hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, "wrong".to_owned())
            }),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let manifest = manifest(
        &[
            format!("http://{addr}/flaky"),
            format!("http://{addr}/mismatch"),
        ],
        Some(&[ABC, ABC]),
    );
    let plan = manifest.plan(Architecture::X64).unwrap();
    let jobs: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let root = tempfile::tempdir().unwrap();
    let results = Downloader::new(DownloadOptions {
        user_agent: Some("dokan-test/1.0".into()),
        max_retries: 1,
        ..options()
    })
    .unwrap()
    .download_batch(&jobs, root.path(), &CancellationToken::new())
    .await
    .unwrap();

    task.abort();
    assert!(results[0].result.is_ok(), "{:?}", results[0].result);
    assert_eq!(state.transient_hits.load(Ordering::SeqCst), 2);
    assert_eq!(
        state.seen_agent.lock().unwrap().as_deref(),
        Some("dokan-test/1.0")
    );
    assert!(matches!(
        results[1].result,
        Err(DownloadError::Verification(_))
    ));
    assert_eq!(state.bad_hash_hits.load(Ordering::SeqCst), 1);
}
