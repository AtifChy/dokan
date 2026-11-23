//! Transient rows and append-only results for observed work.

use super::{
    Progress, ProgressBar, Rows, Style, failure_line, label_width, output, sanitize, success_line,
};

#[derive(Clone, Hash, PartialEq, Eq)]
pub(super) enum LiveId {
    Batch(usize),
    Named(String),
}

pub(super) struct LiveRow {
    pub(super) bar: ProgressBar,
    pub(super) label: String,
    pub(super) version: String,
    bucket_batch: bool,
}

impl Progress {
    /// Show an active row identified by a caller-owned key within the session.
    pub fn live_start(&self, id: usize, label: &str, status: &str) {
        self.live_start_key(LiveId::Batch(id), label, "", status);
    }

    /// Show an operation row using its package or bucket name as identity.
    pub fn live_start_named(&self, id: &str, label: &str, version: &str, status: &str) {
        self.live_start_key(LiveId::Named(id.to_owned()), label, version, status);
    }

    /// Insert or update a row while preserving identity metadata and ticker state.
    pub(super) fn live_start_key(&self, id: LiveId, label: &str, version: &str, status: &str) {
        if !self.enabled() {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.live_start_locked(&mut rows, id, label, version, status);
    }

    /// Insert or update one live row while its owner already holds the row lock.
    pub(super) fn live_start_locked(
        &self,
        rows: &mut Rows,
        id: LiveId,
        label: &str,
        version: &str,
        status: &str,
    ) {
        if !rows.live.contains_key(&id) && rows.live.is_empty() {
            self.preserve_finished(rows);
        }
        let label = sanitize(label);
        let bucket_batch = matches!(id, LiveId::Batch(_));
        if bucket_batch {
            rows.bucket_max_label = rows
                .bucket_max_label
                .max(console::measure_text_width(&label));
        }
        let max_label = if bucket_batch {
            rows.bucket_max_label
        } else {
            rows.max_label = rows.max_label.max(label_width(&label, version));
            rows.max_label
        };
        let row = rows.live.entry(id).or_insert_with(|| LiveRow {
            bar: self.new_bar(),
            label,
            version: sanitize(version),
            bucket_batch,
        });
        self.draw_live(row, max_label, status, None);
    }

    /// Update one active row without inferring a total from its status text.
    pub fn live_update(&self, id: usize, status: &str, counts: Option<(u64, u64)>) {
        self.live_update_key(&LiveId::Batch(id), status, counts);
    }

    /// Update a named operation row.
    pub fn live_update_named(&self, id: &str, status: &str, counts: Option<(u64, u64)>) {
        self.live_update_key(&LiveId::Named(id.to_owned()), status, counts);
    }

    /// Mark every active bucket-batch row while cancellation is being handled.
    pub fn live_mark_batches_cancelling(&self) {
        if !self.enabled() {
            return;
        }
        let rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for (id, row) in &rows.live {
            if matches!(id, LiveId::Batch(_)) {
                self.draw_live(row, rows.bucket_max_label, "cancelling", None);
            }
        }
    }

    /// Update a row identified by the shared transient-row key.
    pub(super) fn live_update_key(&self, id: &LiveId, status: &str, counts: Option<(u64, u64)>) {
        if !self.enabled() {
            return;
        }
        let rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.live_update_locked(&rows, id, status, counts);
    }

    /// Update one row while its owner already holds the row lock.
    pub(super) fn live_update_locked(
        &self,
        rows: &Rows,
        id: &LiveId,
        status: &str,
        counts: Option<(u64, u64)>,
    ) {
        if let Some(row) = rows.live.get(id) {
            let max_label = if row.bucket_batch {
                rows.bucket_max_label
            } else {
                rows.max_label
            };
            self.draw_live(row, max_label, status, counts);
        }
    }

    /// Remove a transient row that does not need a permanent result.
    pub fn live_remove(&self, id: usize) {
        self.live_remove_key(&LiveId::Batch(id));
    }

    /// Remove a named operation row without adding a permanent result.
    pub fn live_remove_named(&self, id: &str) {
        self.live_remove_key(&LiveId::Named(id.to_owned()));
    }

    /// Remove one transient row by its shared key.
    pub(super) fn live_remove_key(&self, id: &LiveId) {
        if !self.enabled() {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(row) = rows.live.remove(id) {
            self.remove_live_bar(&row.bar);
        }
    }

    /// Append a result and its optional failure detail together, even for work
    /// that never started. Other live rows stay attached.
    pub fn live_finish(&self, id: usize, label: &str, result: Result<(), Option<&str>>) {
        self.live_finish_key(LiveId::Batch(id), label, result);
    }

    /// Complete a named operation and append its result to scrollback.
    pub fn live_finish_named(&self, id: &str, label: &str, result: Result<(), Option<&str>>) {
        self.live_finish_key(LiveId::Named(id.to_owned()), label, result);
    }

    /// Commit a cancelled row only when the operation actually started.
    pub fn live_cancelled(&self, id: usize) {
        self.live_cancelled_key(&LiveId::Batch(id));
    }

    /// Remove an active row and leave a distinct cancellation record in history.
    fn live_cancelled_key(&self, id: &LiveId) {
        if !self.enabled() {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(row) = rows.live.remove(id) else {
            return;
        };
        self.remove_live_bar(&row.bar);
        let layout = self.layout(rows.bucket_max_label);
        let line = format!(
            "  {} {}",
            self.inner.palette.dim("−"),
            layout.bucket_result_line(
                self.inner.palette,
                &row.label,
                rows.bucket_max_label,
                &self.inner.palette.dim("cancelled"),
            )
        );
        drop(rows);
        self.message(&line);
    }

    /// Complete one row and append its result record.
    fn live_finish_key(&self, id: LiveId, label: &str, result: Result<(), Option<&str>>) {
        if !self.enabled() {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let bucket_batch = matches!(id, LiveId::Batch(_));
        let row = rows.live.remove(&id);
        let line = self.result_line(&mut rows, row, label, result, bucket_batch);
        drop(rows);
        self.message(&line);
    }

    /// Format one result with its row metadata while other live rows stay attached.
    fn result_line(
        &self,
        rows: &mut Rows,
        row: Option<LiveRow>,
        label: &str,
        result: Result<(), Option<&str>>,
        bucket_batch: bool,
    ) -> String {
        let elapsed = row.as_ref().map(|row| row.bar.elapsed());
        let (label, version) = match row {
            Some(row) => {
                self.remove_live_bar(&row.bar);
                (row.label, row.version)
            }
            None => (sanitize(label), String::new()),
        };
        let palette = self.inner.palette;
        let max_label = if bucket_batch {
            rows.bucket_max_label
                .max(console::measure_text_width(&label))
        } else {
            rows.max_label
        };
        let layout = self.layout(max_label);
        let mut line = if bucket_batch {
            let detail = match result {
                Ok(()) => palette.dim(
                    &elapsed
                        .map(|elapsed| format!("{:.1}s", elapsed.as_secs_f64()))
                        .unwrap_or_default(),
                ),
                Err(_) => String::new(),
            };
            let marker = match result {
                Ok(()) => palette.wrap(Style::new().green(), "✔"),
                Err(_) => palette.wrap(Style::new().red(), "✘"),
            };
            format!(
                "  {marker} {}",
                layout.bucket_result_line(palette, &label, max_label, &detail)
            )
        } else {
            match result {
                Ok(()) => success_line(palette, layout, &label, &version, None, elapsed),
                Err(_) => failure_line(palette, layout, &label, &version, None),
            }
        };
        if let Err(Some(detail)) = result
            && !detail.is_empty()
        {
            line.push('\n');
            line.push_str(&output::render_detail(
                detail,
                output::BlockStyle {
                    colors: palette.colors,
                    prefix: output::PrefixStyle::Failure,
                    dim_text: false,
                },
                self.block_columns(rows.max_label),
            ));
        }
        line
    }

    /// Draw the latest status for this row using the shared terminal layout.
    fn draw_live(&self, row: &LiveRow, max_label: usize, status: &str, counts: Option<(u64, u64)>) {
        let palette = self.inner.palette;
        let detail = palette.wrap(Style::new().dim(), &sanitize(status));
        let layout = self.layout(max_label);
        let line = if row.bucket_batch {
            layout.bucket_live_line(
                palette,
                &row.label,
                max_label,
                counts,
                &detail,
                status != "connecting",
            )
        } else {
            layout.line(palette, &row.label, "", counts, &detail, None)
        };
        row.bar.set_message(line);
    }

    /// Stop all redraws for a row before releasing its handle.
    pub(super) fn remove_live_bar(&self, bar: &ProgressBar) {
        bar.disable_steady_tick();
        bar.finish_and_clear();
        self.inner.multi.remove(bar);
    }
}
