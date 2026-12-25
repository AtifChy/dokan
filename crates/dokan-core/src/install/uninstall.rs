//! Sequential dependency-aware removal under one operation lease.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use super::{InstallError, InstallOptions, InstallStore};
use crate::{CancellationToken, InstallPackageEvent, InstallPackageObserver, ProcessOutput};

#[derive(Debug)]
pub struct UninstallPackageResult {
    pub name: String,
    pub result: Result<Option<ProcessOutput>, InstallError>,
    /// The result completed an earlier journaled removal during this request.
    pub recovered: bool,
}
#[derive(Debug, Default)]
pub struct UninstallBatchReport {
    /// Outcomes retain request order while progress follows dependency-aware execution.
    pub results: Vec<UninstallPackageResult>,
}

/// Deliver the same completed-operation notifications used by single-package removal.
fn completed(
    observer: Option<&InstallPackageObserver>,
    name: &str,
    result: &Result<Option<ProcessOutput>, InstallError>,
) {
    if let Some(observer) = observer {
        observer(InstallPackageEvent::RemovalReport { name, result });
        match result {
            Ok(_) => observer(InstallPackageEvent::Removed { name }),
            Err(error) => observer(InstallPackageEvent::Failed {
                name,
                reason: error.progress_reason(),
            }),
        }
    }
}

/// Bound and own one blocking batch without moving script or state work into async workers.
pub(super) async fn run(
    mut options: InstallOptions,
    observer: Option<InstallPackageObserver>,
    root: &InstallStore,
    packages: &[String],
    purge: bool,
    cancel: &CancellationToken,
) -> Result<UninstallBatchReport, InstallError> {
    if packages.len() > 1024 {
        return Err(InstallError::Options {
            reason: "uninstall batch exceeds 1024 packages",
        });
    }
    if packages.is_empty() {
        return Ok(UninstallBatchReport::default());
    }
    let root = root.clone();
    let packages = packages.to_vec();
    let cancel = cancel.clone();
    let span = tracing::info_span!("package_uninstall_batch");
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    tokio::task::spawn_blocking(move || {
        let _subscriber = tracing::dispatcher::set_default(&dispatch);
        let _span = span.enter();
        let mut results: Vec<_> = packages
            .iter()
            .map(|name| UninstallPackageResult {
                name: name.clone(),
                result: Err(InstallError::Cancelled),
                recovered: false,
            })
            .collect();
        let mut selected = BTreeMap::new();
        let mut canonical = BTreeMap::new();
        let mut remaining = BTreeSet::new();
        for (index, name) in packages.iter().enumerate() {
            let normalized = super::state::name(name)
                .map_err(InstallError::from)
                .and_then(|normalized| {
                    if selected.contains_key(&normalized) {
                        Err(InstallError::DuplicateUninstall { name: normalized })
                    } else {
                        Ok(normalized)
                    }
                });
            match normalized {
                Ok(name) => {
                    selected.insert(name.clone(), index);
                    canonical.insert(index, name);
                    remaining.insert(index);
                }
                Err(error) => {
                    let duplicate = matches!(error, InstallError::DuplicateUninstall { .. });
                    if !duplicate && let Some(observer) = &observer {
                        observer(InstallPackageEvent::Removing { name });
                    }
                    results[index].result = Err(error);
                    if !duplicate {
                        completed(observer.as_ref(), name, &results[index].result);
                    }
                }
            }
        }
        if remaining.is_empty() {
            return Ok(UninstallBatchReport { results });
        }
        let (mut batch, mut unavailable) = if cancel.is_cancelled() {
            (None, None)
        } else {
            match root.begin_uninstall_batch() {
                Ok(batch) => (Some(batch), None),
                Err(error) => (None, Some(Arc::new(error))),
            }
        };
        while !remaining.is_empty() {
            let ready = remaining.iter().copied().find(|index| {
                if unavailable.is_some() || cancel.is_cancelled() {
                    return true;
                }
                batch
                    .as_ref()
                    .and_then(|batch| batch.dependents.get(&canonical[index]))
                    .is_none_or(|dependents| {
                        !dependents.iter().any(|dependent| {
                            selected
                                .get(dependent)
                                .is_some_and(|index| remaining.contains(index))
                        })
                    })
            });
            let Some(index) = ready else {
                for index in remaining {
                    let name = &packages[index];
                    if let Some(observer) = &observer {
                        observer(InstallPackageEvent::Removing { name });
                    }
                    results[index].result = Err(InstallError::InputState(
                        "cycle in selected uninstall dependencies",
                    ));
                    completed(observer.as_ref(), name, &results[index].result);
                }
                break;
            };
            remaining.remove(&index);
            let name = &packages[index];
            let _package_span = tracing::info_span!("package_uninstall", package = %name).entered();
            if let Some(observer) = &observer {
                observer(InstallPackageEvent::Removing { name });
            }
            let mut hooks = false;
            let recovered = !cancel.is_cancelled()
                && unavailable.is_none()
                && batch
                    .as_mut()
                    .is_some_and(|batch| batch.take_recovered_removal(&canonical[&index]));
            let result = if cancel.is_cancelled() {
                Err(InstallError::Cancelled)
            } else if let Some(error) = &unavailable {
                Err(InstallError::UninstallInventory(error.clone()))
            } else if batch
                .as_ref()
                .is_some_and(|batch| batch.is_pending_update(&canonical[&index]))
            {
                Err(InstallError::State(super::StateError::RecoveryPending {
                    name: canonical[&index].clone(),
                }))
            } else if recovered {
                Ok(None)
            } else if let Some(batch) = &batch {
                tokio::runtime::Handle::current().block_on(super::lifecycle::uninstall_in_batch(
                    &root,
                    name,
                    purge,
                    &mut options,
                    &cancel,
                    observer.as_ref(),
                    Some((batch, &mut hooks)),
                ))
            } else {
                Err(InstallError::InputState("missing uninstall inventory"))
            };
            let known_admission_failure = matches!(
                &result,
                Err(InstallError::Cancelled
                    | InstallError::State(
                        super::StateError::Name { .. }
                            | super::StateError::RequiredBy { .. }
                            | super::StateError::ScopeMismatch { .. }
                            | super::StateError::Busy
                    ))
            );
            let known_admission_failure = known_admission_failure
                || (matches!(
                    &result,
                    Err(InstallError::State(super::StateError::NotInstalled { .. }))
                ) && batch
                    .as_ref()
                    .is_some_and(|batch| !batch.packages.contains_key(&canonical[&index])));
            if let Some(batch) = &mut batch {
                if hooks || (result.is_err() && !known_admission_failure && unavailable.is_none()) {
                    if let Err(error) = root.refresh_uninstall_batch(batch) {
                        unavailable = Some(Arc::new(error));
                    }
                } else if result.is_ok() {
                    batch.forget(&canonical[&index]);
                }
            }
            results[index].result = result;
            results[index].recovered = recovered;
            completed(observer.as_ref(), name, &results[index].result);
        }
        Ok(UninstallBatchReport { results })
    })
    .await?
}
