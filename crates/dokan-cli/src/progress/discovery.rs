//! Keep update discovery editable until its final step count can be committed once.

use indicatif::{ProgressBar, ProgressDrawTarget};

use super::{Progress, output};

#[derive(Default)]
pub(super) struct Discovery {
    records: Vec<Record>,
}

enum Record {
    Heading {
        index: usize,
        label: String,
        bar: ProgressBar,
    },
    Result {
        bar: ProgressBar,
    },
    Detail {
        text: String,
        style: output::BlockStyle,
        columns: usize,
        bar: ProgressBar,
    },
}

impl Record {
    /// Retain each native handle until the mutable group is cleared as one display.
    fn bar(&self) -> &ProgressBar {
        match self {
            Self::Heading { bar, .. } | Self::Result { bar } | Self::Detail { bar, .. } => bar,
        }
    }
}

impl Discovery {
    /// Stop ticking settled bucket/package rows without publishing them ahead of their headings.
    pub(super) fn result(&mut self, bar: ProgressBar, line: String) {
        bar.set_message(line);
        bar.force_draw();
        self.records.push(Record::Result { bar });
    }
}

impl Progress {
    /// Add a static live heading that can acquire a total after update discovery finishes.
    pub(super) fn discovery_step(&self, index: usize, label: &str) {
        if !self.inner.enabled {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let bar = self.inner.multi.add(ProgressBar::new_spinner());
        bar.set_style(self.inner.committed_style.clone());
        bar.set_message(self.step_text(index, "?", label));
        bar.force_draw();
        rows.discovery
            .get_or_insert_with(Discovery::default)
            .records
            .push(Record::Heading {
                index,
                label: label.to_owned(),
                bar,
            });
    }

    /// Keep diagnostics beneath their settled row while earlier discovery headings remain editable.
    pub(super) fn discovery_detail(
        &self,
        text: &str,
        style: output::BlockStyle,
        columns: usize,
    ) -> bool {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(discovery) = &mut rows.discovery else {
            return false;
        };
        if text.is_empty() {
            return true;
        }
        let bar = ProgressBar::new_spinner();
        bar.set_style(self.inner.committed_style.clone());
        let bar = match discovery.records.last() {
            Some(previous) => self.inner.multi.insert_after(previous.bar(), bar),
            None => self.inner.multi.add(bar),
        };
        bar.set_message(output::render_detail(text, style, columns));
        bar.force_draw();
        discovery.records.push(Record::Detail {
            text: text.to_owned(),
            style,
            columns,
            bar,
        });
        true
    }

    /// Replace the live group with finalized history, preserving row and diagnostic order.
    pub(crate) fn resolve_discovery_total(&self, total: usize) {
        let discovery = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .discovery
            .take();
        let Some(discovery) = discovery else {
            return;
        };
        {
            let mut output = self
                .inner
                .output
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            output.clear_live(&self.inner.multi);
        }
        self.inner
            .multi
            .set_draw_target(ProgressDrawTarget::hidden());
        for record in &discovery.records {
            self.inner.multi.remove(record.bar());
        }
        self.inner.multi.set_draw_target((self.inner.target)());
        let total = total.to_string();
        for record in discovery.records {
            match record {
                Record::Heading { index, label, .. } => {
                    self.message(&self.step_text(index, &total, &label))
                }
                Record::Result { bar } => self.message(&bar.message()),
                Record::Detail {
                    text,
                    style,
                    columns,
                    ..
                } => {
                    self.inner
                        .output
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .raw(&self.inner.multi, text.as_bytes(), true, style, columns);
                }
            }
        }
    }

    /// Interrupted discovery commits only the steps that were actually reached.
    pub(super) fn finish_discovery(&self) {
        let total = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .discovery
            .as_ref()
            .and_then(|discovery| {
                discovery
                    .records
                    .iter()
                    .filter_map(|record| match record {
                        Record::Heading { index, .. } => Some(*index),
                        _ => None,
                    })
                    .max()
            });
        if let Some(total) = total {
            self.resolve_discovery_total(total);
        }
    }
}
