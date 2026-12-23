use std::collections::BTreeMap;

use dokan_core::DownloadSegments;

use super::{columns::Stats, layout::BatchGauge, rate::Rate, *};

pub(super) struct FetchRow {
    pub(super) bar: ProgressBar,
    pub(super) label: String,
    pub(super) version: String,
    /// usize::MAX commits on any Complete when batch sizes are unknown.
    pub(super) downloads: usize,
    /// Fully cached artifact count, used for the shared committed column text.
    pub(super) cached: usize,
    pub(super) started: Option<Instant>,
    pub(super) artifacts: HashMap<usize, (u64, Option<u64>, bool)>,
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
            artifacts: HashMap::new(),
            segments: BTreeMap::new(),
            bytes: 0,
            total: None,
            rate: Rate::default(),
            committed: false,
        }
    }

    /// Count a terminal transfer and report whether its whole package settled.
    fn settled(&mut self, index: usize) -> bool {
        let entry = self.artifacts.entry(index).or_insert((0, None, false));
        entry.2 = true;
        self.downloads == usize::MAX
            || self.artifacts.values().filter(|(_, _, done)| *done).count() == self.downloads
    }

    /// Sum absolute per-artifact snapshots and keep unknown totals unset.
    fn aggregate(&self) -> (u64, Option<u64>) {
        let bytes = self.artifacts.values().map(|(bytes, _, _)| bytes).sum();
        let total = if self.artifacts.values().all(|(_, total, _)| total.is_some()) {
            Some(
                self.artifacts
                    .values()
                    .map(|(_, total, _)| total.unwrap_or(0))
                    .sum(),
            )
        } else {
            None
        };
        (bytes, total)
    }

    /// Keep the aggregate counter and render one labelled gauge per split artifact.
    fn active_line(&self, palette: Palette, layout: RowLayout, max_label: usize) -> String {
        let cols = layout.columns(max_label);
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
    /// Materialize ordered waiting rows once, after every package label is known.
    /// Waiting and cache-only rows have no ticker threads or animated spinner.
    pub(super) fn prepare_fetch(&self, rows: &mut Rows) {
        if rows.fetch_ready {
            return;
        }
        rows.fetch_ready = true;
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
        let key = match event.package {
            Some(package) => sanitize(package),
            None => format!("#{} {}", event.index, sanitize(event.filename)),
        };
        match event.state {
            DownloadState::Started => {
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
                    if row.artifacts.values().all(|(_, _, done)| *done) {
                        row.bar.set_style(self.inner.active_style.clone());
                        row.bar.enable_steady_tick(TICK_INTERVAL);
                    }
                    row.artifacts.entry(event.index).or_default();
                    let line = row.active_line(palette, self.layout(max_label), max_label);
                    row.bar.set_message(line);
                }
            }
            DownloadState::Receiving { .. } | DownloadState::ReceivingSegments { .. } => {
                if let Some(row) = rows.fetch.get_mut(&key)
                    && !row.committed
                {
                    let (bytes, total) = match event.state {
                        DownloadState::Receiving { bytes, total } => {
                            if row.segments.remove(&event.index).is_some() {
                                row.artifacts.entry(event.index).or_default().1 = None;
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
                    let entry = row.artifacts.entry(event.index).or_default();
                    entry.0 = bytes;
                    entry.1 = entry.1.or(total);
                    let (bytes, total) = row.aggregate();
                    row.bytes = bytes;
                    row.total = total;
                    row.rate.sample(Instant::now(), row.bytes);
                    let line = row.active_line(palette, self.layout(max_label), max_label);
                    row.bar.set_message(line);
                }
            }
            DownloadState::Complete => {
                if let Some(row) = rows.fetch.get_mut(&key)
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
                        if row.artifacts.values().all(|(_, _, done)| *done) {
                            row.bar.disable_steady_tick();
                            row.bar.set_style(self.inner.waiting_style.clone());
                        }
                        row.bar.set_message(row.active_line(
                            palette,
                            self.layout(max_label),
                            max_label,
                        ));
                    }
                }
            }
            DownloadState::Failed { .. } | DownloadState::Cancelled => {
                if let Some(row) = rows.fetch.get_mut(&key)
                    && !row.committed
                {
                    let reason = match event.state {
                        DownloadState::Failed { reason } => Some(sanitize(reason)),
                        _ => Some("cancelled".to_owned()),
                    };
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
    }
    /// Commit cache-only rows at the installing boundary so their columns match
    /// every later label. The caller guarantees the announcement pass is over.
    pub(super) fn commit_cached(&self) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.prepare_fetch(&mut rows);
        let palette = self.inner.palette;
        let max_label = rows.max_label;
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
                self.live_start_locked(
                    &mut rows,
                    super::live::LiveId::Named(key.clone()),
                    &key,
                    version,
                    &format!("updating {} -> {}", sanitize(previous), sanitize(version)),
                    live::LiveFormat::PackageBatch,
                );
                if let Some(row) = rows.live.get_mut(&super::live::LiveId::Named(key.clone())) {
                    row.completion_detail =
                        Some(format!("{} -> {}", sanitize(previous), sanitize(version)));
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
                rows.max_label = rows.max_label.max(label_width(name, version));
                let line = batch_success_line(
                    self.inner.palette,
                    self.layout(rows.max_label),
                    &sanitize(name),
                    &sanitize(version),
                    rows.max_label,
                    Some("already installed"),
                    None,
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
                    self.settle_install(&mut rows, &key, outcome);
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
                rows.active_package = Some(key);
            }
            InstallPackageEvent::RemovalReport { name, result } => {
                if !rows.reported.insert(PathBuf::from(name)) && rows.active_package.is_none() {
                    return;
                }
                let key = rows.active_package.take().unwrap_or_else(|| sanitize(name));
                let outcome = result
                    .as_ref()
                    .map(|_| ())
                    .map_err(|error| error.progress_reason().or(Some("failed")));
                self.settle_install(&mut rows, &key, outcome);
                self.preserve_finished(&mut rows);
                drop(rows);
                match result {
                    Ok(Some(output)) => self.process_output(output, true),
                    Ok(None) => (),
                    Err(error) => self.operation_error(None, error),
                }
            }
            InstallPackageEvent::Removed { name } => {
                self.settle_install(&mut rows, &key_of(name), Ok(()))
            }
            InstallPackageEvent::Installed { name } => {
                self.settle_install(&mut rows, &key_of(name), Ok(()));
            }
            InstallPackageEvent::Failed { name, reason } => {
                self.settle_install(&mut rows, &key_of(name), Err(reason));
            }
        }
    }

    /// Print hook results after the package row is committed and before its output.
    pub(super) fn hook_report(&self, hooks: Vec<HookRow>) {
        let max_label = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .max_label;
        for hook in hooks {
            let mark = if hook.succeeded {
                self.inner.palette.wrap(Style::new().green(), "✔")
            } else {
                self.inner.palette.wrap(Style::new().red(), "✘")
            };
            let elapsed = hook
                .elapsed
                .map(|duration| {
                    self.inner
                        .palette
                        .dim(&format!("{:.0}ms", duration.as_secs_f64() * 1000.0))
                })
                .unwrap_or_default();
            let hook_label = hook_label(hook.phase);
            let hook_layout = RowLayout::new(
                max_label.saturating_sub(2),
                (self.inner.width)().saturating_sub(2),
            );
            let line = hook_layout.batch_line(
                self.inner.palette,
                hook_label,
                "",
                max_label.saturating_sub(2),
                None,
                &elapsed,
            );
            self.message(&format!("    {mark} {line}"));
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
        let line = match outcome {
            Err(reason) => batch_failure_line(
                self.inner.palette,
                self.layout(rows.max_label),
                &row.label,
                &row.version,
                rows.max_label,
                reason,
            ),
            Ok(()) => batch_success_line(
                self.inner.palette,
                self.layout(rows.max_label),
                &row.label,
                &row.version,
                rows.max_label,
                row.completion_detail.as_deref(),
                Some(row.bar.elapsed()),
            ),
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
