//! GitHub release discovery and checksum-verified staging for the bootstrap layout.
use std::{
    fs::File,
    io::{self, Read, Seek},
    path::Path,
    time::Duration,
};

use reqwest::{Client, Response};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use super::{CLI, Error, Event, REPOSITORY, SHIM, TARGET, Version};

const DOWNLOADS: &str = "https://github.com";
const SUMS: &str = "SHA256SUMS";
const BUILD: &str = "build.json";
const MAX_METADATA: usize = 1024 * 1024;
const MAX_ARCHIVE: usize = 64 * 1024 * 1024;
const MAX_EXECUTABLE: u64 = 48 * 1024 * 1024;

#[derive(Deserialize)]
struct Build {
    version: String,
    tag: String,
    target: String,
    commit: String,
}

/// Read only Atom entry IDs. A tag in release notes cannot select a build.
fn include_candidates(stable: Version, feed: &[u8]) -> Result<Version, Error> {
    use quick_xml::{Reader, events::Event};
    let mut reader = Reader::from_reader(feed);
    let mut selected = stable;
    let mut depth = 0usize;
    let mut entry = false;
    let mut id = false;
    let mut found = false;
    loop {
        match reader
            .read_event()
            .map_err(|_| Error::Invalid("invalid GitHub release feed"))?
        {
            Event::Start(tag) => {
                depth += 1;
                if depth == 2 {
                    entry = tag.name().as_ref() == "entry";
                }
                if depth == 3 {
                    id = entry && tag.name().as_ref() == "id";
                }
            }
            Event::End(_) => depth = depth.saturating_sub(1),
            Event::Text(text) if depth == 3 && id => {
                if text.starts_with("tag:github.com,2008:Repository/")
                    && let Some((_, tag)) = text.rsplit_once("/v")
                    && let Ok(version) = tag.parse::<Version>()
                {
                    found = true;
                    if version.is_prerelease() {
                        selected = selected.max(version);
                    }
                }
            }
            Event::Eof if found && depth == 0 => return Ok(selected),
            Event::DocType(_) | Event::Eof => {
                return Err(Error::Invalid("invalid GitHub release feed"));
            }
            _ => {}
        }
    }
}

/// Use the exact archive naming convention shared with the bootstrap installer.
fn archive_name(version: Version) -> String {
    format!("dokan-{version}-{TARGET}.zip")
}

