//! Bounded blocking Git workers share one lease and publish registry entries serially.

use std::{
    collections::HashSet,
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Instant,
};

use super::{
    BucketError, BucketEvent, BucketObserver, BucketRecord, BucketSource, BucketStore, MAX_BUCKETS,
    checked_name, find, git, storage, transaction,
};
use crate::CancellationToken;

/// Limits concurrent Git work independently of per-bucket transfer and tree budgets.
#[derive(Debug, Clone, Copy)]
pub struct BucketUpdateOptions {
    pub max_parallel_buckets: NonZeroUsize,
}

impl Default for BucketUpdateOptions {
    /// Four workers is a bounded initial policy, not a measured optimum.
    fn default() -> Self {
        Self {
            max_parallel_buckets: NonZeroUsize::new(4).unwrap_or(NonZeroUsize::MIN),
        }
    }
}

/// One result per requested canonical name, returned in request order.
#[derive(Debug)]
pub struct BucketUpdateResult {
    pub name: String,
    pub result: Result<BucketRecord, BucketError>,
}

/// Live events identify the input index even when workers complete out of order.
#[derive(Debug)]
pub enum BucketBatchEvent<'a> {
    Started {
        index: usize,
        name: &'a str,
    },
    Progress {
        index: usize,
        name: &'a str,
        event: BucketEvent,
    },
    /// The checkout and registry publication have settled, including failed or unstarted work.
    Completed {
        index: usize,
        name: &'a str,
        result: &'a Result<BucketRecord, BucketError>,
    },
}

