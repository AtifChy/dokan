//! Stable pre-install execution followed by journaled native integrations.
use super::state::{APPS_DIR, PAYLOAD_DIR};
use super::{InstallError, InstallOptions, InstallStore, InstalledPackage};
use crate::{CancellationToken, LoadedManifest, StagedPackage};
use std::{collections::BTreeMap, path::PathBuf};

const CONFIG_FILE: &str = "config.json";

/// Prepare an owned generation, await all PowerShell cleanup and then publish native effects.
pub(super) async fn install(
    root: &InstallStore,
    stage: StagedPackage,
    original: &LoadedManifest,
    source: PathBuf,
    bucket: Option<String>,
    options: &InstallOptions,
    cancel: &CancellationToken,
) -> Result<InstalledPackage, InstallError> {
    let (_lease, mut record, base) =
        root.begin_lifecycle(stage, original, source, options.architecture)?;
    record.bucket = bucket;
    let mut script_output = None;
    let result = async {
        let payload = base.join(PAYLOAD_DIR);
        let script_payload = dunce::simplified(&payload).to_owned();
        let effective;
        let mut environment = BTreeMap::new();
        #[cfg(windows)]
        {
            use crate::{
                HookContext, HookOperation, HookPhase, PhaseContext, PowerShellSession,
                SessionOptions,
            };
            let fields = &original.manifest().installation;
            let branch = original.manifest().architecture.get(&options.architecture);
            let has_pre = branch
                .and_then(|f| f.pre_install.as_ref())
                .or(fields.pre_install.as_ref())
                .is_some();
            let has_env = branch
                .and_then(|f| f.env_set.as_ref())
                .or(fields.env_set.as_ref())
                .is_some();
            if has_pre || has_env {
                let engine = options.powershell.as_ref().ok_or(InstallError::Options {
                    reason: "a PowerShell executable is required for pre_install and env_set",
                })?;
                let mut session_options =
                    SessionOptions::new(engine.clone(), script_payload.clone(), root.work());
                session_options.environment = options.environment.clone();
                session_options.execution_policy = options.execution_policy;
                session_options.process_limits = options.process_limits;
                let script_root = dunce::simplified(root.path()).to_owned();
                let context = HookContext {
                    app: original.name().to_owned(),
                    architecture: options.architecture,
                    global: false,
                    cmd: HookOperation::Install,
                    dir: script_payload.clone(),
                    original_dir: script_payload.clone(),
                    persist_dir: dunce::simplified(&root.persist().join(&record.name)).to_owned(),
                    app_dir: script_root.join(APPS_DIR).join(&record.name),
                    scoop_dir: script_root.clone(),
                    global_dir: script_root.clone(),
                    cache_dir: dunce::simplified(&root.cache()).to_owned(),
                    config_file: script_root.join(CONFIG_FILE),
                    config: options.powershell_config.clone(),
                    bucket: record.bucket.clone(),
                    url: record.bucket.is_none().then(|| dunce::simplified(&record.source_manifest).to_string_lossy().into_owned()),
                    filenames: original
                        .plan_with_policy(options.architecture, options.verification)
                        .map_err(|e| InstallError::Manifest(Box::new(e)))?
                        .downloads
                        .iter()
                        .map(|a| a.source.filename().to_owned())
                        .collect(),
                    install_info: serde_json::json!({"architecture": options.architecture, "bucket": record.bucket, "url": record.bucket.is_none().then(|| record.source_manifest.to_string_lossy())}),
                };
                let mut session =
                    PowerShellSession::start(session_options, context, original, cancel)
                        .await
                        .map_err(|e| InstallError::PowerShell(Box::new(e)))?;
                let prepared = async {
                    let effective = if has_pre {
                        Some(
                            session
                                .run(
                                    HookPhase::PreInstall,
                                    PhaseContext {
                                        dir: script_payload.clone(),
                                        environment: BTreeMap::new(),
                                    },
                                )
                                .await
                                .map_err(|e| InstallError::PowerShell(Box::new(e)))?
                                .manifest,
                        )
                    } else {
                        None
                    };
                    let manifest = effective.as_ref().unwrap_or(original);
                    super::engine::supported(
                        manifest,
                        &manifest
                            .plan_with_policy(options.architecture, options.verification)
                            .map_err(|e| InstallError::Manifest(Box::new(e)))?,
                    )?;
                    let before = original
                        .plan_with_policy(options.architecture, options.verification)
                        .map_err(|e| InstallError::Manifest(Box::new(e)))?;
                    let after = manifest
                        .plan_with_policy(options.architecture, options.verification)
                        .map_err(|e| InstallError::Manifest(Box::new(e)))?;
                    if before.version != after.version
                        || before.downloads != after.downloads
                        || before.extraction != after.extraction
                    {
                        return Err(InstallError::InputState(
                            "pre_install changed already staged downloads, extraction or version",
                        ));
                    }
                    if manifest
                        .manifest()
                        .architecture
                        .get(&options.architecture)
                        .and_then(|f| f.env_set.as_ref())
                        .or(manifest.manifest().installation.env_set.as_ref())
                        .is_some()
                        && options.user_environment.is_none()
                    {
                        return Err(InstallError::Options {
                            reason: "an explicit user environment target is required for env_set",
                        });
                    }
                    root.lifecycle_commands(&mut record, &base, manifest, options.shim_launcher.as_deref())?;
                    let current = root.environment_scope(&record)?;
                    environment = session
                        .environment(dunce::simplified(&current).to_owned())
                        .await
                        .map_err(|e| InstallError::PowerShell(Box::new(e)))?;
                    Ok(effective)
                }
                .await;
                match prepared {
                    Ok(manifest) => {
                        script_output = Some(
                            session
                                .shutdown()
                                .await
                                .map_err(|e| InstallError::PowerShell(Box::new(e)))?,
                        );
                        effective = manifest;
                    }
                    Err(error) => {
                        let _ = session.cancel().await;
                        return Err(error);
                    }
                }
            } else {
                effective = None;
            }
        }
        #[cfg(not(windows))]
        {
            effective = None::<LoadedManifest>;
        }
        if cancel.is_cancelled() {
            return Err(InstallError::Cancelled);
        }
        let mut installed = root.commit_lifecycle(
            record,
            &base,
            effective.as_ref().unwrap_or(original),
            options.shim_launcher.as_deref(),
            options.user_environment.clone(),
            environment,
        )?;
        installed.script_output = script_output;
        Ok(installed)
    }
    .await;
    if result.is_err()
        && let Err(error) = root.abandon_lifecycle()
    {
        tracing::error!(%error, "Installation preparation needs recovery");
    }
    result
}
