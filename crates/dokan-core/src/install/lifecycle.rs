//! Scoop hook ordering around reversible native integration and journaled removal.
use std::{collections::BTreeMap, path::PathBuf};

#[cfg(windows)]
use super::InstalledRecord;
#[cfg(windows)]
use super::state::{APPS_DIR, CURRENT_DIR, PAYLOAD_DIR};
use super::{InstallError, InstallOptions, InstallStore, InstalledPackage};
use crate::{Architecture, CancellationToken, HookPhase, LoadedManifest, StagedPackage};

const INSTALL_PHASES: [HookPhase; 3] = [
    HookPhase::PreInstall,
    HookPhase::Installer,
    HookPhase::PostInstall,
];

pub(super) struct LifecycleOptions<'a> {
    pub options: &'a InstallOptions,
    pub observer: Option<&'a crate::InstallPackageObserver>,
    pub dependencies: &'a [super::state::DependencySnapshot],
    pub independent: bool,
    pub revision: Option<&'a str>,
}

/// Run one hook phase and map PowerShell session failures into InstallError.
#[cfg(windows)]
pub(super) async fn run_phase(
    session: &mut crate::PowerShellSession,
    phase: HookPhase,
    context: crate::PhaseContext,
) -> Result<LoadedManifest, InstallError> {
    session
        .run(phase, context)
        .await
        .map(|result| result.manifest)
        .map_err(|error| InstallError::PowerShell(Box::new(error)))
}

/// Forward actual PowerShell hook boundaries through the caller's package observer.
#[cfg(windows)]
pub(super) fn observe_hooks(
    session: &mut crate::PowerShellSession,
    name: &str,
    observer: Option<&crate::InstallPackageObserver>,
) {
    if let Some(observer) = observer {
        let hook_observer = observer.clone();
        let hook_name = name.to_owned();
        session.set_hook_observer(Some(std::sync::Arc::new(move |phase, running| {
            hook_observer(crate::InstallPackageEvent::Hook {
                name: &hook_name,
                phase,
                running,
            });
        })));
        let observer = observer.clone();
        let name = name.to_owned();
        session.set_hook_output_observer(Some(std::sync::Arc::new(
            move |phase, text, truncated| {
                observer(crate::InstallPackageEvent::HookOutput {
                    name: &name,
                    phase,
                    text,
                    truncated,
                });
            },
        )));
    }
}

/// Preserve Scoop's runtime truthiness fallback by retaining any declared phase for the bridge.
pub(super) fn has_phase(
    manifest: &LoadedManifest,
    architecture: Architecture,
    phase: HookPhase,
) -> bool {
    let select = |fields: &crate::manifest::InstallFields| match phase {
        HookPhase::PreInstall => fields.pre_install.is_some(),
        HookPhase::Installer => fields.installer.is_some(),
        HookPhase::PostInstall => fields.post_install.is_some(),
        HookPhase::PreUninstall => fields.pre_uninstall.is_some(),
        HookPhase::Uninstaller => fields.uninstaller.is_some(),
        HookPhase::PostUninstall => fields.post_uninstall.is_some(),
    };
    manifest
        .manifest()
        .architecture
        .get(&architecture)
        .is_some_and(select)
        || select(&manifest.manifest().installation)
}

/// Identify recipes requiring a removal session without inspecting a live bucket.
pub(super) fn has_uninstall_hooks(manifest: &LoadedManifest, architecture: Architecture) -> bool {
    [
        HookPhase::PreUninstall,
        HookPhase::Uninstaller,
        HookPhase::PostUninstall,
    ]
    .into_iter()
    .any(|phase| has_phase(manifest, architecture, phase))
}

/// Installation scripts and environment expansion share a single retained scope.
pub(super) fn requires_install_session(
    manifest: &LoadedManifest,
    architecture: Architecture,
) -> bool {
    INSTALL_PHASES
        .into_iter()
        .any(|phase| has_phase(manifest, architecture, phase))
        || manifest.manifest().installation.env_set.is_some()
        || manifest
            .manifest()
            .notes
            .as_ref()
            .is_some_and(|notes| !notes.as_slice().is_empty())
        || manifest
            .manifest()
            .architecture
            .get(&architecture)
            .is_some_and(|fields| fields.env_set.is_some())
}