/// Limit redirects to GitHub's HTTPS download and release asset hosts.
pub(super) fn client() -> Result<Client, Error> {
    Ok(Client::builder()
        .user_agent(concat!("dokan/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(90))
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let url = attempt.url();
            if attempt.previous().len() < 5
                && url.scheme() == "https"
                && url.port().is_none()
                && matches!(
                    url.host_str(),
                    Some(
                        "github.com"
                            | "release-assets.githubusercontent.com"
                            | "objects.githubusercontent.com"
                    )
                )
            {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()?)
}

/// Bound both declared and streamed lengths, including for chunked responses.
async fn transfer(
    mut response: Response,
    limit: usize,
    mut dest: impl tokio::io::AsyncWrite + Unpin,
    mut progress: impl FnMut(Event),
) -> Result<[u8; 32], Error> {
    if !response.status().is_success() {
        return Err(Error::Status(response.status()));
    }
    let too_large = Error::Invalid("release download exceeds its size limit");
    let total = response.content_length();
    if total.is_some_and(|len| len > limit as u64) {
        return Err(too_large);
    }
    progress(Event::Downloading { received: 0, total });
    let mut remaining = limit;
    let mut digest = Sha256::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > remaining {
            return Err(too_large);
        }
        remaining -= chunk.len();
        digest.update(&chunk);
        dest.write_all(&chunk).await?;
        progress(Event::Downloading {
            received: (limit - remaining) as u64,
            total,
        });
    }
    dest.flush().await?;
    Ok(digest.finalize().into())
}

/// Keep only small metadata responses in memory.
async fn metadata(client: &Client, url: &str) -> Result<Vec<u8>, Error> {
    let mut data = Vec::new();
    transfer(
        client.get(url).send().await?,
        MAX_METADATA,
        &mut data,
        |_| {},
    )
    .await?;
    Ok(data)
}

/// GitHub's public release redirect and feed require no API credentials or quota.
pub(super) async fn discover(client: &Client, prerelease: bool) -> Result<Version, Error> {
    let base = format!("{DOWNLOADS}/{REPOSITORY}/releases");
    let latest = client.head(format!("{base}/latest")).send().await?;
    if !latest.status().is_success() {
        return Err(Error::Status(latest.status()));
    }
    let stable: Version = latest
        .url()
        .as_str()
        .strip_prefix(&format!("{base}/tag/v"))
        .ok_or(Error::Invalid("unexpected GitHub release redirect"))?
        .parse()?;
    if stable.is_prerelease() {
        return Err(Error::Invalid("expected a stable GitHub release"));
    }
    if prerelease {
        // Feed metadata is intentionally not surfaced as an archive transfer.
        return include_candidates(stable, &metadata(client, &format!("{base}.atom")).await?);
    }
    Ok(stable)
}

/// Require a single checksum for the exact archive, including its target and version.
fn expected_hash(sums: &[u8], name: &str) -> Result<[u8; 32], Error> {
    let text = std::str::from_utf8(sums).map_err(|_| Error::Invalid("invalid SHA256SUMS"))?;
    let mut matches = text.lines().filter_map(|line| {
        let mut parts = line.split_ascii_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?;
        (file.strip_prefix('*').unwrap_or(file) == name && parts.next().is_none()).then_some(hash)
    });
    let hash = matches
        .next()
        .ok_or(Error::Invalid("missing archive checksum"))?;
    if matches.next().is_some() {
        return Err(Error::Invalid("duplicate archive checksum"));
    }
    let mut digest = [0; 32];
    hex::decode_to_slice(hash, &mut digest)
        .map_err(|_| Error::Invalid("invalid archive checksum"))?;
    Ok(digest)
}

/// Extract only fixed filenames, never joining an archive-supplied path to disk.
fn extract(archive: impl Read + Seek, directory: &Path, version: Version) -> Result<String, Error> {
    let mut zip = zip::ZipArchive::new(archive)?;
    if zip.len() > 64 {
        return Err(Error::Invalid("release archive contains too many entries"));
    }
    let mut build = None;
    let mut binaries = [false; 2];
    for index in 0..zip.len() {
        // Release assets only use fixed-memory methods, independently of package features.
        if !matches!(
            zip.by_index_data(index)?.compression(),
            zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
        ) {
            return Err(Error::Invalid("unsupported release compression method"));
        }
        let mut entry = zip.by_index(index)?;
        let name = entry.name()?.into_owned();
        if name == BUILD {
            if build.is_some() || entry.size() > MAX_METADATA as u64 {
                return Err(Error::Invalid("duplicate or oversized build.json"));
            }
            let mut data = Vec::new();
            entry.take(MAX_METADATA as u64 + 1).read_to_end(&mut data)?;
            if data.len() > MAX_METADATA {
                return Err(Error::Invalid("oversized build.json"));
            }
            build = Some(serde_json::from_slice::<Build>(&data)?);
        } else if let Some(i) = [CLI, SHIM].iter().position(|&file| file == name) {
            let size = entry.size();
            if binaries[i] || !(2..=MAX_EXECUTABLE).contains(&size) || !entry.is_file() {
                return Err(Error::Invalid("duplicate or invalid release executable"));
            }
            let mut header = [0; 2];
            entry.read_exact(&mut header)?;
            if header != *b"MZ" {
                return Err(Error::Invalid("invalid release executable header"));
            }
            let mut file = File::create_new(directory.join([CLI, SHIM][i]))?;
            io::Write::write_all(&mut file, &header)?;
            if io::copy(&mut entry.take(size - 1), &mut file)? != size - 2 {
                return Err(Error::Invalid("incorrect executable size"));
            }
            binaries[i] = true;
        }
    }
    let build = build.ok_or(Error::Invalid("missing build.json"))?;
    if binaries != [true; 2]
        || build.version != version.to_string()
        || build.tag != format!("v{version}")
        || build.target != TARGET
        || build.commit.len() != 40
        || !build.commit.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(Error::Invalid(
            "release contents do not match the requested build",
        ));
    }
    Ok(build.commit)
}

/// Stream the archive to private storage and verify before opening any ZIP entries.
pub(super) async fn stage(
    client: &Client,
    version: Version,
    directory: &Path,
    progress: &mut impl FnMut(Event),
) -> Result<String, Error> {
    let base = format!("{DOWNLOADS}/{REPOSITORY}/releases/download/v{version}");
    let archive = archive_name(version);
    progress(Event::FetchingChecksum(version.to_string()));
    let expected = expected_hash(
        &metadata(client, &format!("{base}/{SUMS}")).await?,
        &archive,
    )?;
    progress(Event::Downloading {
        received: 0,
        total: None,
    });
    let response = client.get(format!("{base}/{archive}")).send().await?;
    let mut file = tokio::fs::File::from_std(tempfile::tempfile_in(directory)?);
    let actual = transfer(response, MAX_ARCHIVE, &mut file, &mut *progress).await?;
    progress(Event::VerifyingChecksum);
    if actual != expected {
        return Err(Error::Invalid("release archive checksum mismatch"));
    }
    let file = file.into_std().await;
    let directory = directory.to_owned();
    progress(Event::Extracting);
    tokio::task::spawn_blocking(move || extract(file, &directory, version)).await?
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use super::*;

    #[test]
    fn candidate_discovery_ignores_notes_and_prefers_the_final_release() {
        let feed = br#"<feed>
            <entry><id>tag:github.com,2008:Repository/123/v1.1.0-rc10</id>
            <content>tag:github.com,2008:Repository/123/v9.0.0-rc1</content></entry>
            <entry><id>tag:github.com,2008:Repository/123/v1.1.0-rc2</id></entry>
        </feed>"#;
        let select = |stable: &str| {
            include_candidates(stable.parse().unwrap(), feed)
                .unwrap()
                .to_string()
        };
        assert_eq!(select("1.0.0"), "1.1.0-rc10");
        assert_eq!(select("1.1.0"), "1.1.0");
        assert!(include_candidates("1.0.0".parse().unwrap(), b"<html/>").is_err());
    }

    #[test]
    fn checksum_must_unambiguously_name_the_target() {
        let hash = "a".repeat(64);
        let line = format!("{hash}  archive.zip\n");
        assert_eq!(
            expected_hash(line.as_bytes(), "archive.zip").unwrap(),
            [0xaa; 32]
        );
        assert!(expected_hash(line.as_bytes(), "other.zip").is_err());
        assert!(expected_hash(line.repeat(2).as_bytes(), "archive.zip").is_err());
        assert!(expected_hash(b"short  archive.zip", "archive.zip").is_err());
    }

    /// Include an unrelated traversal entry to ensure only the fixed outputs are written.
    fn archive(target: &str) -> Cursor<Vec<u8>> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let metadata = serde_json::json!({
            "version": "1.0.0", "tag": "v1.0.0", "target": target, "commit": "b".repeat(40)
        })
        .to_string();
        for (name, data) in [
            (CLI, "MZcli"),
            (SHIM, "MZshim"),
            (BUILD, metadata.as_str()),
            ("../outside", "ignored"),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        zip.finish().unwrap()
    }

    #[test]
    fn extracts_fixed_files_and_rejects_incompatible_builds() {
        let root = tempfile::tempdir().unwrap();
        let version = "1.0.0".parse().unwrap();
        let stage = tempfile::tempdir_in(root.path()).unwrap();
        assert_eq!(
            extract(archive(TARGET), stage.path(), version).unwrap(),
            "b".repeat(40)
        );
        assert_eq!(std::fs::read(stage.path().join(SHIM)).unwrap(), b"MZshim");
        assert_eq!(std::fs::read_dir(stage.path()).unwrap().count(), 2);
        assert!(!root.path().join("outside").exists());
        let bad = tempfile::tempdir_in(root.path()).unwrap();
        assert!(extract(archive("other"), bad.path(), version).is_err());
    }

    #[tokio::test]
    async fn transfer_enforces_the_budget_and_hashes_received_bytes() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let router = axum::Router::new().fallback(|| async { "test bytes" });
            axum::serve(listener, router).await.unwrap();
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let mut buffer = Vec::new();
        let response = client.get(&url).send().await.unwrap();
        assert!(transfer(response, 3, &mut buffer, |_| {}).await.is_err());
        let response = client.get(url).send().await.unwrap();
        let hash = transfer(response, 10, &mut buffer, |_| {}).await.unwrap();
        assert_eq!(buffer, b"test bytes");
        assert_eq!(hash, <[u8; 32]>::from(Sha256::digest(&buffer)));
        server.abort();
    }

    #[tokio::test]
    async fn transfer_reports_known_and_unknown_lengths_after_writes() {
        for (header, total) in [
            ("Content-Length: 10\r\n", Some(10)),
            ("Transfer-Encoding: chunked\r\n", None),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 1024];
                let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut request)
                    .await
                    .unwrap();
                stream
                    .write_all(
                        format!("HTTP/1.1 200 OK\r\n{header}Connection: close\r\n\r\n").as_bytes(),
                    )
                    .await
                    .unwrap();
                if header.starts_with("Transfer-Encoding") {
                    stream
                        .write_all(b"a\r\ntest bytes\r\n0\r\n\r\n")
                        .await
                        .unwrap();
                } else {
                    stream.write_all(b"test bytes").await.unwrap();
                }
            });
            let response = Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .get(format!("http://{address}"))
                .send()
                .await
                .unwrap();
            let mut bytes = Vec::new();
            let mut events = Vec::new();
            transfer(response, 10, &mut bytes, |event| events.push(event))
                .await
                .unwrap();
            assert_eq!(bytes, b"test bytes");
            assert_eq!(
                events.first(),
                Some(&Event::Downloading { received: 0, total })
            );
            assert_eq!(
                events.last(),
                Some(&Event::Downloading {
                    received: 10,
                    total,
                })
            );
            server.await.unwrap();
        }
    }
}
