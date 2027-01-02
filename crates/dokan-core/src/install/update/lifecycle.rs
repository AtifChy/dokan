//! Update hooks use distinct retained-old and candidate-new sessions under one operation lease.
use std::{collections::BTreeMap, path::PathBuf};

use super::{
    super::{
        InstallError, InstallStore, InstalledPackage,
        lifecycle::{self, LifecycleOptions},
        state::InstallContext,
    },
    state::{Phase, Transaction},
};
use crate::{CancellationToken, LoadedManifest, StagedPackage};
#[cfg(windows)]
use crate::{HookOperation, HookPhase};

pub(in crate::install) struct Replacement<'a> {
    pub stage: StagedPackage,
    pub original: &'a LoadedManifest,
    pub source: PathBuf,
    pub bucket: Option<String>,
    pub old: InstalledPackage,
}

/// Remove old integrations and install the candidate in upstream phase order, rolling back native failures.
pub(in crate::install) async fn replace(
    root: &InstallStore,
    replacement: Replacement<'_>,
    settings: LifecycleOptions<'_>,
    cancel: &CancellationToken,
) -> Result<InstalledPackage, InstallError> {
    let Replacement {
        stage,
        original,
        source,
        bucket,
        old,
    } = replacement;
    let LifecycleOptions {
        options,
        observer,
        dependencies,
        independent,
        revision,
    } = settings;
    let saved = old
        .payload
        .parent()
        .ok_or(InstallError::InputState(
            "installed payload has no generation",
        ))?
        .join(super::super::state::MANIFEST_FILE);
    let retained = LoadedManifest::from_named_path(&old.record.name, &saved)
        .map_err(|e| InstallError::Manifest(Box::new(e)))?;
    if old.record.scope != options.scope {
        return Err(InstallError::InputState(
            "package scope differs from the operation scope",
        ));
    }
    let mut transaction = Transaction::begin(
        root,
        stage,
        original,
        source,
        &old,
        InstallContext {
            scope: options.scope,
            bucket: bucket.as_deref(),
            bucket_root: options.bucket_root.as_deref(),
            revision,
            dependencies,
            independent,
        },
    )?;
    transaction.record.integration_targets = options.integrations.clone();
    #[cfg(windows)]
    let mut captured = None;
    let result = async {
        let removal_hooks = lifecycle::has_uninstall_hooks(&retained, options.architecture);
        if removal_hooks && let Err(error) = transaction.backup(options.staging, cancel) {
            return Err(if cancel.is_cancelled() {
                InstallError::Cancelled
            } else {
                error.into()
            });
        }
        if cancel.is_cancelled() {
            return Err(InstallError::Cancelled);
        }
        transaction.phase(Phase::OldScripts)?;
        #[cfg(windows)]
        if removal_hooks {
            let payload = dunce::simplified(&old.payload).to_owned();
            let mut session = lifecycle::start_session(
                root,
                &retained,
                &old.record,
                options,
                lifecycle::SessionTarget {
                    cmd: HookOperation::Update,
                    payload: payload.clone(),
                    retained_generation_dir: Some(
                        root.generation_path(&old.record.name, &old.record.generation),
                    ),
                },
                cancel,
            )
            .await?;
            lifecycle::observe_hooks(&mut session, &old.record.name, observer);
            let phases = async {
                let mut effective = None;
                let mut environment = lifecycle::removal_environment(root, &old.record, options)?;
                for phase in [HookPhase::PreUninstall, HookPhase::Uninstaller] {
                    if lifecycle::has_phase(
                        effective.as_ref().unwrap_or(&retained),
                        options.architecture,
                        phase,
                    ) {
                        transaction.hook(phase, true)?;
                        let snapshot = lifecycle::run_phase(
                            &mut session,
                            phase,
                            crate::PhaseContext {
                                dir: payload.clone(),
                                environment: std::mem::take(&mut environment),
                            },
                        )
                        .await?;
                        transaction.hook(phase, false)?;
                        lifecycle::validate_integrated(&retained, &snapshot, options)?;
                        effective = Some(snapshot);
                    }
                }
                if cancel.is_cancelled() {
                    return Err(InstallError::Cancelled);
                }
                transaction.deactivate()?;
                let manifest = effective.as_ref().unwrap_or(&retained);
                if lifecycle::has_phase(manifest, options.architecture, HookPhase::PostUninstall) {
                    transaction.hook(HookPhase::PostUninstall, true)?;
                    let environment = lifecycle::removal_environment(root, &old.record, options)?;
                    let snapshot = lifecycle::run_phase(
                        &mut session,
                        HookPhase::PostUninstall,
                        crate::PhaseContext {
                            dir: payload,
                            environment,
                        },
                    )
                    .await?;
                    transaction.hook(HookPhase::PostUninstall, false)?;
                    lifecycle::validate_integrated(manifest, &snapshot, options)?;
                }
                Ok::<_, InstallError>(())
            }
            .await;
            if let Err(error) = phases {
                let cancelled = InstallError::PowerShell(Box::new(session.cancel().await));
                if error.output().is_none() {
                    captured = cancelled.output().cloned();
                }
                return Err(error);
            }
            captured = Some(
                session
                    .shutdown()
                    .await
                    .map_err(|e| InstallError::PowerShell(Box::new(e)))?,
            )
        } else {
            transaction.deactivate()?;
        }
        #[cfg(not(windows))]
        {
            if removal_hooks {
                return Err(InstallError::Unsupported {
                    reason: "PowerShell integration requires Windows",
                });
            }
            transaction.deactivate()?;
        }
        if cancel.is_cancelled() {
            return Err(InstallError::Cancelled);
        }
        transaction.phase(Phase::NewHooks)?;
        #[cfg(windows)]
        if lifecycle::requires_install_session(original, options.architecture) {
            let payload =
                dunce::simplified(&transaction.base.join(super::super::state::PAYLOAD_DIR))
                    .to_owned();
            let mut child_options = options.clone();
            // Reflect removed old values in the new child without changing this process.
            if let Some(target) = &old.record.environment_target {
                super::super::engine::inherit_environment_patch(
                    &mut child_options.environment,
                    &target.process_patch(&old.record.environment)?,
                    &old.record.environment,
                );
            }
            let mut session = lifecycle::start_session(
                root,
                original,
                &transaction.record,
                &child_options,
                lifecycle::SessionTarget {
                    cmd: HookOperation::Update,
                    payload: payload.clone(),
                    retained_generation_dir: revision.is_some().then(|| transaction.base.clone()),
                },
                cancel,
            )
            .await?;
            lifecycle::observe_hooks(&mut session, &old.record.name, observer);
            let mut notices = Vec::new();
            let work = async {
                let mut effective = None;
                for phase in [HookPhase::PreInstall, HookPhase::Installer] {
                    if lifecycle::has_phase(
                        effective.as_ref().unwrap_or(original),
                        options.architecture,
                        phase,
                    ) {
                        transaction.hook(phase, true)?;
                        let snapshot = lifecycle::run_phase(
                            &mut session,
                            phase,
                            crate::PhaseContext {
                                dir: payload.clone(),
                                environment: BTreeMap::new(),
                            },
                        )
                        .await?;
                        transaction.hook(phase, false)?;
                        lifecycle::validate_effective(original, &snapshot, options)?;
                        effective = Some(snapshot);
                    }
                }
                if cancel.is_cancelled() {
                    return Err(InstallError::Cancelled);
                }
                let manifest = effective.as_ref().unwrap_or(original);
                if let Some(observer) = observer {
                    observer(crate::InstallPackageEvent::Linking {
                        name: &transaction.record.name,
                    });
                }
                root.lifecycle_commands(
                    &mut transaction.record,
                    &transaction.base,
                    manifest,
                    crate::install::shims::Inputs::from(options),
                )?;
                let current = dunce::simplified(&transaction.expose()?).to_owned();
                let values = session
                    .environment(current.clone())
                    .await
                    .map_err(|e| InstallError::PowerShell(Box::new(e)))?;
                transaction.check_environment(&values)?;
                root.prepare_integrations(
                    &mut transaction.record,
                    &transaction.base,
                    manifest,
                    crate::install::shims::Inputs::from(options),
                    options.environment_target.clone(),
                    values,
                )?;
                if let Some(target) = &transaction.record.environment_target {
                    target.apply(&transaction.record.environment)?;
                }
                notices.extend(super::super::integrations::publish(
                    &transaction.record,
                    &transaction.base,
                )?);
                let persist_dir = root.persist().join(&old.record.name);
                super::super::persist::apply(
                    &payload,
                    &persist_dir,
                    &transaction.record.persistence,
                )?;
                super::super::state::apply_global_persist_permission(
                    &transaction.record,
                    &persist_dir,
                )?;
                transaction.record.persist_permission = transaction.record.scope
                    == super::super::InstallScope::Global
                    && !transaction.record.persistence.is_empty();
                if lifecycle::has_phase(manifest, options.architecture, HookPhase::PostInstall) {
                    transaction.hook(HookPhase::PostInstall, true)?;
                    let snapshot = lifecycle::run_phase(
                        &mut session,
                        HookPhase::PostInstall,
                        crate::PhaseContext {
                            dir: current,
                            environment: lifecycle::module_environment(
                                &transaction.record,
                                options,
                            ),
                        },
                    )
                    .await?;
                    transaction.hook(HookPhase::PostInstall, false)?;
                    lifecycle::validate_integrated(manifest, &snapshot, options)?;
                    effective = Some(snapshot);
                }
                if cancel.is_cancelled() {
                    return Err(InstallError::Cancelled);
                }
                Ok::<_, InstallError>(effective)
            }
            .await;
            let effective = match work {
                Ok(value) => value,
                Err(error) => {
                    let cancelled = InstallError::PowerShell(Box::new(session.cancel().await));
                    if error.output().is_none()
                        && let Some(output) = cancelled.output()
                    {
                        captured = Some(merge_output(
                            captured.take(),
                            output.clone(),
                            options.process_limits,
                        ));
                    }
                    return Err(error);
                }
            };
            let notes = session
                .notes(crate::PhaseContext {
                    dir: dunce::simplified(
                        &root
                            .apps()
                            .join(&transaction.record.name)
                            .join(super::super::state::CURRENT_DIR),
                    )
                    .to_owned(),
                    environment: lifecycle::module_environment(&transaction.record, options),
                })
                .await
                .map_err(|e| InstallError::PowerShell(Box::new(e)))?;
            let helper_environment = session.take_user_environment_writes();
            let helper_shortcuts = session.take_start_menu_shortcuts();
            let helper_shims = lifecycle::take_shim_requests(&mut session);
            let output = session
                .shutdown()
                .await
                .map_err(|e| InstallError::PowerShell(Box::new(e)))?;
            captured = Some(merge_output(
                captured.take(),
                output,
                options.process_limits,
            ));
            if !helper_environment.is_empty() {
                if cancel.is_cancelled() {
                    return Err(InstallError::Cancelled);
                }
                transaction.check_environment(&helper_environment)?;
                root.add_late_environment_values(
                    &mut transaction.record,
                    &transaction.base,
                    options.environment_target.as_ref(),
                    helper_environment,
                )?;
            }
            if !helper_shortcuts.is_empty() {
                if cancel.is_cancelled() {
                    return Err(InstallError::Cancelled);
                }
                notices.extend(root.add_late_shortcuts(
                    &mut transaction.record,
                    &transaction.base,
                    helper_shortcuts,
                )?);
            }
            if !helper_shims.is_empty() {
                if cancel.is_cancelled() {
                    return Err(InstallError::Cancelled);
                }
                transaction
                    .add_late_shims(helper_shims, super::super::shims::Inputs::from(options))?;
            }
            let mut installed = transaction.commit(effective.as_ref().unwrap_or(original))?;
            notices.append(&mut installed.notices);
            installed.notices = notices;
            installed.script_output = captured.take();
            installed.notes = notes.filter(|note| !note.is_empty()).into_iter().collect();
            return Ok(installed);
        }
        if let Some(observer) = observer {
            observer(crate::InstallPackageEvent::Linking {
                name: &transaction.record.name,
            });
        }
        root.lifecycle_commands(
            &mut transaction.record,
            &transaction.base,
            original,
            crate::install::shims::Inputs::from(options),
        )?;
        // Integration metadata is durable before any native publication, including persistence-only recipes.
        root.prepare_integrations(
            &mut transaction.record,
            &transaction.base,
            original,
            crate::install::shims::Inputs::from(options),
            options.environment_target.clone(),
            BTreeMap::new(),
        )?;
        transaction.expose()?;
        if let Some(target) = &transaction.record.environment_target {
            target.apply(&transaction.record.environment)?;
        }
        let mut notices =
            super::super::integrations::publish(&transaction.record, &transaction.base)?;
        let persist_dir = root.persist().join(&old.record.name);
        super::super::persist::apply(
            &transaction.base.join(super::super::state::PAYLOAD_DIR),
            &persist_dir,
            &transaction.record.persistence,
        )?;
        super::super::state::apply_global_persist_permission(&transaction.record, &persist_dir)?;
        transaction.record.persist_permission = transaction.record.scope
            == super::super::InstallScope::Global
            && !transaction.record.persistence.is_empty();
        if cancel.is_cancelled() {
            return Err(InstallError::Cancelled);
        }
        let mut installed = transaction.commit(original)?;
        notices.append(&mut installed.notices);
        installed.notices = notices;
        #[cfg(windows)]
        {
            installed.script_output = captured.take();
        }
        Ok(installed)
    }
    .await;
    if result.is_err()
        && let Err(error) = transaction.rollback()
    {
        tracing::error!(%error,"Package update needs recovery");
    }
    #[cfg(windows)]
    let result = result.map_err(|source| {
        if let Some(output) = captured {
            let output = merge_output(
                Some(output),
                source.output().cloned().unwrap_or_default(),
                options.process_limits,
            );
            InstallError::LifecycleOutput {
                source: Box::new(source),
                output: Box::new(output),
            }
        } else {
            source
        }
    });
    result
}

/// Join bounded old/new captured output while retaining truncation evidence from both sessions.
#[cfg(windows)]
fn merge_output(
    old: Option<crate::ProcessOutput>,
    mut new: crate::ProcessOutput,
    limits: crate::ProcessLimits,
) -> crate::ProcessOutput {
    if let Some(old) = old {
        let append = |before: crate::CapturedOutput, after: &mut crate::CapturedOutput| {
            let mut bytes = before.tail;
            bytes.extend_from_slice(&after.tail);
            let skip = bytes.len().saturating_sub(limits.tail_bytes);
            after.tail = bytes.into_iter().skip(skip).collect();
            after.bytes_read = after.bytes_read.saturating_add(before.bytes_read);
        };
        append(old.stdout, &mut new.stdout);
        append(old.stderr, &mut new.stderr);
    }
    new
}
