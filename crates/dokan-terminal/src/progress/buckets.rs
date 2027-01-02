use super::*;

/// Clone stages sharing one live row until checkout starts.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum BucketPhase {
    Connecting,
    Receiving,
    Indexing,
    Deltas,
    Checkout,
}
/// One bucket clone observation mapped to a single terminal row.
pub(super) struct BucketRow {
    pub(super) bar: ProgressBar,
    /// Whether the bar already joined the multi and can render.
    pub(super) attached: bool,
    pub(super) started: Instant,
    pub(super) bytes: u64,
    /// Whether the checkout step heading already printed for this row.
    pub(super) checkout_step: bool,
    /// Checked-out file total from the latest checkout event.
    pub(super) files: usize,
    /// Phase this row's gauge currently renders.
    pub(super) phase: BucketPhase,
    /// Whether this row currently uses the live elapsed timer template.
    pub(super) timed: bool,
}

impl Progress {
    /// Keep clone stages on one live row and attach checkout below its heading.
    pub(super) fn on_bucket(&self, name: &str, event: BucketEvent) {
        let (worked, total, text, bytes, phase) = match event {
            BucketEvent::Connecting => (0, 0, "connecting".to_owned(), 0, BucketPhase::Connecting),
            BucketEvent::Receiving {
                received,
                total,
                bytes,
            } => {
                let text = if total > 0 {
                    format!("receiving {received}/{total}")
                } else {
                    format!("receiving {received}")
                };
                (received, total, text, bytes, BucketPhase::Receiving)
            }
            BucketEvent::Indexing { indexed, total } => (
                indexed,
                total,
                format!("indexing {indexed}/{total}"),
                0,
                BucketPhase::Indexing,
            ),
            BucketEvent::Deltas { resolved, total } => (
                resolved,
                total,
                format!("deltas {resolved}/{total}"),
                0,
                BucketPhase::Deltas,
            ),
            BucketEvent::Validating { entries, bytes, .. } => (
                entries,
                0,
                format!("checking {entries} entries"),
                bytes,
                BucketPhase::Deltas,
            ),
            BucketEvent::Checkout { completed, total } => (
                completed,
                total,
                format!("checkout {completed}/{total}"),
                0,
                BucketPhase::Checkout,
            ),
        };
        // Heading choices and row rotation happen under the rows lock, while the
        // heading itself prints after it drops, since heading() takes the same lock.
        let heading = {
            let mut rows = self
                .inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let mut heading = None;
            let mut row = rows.bucket.remove(name);
            match row.as_mut() {
                Some(existing) if phase == BucketPhase::Checkout && !existing.checkout_step => {
                    existing.checkout_step = true;
                    heading = Some("Checking out bucket");
                    // Like install's fetch section, commit the transfer row so its
                    // ✔ line stays under the clone step. The checkout row starts
                    // detached and joins the multi after this event's heading
                    // reaches the terminal record.
                    let finished = std::mem::replace(
                        existing,
                        BucketRow {
                            bar: ProgressBar::hidden(),
                            attached: false,
                            started: Instant::now(),
                            bytes: 0,
                            checkout_step: true,
                            files: 0,
                            phase: BucketPhase::Checkout,
                            timed: false,
                        },
                    );
                    let width = console::measure_text_width(name);
                    let layout = self.layout(width);
                    let cols = layout.install_columns(width, 0);
                    let line = batch_success_line(
                        self.inner.palette,
                        layout,
                        cols,
                        name,
                        "",
                        Some(&size_text(finished.bytes)),
                        Some(finished.started.elapsed()),
                    );
                    finished.bar.disable_steady_tick();
                    finished.bar.set_style(self.inner.committed_style.clone());
                    finished.bar.finish_with_message(line);
                    rows.finished.push(finished.bar);
                    rows.detail_under_heading = false;
                }
                Some(existing)
                    if existing.phase == BucketPhase::Connecting
                        && phase != BucketPhase::Connecting =>
                {
                    existing.phase = phase;
                    heading = Some("Cloning bucket");
                }
                Some(existing) if phase > existing.phase => {
                    // Keep the same ticking handle through all transfer stages.
                    existing.phase = phase;
                }
                None => {
                    let label = match phase {
                        BucketPhase::Connecting => "Connecting to bucket",
                        BucketPhase::Checkout => "Checking out bucket",
                        _ => "Cloning bucket",
                    };
                    heading = Some(label);
                    row = Some(BucketRow {
                        bar: self.new_bar(),
                        attached: true,
                        started: Instant::now(),
                        bytes: 0,
                        checkout_step: false,
                        files: 0,
                        phase,
                        timed: false,
                    });
                }
                _ => {}
            }
            if let Some(existing) = row.as_mut() {
                existing.bytes = bytes.max(existing.bytes);
                if phase == BucketPhase::Checkout {
                    existing.files = total;
                }
                let width = console::measure_text_width(name);
                let layout = self.layout(width);
                let gauge = (total > 0).then_some((worked as u64, total as u64));
                let line = layout.bucket_live_line(
                    self.inner.palette,
                    name,
                    width,
                    gauge,
                    &self.inner.palette.dim(&text),
                );
                let (line, timed) = layout.reserve_live_timer(line);
                // A new checkout row attaches below its heading before this
                // callback returns, even if no further callback arrives.
                if !existing.attached && heading.is_none() {
                    self.settle_phase_locked(&mut rows);
                    self.preserve_finished(&mut rows);
                    existing.timed = timed;
                    existing.bar.set_message(line);
                    self.attach_bucket_bar(existing);
                } else if !existing.attached {
                    existing.timed = timed;
                    existing.bar.set_message(line);
                } else {
                    self.set_live_bar(&existing.bar, &mut existing.timed, line, timed);
                }
            }
            rows.bucket
                .insert(name.to_owned(), row.expect("row exists"));
            heading
        };
        if let Some(label) = heading {
            self.heading(label);
            let mut rows = self
                .inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(row) = rows.bucket.get_mut(name)
                && !row.attached
            {
                self.attach_bucket_bar(row);
            }
        }
    }
    /// Attach the existing row without discarding its prepared phase message.
    pub(super) fn attach_bucket_bar(&self, row: &mut BucketRow) {
        let style = if row.timed {
            &self.inner.timed_active_style
        } else {
            &self.inner.active_style
        };
        row.bar.set_style(style.clone());
        row.bar = self.inner.multi.add(row.bar.clone());
        row.bar.enable_steady_tick(TICK_INTERVAL);
        row.bar.force_draw();
        row.attached = true;
    }
}