/// Reject changes to already staged inputs before any later execution or publication.
#[cfg(windows)]
pub(super) fn validate_effective(
    original: &LoadedManifest,
    effective: &LoadedManifest,
    options: &InstallOptions,
) -> Result<(), InstallError> {
    let before = original
        .plan_with_policy(options.architecture, options.verification)
        .map_err(|e| InstallError::Manifest(Box::new(e)))?;
    let after = effective
        .plan_with_policy(options.architecture, options.verification)
        .map_err(|e| InstallError::Manifest(Box::new(e)))?;
    super::engine::supported(effective, &after, true)?;
    if before.version != after.version
        || before.downloads != after.downloads
        || before.extraction != after.extraction
        || before.dependencies != after.dependencies
        || original.manifest().cookie != effective.manifest().cookie
    {
        return Err(InstallError::InputState(
            "hook changed planned dependencies, downloads, extraction or version",
        ));
    }
    Ok(())
}

/// Borrow the selected property without copying entire environment or binary definitions.
#[cfg(windows)]
fn integration_field<'a>(
    manifest: &'a LoadedManifest,
    architecture: Architecture,
    field: &str,
) -> Option<&'a serde_json::Value> {
    manifest
        .document()
        .get("architecture")
        .and_then(|value| value.get(architecture.as_str()))
        .and_then(|value| value.get(field))
        .or_else(|| manifest.document().get(field))
}

/// Once native effects exist, manifest edits may not redefine their ownership or removal inputs.
#[cfg(windows)]
pub(super) fn validate_integrated(
    before: &LoadedManifest,
    after: &LoadedManifest,
    options: &InstallOptions,
) -> Result<(), InstallError> {
    validate_effective(before, after, options)?;
    for field in [
        "bin",
        "env_set",
        "env_add_path",
        "shortcuts",
        "psmodule",
        "persist",
    ] {
        if integration_field(before, options.architecture, field)
            != integration_field(after, options.architecture, field)
        {
            return Err(InstallError::InputState(
                "hook changed already applied native integrations",
            ));
        }
    }
    Ok(())
}

/// Supply saved source identity and explicit paths consistently for installation and removal.
#[cfg(windows)]
fn context(
    root: &InstallStore,
    options: &InstallOptions,
    manifest: &LoadedManifest,
    record: &InstalledRecord,
    cmd: crate::HookOperation,
    dir: PathBuf,
    installed: &[InstalledPackage],
) -> Result<crate::HookContext, InstallError> {
    let script_root = dunce::simplified(root.path()).to_owned();
    // Global hooks still read bucket assets and configuration from the user's root.
    let scoop_dir = match options.bucket_root.as_deref() {
        Some(path) => dunce::simplified(
            &std::path::absolute(path)
                .map_err(|source| super::fs::error("resolve bucket root", path, source))?,
        )
        .to_owned(),
        None => script_root.clone(),
    };
    let source = dunce::simplified(&record.source_manifest)
        .to_string_lossy()
        .into_owned();
    Ok(crate::HookContext {
        app: record.name.clone(),
        architecture: record.architecture,
        global: options.scope == super::InstallScope::Global,
        cmd,
        original_dir: dir.clone(),
        dir,
        persist_dir: dunce::simplified(&root.persist().join(&record.name)).to_owned(),
        app_dir: script_root.join(APPS_DIR).join(&record.name),
        config_file: scoop_dir.join(crate::config::CONFIG_FILE),
        scoop_dir,
        global_dir: script_root,
        cache_dir: dunce::simplified(&root.cache()).to_owned(),
        config: options.powershell_config.clone(),
        bucket: record.bucket.clone(),
        url: record.bucket.is_none().then(|| source.clone()),
        filenames: manifest
            .plan_with_policy(record.architecture, crate::VerificationPolicy::Skip)
            .map_err(|e| InstallError::Manifest(Box::new(e)))?
            .downloads
            .iter()
            .map(|a| a.source.filename().to_owned())
            .collect(),
        install_info: serde_json::json!({"architecture": record.architecture, "bucket": record.bucket, "url": record.bucket.is_none().then_some(source)}),
        installed_versions: installed
            .iter()
            .map(|package| (package.record.name.clone(), package.record.version.clone()))
            .collect(),
    })
}

