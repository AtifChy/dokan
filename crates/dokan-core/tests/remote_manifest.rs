use dokan_core::{CancellationToken, RemoteManifestError, load_remote};

#[tokio::test]
async fn remote_manifest_is_bounded_named_and_parsed_from_loopback() {
    let app = axum::Router::new().route(
        "/Remote.App.JSON",
        axum::routing::get(|| async {
            r#"{"version":"1.0","url":"https://example.invalid/app.zip"}"#
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let manifest = load_remote(
        &format!("http://{address}/Remote.App.JSON?fixture=1"),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(manifest.name(), "remote.app");
    assert_eq!(manifest.manifest().version, "1.0");
    server.abort();
}

#[tokio::test]
async fn remote_manifest_rejects_redirects_and_oversized_responses() {
    let app = axum::Router::new()
        .route(
            "/redirect.json",
            axum::routing::get(|| async {
                (
                    axum::http::StatusCode::FOUND,
                    [(axum::http::header::LOCATION, "/manifest.json")],
                )
            }),
        )
        .route(
            "/manifest.json",
            axum::routing::get(|| async {
                axum::body::Body::from(vec![b' '; dokan_core::MAX_MANIFEST_BYTES as usize + 1])
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    assert!(matches!(
        load_remote(
            &format!("http://{address}/redirect.json"),
            &CancellationToken::new()
        )
        .await,
        Err(RemoteManifestError::RedirectsUnsupported)
    ));
    assert!(matches!(
        load_remote(
            &format!("http://{address}/manifest.json"),
            &CancellationToken::new()
        )
        .await,
        Err(RemoteManifestError::TooLarge { .. })
    ));
    server.abort();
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
