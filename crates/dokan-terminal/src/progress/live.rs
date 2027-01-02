//! Transient rows and append-only results for observed work.

use super::{
    Progress, ProgressBar, Rows, Style, TICK_INTERVAL, batch_failure_line, batch_success_line,
    label_width,
    layout::{InstallColumns, InstallRow},
    output, row_columns, sanitize,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PackageAction {
    Installed,
    Updated,
    Reinstalled,
    Removed,
}

impl PackageAction {
    /// Label used in the action column once a package operation succeeds.
    pub(super) fn past_tense(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::Updated => "updated",
            Self::Reinstalled => "reinstalled",
            Self::Removed => "removed",
        }
    }

    /// Label used in the action column while a package operation is active.
    pub(super) fn in_progress(self) -> &'static str {
        match self {
            Self::Installed => "installing",
            Self::Updated => "updating",
            Self::Reinstalled => "reinstalling",
            Self::Removed => "removing",
        }
    }
}

#[derive(Clone, Hash, PartialEq, Eq)]
pub(super) enum LiveId {
    Batch(usize),
    Named(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LiveFormat {
    Standard,
    BucketBatch,
    PackageBatch,
}

pub(super) struct LiveRow {
    pub(super) bar: ProgressBar,
    pub(super) label: String,
    pub(super) version: String,
    pub(super) completion_detail: Option<String>,
    pub(super) action: Option<PackageAction>,
    format: LiveFormat,
    timed: bool,
    pub(super) settled: Option<String>,
}

/// Report whether any earlier bucket batch index is still queued or actively running.
fn has_earlier_unsettled(rows: &Rows, id: usize) -> bool {
    rows.batch_pending.iter().any(|&other| other < id)
        || rows.live.iter().any(|(key, row)| {
            matches!(key, LiveId::Batch(other) if *other < id) && row.settled.is_none()
        })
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
        let format = if matches!(id, LiveId::Batch(_)) {
            LiveFormat::BucketBatch
        } else {
            LiveFormat::Standard
        };
        self.live_start_locked(&mut rows, id, label, version, status, format);
    }

    /// Insert or update one live row while its owner already holds the row lock.
    pub(super) fn live_start_locked(
        &self,
        rows: &mut Rows,
        id: LiveId,
        label: &str,
        version: &str,
        status: &str,
        format: LiveFormat,
    ) {
        if !rows.live.contains_key(&id) && rows.live.is_empty() {
            self.preserve_finished(rows);
        }
        self.settle_phase_locked(rows);
        self.preserve_finished(rows);
        let label = sanitize(label);
        let max_label = match format {
            LiveFormat::BucketBatch => {
                rows.bucket_max_label = rows
                    .bucket_max_label
                    .max(console::measure_text_width(&label));
                rows.bucket_max_label
            }
            LiveFormat::PackageBatch => {
                rows.max_label = rows.max_label.max(label_width(&label, version));
                rows.name_max = rows.name_max.max(console::measure_text_width(&label));
                if !version.is_empty() {
                    rows.version_max = rows
                        .version_max
                        .max(console::measure_text_width(&sanitize(version)));
                }
                rows.max_label
            }
            LiveFormat::Standard => {
                rows.max_label = rows.max_label.max(label_width(&label, version));
                rows.max_label
            }
        };
        let install_cols = self
            .layout(rows.name_max)
            .install_columns(rows.name_max, rows.version_max);
        if !rows.live.contains_key(&id) {
            let bar = match id {
                LiveId::Batch(batch_id) => self.new_batch_bar(rows, batch_id),
                LiveId::Named(_) => self.new_bar(),
            };
            rows.live.insert(
                id.clone(),
                LiveRow {
                    bar,
                    label,
                    version: sanitize(version),
                    completion_detail: None,
                    action: None,
                    format,
                    timed: false,
                    settled: None,
                },
            );
        }
        if let Some(row) = rows.live.get_mut(&id)
            && row.settled.is_none()
        {
            self.draw_live(row, max_label, install_cols, status, None);
        }
    }

    /// Insert a batch bar before the smallest higher batch index already attached.
    fn insert_batch_bar(&self, rows: &Rows, id: usize) -> ProgressBar {
        let next = rows
            .live
            .iter()
            .filter_map(|(key, row)| match key {
                LiveId::Batch(other) if *other > id => Some((*other, &row.bar)),
                _ => None,
            })
            .min_by_key(|(other, _)| *other)
            .map(|(_, bar)| bar);
        match next {
            Some(before) => self
                .inner
                .multi
                .insert_before(before, ProgressBar::new_spinner()),
            None => self.inner.multi.add(ProgressBar::new_spinner()),
        }
    }

    /// Create an active ticking bar positioned in ascending bucket batch order.
    fn new_batch_bar(&self, rows: &Rows, id: usize) -> ProgressBar {
        let bar = self.insert_batch_bar(rows, id);
        bar.set_style(self.inner.active_style.clone());
        bar.enable_steady_tick(TICK_INTERVAL);
        bar
    }

    /// Create a frozen settled bar positioned in ascending bucket batch order.
    fn new_settled_batch_bar(&self, rows: &Rows, id: usize, line: &str) -> ProgressBar {
        let bar = self.insert_batch_bar(rows, id);
        bar.set_style(self.inner.committed_style.clone());
        bar.set_message(line.to_owned());
        bar.force_draw();
        bar
    }

    /// Drain contiguous settled batch rows that are no longer blocked by earlier indices.
    fn drain_ready_settled_batches(&self, rows: &mut Rows) -> Vec<String> {
        let mut ids: Vec<usize> = rows
            .live
            .iter()
            .filter_map(|(key, row)| match key {
                LiveId::Batch(id) if row.settled.is_some() => Some(*id),
                _ => None,
            })
            .collect();
        ids.sort_unstable();
        let mut lines = Vec::new();
        for id in ids {
            if has_earlier_unsettled(rows, id) {
                break;
            }
            if let Some(mut row) = rows.live.remove(&LiveId::Batch(id)) {
                self.remove_live_bar(&row.bar);
                if let Some(line) = row.settled.take() {
                    lines.push(line);
                }
            }
        }
        lines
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
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let bucket_max_label = rows.bucket_max_label;
        let install_cols = self
            .layout(rows.name_max)
            .install_columns(rows.name_max, rows.version_max);
        for (id, row) in &mut rows.live {
            if matches!(id, LiveId::Batch(_)) && row.settled.is_none() {
                self.draw_live(row, bucket_max_label, install_cols, "cancelling", None);
            }
        }
    }

    /// Update a row identified by the shared transient-row key.
    pub(super) fn live_update_key(&self, id: &LiveId, status: &str, counts: Option<(u64, u64)>) {
        if !self.enabled() {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.live_update_locked(&mut rows, id, status, counts);
    }

    /// Update one row while its owner already holds the row lock.
    pub(super) fn live_update_locked(
        &self,
        rows: &mut Rows,
        id: &LiveId,
        status: &str,
        counts: Option<(u64, u64)>,
    ) {
        let name_max = rows.name_max;
        let version_max = rows.version_max;
        let bucket_max_label = rows.bucket_max_label;
        let standard_max_label = rows.max_label;
        let install_cols = self.layout(name_max).install_columns(name_max, version_max);
        if let Some(row) = rows.live.get_mut(id)
            && row.settled.is_none()
        {
            let max_label = match row.format {
                LiveFormat::BucketBatch => bucket_max_label,
                LiveFormat::PackageBatch | LiveFormat::Standard => standard_max_label,
            };
            self.draw_live(row, max_label, install_cols, status, counts);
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
        if let LiveId::Batch(batch_id) = id {
            rows.batch_pending.remove(batch_id);
        }
        if let Some(row) = rows.live.remove(id) {
            self.remove_live_bar(&row.bar);
        }
        let to_flush = if matches!(id, LiveId::Batch(_)) {
            self.drain_ready_settled_batches(&mut rows)
        } else {
            Vec::new()
        };
        drop(rows);
        for line in to_flush {
            self.message(&line);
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
        if let LiveId::Batch(batch_id) = id {
            rows.batch_pending.remove(batch_id);
        }
        if !rows.live.contains_key(id) {
            let to_flush = if matches!(id, LiveId::Batch(_)) {
                self.drain_ready_settled_batches(&mut rows)
            } else {
                Vec::new()
            };
            if !to_flush.is_empty() {
                rows.detail_under_heading = false;
            }
            drop(rows);
            for line in to_flush {
                self.message(&line);
            }
            return;
        }
        let label = rows.live[id].label.clone();
        let layout = self.layout(rows.bucket_max_label);
        let cols = layout.install_columns(rows.bucket_max_label, 0);
        let palette = self.inner.palette;
        let body = if cols.show_action {
            layout.install_line(
                palette,
                cols,
                InstallRow {
                    name: &label,
                    version: "",
                    status: "cancelled",
                    status_red: false,
                    elapsed: None,
                },
            )
        } else {
            layout.committed_line(&palette.bold(&label), &palette.dim("cancelled"))
        };
        let line = format!("  {} {body}", palette.dim("−"));
        if let LiveId::Batch(batch_id) = *id
            && has_earlier_unsettled(&rows, batch_id)
        {
            if let Some(row) = rows.live.get_mut(id) {
                self.settle_existing_row(row, line);
            }
            return;
        }
        if let Some(row) = rows.live.remove(id) {
            self.remove_live_bar(&row.bar);
        }
        let mut to_flush = vec![line];
        if matches!(id, LiveId::Batch(_)) {
            to_flush.extend(self.drain_ready_settled_batches(&mut rows));
        }
        rows.detail_under_heading = false;
        drop(rows);
        for line in to_flush {
            self.message(&line);
        }
    }

    /// Freeze an existing batch row in place until earlier batch entries settle.
    fn settle_existing_row(&self, row: &mut LiveRow, line: String) {
        row.bar.disable_steady_tick();
        row.bar.set_style(self.inner.committed_style.clone());
        row.bar.set_message(line.clone());
        row.bar.force_draw();
        row.timed = false;
        row.settled = Some(line);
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
        let format = match id {
            LiveId::Batch(_) => LiveFormat::BucketBatch,
            LiveId::Named(_) => rows
                .live
                .get(&id)
                .map(|row| row.format)
                .unwrap_or(LiveFormat::Standard),
        };
        if let LiveId::Batch(batch_id) = id {
            rows.batch_pending.remove(&batch_id);
            let line = self.format_result_line(&rows, rows.live.get(&id), label, result, format);
            if has_earlier_unsettled(&rows, batch_id) {
                if let Some(row) = rows.live.get_mut(&id) {
                    self.settle_existing_row(row, line);
                } else {
                    let bar = self.new_settled_batch_bar(&rows, batch_id, &line);
                    rows.live.insert(
                        id,
                        LiveRow {
                            bar,
                            label: sanitize(label),
                            version: String::new(),
                            completion_detail: None,
                            action: None,
                            format,
                            timed: false,
                            settled: Some(line),
                        },
                    );
                }
                return;
            }
            if let Some(row) = rows.live.remove(&id) {
                self.remove_live_bar(&row.bar);
            }
            let mut to_flush = vec![line];
            to_flush.extend(self.drain_ready_settled_batches(&mut rows));
            rows.detail_under_heading = false;
            drop(rows);
            for line in to_flush {
                self.message(&line);
            }
            return;
        }
        let row = rows.live.remove(&id);
        let line = self.format_result_line(&rows, row.as_ref(), label, result, format);
        if let Some(row) = row {
            self.remove_live_bar(&row.bar);
        }
        rows.detail_under_heading = false;
        drop(rows);
        self.message(&line);
    }

    /// Format one result from its row metadata without detaching its live handle.
    fn format_result_line(
        &self,
        rows: &Rows,
        row: Option<&LiveRow>,
        label: &str,
        result: Result<(), Option<&str>>,
        format: LiveFormat,
    ) -> String {
        let elapsed = row.map(|row| row.bar.elapsed());
        let (label, version, completion_detail) = match row {
            Some(row) => (
                row.label.as_str(),
                row.version.as_str(),
                row.completion_detail.as_deref(),
            ),
            None => (label, "", None),
        };
        let label = sanitize(label);
        let palette = self.inner.palette;
        let max_label = match format {
            LiveFormat::BucketBatch => rows
                .bucket_max_label
                .max(console::measure_text_width(&label)),
            LiveFormat::PackageBatch | LiveFormat::Standard => rows.max_label,
        };
        let layout = self.layout(max_label);
        let cols = match format {
            LiveFormat::BucketBatch => layout.install_columns(max_label, 0),
            LiveFormat::PackageBatch | LiveFormat::Standard => {
                row_columns(layout, rows.name_max, rows.version_max, &label, version)
            }
        };
        let mut line = match result {
            Ok(()) => batch_success_line(
                palette,
                layout,
                cols,
                &label,
                version,
                completion_detail,
                elapsed,
            ),
            Err(_) => batch_failure_line(palette, layout, cols, &label, version, None),
        };
        if let Err(Some(detail)) = result
            && !detail.is_empty()
        {
            let style = output::BlockStyle {
                colors: palette.colors,
                prefix: output::PrefixStyle::Failure,
                dim_text: false,
                margin: super::columns::ROW_MARGIN,
            };
            line.push('\n');
            line.push_str(&output::render_detail(detail, style));
        }
        line
    }

    /// Draw the latest status for this row using the shared terminal layout.
    fn draw_live(
        &self,
        row: &mut LiveRow,
        max_label: usize,
        install_cols: InstallColumns,
        status: &str,
        counts: Option<(u64, u64)>,
    ) {
        let palette = self.inner.palette;
        let layout = self.layout(max_label);
        if row.format == LiveFormat::PackageBatch {
            let (line, timed) = layout.install_live_line(
                palette,
                install_cols,
                InstallRow {
                    name: &row.label,
                    version: &row.version,
                    status: &sanitize(status),
                    status_red: false,
                    elapsed: None,
                },
            );
            self.set_live_bar(&row.bar, &mut row.timed, line, timed);
        } else {
            let detail = palette.wrap(Style::new().dim(), &sanitize(status));
            let line = if matches!(row.format, LiveFormat::BucketBatch | LiveFormat::Standard) {
                layout.bucket_live_line(palette, &row.label, max_label, counts, &detail)
            } else {
                layout.batch_line(
                    palette,
                    &row.label,
                    &row.version,
                    max_label,
                    counts,
                    &detail,
                )
            };
            let (line, timed) = layout.reserve_live_timer(line);
            self.set_live_bar(&row.bar, &mut row.timed, line, timed);
        }
    }

    /// Stop all redraws for a row before releasing its handle.
    pub(super) fn remove_live_bar(&self, bar: &ProgressBar) {
        bar.disable_steady_tick();
        bar.finish_and_clear();
        self.inner.multi.remove(bar);
    }
}
