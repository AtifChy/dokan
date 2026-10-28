#[path = "support/download_server.rs"]
mod download_server;

use std::sync::{Arc, Mutex};

use dokan_core::{
    Architecture, CancellationToken, DownloadOptions, DownloadRequest, DownloadState, Downloader,
    LoadedManifest, ProxyPolicy,
};
use download_server::Server;

const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

type Events = Arc<Mutex<Vec<(usize, String, DownloadState)>>>;

/// Capture progress independently of tracing configuration or terminal rendering.
fn downloader(events: &Events, active: usize) -> Downloader {
    let mut downloader = Downloader::new(DownloadOptions {
        proxy: ProxyPolicy::Disabled,
        max_active_files: active,
        max_requests_per_host: active,
        ..Default::default()
    })
    .unwrap();
    let events = Arc::clone(events);
    downloader.set_observer(Some(Arc::new(move |event| {
        events
            .lock()
            .unwrap()
            .push((event.index, event.filename.to_owned(), event.state));
    })));
    downloader
}

/// Build owned loopback recipes with the same verification requirements as installation.
fn manifest(urls: Vec<String>) -> LoadedManifest {
    let hashes = vec![ABC; urls.len()];
    LoadedManifest::from_slice(
        "test",
        &serde_json::to_vec(&serde_json::json!({
            "version":"1", "url":urls, "hash":hashes
        }))
        .unwrap(),
    )
    .unwrap()
}

/// Concurrent transfers retain distinct identities and independent failure outcomes.
#[tokio::test]
async fn concurrent_progress_reports_each_written_size_and_verified_outcome() {
    let server = Server::start().await;
    let manifest = manifest(vec![
        server.url("/hold-first?secret=hidden"),
        server.other_host_url("/hold-second"),
        server.url("/bad"),
    ]);
    let plan = manifest.plan(Architecture::X64).unwrap();
    let requests: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let root = tempfile::tempdir().unwrap();
    let events = Events::default();
    let mut downloader = downloader(&events, 2);
    let cancel = CancellationToken::new();
    let control = async {
        server.wait_started(2).await;
        let snapshot = events.lock().unwrap().clone();
        assert_eq!(
            snapshot
                .iter()
                .filter(|event| event.2 == DownloadState::Started)
                .count(),
            2
        );
        assert!(!snapshot.iter().any(|event| {
            matches!(
                event.2,
                DownloadState::Complete | DownloadState::Failed { .. }
            )
        }));
        server.release();
    };
    let (result, ()) = tokio::join!(
        downloader.download_batch(&requests, root.path(), &cancel),
        control
    );
    let result = result.unwrap();
    assert!(result[0].result.is_ok());
    assert!(result[1].result.is_ok());
    assert!(result[2].result.is_err());
    assert_eq!(
        server.headers_for("/hold-first")["accept-encoding"],
        "identity"
    );
    let events = events.lock().unwrap();
    for index in 0..3 {
        let states: Vec<_> = events
            .iter()
            .filter(|event| event.0 == index)
            .map(|event| event.2)
            .collect();
        assert_eq!(states.first(), Some(&DownloadState::Started));
        assert_eq!(
            states.last(),
            Some(&if index == 2 {
                DownloadState::Failed {
                    reason: "hash mismatch",
                }
            } else {
                DownloadState::Complete
            })
        );
        assert!(states.contains(&DownloadState::Receiving {
            bytes: 3,
            total: Some(3)
        }));
        assert_eq!(
            states
                .iter()
                .filter(|state| matches!(
                    state,
                    DownloadState::Complete
                        | DownloadState::Failed { .. }
                        | DownloadState::Cancelled
                ))
                .count(),
            1
        );
    }
    assert!(!format!("{events:?}").contains("hidden"));
}

/// Redirects keep a single progress identity and chunked bodies keep an unknown total.
#[tokio::test]
async fn redirects_and_unknown_lengths_do_not_invent_a_percentage() {
    let server = Server::start().await;
    server.redirect("/redirect", "/chunked");
    let manifest = manifest(vec![server.url("/redirect"), server.url("/chunked")]);
    let plan = manifest.plan(Architecture::X64).unwrap();
    let requests: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let root = tempfile::tempdir().unwrap();
    let events = Events::default();
    let mut downloader = downloader(&events, 2);
    let results = downloader
        .download_batch(&requests, root.path(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(results.iter().all(|result| result.result.is_ok()));
    let events = events.lock().unwrap();
    for index in 0..2 {
        let states: Vec<_> = events
            .iter()
            .filter(|event| event.0 == index)
            .map(|event| event.2)
            .collect();
        assert_eq!(
            states
                .iter()
                .filter(|state| **state == DownloadState::Started)
                .count(),
            1
        );
        assert!(states.contains(&DownloadState::Receiving {
            bytes: 3,
            total: None
        }));
        assert_eq!(states.last(), Some(&DownloadState::Complete));
    }
    assert!(
        events
            .iter()
            .filter(|event| event.0 == 0)
            .all(|event| event.1 == "redirect")
    );
}

/// Cancellation settles active displays and leaves never-dispatched artifacts undisplayed.
#[tokio::test]
async fn cancellation_finishes_active_progress_and_cleans_temporary_files() {
    let server = Server::start().await;
    let manifest = manifest(vec![server.url("/body-hold"), server.url("/queued")]);
    let plan = manifest.plan(Architecture::X64).unwrap();
    let requests: Vec<_> = plan.downloads.iter().map(DownloadRequest::new).collect();
    let root = tempfile::tempdir().unwrap();
    let events = Events::default();
    let mut downloader = downloader(&events, 1);
    let cancel = CancellationToken::new();
    let control = async {
        server.wait_started(1).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(
        downloader.download_batch(&requests, root.path(), &cancel),
        control
    );
    assert!(result.unwrap().iter().all(|result| result.result.is_err()));
    let events = events.lock().unwrap();
    assert_eq!(events.first().unwrap().2, DownloadState::Started);
    assert_eq!(events.last().unwrap().2, DownloadState::Cancelled);
    assert!(events.iter().all(|event| event.0 == 0));
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}