/// Callbacks may overlap across buckets. Return promptly without blocking or panicking.
pub type BucketBatchObserver = Arc<dyn Fn(BucketBatchEvent<'_>) + Send + Sync>;

impl BucketStore {
    /// Refresh explicit unique targets with one writer lease and ordered independent results.
    /// Setup errors precede dispatch. Cancellation stops new work and joins active workers.
    /// Git and registry work is blocking. Cache maintenance remains an explicit caller operation.
    pub fn update_many_observed(
        &self,
        names: &[String],
        options: BucketUpdateOptions,
        cancel: &CancellationToken,
        notify: Option<BucketBatchObserver>,
    ) -> Result<Vec<BucketUpdateResult>, BucketError> {
        if names.len() > MAX_BUCKETS {
            return Err(BucketError::Limit);
        }
        let names = names
            .iter()
            .map(|name| checked_name(name))
            .collect::<Result<Vec<_>, _>>()?;
        let mut seen = HashSet::new();
        for name in &names {
            if !seen.insert(name) {
                return Err(BucketError::DuplicateUpdate { name: name.clone() });
            }
        }
        if names.is_empty() {
            return Ok(Vec::new());
        }
        // An already cancelled batch has no storage side effects and still reports every target.
        if cancel.is_cancelled() {
            return Ok(names
                .into_iter()
                .enumerate()
                .map(|(index, name)| {
                    complete(index, name, Err(BucketError::Cancelled), notify.as_ref())
                })
                .collect());
        }
        let lease = storage::writer(&self.root)?;
        let mut registry = storage::read(&lease.root)?;
        let records: Vec<_> = names
            .iter()
            .map(|name| {
                find(&registry, name)
                    .ok()
                    .map(|index| registry.buckets[index].clone())
            })
            .collect();
        let mut results: Vec<_> = (0..names.len()).map(|_| None).collect();
        let worker_count = options.max_parallel_buckets.get().min(names.len());
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let parent = tracing::Span::current();

        thread::scope(|scope| -> Result<(), BucketError> {
            let (finished_tx, finished_rx) = mpsc::sync_channel(worker_count);
            let mut senders = Vec::new();
            let mut handles = Vec::new();
            // Workers receive nothing until all threads have started successfully.
            for worker in 0..worker_count {
                let (tx, rx) = mpsc::channel::<usize>();
                let finished = finished_tx.clone();
                let names = &names;
                let records = &records;
                let root = &lease.root;
                let notify = notify.as_ref();
                let dispatch = dispatch.clone();
                let parent = parent.clone();
                let handle = thread::Builder::new()
                    .name("dokan-bucket".into())
                    .spawn_scoped(scope, move || {
                        tracing::dispatcher::with_default(&dispatch, || {
                            let _entered = parent.enter();
                            while let Ok(index) = rx.recv() {
                                let name = &names[index];
                                let result = catch_unwind(AssertUnwindSafe(|| {
                                    let _span =
                                        tracing::info_span!("bucket_update", bucket = %name)
                                            .entered();
                                    super::check_cancelled(cancel)?;
                                    if let Some(notify) = notify {
                                        notify(BucketBatchEvent::Started { index, name });
                                    }
                                    let observer = notify.map(|notify| {
                                        let notify = Arc::clone(notify);
                                        let name = name.clone();
                                        let connecting = AtomicBool::new(false);
                                        Arc::new(move |event| {
                                            // A probe followed by fetch still starts one logical connection phase.
                                            if matches!(event, BucketEvent::Connecting)
                                                && connecting.swap(true, Ordering::Relaxed)
                                            {
                                                return;
                                            }
                                            notify(BucketBatchEvent::Progress {
                                                index,
                                                name: &name,
                                                event,
                                            })
                                        }) as BucketObserver
                                    });
                                    refresh(
                                        name,
                                        records[index].as_ref(),
                                        root,
                                        self.limits,
                                        cancel,
                                        observer,
                                    )
                                }))
                                .unwrap_or_else(|_| {
                                    Err(BucketError::WorkerPanicked { name: name.clone() })
                                });
                                if finished.send((worker, index, result)).is_err() {
                                    break;
                                }
                            }
                        });
                    });
                match handle {
                    Ok(handle) => {
                        handles.push(handle);
                        senders.push(tx);
                    }
                    Err(source) => {
                        drop(senders);
                        for handle in handles {
                            let _ = handle.join();
                        }
                        return Err(BucketError::WorkerStart { source });
                    }
                }
            }
            drop(finished_tx);
            let mut next = 0;
            let mut active = 0;
            for sender in &senders {
                if !cancel.is_cancelled() && next < names.len() {
                    if sender.send(next).is_ok() {
                        active += 1;
                    }
                    next += 1;
                }
            }
            while active > 0 {
                let Ok((worker, index, result)) = finished_rx.recv() else {
                    break;
                };
                active -= 1;
                let result = result.and_then(|prepared| {
                    publish(&lease, &mut registry, prepared, self.limits, cancel)
                });
                results[index] = Some(complete(
                    index,
                    names[index].clone(),
                    result,
                    notify.as_ref(),
                ));
                if !cancel.is_cancelled() && next < names.len() {
                    if senders[worker].send(next).is_ok() {
                        active += 1;
                    }
                    next += 1;
                }
            }
            drop(senders);
            for handle in handles {
                let _ = handle.join();
            }
            Ok(())
        })?;

        Ok(results
            .into_iter()
            .zip(names)
            .enumerate()
            .map(|(index, (result, name))| {
                result.unwrap_or_else(|| {
                    let error = if cancel.is_cancelled() {
                        BucketError::Cancelled
                    } else {
                        BucketError::WorkerPanicked { name: name.clone() }
                    };
                    complete(index, name, Err(error), notify.as_ref())
                })
            })
            .collect())
    }
}

/// Each worker owns its Git handles and returns metadata without touching the shared registry.
struct Refreshed {
    record: BucketRecord,
    preparation: Preparation,
}

enum Preparation {
    Unchanged(git::RemoteCheck),
    Staged {
        candidate: tempfile::TempDir,
        expected: String,
    },
}

/// Skip private preparation for verified remote hits, staging all other refreshes.
fn refresh(
    name: &str,
    record: Option<&BucketRecord>,
    root: &std::path::Path,
    limits: super::BucketLimits,
    cancel: &CancellationToken,
    notify: Option<BucketObserver>,
) -> Result<Refreshed, BucketError> {
    tracing::info!("Updating bucket");
    transaction::available(root, name)?;
    let record = record.ok_or_else(|| crate::Error::UnknownBucket {
        name: name.to_owned(),
    })?;
    if matches!(record.source, BucketSource::Local { .. }) {
        return Err(BucketError::LocalUpdate {
            name: name.to_owned(),
        });
    }
    transaction::inspect(root, name, limits, cancel)?;
    let checkout = root.join(crate::layout::BUCKETS_DIR).join(name);
    if let Some(checked) = git::check_remote(name, &checkout, record, cancel, notify.as_ref())? {
        return Ok(Refreshed {
            record: record.clone(),
            preparation: Preparation::Unchanged(checked),
        });
    }
    let (candidate, expected) = transaction::prepare(root, name, limits, cancel)?;
    let checkout = candidate.path().join(super::CHECKOUT_DIR);
    let started = Instant::now();
    let result = git::update(name, &checkout, limits, cancel, notify.as_ref());
    tracing::debug!(
        bucket = name,
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        success = result.is_ok(),
        "Bucket fetch and checkout finished"
    );
    result?;
    let (revision, updated_at) = git::head_metadata(name, &checkout)?;
    Ok(Refreshed {
        record: BucketRecord {
            revision: Some(revision),
            updated_at: Some(updated_at),
            ..record.clone()
        },
        preparation: Preparation::Staged {
            candidate,
            expected,
        },
    })
}

/// Failed saves restore the in-memory entry so a later success cannot publish a failed result.
fn publish(
    lease: &storage::Writer,
    registry: &mut storage::Registry,
    prepared: Refreshed,
    limits: super::BucketLimits,
    cancel: &CancellationToken,
) -> Result<BucketRecord, BucketError> {
    let Refreshed {
        record,
        preparation,
    } = prepared;
    let _span = tracing::debug_span!("bucket_publish", bucket = %record.name).entered();
    let index = find(registry, &record.name)?;
    let previous = registry.buckets[index].clone();
    match preparation {
        Preparation::Unchanged(checked) => {
            super::check_cancelled(cancel)?;
            transaction::inspect(&lease.root, &record.name, limits, cancel)?;
            git::confirm_remote(
                &record.name,
                &lease
                    .root
                    .join(crate::layout::BUCKETS_DIR)
                    .join(&record.name),
                &checked,
            )?;
            super::check_cancelled(cancel)?;
        }
        Preparation::Staged {
            candidate,
            expected,
        } => {
            if previous != record {
                transaction::publish(
                    lease,
                    registry,
                    Some(previous),
                    Some(record.clone()),
                    Some(candidate),
                    limits,
                    Some(&expected),
                )?;
            } else {
                transaction::revalidate(&lease.root, &record.name, &expected, limits)?;
            }
        }
    }
    tracing::info!(bucket = %record.name, "Bucket updated");
    Ok(record)
}

/// Publication events borrow results before ownership moves into the ordered report.
fn complete(
    index: usize,
    name: String,
    result: Result<BucketRecord, BucketError>,
    notify: Option<&BucketBatchObserver>,
) -> BucketUpdateResult {
    if let Some(notify) = notify {
        notify(BucketBatchEvent::Completed {
            index,
            name: &name,
            result: &result,
        });
    }
    BucketUpdateResult { name, result }
}