/// Group operation kind, payload directory, and retained-bucket policy for a hook session.
#[cfg(windows)]
pub(super) struct SessionTarget {
    pub cmd: crate::HookOperation,
    pub payload: PathBuf,
    pub retained_generation_dir: Option<PathBuf>,
}

/// Start the caller-selected engine, keeping removal working directories outside the deleted payload.
#[cfg(windows)]
pub(super) async fn start_session(
    root: &InstallStore,
    manifest: &LoadedManifest,
    record: &InstalledRecord,
    options: &InstallOptions,
    target: SessionTarget,
    cancel: &CancellationToken,
) -> Result<crate::PowerShellSession, InstallError> {
    let SessionTarget {
        cmd,
        payload,
        retained_generation_dir,
    } = target;
    let engine = options.powershell.as_ref().ok_or(InstallError::Options {
        reason: "a PowerShell executable is required for hooks, env_set and notes",
    })?;
    let directory = if matches!(cmd, crate::HookOperation::Uninstall) {
        root.work()
    } else {
        payload.clone()
    };
    let mut session_options = crate::SessionOptions::new(
        engine.clone(),
        dunce::simplified(&directory).to_owned(),
        root.work(),
    );
    session_options.environment = hook_environment(root, &options.environment)?;
    session_options.execution_policy = options.execution_policy;
    session_options.process_limits = options.process_limits;
    session_options.show_hook_status = options.show_hook_status;
    let installed = root.list_locked()?;
    let context = context(
        root,
        options,
        manifest,
        record,
        cmd,
        payload.clone(),
        &installed,
    )?;
    let mut session = crate::PowerShellSession::start_with_shortcut_folder(
        session_options,
        context,
        manifest,
        cancel,
        record.integration_targets.shortcuts.clone(),
        true,
    )
    .await
    .map_err(|e| InstallError::PowerShell(Box::new(e)))?;
    session.allow_user_environment_writes(options.environment_target.is_some());
    session.allow_start_menu_shortcuts(options.integrations.shortcuts.is_some());
    session.allow_shims(options.shim_launcher.is_some());
    if matches!(
        cmd,
        crate::HookOperation::Uninstall | crate::HookOperation::Update
    ) {
        session.allow_owned_shim_removal(
            record.name.clone(),
            dunce::simplified(&root.shims()).to_owned(),
            record.shims.iter().map(|shim| shim.name.clone()).collect(),
        );
        let shortcut_names = record
            .integration_targets
            .shortcuts
            .as_deref()
            .map(|parent| {
                record
                    .shortcuts
                    .iter()
                    .filter_map(|shortcut| {
                        shortcut.path.strip_prefix(parent).ok().map(|rel| {
                            let text = rel.to_string_lossy().replace('\\', "/");
                            text.strip_suffix(".lnk")
                                .or_else(|| text.strip_suffix(".LNK"))
                                .unwrap_or(&text)
                                .to_owned()
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        session.allow_owned_shortcut_removal(shortcut_names);
        session.allow_persist_unlink(
            dunce::simplified(&payload).to_owned(),
            record
                .persistence
                .iter()
                .map(|mapping| (mapping.source.clone(), mapping.target.clone()))
                .collect(),
        );
    }
    let app_file_payloads = installed
        .into_iter()
        .map(|package| {
            let name = package.record.name;
            let payload = root
                .generation_path(&name, &package.record.generation)
                .join(PAYLOAD_DIR);
            (name, dunce::simplified(&payload).to_owned())
        })
        .collect();
    session.set_app_file_payloads(app_file_payloads);
    let payload_root = dunce::simplified(&payload).to_owned();
    let current_root =
        dunce::simplified(&root.apps().join(&record.name).join(CURRENT_DIR)).to_owned();
    let current_target = dunce::simplified(
        &root
            .generation_path(&record.name, &record.generation)
            .join(PAYLOAD_DIR),
    )
    .to_owned();
    let persist_root = dunce::simplified(&root.persist().join(&record.name)).to_owned();
    let environment_target = match options.environment_target.clone() {
        Some(target) => Some(target),
        None if options.scope == super::InstallScope::Global => {
            return Err(InstallError::Options {
                reason: "an explicit environment target is required for global installations",
            });
        }
        None => Some(crate::EnvironmentTarget::current_user()),
    };
    let bucket_root = options
        .bucket_root
        .clone()
        .unwrap_or_else(|| root.path().to_owned());
    let retained_bucket = if let Some(generation_dir) = retained_generation_dir
        && let Some(assets) = record.retained_bucket_assets.as_ref()
    {
        Some(super::bucket_assets::verify_retained(
            &generation_dir,
            assets,
            &root.work(),
        )?)
    } else {
        None
    };
    session.set_lifecycle_helper_handler(Some(
        crate::powershell::lifecycle_helper_handler_with_environment(
            options.process_limits,
            options.staging,
            vec![
                (payload_root.clone(), payload_root),
                (current_root, current_target),
                (persist_root.clone(), persist_root),
            ],
            dunce::simplified(&payload).to_owned(),
            environment_target,
            Some(bucket_root),
            retained_bucket,
        ),
    ));
    Ok(session)
}

/// Transfer queued hook shims to the native candidate publication path.
#[cfg(windows)]
pub(super) fn take_shim_requests(
    session: &mut crate::PowerShellSession,
) -> Vec<super::shims::LateShimRequest> {
    session
        .take_shims()
        .into_iter()
        .map(|(target, name, arguments)| super::shims::LateShimRequest {
            target,
            name,
            arguments,
        })
        .collect()
}

/// Make owned dependency commands available only to child workers, preserving the caller's PATH.
#[cfg(windows)]
fn hook_environment(
    root: &InstallStore,
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
) -> Result<Vec<(std::ffi::OsString, std::ffi::OsString)>, InstallError> {
    let mut result = environment.to_vec();
    let path = result
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| value.clone());
    result.retain(|(name, _)| !name.eq_ignore_ascii_case("PATH"));
    let mut paths = vec![dunce::simplified(&root.shims()).to_owned()];
    if let Some(path) = path {
        paths.extend(std::env::split_paths(&path));
    }
    let path = std::env::join_paths(paths).map_err(|_| InstallError::Options {
        reason: "child PATH contains an invalid component",
    })?;
    result.push(("PATH".into(), path));
    Ok(result)
}

/// Keep module discovery available to post-install hooks and notes without changing the parent process.
#[cfg(windows)]
pub(super) fn module_environment(
    record: &InstalledRecord,
    options: &InstallOptions,
) -> BTreeMap<String, Option<String>> {
    let mut result = BTreeMap::new();
    if let Some(module) = &record.module {
        let name = "PSModulePath";
        let original = options
            .environment
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(parent) = module.path.parent() {
            let mut value = dunce::simplified(parent).to_string_lossy().into_owned();
            if !original.is_empty() {
                value.push(';');
                value.push_str(&original);
            }
            result.insert(name.to_owned(), Some(value));
        }
    }
    result
}

/// Merge live owned path entries with caller search paths before and after native removal.
#[cfg(windows)]
pub(super) fn removal_environment(
    root: &InstallStore,
    record: &InstalledRecord,
    options: &InstallOptions,
) -> Result<BTreeMap<String, Option<String>>, InstallError> {
    let mut patch = record
        .environment_target
        .as_ref()
        .map(|target| target.process_patch(&record.environment))
        .transpose()?
        .unwrap_or_default();
    if record
        .environment
        .iter()
        .any(|change| !change.added.is_empty())
    {
        let mut environment = options.environment.clone();
        super::engine::inherit_environment_patch(&mut environment, &patch, &record.environment);
        let environment = hook_environment(root, &environment)?;
        for change in record
            .environment
            .iter()
            .filter(|change| !change.added.is_empty())
        {
            patch.insert(
                change.name.clone(),
                environment
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(&change.name))
                    .map(|(_, value)| value.to_string_lossy().into_owned()),
            );
            if super::environment::dokan_path_reference_for(&change.name).is_some() {
                patch.insert(
                    "PATH".to_owned(),
                    environment
                        .iter()
                        .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
                        .map(|(_, value)| value.to_string_lossy().into_owned()),
                );
            }
        }
    }
    Ok(patch)
}

/// Run pre-install and installer before native effects, then post-install before final commit.
pub(super) async fn install(
    root: &InstallStore,
    stage: StagedPackage,
    original: &LoadedManifest,
    source: PathBuf,
    bucket: Option<String>,
    settings: LifecycleOptions<'_>,
    cancel: &CancellationToken,
) -> Result<InstalledPackage, InstallError> {
    let LifecycleOptions {
        options,
        observer,
        dependencies,
        independent,
        revision,
    } = settings;
    let (_lease, mut record, base) = root.begin_lifecycle_context(
        stage,
        original,
        source,
        options.architecture,
        super::state::InstallContext {
            scope: options.scope,
            bucket: bucket.as_deref(),
            bucket_root: options.bucket_root.as_deref(),
            revision,
            dependencies,
            independent,
        },
    )?;
    let package_name = record.name.clone();
    record.bucket = bucket;
    record.integration_targets = options.integrations.clone();
    let result = async {
        #[cfg(windows)]
        if requires_install_session(original, options.architecture) {
            let payload = dunce::simplified(&base.join(PAYLOAD_DIR)).to_owned();
            let mut session = start_session(
                root,
                original,
                &record,
                options,
                SessionTarget {
                    cmd: crate::HookOperation::Install,
                    payload: payload.clone(),
                    retained_generation_dir: revision.is_some().then(|| base.clone()),
                },
                cancel,
            )
            .await?;
            observe_hooks(&mut session, &record.name, observer);
            let mut notices = Vec::new();
            let work = async {
                let mut effective = None;
                for phase in [HookPhase::PreInstall, HookPhase::Installer] {
                    if has_phase(
                        effective.as_ref().unwrap_or(original),
                        options.architecture,
                        phase,
                    ) {
                        root.lifecycle_hook(&record, phase, true)?;
                        let snapshot = run_phase(
                            &mut session,
                            phase,
                            crate::PhaseContext {
                                dir: payload.clone(),
                                environment: BTreeMap::new(),
                            },
                        )
                        .await?;
                        root.lifecycle_hook(&record, phase, false)?;
                        validate_effective(original, &snapshot, options)?;
                        effective = Some(snapshot);
                    }
                }
                let manifest = effective.as_ref().unwrap_or(original);
                let has_environment = manifest
                    .manifest()
                    .architecture
                    .get(&options.architecture)
                    .and_then(|fields| fields.env_set.as_ref())
                    .or(manifest.manifest().installation.env_set.as_ref())
                    .is_some();
                if has_environment && options.environment_target.is_none() {
                    return Err(InstallError::Options {
                        reason: "an explicit environment target is required for env_set",
                    });
                }
                if let Some(observer) = observer {
                    observer(crate::InstallPackageEvent::Linking { name: &record.name });
                }
                root.lifecycle_commands(
                    &mut record,
                    &base,
                    manifest,
                    crate::install::shims::Inputs::from(options),
                )?;
                let current = dunce::simplified(&root.environment_scope(&record)?).to_owned();
                let environment = session
                    .environment(current.clone())
                    .await
                    .map_err(|e| InstallError::PowerShell(Box::new(e)))?;
                notices.extend(root.integrate_lifecycle(
                    &mut record,
                    &base,
                    manifest,
                    crate::install::shims::Inputs::from(options),
                    options.environment_target.clone(),
                    environment,
                )?);
                if has_phase(manifest, options.architecture, HookPhase::PostInstall) {
                    root.lifecycle_hook(&record, HookPhase::PostInstall, true)?;
                    let snapshot = run_phase(
                        &mut session,
                        HookPhase::PostInstall,
                        crate::PhaseContext {
                            dir: current,
                            environment: module_environment(&record, options),
                        },
                    )
                    .await?;
                    root.lifecycle_hook(&record, HookPhase::PostInstall, false)?;
                    validate_integrated(manifest, &snapshot, options)?;
                    effective = Some(snapshot);
                }
                if cancel.is_cancelled() {
                    return Err(InstallError::Cancelled);
                }
                Ok(effective)
            }
            .await;
            let effective = match work {
                Ok(manifest) => manifest,
                Err(error) => {
                    let _ = session.cancel().await;
                    return Err(error);
                }
            };
            let notes = session
                .notes(crate::PhaseContext {
                    dir: dunce::simplified(
                        &root
                            .path()
                            .join(APPS_DIR)
                            .join(&record.name)
                            .join(super::state::CURRENT_DIR),
                    )
                    .to_owned(),
                    environment: module_environment(&record, options),
                })
                .await
                .map_err(|e| InstallError::PowerShell(Box::new(e)))?;
            let helper_environment = session.take_user_environment_writes();
            let helper_shortcuts = session.take_start_menu_shortcuts();
            let helper_shims = take_shim_requests(&mut session);
            let output = session
                .shutdown()
                .await
                .map_err(|e| InstallError::PowerShell(Box::new(e)))?;
            if !helper_environment.is_empty() {
                if cancel.is_cancelled() {
                    return Err(InstallError::Cancelled);
                }
                root.add_late_environment_values(
                    &mut record,
                    &base,
                    options.environment_target.as_ref(),
                    helper_environment,
                )?;
            }
            if !helper_shortcuts.is_empty() {
                if cancel.is_cancelled() {
                    return Err(InstallError::Cancelled);
                }
                notices.extend(root.add_late_shortcuts(&mut record, &base, helper_shortcuts)?);
            }
            if !helper_shims.is_empty() {
                if cancel.is_cancelled() {
                    return Err(InstallError::Cancelled);
                }
                root.add_late_shims(
                    &mut record,
                    &base,
                    helper_shims,
                    super::shims::Inputs::from(options),
                )?;
            }
            let mut installed =
                root.finish_lifecycle(record, &base, effective.as_ref().unwrap_or(original))?;
            notices.append(&mut installed.notices);
            installed.notices = notices;
            installed.script_output = Some(output);
            installed.notes = notes.filter(|note| !note.is_empty()).into_iter().collect();
            return Ok(installed);
        }
        if cancel.is_cancelled() {
            return Err(InstallError::Cancelled);
        }
        if let Some(observer) = observer {
            observer(crate::InstallPackageEvent::Linking { name: &record.name });
        }
        root.commit_lifecycle(
            record,
            &base,
            original,
            crate::install::shims::Inputs::from(options),
            options.environment_target.clone(),
            BTreeMap::new(),
        )
        .map_err(InstallError::from)
    }
    .await;
    if result.is_err()
        && let Err(error) = root.abandon_lifecycle(&package_name)
    {
        tracing::error!(%error, "Installation preparation needs recovery");
    }
    result
}

/// Run removal hooks from the installed recipe, retaining saved data until post-uninstall succeeds.
pub(super) async fn uninstall(
    root: &InstallStore,
    package: &str,
    purge: bool,
    options: &mut InstallOptions,
    cancel: &CancellationToken,
    observer: Option<&crate::InstallPackageObserver>,
) -> Result<Option<crate::ProcessOutput>, InstallError> {
    uninstall_in_batch(root, package, purge, options, cancel, observer, None).await
}

/// Use an existing batch lease and report whether hooks require an inventory refresh.
pub(super) async fn uninstall_in_batch(
    root: &InstallStore,
    package: &str,
    purge: bool,
    options: &mut InstallOptions,
    cancel: &CancellationToken,
    observer: Option<&crate::InstallPackageObserver>,
    batch: Option<(&super::state::RemovalBatch, &mut bool)>,
) -> Result<Option<crate::ProcessOutput>, InstallError> {
    #[cfg(not(windows))]
    let _ = observer;
    if cancel.is_cancelled() {
        return Err(InstallError::Cancelled);
    }
    let (_lease, installed, original) = if let Some((batch, _)) = batch.as_ref() {
        let (installed, original) = root
            .begin_uninstall_in_batch(package, options.scope, batch)
            .map_err(|error| match error {
                super::StateError::ScopeMismatch { .. } => {
                    InstallError::InputState("package scope differs from the operation scope")
                }
                other => other.into(),
            })?;
        (None, installed, original)
    } else {
        let (lease, installed, original) =
            root.begin_uninstall(package, options.scope)
                .map_err(|error| match error {
                    super::StateError::ScopeMismatch { .. } => {
                        InstallError::InputState("package scope differs from the operation scope")
                    }
                    other => other.into(),
                })?;
        (Some(lease), installed, original)
    };
    if let Some((_, hooks)) = batch {
        *hooks = has_uninstall_hooks(&original, installed.record.architecture);
    }
    options.architecture = installed.record.architecture;
    let result = async {
        #[cfg(windows)]
        if has_uninstall_hooks(&original, installed.record.architecture) {
            let payload = dunce::simplified(&installed.payload).to_owned();
            let mut session = start_session(
                root,
                &original,
                &installed.record,
                options,
                SessionTarget {
                    cmd: crate::HookOperation::Uninstall,
                    payload: payload.clone(),
                    retained_generation_dir: Some(
                        root.generation_path(&installed.record.name, &installed.record.generation),
                    ),
                },
                cancel,
            )
            .await?;
            observe_hooks(&mut session, package, observer);
            let phases = async {
                let mut effective = None;
                let mut environment = removal_environment(root, &installed.record, options)?;
                for phase in [HookPhase::PreUninstall, HookPhase::Uninstaller] {
                    if has_phase(
                        effective.as_ref().unwrap_or(&original),
                        options.architecture,
                        phase,
                    ) {
                        root.lifecycle_hook(&installed.record, phase, true)?;
                        let snapshot = run_phase(
                            &mut session,
                            phase,
                            crate::PhaseContext {
                                dir: payload.clone(),
                                environment: std::mem::take(&mut environment),
                            },
                        )
                        .await?;
                        root.lifecycle_hook(&installed.record, phase, false)?;
                        validate_integrated(&original, &snapshot, options)?;
                        effective = Some(snapshot);
                    }
                }
                if cancel.is_cancelled() {
                    return Err(InstallError::Cancelled);
                }
                root.remove_for_hooks(&installed.record)?;
                let manifest = effective.as_ref().unwrap_or(&original);
                if has_phase(manifest, options.architecture, HookPhase::PostUninstall) {
                    let environment = removal_environment(root, &installed.record, options)?;
                    root.lifecycle_hook(&installed.record, HookPhase::PostUninstall, true)?;
                    let snapshot = run_phase(
                        &mut session,
                        HookPhase::PostUninstall,
                        crate::PhaseContext {
                            dir: payload,
                            environment,
                        },
                    )
                    .await?;
                    root.lifecycle_hook(&installed.record, HookPhase::PostUninstall, false)?;
                    validate_integrated(manifest, &snapshot, options)?;
                }
                if cancel.is_cancelled() {
                    return Err(InstallError::Cancelled);
                }
                Ok(())
            }
            .await;
            if let Err(error) = phases {
                let _ = session.cancel().await;
                return Err(error);
            }
            let output = session
                .shutdown()
                .await
                .map_err(|e| InstallError::PowerShell(Box::new(e)))?;
            root.finish_uninstall(&installed.record, purge)?;
            return Ok(Some(output));
        }
        #[cfg(not(windows))]
        if has_uninstall_hooks(&original, installed.record.architecture) {
            return Err(InstallError::Unsupported {
                reason: "PowerShell integration requires Windows",
            });
        }
        root.remove_for_hooks(&installed.record)?;
        root.finish_uninstall(&installed.record, purge)?;
        Ok(None)
    }
    .await;
    if result.is_err()
        && let Err(error) = root.abandon_uninstall()
    {
        tracing::error!(%error, "Removal needs recovery");
    }
    result
}
