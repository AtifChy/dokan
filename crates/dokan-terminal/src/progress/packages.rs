use std::collections::{BTreeMap, VecDeque};

use dokan_core::DownloadSegments;

use super::{
    columns::{Columns, Stats},
    layout::{BatchGauge, INSTALL_TIME_WIDTH, InstallRow},
    live::PackageAction,
    rate::Rate,
    *,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FetchMode {
    #[default]
    Detailed,
    Dashboard,
}

#[derive(Default)]
pub(super) struct Dashboard {
    pub(super) mode: FetchMode,
    pub(super) started: Option<Instant>,
    pub(super) total: usize,
    pub(super) completed: usize,
    pub(super) cached: usize,
    pub(super) failed: usize,
    pub(super) completed_bytes: u64,
    pub(super) visible: Vec<String>,
    pub(super) hidden: VecDeque<String>,
    pub(super) footer: Option<ProgressBar>,
    pub(super) collapsed: bool,
}

impl Dashboard {
    /// Combine completed and live bytes. Parallel transfers finish at the slowest ETA.
    /// Queued packages and unknown sizes prevent a reliable batch percentage.
    pub(super) fn aggregate(
        &self,
        active: impl Iterator<Item = rate::Transfer>,
    ) -> (rate::Transfer, Option<Duration>) {
        let mut bytes = self.completed_bytes;
        let mut total = Some(bytes);
        let mut speed = 0.0;
        let mut longest = None;
        let mut accounted = self.completed + self.failed;
        for transfer in active {
            accounted += 1;
            bytes = bytes.saturating_add(transfer.bytes);
            total = total
                .zip(transfer.total)
                .and_then(|(sum, size)| sum.checked_add(size));
            if let Some(rate) = transfer.rate {
                speed += rate;
                if let Some(size) = transfer.total
                    && let Some(eta) = rate::eta(size.saturating_sub(transfer.bytes), rate)
                {
                    longest = longest.max(Some(eta));
                }
            }
        }
        let total = total.filter(|size| *size > 0 && accounted == self.total);
        (
            rate::Transfer {
                bytes,
                total,
                rate: (speed > 0.0).then_some(speed),
            },
            total.and(longest),
        )
    }
}

pub(super) struct ArtifactState {
    pub(super) filename: String,
    pub(super) bytes: u64,
    pub(super) total: Option<u64>,
    pub(super) done: bool,
}

pub(super) struct FetchRow {
    pub(super) bar: ProgressBar,
    pub(super) label: String,
    pub(super) version: String,
    /// usize::MAX commits on any Complete when batch sizes are unknown.
    pub(super) downloads: usize,
    /// Fully cached artifact count, used for the shared committed column text.
    pub(super) cached: usize,
    pub(super) started: Option<Instant>,
    pub(super) artifacts: BTreeMap<usize, ArtifactState>,
    segments: BTreeMap<usize, DownloadSegments>,
    pub(super) bytes: u64,
    pub(super) total: Option<u64>,
    rate: Rate,
    pub(super) committed: bool,
}
impl FetchRow {
    /// A row created outside a known batch commits on its next terminal event.
    fn new(
        bar: ProgressBar,
        label: String,
        version: String,
        cached: usize,
        downloads: usize,
    ) -> Self {
        Self {
            bar,
            label,
            version,
            cached,
            downloads,
            started: None,
            artifacts: BTreeMap::new(),
            segments: BTreeMap::new(),
            bytes: 0,
            total: None,
            rate: Rate::default(),
            committed: false,
        }
    }

    /// Count a terminal transfer and report whether its whole package settled.
    fn settled(&mut self, index: usize) -> bool {
        let entry = self
            .artifacts
            .entry(index)
            .or_insert_with(|| ArtifactState {
                filename: String::new(),
                bytes: 0,
                total: None,
                done: false,
            });
        entry.done = true;
        self.downloads == usize::MAX
            || self
                .artifacts
                .values()
                .filter(|artifact| artifact.done)
                .count()
                == self.downloads
    }

    /// Sum absolute per-artifact snapshots and keep unknown or incomplete totals unset.
    fn aggregate(&self) -> (u64, Option<u64>) {
        let bytes = self.artifacts.values().map(|artifact| artifact.bytes).sum();
        let all_started = self.downloads == usize::MAX || self.artifacts.len() >= self.downloads;
        let total = if !self.artifacts.is_empty()
            && all_started
            && self
                .artifacts
                .values()
                .all(|artifact| artifact.total.is_some())
        {
            Some(
                self.artifacts
                    .values()
                    .map(|artifact| artifact.total.unwrap_or(0))
                    .sum(),
            )
        } else {
            None
        };
        (bytes, total)
    }

    /// Report whether this package transfers more than one artifact.
    fn has_multiple_artifacts(&self) -> bool {
        (self.downloads > 1 && self.downloads != usize::MAX) || self.artifacts.len() > 1
    }

    /// Count how many terminal lines this active row occupies, including children.
    fn line_count(&self, cols: Columns, dashboard: bool) -> usize {
        let own = label_width(&self.label, &self.version);
        let name_width = console::measure_text_width(&self.label);
        let overflows =
            own > cols.label && (self.version.is_empty() || name_width + 1 + 2 > cols.label);
        let children = if dashboard && cols.bar.is_some() && self.has_multiple_artifacts() {
            self.artifacts.len()
        } else {
            0
        };
        1 + usize::from(overflows) + children
    }

    /// Keep the aggregate counter and render child tree rows consistently across fetch modes.
    fn active_line(
        &self,
        palette: Palette,
        layout: RowLayout,
        max_label: usize,
        dashboard: bool,
    ) -> String {
        let cols = layout.columns(max_label);
        if !dashboard
            && !self.has_multiple_artifacts()
            && self.segments.len() == 1
            && self.artifacts.len() == 1
            && let Some(segments) = self.segments.values().next()
        {
            let total = self.total.filter(|total| *total > 0);
            let detail =
                rate::transfer_stats(cols.stats, self.bytes, total, self.rate.per_second());
            return layout.batch_gauge_line(
                palette,
                &self.label,
                &self.version,
                max_label,
                Some(BatchGauge::Split(*segments)),
                &palette.dim(&detail),
            );
        }
        let mut line = batch_active_line(
            palette,
            layout,
            &self.label,
            &self.version,
            max_label,
            rate::Transfer {
                bytes: self.bytes,
                total: self.total,
                rate: self.rate.per_second(),
            },
        );
        if cols.bar.is_some() && self.has_multiple_artifacts() && !self.artifacts.is_empty() {
            let child_tier = match cols.stats {
                Stats::Full | Stats::NoEta | Stats::Sizes => Stats::Sizes,
                other => other,
            };
            let count = self.artifacts.len();
            for (position, (artifact_index, artifact)) in self.artifacts.iter().enumerate() {
                let branch = if position + 1 == count {
                    "└─ "
                } else {
                    "├─ "
                };
                let known = artifact.total.filter(|total| *total > 0);
                let gauge = if !dashboard && let Some(segments) = self.segments.get(artifact_index)
                {
                    Some(BatchGauge::Split(*segments))
                } else {
                    known.map(|total| BatchGauge::Whole(artifact.bytes, total))
                };
                let detail = rate::transfer_stats(child_tier, artifact.bytes, known, None);
                line.push_str("\n    ");
                line.push_str(&layout.batch_child_line(
                    palette,
                    branch,
                    &artifact.filename,
                    max_label,
                    gauge,
                    &palette.dim(&detail),
                ));
            }
        }
        line
    }
}

impl Progress {
    /// Materialize fetch state once, selecting dashboard mode for multi-package runs.
    pub(super) fn prepare_fetch(&self, rows: &mut Rows) {
        if rows.fetch_ready {
            return;
        }
        self.clear_transient_locked(rows);
        rows.fetch_ready = true;
        if !self.verbose() && rows.labels.len() > 1 {
            rows.dashboard.mode = FetchMode::Dashboard;
            rows.dashboard.started = Some(Instant::now());
            rows.dashboard.total = rows.labels.len();
            let mut cached = 0usize;
            for (name, _) in &rows.labels {
                if let Some(row) = rows.fetch.get(name)
                    && row.downloads == 0
                    && row.cached > 0
                {
                    cached += 1;
                }
            }
            rows.dashboard.cached = cached;
            rows.dashboard.completed = cached;
            let footer = self.inner.multi.add(ProgressBar::new_spinner());
            footer.set_style(self.inner.committed_style.clone());
            rows.dashboard.footer = Some(footer);
            self.draw_dashboard_footer(rows);
            return;
        }
        rows.dashboard.mode = FetchMode::Detailed;
        for (name, _) in &rows.labels {
            let Some(row) = rows.fetch.get_mut(name) else {
                continue;
            };
            let message = if row.downloads == 0 {
                self.layout(rows.max_label).batch_line(
                    self.inner.palette,
                    &row.label,
                    &row.version,
                    rows.max_label,
                    None,
                    &self
                        .inner
                        .palette
                        .dim(if row.cached > 0 { "cached" } else { "waiting" }),
                )
            } else {
                batch_active_line(
                    self.inner.palette,
                    self.layout(rows.max_label),
                    &row.label,
                    &row.version,
                    rows.max_label,
                    rate::Transfer {
                        bytes: 0,
                        total: None,
                        rate: None,
                    },
                )
            };
            let bar = ProgressBar::new_spinner();
            bar.set_style(self.inner.waiting_style.clone());
            row.bar = self.inner.multi.add(bar);
            row.bar.set_message(message);
            row.bar.force_draw();
        }
    }

    /// Cap live dashboard rows so redraws stay within the terminal viewport.
    fn dashboard_row_budget(&self) -> usize {
        self.height().saturating_sub(7).max(1)
    }

    /// Sum viewport lines used by currently visible dashboard package rows.
    fn dashboard_used_lines(&self, rows: &Rows, cols: Columns) -> usize {
        rows.dashboard
            .visible
            .iter()
            .filter_map(|key| rows.fetch.get(key))
            .map(|row| row.line_count(cols, true))
            .sum()
    }

    /// Attach a dashboard row directly above the pinned footer bar.
    fn attach_dashboard_row(&self, rows: &mut Rows, key: &str) {
        let palette = self.inner.palette;
        let max_label = rows.max_label;
        let layout = self.layout(max_label);
        let footer = rows.dashboard.footer.clone();
        if let Some(row) = rows.fetch.get_mut(key) {
            let bar = ProgressBar::new_spinner();
            let bar = match footer {
                Some(ref footer) => self.inner.multi.insert_before(footer, bar),
                None => self.inner.multi.add(bar),
            };
            let active = row.artifacts.is_empty() || row.artifacts.values().any(|a| !a.done);
            if active {
                bar.set_style(self.inner.active_style.clone());
                bar.enable_steady_tick(TICK_INTERVAL);
            } else {
                bar.set_style(self.inner.waiting_style.clone());
            }
            bar.set_message(row.active_line(palette, layout, max_label, true));
            row.bar = bar;
            rows.dashboard.visible.push(key.to_owned());
        }
    }

    /// Clear a dashboard row's live bar whether it is visible or queued.
    fn detach_dashboard_row(&self, rows: &mut Rows, key: &str) {
        if let Some(pos) = rows.dashboard.visible.iter().position(|item| item == key) {
            rows.dashboard.visible.remove(pos);
            if let Some(row) = rows.fetch.get_mut(key) {
                let bar = std::mem::replace(&mut row.bar, ProgressBar::hidden());
                bar.disable_steady_tick();
                bar.finish_and_clear();
                self.inner.multi.remove(&bar);
            }
        } else if let Some(pos) = rows.dashboard.hidden.iter().position(|item| item == key) {
            rows.dashboard.hidden.remove(pos);
        }
    }

    /// Demote the newest other visible row when child expansion exceeds the viewport cap.
    fn enforce_dashboard_budget(&self, rows: &mut Rows, keep_key: &str) {
        let budget = self.dashboard_row_budget();
        let cols = self.layout(rows.max_label).columns(rows.max_label);
        while rows.dashboard.visible.len() > 1 && self.dashboard_used_lines(rows, cols) > budget {
            let Some(pos) = rows
                .dashboard
                .visible
                .iter()
                .rposition(|item| item != keep_key)
            else {
                break;
            };
            let demoted = rows.dashboard.visible.remove(pos);
            if let Some(row) = rows.fetch.get_mut(&demoted) {
                let bar = std::mem::replace(&mut row.bar, ProgressBar::hidden());
                bar.disable_steady_tick();
                bar.finish_and_clear();
                self.inner.multi.remove(&bar);
            }
            rows.dashboard.hidden.push_front(demoted);
        }
    }

    /// Promote waiting active rows whenever viewport space opens up.
    fn promote_hidden(&self, rows: &mut Rows) {
        let budget = self.dashboard_row_budget();
        let cols = self.layout(rows.max_label).columns(rows.max_label);
        while let Some(next_key) = rows.dashboard.hidden.front().cloned() {
            let need = rows
                .fetch
                .get(&next_key)
                .map(|row| row.line_count(cols, true))
                .unwrap_or(1);
            let used = self.dashboard_used_lines(rows, cols);
            if used + need <= budget || rows.dashboard.visible.is_empty() {
                rows.dashboard.hidden.pop_front();
                self.attach_dashboard_row(rows, &next_key);
            } else {
                break;
            }
        }
    }

    /// Clear every remaining visible row and pinned footer bar from the dashboard.
    pub(super) fn clear_dashboard_bars(&self, rows: &mut Rows) {
        let visible = std::mem::take(&mut rows.dashboard.visible);
        for key in visible {
            if let Some(row) = rows.fetch.get_mut(&key) {
                let bar = std::mem::replace(&mut row.bar, ProgressBar::hidden());
                bar.disable_steady_tick();
                bar.finish_and_clear();
                self.inner.multi.remove(&bar);
            }
        }
        rows.dashboard.hidden.clear();
        if let Some(footer) = rows.dashboard.footer.take() {
            footer.disable_steady_tick();
            footer.finish_and_clear();
            self.inner.multi.remove(&footer);
        }
    }

    /// Align the byte-weighted total with package rows and separate it with a blank line.
    fn draw_dashboard_footer(&self, rows: &Rows) {
        let Some(footer) = &rows.dashboard.footer else {
            return;
        };
        let palette = self.inner.palette;
        let dashboard = &rows.dashboard;
        let layout = self.layout(rows.max_label);
        let cols = layout.columns(rows.max_label);
        let mut label = format!("Total ({}/{})", dashboard.completed, dashboard.total);
        let hidden = dashboard.hidden.len();
        if hidden > 0 {
            let extra = format!(" +{hidden} more");
            if label.len() + extra.len() <= cols.label {
                label.push_str(&extra);
            }
        }
        let active = dashboard
            .visible
            .iter()
            .chain(&dashboard.hidden)
            .filter_map(|key| {
                let row = rows.fetch.get(key)?;
                Some(rate::Transfer {
                    bytes: row.bytes,
                    total: row.total,
                    rate: row.rate.per_second(),
                })
            });
        let (transfer, eta) = dashboard.aggregate(active);
        let detail = rate::stats_with_eta(
            cols.stats,
            transfer.bytes,
            transfer.total,
            transfer.rate,
            eta,
        );
        let line = layout.batch_line(
            palette,
            &label,
            "",
            rows.max_label,
            transfer.total.map(|total| (transfer.bytes, total)),
            &palette.dim(&detail),
        );
        footer.set_message(format!("\n    {line}"));
    }

    /// Render package-keyed absolute snapshots so concurrent transfers never mix counters.
    pub(super) fn update(&self, event: DownloadEvent<'_>) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.prepare_fetch(&mut rows);
        let palette = self.inner.palette;
        let max_label = rows.max_label;
        let dashboard = rows.dashboard.mode == FetchMode::Dashboard;
        let key = match event.package {
            Some(package) => sanitize(package),
            None => format!("#{} {}", event.index, sanitize(event.filename)),
        };
        let mut permanent_line = None;
        match event.state {
            DownloadState::Started => {
                if dashboard {
                    let created_label = if !rows.fetch.contains_key(&key) {
                        let label = sanitize(event.filename);
                        rows.name_max = rows.name_max.max(console::measure_text_width(&label));
                        Some(label)
                    } else {
                        None
                    };
                    let row = rows.fetch.entry(key.clone()).or_insert_with(|| {
                        FetchRow::new(
                            ProgressBar::hidden(),
                            created_label.unwrap_or_else(|| sanitize(event.filename)),
                            String::new(),
                            0,
                            usize::MAX,
                        )
                    });
                    if row.started.is_none() {
                        row.started = Some(Instant::now());
                    }
                    let committed = row.committed;
                    let all_done = row.artifacts.values().all(|artifact| artifact.done);
                    let entry = row
                        .artifacts
                        .entry(event.index)
                        .or_insert_with(|| ArtifactState {
                            filename: sanitize(event.filename),
                            bytes: 0,
                            total: None,
                            done: false,
                        });
                    if entry.filename.is_empty() {
                        entry.filename = sanitize(event.filename);
                    }
                    if !committed {
                        let visible = rows.dashboard.visible.contains(&key);
                        let hidden = rows.dashboard.hidden.contains(&key);
                        if visible {
                            let layout = self.layout(max_label);
                            if let Some(row) = rows.fetch.get(&key) {
                                if all_done {
                                    row.bar.set_style(self.inner.active_style.clone());
                                    row.bar.enable_steady_tick(TICK_INTERVAL);
                                }
                                row.bar
                                    .set_message(row.active_line(palette, layout, max_label, true));
                            }
                            self.enforce_dashboard_budget(&mut rows, &key);
                        } else if !hidden {
                            let cols = self.layout(max_label).columns(max_label);
                            let budget = self.dashboard_row_budget();
                            let used = self.dashboard_used_lines(&rows, cols);
                            let need = rows
                                .fetch
                                .get(&key)
                                .map(|row| row.line_count(cols, true))
                                .unwrap_or(1);
                            if used + need <= budget || rows.dashboard.visible.is_empty() {
                                self.attach_dashboard_row(&mut rows, &key);
                            } else {
                                rows.dashboard.hidden.push_back(key);
                            }
                        }
                    }
                    self.draw_dashboard_footer(&rows);
                } else {
                    let created_label = if !rows.fetch.contains_key(&key) {
                        let label = sanitize(event.filename);
                        rows.name_max = rows.name_max.max(console::measure_text_width(&label));
                        Some(label)
                    } else {
                        None
                    };
                    let row = rows.fetch.entry(key).or_insert_with(|| {
                        FetchRow::new(
                            self.inner.multi.add(ProgressBar::new_spinner()),
                            created_label.unwrap_or_else(|| sanitize(event.filename)),
                            String::new(),
                            0,
                            usize::MAX,
                        )
                    });
                    if row.started.is_none() {
                        row.started = Some(Instant::now());
                    }
                    if !row.committed {
                        if row.artifacts.values().all(|artifact| artifact.done) {
                            row.bar.set_style(self.inner.active_style.clone());
                            row.bar.enable_steady_tick(TICK_INTERVAL);
                        }
                        let entry =
                            row.artifacts
                                .entry(event.index)
                                .or_insert_with(|| ArtifactState {
                                    filename: sanitize(event.filename),
                                    bytes: 0,
                                    total: None,
                                    done: false,
                                });
                        if entry.filename.is_empty() {
                            entry.filename = sanitize(event.filename);
                        }
                        let line =
                            row.active_line(palette, self.layout(max_label), max_label, false);
                        row.bar.set_message(line);
                    }
                }
            }
            DownloadState::Receiving { .. } | DownloadState::ReceivingSegments { .. } => {
                let layout = self.layout(max_label);
                let visible = !dashboard || rows.dashboard.visible.contains(&key);
                if let Some(row) = rows.fetch.get_mut(&key)
                    && !row.committed
                {
                    let (bytes, total) = match event.state {
                        DownloadState::Receiving { bytes, total } => {
                            if row.segments.remove(&event.index).is_some()
                                && let Some(artifact) = row.artifacts.get_mut(&event.index)
                            {
                                artifact.total = None;
                            }
                            (bytes, total)
                        }
                        DownloadState::ReceivingSegments { segments } => {
                            row.segments.insert(event.index, segments);
                            (
                                segments
                                    .as_slice()
                                    .iter()
                                    .map(|segment| segment.bytes)
                                    .sum(),
                                Some(
                                    segments
                                        .as_slice()
                                        .iter()
                                        .map(|segment| segment.total)
                                        .sum(),
                                ),
                            )
                        }
                        _ => unreachable!("matched a receiving snapshot"),
                    };
                    let entry = row
                        .artifacts
                        .entry(event.index)
                        .or_insert_with(|| ArtifactState {
                            filename: sanitize(event.filename),
                            bytes: 0,
                            total: None,
                            done: false,
                        });
                    if entry.filename.is_empty() {
                        entry.filename = sanitize(event.filename);
                    }
                    entry.bytes = bytes;
                    entry.total = entry.total.or(total);
                    let (bytes, total) = row.aggregate();
                    row.bytes = bytes;
                    row.total = total;
                    row.rate.sample(Instant::now(), row.bytes);
                    if visible {
                        let line = row.active_line(palette, layout, max_label, dashboard);
                        row.bar.set_message(line);
                    }
                }
                if dashboard {
                    self.draw_dashboard_footer(&rows);
                }
            }
            DownloadState::Complete => {
                if dashboard {
                    let is_visible = rows.dashboard.visible.contains(&key);
                    let layout = self.layout(max_label);
                    let settled_bytes = if let Some(row) = rows.fetch.get_mut(&key)
                        && !row.committed
                    {
                        row.segments.remove(&event.index);
                        if row.settled(event.index) {
                            row.committed = true;
                            Some(row.bytes)
                        } else {
                            if is_visible {
                                let paused = row.artifacts.values().all(|artifact| artifact.done);
                                if paused {
                                    row.bar.disable_steady_tick();
                                    row.bar.set_style(self.inner.waiting_style.clone());
                                }
                                row.bar
                                    .set_message(row.active_line(palette, layout, max_label, true));
                                if paused {
                                    row.bar.force_draw();
                                }
                            }
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(bytes) = settled_bytes {
                        rows.dashboard.completed += 1;
                        rows.dashboard.completed_bytes += bytes;
                        self.detach_dashboard_row(&mut rows, &key);
                        self.promote_hidden(&mut rows);
                    }
                    self.draw_dashboard_footer(&rows);
                } else {
                    let name_max = rows.name_max;
                    let version_max = rows.version_max;
                    let layout = self.layout(max_label);
                    if let Some(row) = rows.fetch.get_mut(&key)
                        && !row.committed
                    {
                        row.segments.remove(&event.index);
                        if row.settled(event.index) {
                            let size = size_text(row.bytes);
                            let cols = row_columns(
                                layout,
                                name_max,
                                version_max,
                                &row.label,
                                &row.version,
                            );
                            let line = batch_success_line(
                                palette,
                                layout,
                                cols,
                                &row.label,
                                &row.version,
                                Some(&size),
                                row.started.map(|started| started.elapsed()),
                            );
                            self.commit_fetch(&mut rows, &key, line);
                        } else {
                            let paused = row.artifacts.values().all(|artifact| artifact.done);
                            if paused {
                                row.bar.disable_steady_tick();
                                row.bar.set_style(self.inner.waiting_style.clone());
                            }
                            row.bar
                                .set_message(row.active_line(palette, layout, max_label, false));
                            if paused {
                                row.bar.force_draw();
                            }
                        }
                    }
                }
            }
            DownloadState::Failed { .. } | DownloadState::Cancelled => {
                let reason = match event.state {
                    DownloadState::Failed { reason } => Some(sanitize(reason)),
                    _ => Some("cancelled".to_owned()),
                };
                let name_max = rows.name_max;
                let version_max = rows.version_max;
                let layout = self.layout(max_label);
                if dashboard {
                    let line = if let Some(row) = rows.fetch.get_mut(&key)
                        && !row.committed
                    {
                        row.committed = true;
                        let cols =
                            row_columns(layout, name_max, version_max, &row.label, &row.version);
                        Some(batch_failure_line(
                            palette,
                            layout,
                            cols,
                            &row.label,
                            &row.version,
                            reason.as_deref(),
                        ))
                    } else {
                        None
                    };
                    if line.is_some() {
                        rows.dashboard.failed += 1;
                        self.detach_dashboard_row(&mut rows, &key);
                        self.promote_hidden(&mut rows);
                        permanent_line = line;
                    }
                    self.draw_dashboard_footer(&rows);
                } else if let Some(row) = rows.fetch.get_mut(&key)
                    && !row.committed
                {
                    let cols = row_columns(layout, name_max, version_max, &row.label, &row.version);
                    let line = batch_failure_line(
                        palette,
                        layout,
                        cols,
                        &row.label,
                        &row.version,
                        reason.as_deref(),
                    );
                    self.commit_fetch(&mut rows, &key, line);
                }
            }
        }
        drop(rows);
        if let Some(line) = permanent_line {
            self.message(&line);
        }
    }

    /// Collapse dashboard fetches into one summary line or commit detailed cache rows.
    pub(super) fn finish_fetch(&self) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        rows.fetch_heading_shown = false;
        self.prepare_fetch(&mut rows);
        let palette = self.inner.palette;
        let max_label = rows.max_label;
        if rows.dashboard.mode == FetchMode::Dashboard {
            if rows.dashboard.collapsed {
                return;
            }
            rows.dashboard.collapsed = true;
            self.clear_dashboard_bars(&mut rows);
            for row in rows.fetch.values_mut().filter(|row| row.downloads == 0) {
                row.committed = true;
            }
            let collapsed_line = if rows.dashboard.completed > 0 {
                let completed = rows.dashboard.completed;
                let mut parts = vec![format!(
                    "{completed} package{}",
                    if completed == 1 { "" } else { "s" }
                )];
                if rows.dashboard.completed_bytes > 0 {
                    parts.push(size_text(rows.dashboard.completed_bytes));
                }
                if rows.dashboard.cached > 0 {
                    parts.push(format!("{} cached", rows.dashboard.cached));
                }
                let summary = parts.join(" · ");
                let elapsed = rows
                    .dashboard
                    .started
                    .map(|started| palette.dim(&summary::elapsed_text(started.elapsed())))
                    .unwrap_or_default();
                let line = format!(
                    "  {} {}",
                    palette.wrap(Style::new().green(), "✔"),
                    self.layout(max_label).committed_line(&summary, &elapsed)
                );
                Some(line)
            } else {
                None
            };
            self.preserve_finished(&mut rows);
            drop(rows);
            if let Some(line) = collapsed_line {
                self.message(&line);
            }
            return;
        }
        let name_max = rows.name_max;
        let version_max = rows.version_max;
        let layout = self.layout(max_label);
        let mut committed = Vec::new();
        for row in rows
            .fetch
            .values_mut()
            .filter(|row| row.downloads == 0 && !row.committed)
        {
            let cols = row_columns(layout, name_max, version_max, &row.label, &row.version);
            let line = batch_success_line(
                palette,
                layout,
                cols,
                &row.label,
                &row.version,
                (row.cached > 0).then_some("cached"),
                None,
            );
            row.bar.disable_steady_tick();
            row.bar.set_style(self.inner.committed_style.clone());
            row.bar.finish_with_message(line);
            committed.push(std::mem::replace(&mut row.bar, ProgressBar::hidden()));
            row.committed = true;
        }
        rows.finished.extend(committed);
    }
    /// Commit a settled fetch row once so finished lines never redraw or move.
    fn commit_fetch(&self, rows: &mut Rows, key: &str, line: String) {
        if let Some(row) = rows.fetch.get_mut(key) {
            row.bar.disable_steady_tick();
            row.bar.set_style(self.inner.committed_style.clone());
            row.bar.finish_with_message(line);
            rows.finished
                .push(std::mem::replace(&mut row.bar, ProgressBar::hidden()));
            row.committed = true;
        }
    }
    /// Register per-package identity before transfers and outcomes during install.
    pub(super) fn on_package(&self, event: InstallPackageEvent<'_>) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match event {
            InstallPackageEvent::Updating {
                name,
                previous,
                version,
            } => {
                let key = sanitize(name);
                let previous = sanitize(previous);
                let version = sanitize(version);
                let reinstalled = previous == version;
                let version_text = if reinstalled {
                    version
                } else {
                    format!("{previous} → {version}")
                };
                let (action, status) = if reinstalled {
                    (PackageAction::Reinstalled, "reinstalling")
                } else {
                    (PackageAction::Updated, "updating")
                };
                self.live_start_locked(
                    &mut rows,
                    super::live::LiveId::Named(key.clone()),
                    &key,
                    &version_text,
                    status,
                    live::LiveFormat::PackageBatch,
                );
                if let Some(row) = rows.live.get_mut(&super::live::LiveId::Named(key.clone())) {
                    row.action = Some(action);
                }
                rows.active_package = Some(key);
            }
            InstallPackageEvent::Unchanged { manifest, .. } => {
                rows.reported.insert(manifest.to_owned());
            }
            InstallPackageEvent::Reused {
                name,
                version,
                manifest,
            } => {
                rows.reported.insert(manifest.to_owned());
                let name = sanitize(name);
                let version = sanitize(version);
                rows.max_label = rows.max_label.max(label_width(&name, &version));
                rows.name_max = rows.name_max.max(console::measure_text_width(&name));
                rows.version_max = rows.version_max.max(console::measure_text_width(&version));
                let layout = self.layout(rows.name_max);
                let cols = layout.install_columns(rows.name_max, rows.version_max);
                let body = layout.install_line(
                    self.inner.palette,
                    cols,
                    InstallRow {
                        name: &name,
                        version: &version,
                        status: "already installed",
                        status_red: false,
                        elapsed: None,
                    },
                );
                let line = format!(
                    "  {} {body}",
                    self.inner.palette.wrap(Style::new().green(), "✔")
                );
                self.preserve_finished(&mut rows);
                drop(rows);
                self.message(&line);
            }
            InstallPackageEvent::Fetched {
                name,
                version,
                cached,
                downloads,
            } => {
                let name = sanitize(name);
                let version = sanitize(version);
                rows.max_label = rows.max_label.max(label_width(&name, &version));
                rows.name_max = rows.name_max.max(console::measure_text_width(&name));
                rows.version_max = rows.version_max.max(console::measure_text_width(&version));
                rows.labels.push((name.clone(), version.clone()));
                let row = FetchRow::new(
                    ProgressBar::hidden(),
                    name.clone(),
                    version,
                    cached,
                    downloads,
                );
                rows.fetch.insert(name, row);
            }
            InstallPackageEvent::Installing { name } => {
                let key = sanitize(name);
                let version = rows
                    .fetch
                    .get(&key)
                    .map(|row| row.version.clone())
                    .unwrap_or_default();
                self.live_start_locked(
                    &mut rows,
                    super::live::LiveId::Named(key.clone()),
                    &key,
                    &version,
                    "installing",
                    live::LiveFormat::PackageBatch,
                );
                if let Some(row) = rows.live.get_mut(&super::live::LiveId::Named(key.clone())) {
                    row.action = Some(PackageAction::Installed);
                }
                rows.active_package = Some(key);
            }
            InstallPackageEvent::Extracting { name } => {
                let id = super::live::LiveId::Named(sanitize(name));
                self.live_update_locked(&mut rows, &id, "extracting", None);
            }
            InstallPackageEvent::Activating { name } => {
                let id = super::live::LiveId::Named(sanitize(name));
                let status = rows
                    .live
                    .get(&id)
                    .and_then(|row| row.action)
                    .map_or("installing", PackageAction::in_progress);
                self.live_update_locked(&mut rows, &id, status, None);
            }
            InstallPackageEvent::Linking { name } => {
                let id = super::live::LiveId::Named(sanitize(name));
                self.live_update_locked(&mut rows, &id, "linking", None);
            }
            InstallPackageEvent::Hook {
                name,
                phase,
                running,
            } => {
                let key = sanitize(name);
                if matches!(
                    phase,
                    dokan_core::HookPhase::PreInstall
                        | dokan_core::HookPhase::Installer
                        | dokan_core::HookPhase::PostInstall
                ) {
                    let hooks = rows.hooks.entry(key.clone()).or_default();
                    if running {
                        hooks.push(HookRow {
                            phase,
                            started: Instant::now(),
                            elapsed: None,
                            succeeded: false,
                            output: Vec::new(),
                        });
                    } else if let Some(hook) = hooks
                        .iter_mut()
                        .rev()
                        .find(|hook| hook.phase == phase && hook.elapsed.is_none())
                    {
                        hook.elapsed = Some(hook.started.elapsed());
                        hook.succeeded = true;
                    }
                }
                let id = super::live::LiveId::Named(key);
                let status = if running {
                    hook_label(phase)
                } else {
                    let fallback = if matches!(
                        phase,
                        dokan_core::HookPhase::PreUninstall
                            | dokan_core::HookPhase::Uninstaller
                            | dokan_core::HookPhase::PostUninstall
                    ) {
                        "removing"
                    } else {
                        "installing"
                    };
                    rows.live
                        .get(&id)
                        .and_then(|row| row.action)
                        .map_or(fallback, PackageAction::in_progress)
                };
                self.live_update_locked(&mut rows, &id, status, None);
            }
            InstallPackageEvent::HookOutput {
                name,
                phase,
                text,
                truncated,
            } => {
                let key = sanitize(name);
                let hooks = rows.hooks.get_mut(&key);
                if let Some(hook) = hooks.and_then(|hooks| {
                    hooks
                        .iter_mut()
                        .rev()
                        .find(|hook| hook.phase == phase && hook.elapsed.is_none())
                }) {
                    hook.output.push((text.to_owned(), truncated));
                }
            }
            InstallPackageEvent::Report { manifest, result } => {
                if !rows.reported.insert(manifest.to_owned()) && rows.active_package.is_none() {
                    return;
                }
                let operand = rows
                    .operands
                    .get(manifest)
                    .cloned()
                    .or_else(|| rows.active_package.clone())
                    .unwrap_or_else(|| manifest.display().to_string());
                let hook_key = rows.active_package.clone();
                let warned = matches!(
                    result,
                    Ok(package)
                        if !package.notices.is_empty()
                            || !package.record.unverified_artifacts.is_empty()
                );
                if let Err(error) = result
                    && !error.is_cancelled()
                {
                    let failed = rows
                        .active_package
                        .clone()
                        .unwrap_or_else(|| operand.clone());
                    rows.record_failed(&failed);
                } else if warned && let Ok(package) = result {
                    let name = rows
                        .active_package
                        .clone()
                        .unwrap_or_else(|| package.record.name.clone());
                    rows.record_warned(&name);
                }
                if let Some(key) = rows.active_package.take() {
                    if result.is_err()
                        && let Some(hook) = rows.hooks.get_mut(&key).and_then(|hooks| {
                            hooks.iter_mut().rev().find(|hook| hook.elapsed.is_none())
                        })
                    {
                        hook.elapsed = Some(hook.started.elapsed());
                    }
                    let outcome = result
                        .as_ref()
                        .map(|_| ())
                        .map_err(|error| error.progress_reason().or(Some("failed")));
                    self.settle_install(&mut rows, &key, outcome, warned);
                }
                self.preserve_finished(&mut rows);
                let hooks = hook_key.and_then(|key| rows.hooks.remove(&key));
                drop(rows);
                if let Some(hooks) = hooks {
                    self.hook_report(hooks, result.is_ok());
                }
                match result {
                    Ok(package) => self.package_report(package),
                    Err(error) => self.operation_error(Some(&operand), error),
                }
            }
            InstallPackageEvent::Removing { name } => {
                let key = sanitize(name);
                self.live_start_locked(
                    &mut rows,
                    super::live::LiveId::Named(key.clone()),
                    &key,
                    "",
                    "removing",
                    live::LiveFormat::PackageBatch,
                );
                if let Some(row) = rows.live.get_mut(&super::live::LiveId::Named(key.clone())) {
                    row.action = Some(PackageAction::Removed);
                }
                rows.active_package = Some(key);
            }
            InstallPackageEvent::RemovalReport { name, result } => {
                if !rows.reported.insert(PathBuf::from(name)) && rows.active_package.is_none() {
                    return;
                }
                let key = rows.active_package.take().unwrap_or_else(|| sanitize(name));
                if let Err(error) = result
                    && !error.is_cancelled()
                {
                    rows.record_failed(&key);
                }
                let outcome = result
                    .as_ref()
                    .map(|_| ())
                    .map_err(|error| error.progress_reason().or(Some("failed")));
                self.settle_install(&mut rows, &key, outcome, false);
                self.preserve_finished(&mut rows);
                drop(rows);
                match result {
                    Ok(Some(output)) if self.verbose() => self.process_output(output, true),
                    Ok(_) => (),
                    Err(error) => self.operation_error(None, error),
                }
            }
            InstallPackageEvent::Removed { name } => {
                self.settle_install(&mut rows, &key_of(name), Ok(()), false);
            }
            InstallPackageEvent::Installed { name } => {
                self.settle_install(&mut rows, &key_of(name), Ok(()), false);
            }
            InstallPackageEvent::Failed { name, reason } => {
                let key = key_of(name);
                rows.record_failed(&key);
                self.settle_install(&mut rows, &key, Err(reason), false);
            }
        }
    }

    /// Print failed hooks, verbose timings and hook output on failure or verbose runs.
    pub(super) fn hook_report(&self, hooks: Vec<HookRow>, package_succeeded: bool) {
        let (name_max, version_max) = {
            let rows = self
                .inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            (rows.name_max, rows.version_max)
        };
        let cols = self.layout(name_max).install_columns(name_max, version_max);
        let verbose = self.verbose();
        for hook in hooks {
            let show_header = !hook.succeeded || verbose;
            if show_header {
                let mark = if hook.succeeded {
                    self.inner.palette.wrap(Style::new().green(), "✔")
                } else {
                    self.inner.palette.wrap(Style::new().red(), "✘")
                };
                let label = hook_label(hook.phase);
                let mut line = format!("    {mark} {label}");
                if let Some(duration) = hook.elapsed {
                    let text = format!("{:.0}ms", duration.as_secs_f64() * 1000.0);
                    let padded = format!("{text:>INSTALL_TIME_WIDTH$}");
                    let prefix_width = console::measure_text_width(&line);
                    let right_width = console::measure_text_width(&padded);
                    if let Some(end) = cols.time_end()
                        && prefix_width + 2 + right_width <= end
                    {
                        line.push_str(&" ".repeat(end - prefix_width - right_width));
                        line.push_str(&self.inner.palette.dim(&padded));
                    } else {
                        line.push_str("  ");
                        line.push_str(&self.inner.palette.dim(&text));
                    }
                }
                self.message(&line);
            }
            if !package_succeeded || !hook.succeeded || verbose {
                let margin = if show_header {
                    columns::NESTED_MARGIN
                } else {
                    columns::ROW_MARGIN
                };
                for (text, truncated) in hook.output {
                    for line in text.split('\n') {
                        let marker = self.inner.palette.dim("│");
                        let text = self
                            .inner
                            .palette
                            .dim(&sanitize(line.trim_end_matches('\r')));
                        self.message(&format!("{margin}{marker} {text}"));
                    }
                    if truncated {
                        let marker = self.inner.palette.dim("│");
                        let warning = self.inner.palette.dim("warning: hook output was truncated");
                        self.message(&format!("{margin}{marker} {warning}"));
                    }
                }
            }
        }
    }
    /// Commit a finished install row so only remaining or future rows redraw.
    pub(super) fn settle_install(
        &self,
        rows: &mut Rows,
        key: &str,
        outcome: Result<(), Option<&str>>,
        warned: bool,
    ) {
        if rows.active_package.as_deref() == Some(key) {
            rows.active_package = None;
        }
        let Some(row) = rows
            .live
            .remove(&super::live::LiveId::Named(key.to_owned()))
        else {
            return;
        };
        let layout = self.layout(rows.name_max);
        let cols = layout.install_columns(rows.name_max, rows.version_max);
        let palette = self.inner.palette;
        let line = match outcome {
            Err(reason) => {
                let body = layout.install_line(
                    palette,
                    cols,
                    InstallRow {
                        name: &row.label,
                        version: &row.version,
                        status: reason.unwrap_or("failed"),
                        status_red: true,
                        elapsed: None,
                    },
                );
                format!("  {} {body}", palette.wrap(Style::new().red(), "✘"))
            }
            Ok(()) => {
                let glyph = if warned {
                    palette.wrap(Style::new().yellow(), "⚠")
                } else {
                    palette.wrap(Style::new().green(), "✔")
                };
                let status = row.action.map_or("installed", PackageAction::past_tense);
                let body = layout.install_line(
                    palette,
                    cols,
                    InstallRow {
                        name: &row.label,
                        version: &row.version,
                        status,
                        status_red: false,
                        elapsed: Some(row.bar.elapsed()),
                    },
                );
                format!("  {glyph} {body}")
            }
        };
        row.bar.disable_steady_tick();
        row.bar.set_style(self.inner.committed_style.clone());
        row.bar.finish_with_message(line);
        rows.finished.push(row.bar);
    }
}

fn key_of(name: &str) -> String {
    sanitize(name)
}
/// Keep the phase labels independent of PowerShell serialization and CLI argument types.
fn hook_label(phase: dokan_core::HookPhase) -> &'static str {
    match phase {
        dokan_core::HookPhase::PreInstall => "pre-install",
        dokan_core::HookPhase::Installer => "installer",
        dokan_core::HookPhase::PostInstall => "post-install",
        dokan_core::HookPhase::PreUninstall => "pre_uninstall",
        dokan_core::HookPhase::Uninstaller => "uninstaller",
        dokan_core::HookPhase::PostUninstall => "post_uninstall",
    }
}
