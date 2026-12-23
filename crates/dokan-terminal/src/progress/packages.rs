use std::collections::{BTreeMap, VecDeque};

use dokan_core::DownloadSegments;

use super::{
    columns::{Columns, DETAIL_GAP, INDENT, LABEL_GAP, Stats},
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
    segments: BTreeMap<usize, (String, DownloadSegments)>,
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

    /// Count how many terminal lines this active row occupies, including children.
    fn line_count(&self, cols: Columns, dashboard: bool) -> usize {
        let own = label_width(&self.label, &self.version);
        let name_width = console::measure_text_width(&self.label);
        let overflows =
            own > cols.label && !(!self.version.is_empty() && name_width + 1 + 2 <= cols.label);
        let children = if dashboard
            && cols.bar.is_some()
            && (self.downloads > 1 || self.artifacts.len() > 1)
        {
            self.artifacts.len()
        } else {
            0
        };
        1 + usize::from(overflows) + children
    }

    /// Keep the aggregate counter and render child gauges according to fetch mode.
    fn active_line(
        &self,
        palette: Palette,
        layout: RowLayout,
        max_label: usize,
        dashboard: bool,
    ) -> String {
        let cols = layout.columns(max_label);
        if dashboard {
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
            if cols.bar.is_some()
                && (self.downloads > 1 || self.artifacts.len() > 1)
                && !self.artifacts.is_empty()
            {
                let child_tier = match cols.stats {
                    Stats::Full | Stats::NoEta | Stats::Sizes => Stats::Sizes,
                    other => other,
                };
                let count = self.artifacts.len();
                for (index, artifact) in self.artifacts.values().enumerate() {
                    let branch = if index + 1 == count {
                        "└─ "
                    } else {
                        "├─ "
                    };
                    let known = artifact.total.filter(|total| *total > 0);
                    let gauge = known.map(|total| (artifact.bytes, total));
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
            return line;
        }
        if self.segments.len() == 1
            && self.artifacts.len() == 1
            && let Some((_, segments)) = self.segments.values().next()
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
        if cols.bar.is_some() {
            let child_tier = match cols.stats {
                Stats::Full | Stats::NoEta | Stats::Sizes => Stats::Sizes,
                other => other,
            };
            for (filename, segments) in self.segments.values() {
                let filename = columns::truncate_middle(filename, cols.label);
                let bytes = segments
                    .as_slice()
                    .iter()
                    .map(|segment| segment.bytes)
                    .sum();
                let total = segments
                    .as_slice()
                    .iter()
                    .map(|segment| segment.total)
                    .sum();
                let detail = rate::transfer_stats(child_tier, bytes, Some(total), None);
                line.push_str("\n    ");
                line.push_str(&layout.batch_gauge_line(
                    palette,
                    &filename,
                    "",
                    max_label,
                    Some(BatchGauge::Split(*segments)),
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
        }
    }

    /// Cap live dashboard rows so redraws stay within the terminal viewport.
    fn dashboard_row_budget(&self) -> usize {
        self.height().saturating_sub(6).max(1)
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

    /// Redraw the single-line package-count footer pinned below active rows.
    fn draw_dashboard_footer(&self, rows: &Rows) {
        let Some(footer) = &rows.dashboard.footer else {
            return;
        };
        let palette = self.inner.palette;
        let settled = rows.dashboard.completed + rows.dashboard.failed;
        let total = rows.dashboard.total;
        let active = rows.dashboard.visible.len() + rows.dashboard.hidden.len();
        let hidden_count = rows.dashboard.hidden.len();
        let pending = total.saturating_sub(settled + active);
        let mut speed_sum = 0.0f64;
        let mut has_speed = false;
        for key in rows
            .dashboard
            .visible
            .iter()
            .chain(rows.dashboard.hidden.iter())
        {
            if let Some(rate) = rows.fetch.get(key).and_then(|row| row.rate.per_second()) {
                speed_sum += rate;
                has_speed = true;
            }
        }
        let agg_speed = (has_speed && speed_sum > 0.0).then_some(speed_sum);
        let cols = self.layout(rows.max_label).columns(rows.max_label);
        let label = format!("{settled} of {total} done");
        let line = if let Some(bar_width) = cols.bar {
            let mut line = format!("  {}", palette.dim(&label));
            let label_pad = (cols.label + 2).saturating_sub(console::measure_text_width(&label));
            line.push_str(&" ".repeat(label_pad));
            line.push_str(&" ".repeat(LABEL_GAP));
            line.push_str(&bar_text(palette, settled as u64, total as u64, bar_width));
            line.push_str(&" ".repeat(DETAIL_GAP));
            let pct = (settled * 100)
                .checked_div(total)
                .map_or(0, |value| value.min(100));
            line.push_str(&palette.dim(&format!("{pct:>3}%")));
            let mut used = console::measure_text_width(&line);
            let mut parts = Vec::new();
            if active > 0 {
                parts.push(format!("{active} active"));
            }
            if hidden_count > 0 {
                parts.push(format!("+{hidden_count} more active"));
            }
            if pending > 0 {
                parts.push(format!("{pending} pending"));
            }
            if let Some(speed) = agg_speed {
                parts.push(rate::speed_text(speed));
            }
            let mut kept = String::new();
            for part in parts {
                let candidate = if kept.is_empty() {
                    format!("  {part}")
                } else {
                    format!(" · {part}")
                };
                let candidate_width = console::measure_text_width(&candidate);
                if used + candidate_width <= cols.width {
                    kept.push_str(&candidate);
                    used += candidate_width;
                } else {
                    break;
                }
            }
            if !kept.is_empty() {
                line.push_str(&palette.dim(&kept));
            }
            line
        } else {
            let mut text = format!("  {label}");
            let mut used = console::measure_text_width(&text);
            if active > 0 {
                let part = format!(" · {active} active");
                let w = console::measure_text_width(&part);
                if used + w <= cols.width {
                    text.push_str(&part);
                    used += w;
                }
            }
            if hidden_count > 0 {
                let part = format!(" · +{hidden_count} more");
                let w = console::measure_text_width(&part);
                if used + w <= cols.width {
                    text.push_str(&part);
                }
            }
            palette.dim(&text)
        };
        footer.set_message(line);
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
                    let row = rows.fetch.entry(key.clone()).or_insert_with(|| {
                        FetchRow::new(
                            ProgressBar::hidden(),
                            sanitize(event.filename),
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
                                rows.dashboard.hidden.push_back(key.clone());
                            }
                        }
                    }
                    self.draw_dashboard_footer(&rows);
                } else {
                    let row = rows.fetch.entry(key).or_insert_with(|| {
                        FetchRow::new(
                            self.inner.multi.add(ProgressBar::new_spinner()),
                            sanitize(event.filename),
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
                        row.artifacts
                            .entry(event.index)
                            .or_insert_with(|| ArtifactState {
                                filename: sanitize(event.filename),
                                bytes: 0,
                                total: None,
                                done: false,
                            });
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
                            row.segments
                                .entry(event.index)
                                .and_modify(|(_, previous)| *previous = segments)
                                .or_insert_with(|| (sanitize(event.filename), segments));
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
                                if row.artifacts.values().all(|artifact| artifact.done) {
                                    row.bar.disable_steady_tick();
                                    row.bar.set_style(self.inner.waiting_style.clone());
                                }
                                row.bar
                                    .set_message(row.active_line(palette, layout, max_label, true));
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
                } else if let Some(row) = rows.fetch.get_mut(&key)
                    && !row.committed
                {
                    row.segments.remove(&event.index);
                    if row.settled(event.index) {
                        let size = size_text(row.bytes);
                        let line = batch_success_line(
                            palette,
                            self.layout(max_label),
                            &row.label,
                            &row.version,
                            max_label,
                            Some(&size),
                            row.started.map(|started| started.elapsed()),
                        );
                        self.commit_fetch(&mut rows, &key, line);
                    } else {
                        if row.artifacts.values().all(|artifact| artifact.done) {
                            row.bar.disable_steady_tick();
                            row.bar.set_style(self.inner.waiting_style.clone());
                        }
                        row.bar.set_message(row.active_line(
                            palette,
                            self.layout(max_label),
                            max_label,
                            false,
                        ));
                    }
                }
            }
            DownloadState::Failed { .. } | DownloadState::Cancelled => {
                let reason = match event.state {
                    DownloadState::Failed { reason } => Some(sanitize(reason)),
                    _ => Some("cancelled".to_owned()),
                };
                if dashboard {
                    let line = if let Some(row) = rows.fetch.get_mut(&key)
                        && !row.committed
                    {
                        row.committed = true;
                        Some(batch_failure_line(
                            palette,
                            self.layout(max_label),
                            &row.label,
                            &row.version,
                            max_label,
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
                    let line = batch_failure_line(
                        palette,
                        self.layout(max_label),
                        &row.label,
                        &row.version,
                        max_label,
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
                let elapsed = rows.dashboard.started.map(|started| {
                    let duration = started.elapsed();
                    if duration.as_secs() < 60 {
                        format!("{:.1}s", duration.as_secs_f64())
                    } else {
                        rate::duration_text(duration)
                    }
                });
                let cols = self.layout(max_label).columns(max_label);
                let target_width = cols.bar.map_or(cols.width, |bar| {
                    (INDENT + cols.label + LABEL_GAP + bar + DETAIL_GAP + cols.stats.cells())
                        .min(cols.width)
                });
                let mut line = format!("  {} {}", palette.wrap(Style::new().green(), "✔"), summary);
                if let Some(elapsed) = elapsed {
                    let left_width = console::measure_text_width(&line);
                    let right_width = console::measure_text_width(&elapsed);
                    if left_width + 2 + right_width <= target_width {
                        line.push_str(&" ".repeat(target_width - left_width - right_width));
                        line.push_str(&palette.dim(&elapsed));
                    } else if left_width + 2 + right_width <= cols.width {
                        line.push_str("  ");
                        line.push_str(&palette.dim(&elapsed));
                    }
                }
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
        let mut committed = Vec::new();
        for row in rows
            .fetch
            .values_mut()
            .filter(|row| row.downloads == 0 && !row.committed)
        {
            let line = batch_success_line(
                palette,
                self.layout(max_label),
                &row.label,
                &row.version,
                max_label,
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
                let status = if running {
                    hook_label(phase)
                } else if matches!(
                    phase,
                    dokan_core::HookPhase::PreUninstall
                        | dokan_core::HookPhase::Uninstaller
                        | dokan_core::HookPhase::PostUninstall
                ) {
                    "removing"
                } else {
                    "installing"
                };
                self.live_update_locked(&rows, &super::live::LiveId::Named(key), status, None);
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
                    self.hook_report(hooks);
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
                    Ok(Some(output)) => self.process_output(output, true),
                    Ok(None) => (),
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

    /// Print failed hook rows, verbose hook timings and all hook output lines.
    pub(super) fn hook_report(&self, hooks: Vec<HookRow>) {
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
            if !hook.succeeded || verbose {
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
            for (text, truncated) in hook.output {
                for line in text.split('\n') {
                    let marker = self.inner.palette.dim("│");
                    let text = self
                        .inner
                        .palette
                        .dim(&sanitize(line.trim_end_matches('\r')));
                    self.message(&format!("    {marker} {text}"));
                }
                if truncated {
                    let marker = self.inner.palette.dim("│");
                    let warning = self.inner.palette.dim("warning: hook output was truncated");
                    self.message(&format!("    {marker} {warning}"));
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
