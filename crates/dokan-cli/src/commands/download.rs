use std::{
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{
    ArtifactCache, BucketStore, CacheKey, CacheLookup, CacheMode, CacheOptions, CacheReference,
    CancellationToken, DownloadOptions, DownloadRequest, Downloader, LoadedManifest,
    VerificationPolicy,
};

use crate::{
    cli::DownloadArgs,
    error::CliError,
    progress::{BatchAction, Outcome},
};

struct Package {
    label: String,
    manifest: LoadedManifest,
}

/// Fetch selected manifests' artifacts without resolving dependencies or installing packages.
pub(crate) fn download(
    root: Option<PathBuf>,
    args: DownloadArgs,
    progress: &crate::progress::Progress,
) -> Result<(), CliError> {
    let root = crate::root::path(root)?;
    let resolved = dokan_core::config::ConfigStore::new(root.as_path())
        .load()?
        .resolve();
    super::install::ordinary_root(&root, true)?;
    let cache_root = root.join("cache");
    super::install::ordinary_root(&cache_root, true)?;
    let work_root = root.join("temp");
    super::install::ordinary_root(&work_root, true)?;
    let downloads_root = work_root.join("downloads");
    super::install::ordinary_root(&downloads_root, true)?;

    let architecture = super::resolve_architecture(args.arch)?;
    let policy = if args.skip_hash_check {
        VerificationPolicy::Skip
    } else {
        VerificationPolicy::Check
    };
    let mut packages = Vec::new();
    let mut failures = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let runtime = super::build_runtime()?;
    let cancel = CancellationToken::new();
    for operand in args.apps {
        let text = operand.to_str().ok_or(CliError::PackageNameEncoding)?;
        if !seen.insert(text.to_ascii_lowercase()) {
            continue;
        }
        let loaded = if text.contains("://") {
            runtime
                .block_on(dokan_core::load_remote(text, &cancel))
                .map_err(CliError::from)
        } else {
            match super::discover::parse_versioned_operand(text) {
                Ok(Some((package, version))) => {
                    let store_root = root.clone();
                    let version = version.to_owned();
                    let token = cancel.clone();
                    runtime.block_on(async move {
                        let signal_cancel = token.clone();
                        let signal = tokio::spawn(async move {
                            if tokio::signal::ctrl_c().await.is_ok() {
                                signal_cancel.cancel();
                            }
                        });
                        let result = tokio::task::spawn_blocking(move || {
                            BucketStore::new(&store_root)
                                .load_historical_manifest(&package, &version, &token)
                                .map(|historical| historical.manifest)
                                .map_err(CliError::from)
                        })
                        .await?;
                        signal.abort();
                        let _ = signal.await;
                        result
                    })
                }
                Ok(None) => super::discover::recipe(Some(root.clone()), &operand)
                    .map(|recipe| recipe.manifest),
                Err(error) => Err(error),
            }
        };
        match loaded {
            Ok(manifest) => packages.push(Package {
                label: text.to_owned(),
                manifest,
            }),
            Err(error) => failures.push((text.to_owned(), error.to_string())),
        }
    }
    let mut plans = Vec::new();
    for package in &packages {
        match package.manifest.plan_with_policy(architecture, policy) {
            Ok(plan) => plans.push(Some(plan)),
            Err(error) => {
                failures.push((package.label.clone(), error.to_string()));
                plans.push(None);
            }
        }
    }

    let cache = ArtifactCache::open(
        &cache_root,
        CacheOptions {
            max_artifact_bytes: DownloadOptions::default().max_artifact_bytes,
        },
    )?;
    let mut requests = Vec::new();
    let mut positions = Vec::new();
    let mut cached = 0usize;
    for (package_index, plan) in plans.iter().enumerate() {
        let Some(plan) = plan else {
            continue;
        };
        for (artifact_index, artifact) in plan.downloads.iter().enumerate() {
            if !args.force
                && let CacheLookup::Hit(_) = cache.lookup(artifact, CacheMode::Use)?
            {
                cached += 1;
                if let Some(key) = CacheKey::from_requirement(&artifact.verification) {
                    cache.record_usage(
                        &key,
                        CacheReference {
                            app: plan.name.to_ascii_lowercase(),
                            version: plan.version.to_owned(),
                            filename: artifact.source.filename().to_owned(),
                        },
                    )?;
                }
                continue;
            }
            let mut request = DownloadRequest::new(artifact);
            request.package = Some(plan.name);
            request.headers = cookie_headers(&packages[package_index].manifest)?;
            requests.push(request);
            positions.push((package_index, artifact_index));
        }
    }

    let session = progress.session();
    let observer = progress.observer();
    let mut options = DownloadOptions::default();
    resolved.apply_download_options(&mut options);
    options.max_artifacts = options.max_artifacts.min(requests.len().max(1));
    let outcome = runtime.block_on(async {
        let signal_cancel = cancel.clone();
        let signal_progress = progress.clone();
        let signal = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                signal_cancel.cancel();
                let _ = super::cancellation_notice(&signal_progress, "Downloading packages");
            }
        });
        let mut downloader = Downloader::new(options)?;
        downloader.set_observer(observer);
        let result = downloader
            .download_batch(&requests, &downloads_root, &cancel)
            .await;
        signal.abort();
        let _ = signal.await;
        result
    })?;

    let mut downloaded = 0usize;
    for transfer in outcome {
        let (package_index, artifact_index) = positions
            .get(transfer.index)
            .copied()
            .ok_or(CliError::DownloadState)?;
        let plan = plans[package_index]
            .as_ref()
            .ok_or(CliError::DownloadState)?;
        match transfer.result {
            Err(dokan_core::DownloadError::Cancelled) => (),
            Err(error) => failures.push((packages[package_index].label.clone(), error.to_string())),
            Ok(artifact) => {
                let reference = CacheReference {
                    app: plan.name.to_ascii_lowercase(),
                    version: plan.version.to_owned(),
                    filename: plan.downloads[artifact_index].source.filename().to_owned(),
                };
                if matches!(
                    artifact.verification(),
                    dokan_core::VerificationOutcome::Verified { .. }
                ) {
                    let publication = match cache.publish(
                        &plan.downloads[artifact_index],
                        &artifact,
                        if args.force {
                            CacheMode::Refresh
                        } else {
                            CacheMode::Use
                        },
                    ) {
                        Ok(publication) => publication,
                        Err(error) => {
                            failures
                                .push((packages[package_index].label.clone(), error.to_string()));
                            continue;
                        }
                    };
                    if let Some(key) =
                        CacheKey::from_requirement(&plan.downloads[artifact_index].verification)
                        && let Err(error) = cache.record_usage(&key, reference)
                    {
                        failures.push((packages[package_index].label.clone(), error.to_string()));
                        continue;
                    }
                    tracing::debug!(?publication, "Download cached");
                } else {
                    let dokan_core::VerificationOutcome::Unverified { reason, .. } =
                        artifact.verification()
                    else {
                        return Err(CliError::DownloadState);
                    };
                    if let Err(error) = cache.publish_unverified(reference, *reason, &artifact) {
                        failures.push((packages[package_index].label.clone(), error.to_string()));
                        continue;
                    }
                }
                downloaded += 1;
            }
        }
    }

    if cancel.is_cancelled() {
        session.finish_cancelled();
        return Err(CliError::DownloadFailures { count: 1 });
    }

    let output = (|| -> Result<(), CliError> {
        for (name, error) in &failures {
            super::diagnostic(progress, &format!("error: {name}: {error}"))?;
        }
        if !progress.enabled() {
            writeln!(
                io::stdout().lock(),
                "Downloaded {downloaded} artifact{} ({cached} cached)",
                if downloaded == 1 { "" } else { "s" }
            )?;
        }
        Ok(())
    })();
    let failure_count = failures.len();
    session.finish_with(if failure_count == 0 {
        Outcome::Batch {
            action: BatchAction::Download,
            succeeded: downloaded + cached,
            failed: 0,
        }
    } else {
        Outcome::Failed(BatchAction::Download)
    });
    let failure = (failure_count > 0).then_some(CliError::DownloadFailures {
        count: failure_count,
    });
    super::complete(output, failure)
}

fn cookie_headers(
    manifest: &LoadedManifest,
) -> Result<dokan_core::download_headers::HeaderMap, CliError> {
    dokan_core::manifest_cookie_headers(manifest).map_err(|_| CliError::InvalidDownloadCookie)
}
