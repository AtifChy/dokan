use dokan_core::{CancellationToken, RemoteManifestError, load_remote};

#[path = "support/loopback.rs"]
mod loopback;

use loopback::LoopbackServer;

#[tokio::test]
async fn remote_manifest_is_bounded_named_and_parsed_from_loopback() {
    let app = axum::Router::new()
        .route(
            "/Remote.App.JSON",
            axum::routing::get(|| async {
                (
                    axum::http::StatusCode::TEMPORARY_REDIRECT,
                    [(axum::http::header::LOCATION, "/final")],
                )
            }),
        )
        .route(
            "/final",
            axum::routing::get(|| async {
                r#"{"version":"1.0","url":"https://example.invalid/app.zip"}"#
            }),
        );
    let server = LoopbackServer::start(app).await;

    let manifest = load_remote(
        &server.url("/Remote.App.JSON?fixture=1"),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(manifest.name(), "remote.app");
    assert_eq!(manifest.manifest().version, "1.0");
    server.stop();
}

#[tokio::test]
async fn remote_manifest_bounds_redirects_and_response_size() {
    let app = axum::Router::new().route(
        "/manifest.json",
        axum::routing::get(|| async {
            axum::body::Body::from(vec![b' '; dokan_core::MAX_MANIFEST_BYTES as usize + 1])
        }),
    );
    let server = LoopbackServer::start(app).await;

    assert!(matches!(
        load_remote(&server.url("/manifest.json"), &CancellationToken::new()).await,
        Err(RemoteManifestError::TooLarge { .. })
    ));
    server.stop();
}

#[tokio::test]
async fn remote_manifest_rejects_redirect_loops_and_unsafe_targets() {
    let app = axum::Router::new()
        .route(
            "/loop.json",
            axum::routing::get(|| async {
                (
                    axum::http::StatusCode::FOUND,
                    [(axum::http::header::LOCATION, "/loop.json")],
                )
            }),
        )
        .route(
            "/bad.json",
            axum::routing::get(|| async {
                (
                    axum::http::StatusCode::FOUND,
                    [(axum::http::header::LOCATION, "file:///etc/passwd")],
                )
            }),
        )
        .route(
            "/credentials.json",
            axum::routing::get(|| async {
                (
                    axum::http::StatusCode::FOUND,
                    [(
                        axum::http::header::LOCATION,
                        "http://user:secret@example.invalid/app.json",
                    )],
                )
            }),
        );
    let server = LoopbackServer::start(app).await;

    assert!(matches!(
        load_remote(&server.url("/loop.json"), &CancellationToken::new()).await,
        Err(RemoteManifestError::RedirectLimit { .. })
    ));
    assert!(matches!(
        load_remote(&server.url("/bad.json"), &CancellationToken::new()).await,
        Err(RemoteManifestError::InvalidRedirect)
    ));
    assert!(matches!(
        load_remote(&server.url("/credentials.json"), &CancellationToken::new()).await,
        Err(RemoteManifestError::CredentialsNotSupported)
    ));
    server.stop();
}

#[tokio::test]
async fn remote_manifest_rejects_bad_sources_and_precancelled_requests() {
    assert!(matches!(
        load_remote("file:///app.json", &CancellationToken::new()).await,
        Err(RemoteManifestError::UnsupportedScheme)
    ));
    assert!(matches!(
        load_remote(
            "https://user:secret@example.invalid/app.json",
            &CancellationToken::new()
        )
        .await,
        Err(RemoteManifestError::CredentialsNotSupported)
    ));
    assert!(matches!(
        load_remote(
            "https://example.invalid/not-a-manifest.zip",
            &CancellationToken::new()
        )
        .await,
        Err(RemoteManifestError::InvalidName)
    ));
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        load_remote("https://example.invalid/app.json", &cancel).await,
        Err(RemoteManifestError::Cancelled)
    ));
}
