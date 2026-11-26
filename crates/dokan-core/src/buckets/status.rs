use super::{BucketError, BucketSource, BucketStore, git, storage};
use crate::CancellationToken;

/// Result of checking a managed bucket's upstream without checking out its changes.
#[derive(Debug)]
pub struct BucketStatusResult {
    pub name: String,
    /// True when the fetched upstream has commits that are not reachable from HEAD.
    pub result: Result<bool, BucketError>,
}

impl BucketStore {
    /// Fetch managed bucket refs and report whether upstream has commits beyond HEAD.
    pub fn check_remote_status(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Vec<BucketStatusResult>, BucketError> {
        if cancel.is_cancelled() {
            return Err(BucketError::Cancelled);
        }
        if !self
            .list()?
            .iter()
            .any(|record| matches!(record.source, BucketSource::Git { .. }))
        {
            return Ok(Vec::new());
        }

        let lease = storage::status_lease(&self.root)?;
        let registry = storage::read(&lease.root)?;
        let records = registry
            .buckets
            .into_iter()
            .filter(|record| matches!(record.source, BucketSource::Git { .. }))
            .collect::<Vec<_>>();
        let mut results = Vec::with_capacity(records.len());

        for record in records {
            let result = if cancel.is_cancelled() {
                Err(BucketError::Cancelled)
            } else {
                git::check_remote_status(
                    &record.name,
                    &lease.root.join(super::BUCKETS_DIR).join(&record.name),
                    self.limits,
                    cancel,
                )
            };
            let cancelled = matches!(result, Err(BucketError::Cancelled));
            results.push(BucketStatusResult {
                name: record.name,
                result,
            });
            if cancelled {
                break;
            }
        }

        Ok(results)
    }
}
