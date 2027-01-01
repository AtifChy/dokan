use std::time::Duration;

use console::Style;

use super::{Palette, sanitize};

/// Batch actions select wording and units without encoding presentation in callers.
#[derive(Clone, Copy)]
pub enum BatchAction {
    Install,
    Remove,
    UpdateBuckets,
    UpdatePackages,
    Download,
    Clean,
    ClearCache,
}

impl BatchAction {
    /// Keep past tense, infinitive and countable noun together for each action.
    fn words(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Install => ("Installed", "install", "package"),
            Self::Remove => ("Removed", "remove", "package"),
            Self::UpdateBuckets => ("Updated", "update", "bucket"),
            Self::UpdatePackages => ("Updated", "update", "package"),
            Self::Download => ("Downloaded", "download", "artifact"),
            Self::Clean => ("Cleaned", "clean", "package"),
            Self::ClearCache => ("Cleared", "clear", "cache"),
        }
    }
}

/// Single-bucket changes keep their subject visible on both success and failure.
#[derive(Clone, Copy)]
pub enum BucketChange {
    Add,
    Remove,
}

/// Format session durations with one decimal under one minute and compact units above.
pub(super) fn elapsed_text(elapsed: Duration) -> String {
    if elapsed.as_secs() < 60 {
        format!("{:.1}s", elapsed.as_secs_f64())
    } else {
        super::rate::duration_text(elapsed)
    }
}

/// Final outcomes borrow names and receive actual counts from completed command work.
#[derive(Clone, Copy)]
pub enum Outcome<'a> {
    CheckUpdates {
        available: usize,
        unknown: usize,
        failed: usize,
        skipped: usize,
        buckets_failed: usize,
        buckets_outdated: usize,
    },
    Update {
        updated: usize,
        installed: usize,
        failed: usize,
        buckets_failed: usize,
    },
    Install {
        installed: usize,
        reused: usize,
        failed: usize,
    },
    Batch {
        action: BatchAction,
        succeeded: usize,
        failed: usize,
    },
    Bucket {
        change: BucketChange,
        name: &'a str,
        succeeded: bool,
    },
    CacheRm {
        all: bool,
        checked_files: usize,
        unverified_files: usize,
        references: usize,
        bytes: u64,
    },
    Cleanup {
        packages: usize,
        cache_files: usize,
        cache_references: usize,
        bytes: u64,
    },
    Failed(BatchAction),
    NoBuckets,
    BucketsFresh {
        count: usize,
    },
    Sources,
    SelfUpdate(Option<&'a str>),
}

impl Outcome<'_> {
    /// Share incomplete-check wording between the live footer and plain output.
    pub fn incomplete_check_wording(self) -> Option<String> {
        let Self::CheckUpdates {
            failed,
            skipped,
            buckets_failed,
            ..
        } = self
        else {
            return None;
        };
        let details = [
            (failed, "check failed", "checks failed"),
            (buckets_failed, "bucket failed", "buckets failed"),
            (skipped, "app skipped", "apps skipped"),
        ]
        .into_iter()
        .filter(|(count, ..)| *count > 0)
        .map(|(count, one, many)| {
            let detail = if count == 1 { one } else { many };
            format!("{count} {detail}")
        })
        .collect::<Vec<_>>();
        (!details.is_empty()).then(|| format!("Update check incomplete ({})", details.join(", ")))
    }

    /// Reporting failures must not turn completed operations into a success footer.
    pub(super) fn reporting_failed(self) -> Self {
        match self {
            Self::CheckUpdates {
                failed: 0,
                skipped: 0,
                buckets_failed: 0,
                buckets_outdated: 0,
                ..
            } => Self::Failed(BatchAction::UpdatePackages),
            Self::Update {
                failed: 0,
                buckets_failed: 0,
                ..
            } => Self::Failed(BatchAction::UpdatePackages),
            Self::Install { failed: 0, .. } => Self::Failed(BatchAction::Install),
            Self::Batch {
                action, failed: 0, ..
            } => Self::Failed(action),
            Self::Bucket { change, name, .. } => Self::Bucket {
                change,
                name,
                succeeded: false,
            },
            Self::CacheRm { .. } => Self::Failed(BatchAction::ClearCache),
            Self::Cleanup { .. } => Self::Failed(BatchAction::Clean),
            Self::NoBuckets => Self::Failed(BatchAction::UpdateBuckets),
            Self::Sources => Self::Failed(BatchAction::UpdateBuckets),
            Self::SelfUpdate(_) => Self::SelfUpdate(None),
            _ => self,
        }
    }

    /// Render one compact outcome after all rows and diagnostics have settled.
    pub(super) fn line(self, palette: Palette, elapsed: Duration) -> String {
        if let Self::CheckUpdates {
            available,
            unknown,
            buckets_outdated,
            ..
        } = self
        {
            let incomplete = self.incomplete_check_wording();
            if available == 0 && unknown == 0 && buckets_outdated == 0 && incomplete.is_none() {
                return format!(
                    "{} {}",
                    palette.wrap(Style::new().green(), "Everything is up to date"),
                    palette.dim(&format!("in {}", elapsed_text(elapsed)))
                );
            }
            let message = if available == 0 && unknown == 0 {
                incomplete
                    .as_deref()
                    .unwrap_or("No available updates")
                    .to_owned()
            } else if available == 0 {
                format!("No known updates ({unknown} freshness unknown)")
            } else {
                format!(
                    "Found {available} available update{}",
                    if available == 1 { "" } else { "s" }
                )
            };
            let message = if available > 0 && unknown > 0 {
                format!("{message} ({unknown} freshness unknown)")
            } else {
                message
            };
            let message = if buckets_outdated > 0 {
                format!(
                    "{message} ({} bucket{} out of date)",
                    buckets_outdated,
                    if buckets_outdated == 1 { "" } else { "s" }
                )
            } else {
                message
            };
            let style = if incomplete.is_some() {
                Style::new().red()
            } else {
                Style::new().green()
            };
            let message = match incomplete {
                Some(incomplete) if available > 0 || unknown > 0 => {
                    format!("{message}. {incomplete}")
                }
                _ => message,
            };
            return format!(
                "{} {}",
                palette.wrap(style, &message),
                palette.dim(&format!("in {}", elapsed_text(elapsed)))
            );
        }
        if let Self::Update {
            updated,
            installed,
            failed,
            buckets_failed,
        } = self
        {
            let style = if failed > 0 || buckets_failed > 0 {
                Style::new().red()
            } else {
                Style::new().green()
            };
            let wording = update_wording(updated, installed, failed, buckets_failed);
            return format!(
                "{} {}",
                palette.wrap(style, &wording),
                palette.dim(&format!("in {}", elapsed_text(elapsed)))
            );
        }
        if let Self::Install {
            installed,
            reused,
            failed,
        } = self
        {
            let line = Self::Batch {
                action: BatchAction::Install,
                succeeded: installed,
                failed,
            }
            .line(palette, elapsed);
            return if reused == 0 {
                line
            } else {
                format!("{line} ({reused} already installed)")
            };
        }
        if let Self::CacheRm {
            all,
            checked_files,
            unverified_files,
            references,
            bytes,
        } = self
        {
            let elapsed = elapsed_text(elapsed);
            let message = if checked_files == 0 && unverified_files == 0 && references == 0 {
                if all {
                    "Cache is already empty".to_owned()
                } else {
                    "No cached downloads matched".to_owned()
                }
            } else if all {
                "Cleared cache".to_owned()
            } else {
                let total_files = checked_files + unverified_files;
                let base = if total_files > 0 {
                    format!(
                        "Removed {total_files} file{}",
                        if total_files == 1 { "" } else { "s" }
                    )
                } else {
                    format!(
                        "Removed {references} cached reference{}",
                        if references == 1 { "" } else { "s" }
                    )
                };
                if bytes > 0 {
                    format!("{base} · {} freed", super::size_text(bytes))
                } else {
                    base
                }
            };
            return format!(
                "{} {}",
                palette.wrap(Style::new().green(), &message),
                palette.dim(&format!("in {elapsed}"))
            );
        }
        if let Self::Cleanup {
            packages,
            cache_files,
            cache_references,
            bytes,
        } = self
        {
            let wording = cleanup_wording(packages, cache_files, cache_references, bytes);
            return format!(
                "{} {}",
                palette.wrap(Style::new().green(), &wording),
                palette.dim(&format!("in {}", elapsed_text(elapsed)))
            );
        }
        let elapsed = elapsed_text(elapsed);
        let (wording, failed, partial) = match self {
            Self::CheckUpdates { .. }
            | Self::Install { .. }
            | Self::Update { .. }
            | Self::CacheRm { .. }
            | Self::Cleanup { .. } => {
                unreachable!("specialized summaries return before batch wording")
            }
            Self::Batch {
                action,
                succeeded,
                failed,
            } => {
                let failed_any = failed > 0;
                (
                    batch_wording(action, succeeded, failed),
                    failed_any,
                    (failed_any && succeeded > 0).then_some(failed),
                )
            }
            Self::Bucket {
                change,
                name,
                succeeded,
            } => {
                let (past, verb) = match change {
                    BucketChange::Add => ("Added", "add"),
                    BucketChange::Remove => ("Removed", "remove"),
                };
                let name = sanitize(name);
                let wording = if succeeded {
                    format!("{past} bucket '{name}'")
                } else {
                    format!("Failed to {verb} bucket '{name}'")
                };
                (wording, !succeeded, None)
            }
            Self::Failed(action) => {
                let (_, verb, noun) = action.words();
                (format!("Failed to {verb} {noun}s"), true, None)
            }
            Self::NoBuckets => {
                return format!(
                    "No managed buckets to update {}",
                    palette.dim(&format!("({elapsed})"))
                );
            }
            Self::BucketsFresh { count } => {
                let message = if count == 1 {
                    "Bucket synced recently (use --force to refresh)"
                } else {
                    "All buckets synced recently (use --force to refresh)"
                };
                return format!(
                    "{} {}",
                    palette.wrap(Style::new().green(), message),
                    palette.dim(&format!("in {elapsed}"))
                );
            }
            Self::Sources => ("Source refresh finished".to_owned(), false, None),
            Self::SelfUpdate(Some(message)) => (sanitize(message), false, None),
            Self::SelfUpdate(None) => ("Self-update reporting failed".to_owned(), true, None),
        };
        let style = if failed {
            Style::new().red()
        } else {
            Style::new().green()
        };
        let mut line = format!(
            "{} {}",
            palette.wrap(style, &wording),
            palette.dim(&format!("in {elapsed}"))
        );
        if let Some(failed) = partial {
            line.push_str(&palette.wrap(Style::new().red(), &format!(" ({failed} failed)")));
        }
        line
    }
}

/// Compact interactive detail line for `cache rm --all`.
pub fn cache_rm_detail(
    checked_files: usize,
    unverified_files: usize,
    references: usize,
    bytes: u64,
) -> String {
    let mut parts = Vec::new();
    if checked_files > 0 {
        parts.push(format!(
            "{checked_files} cached file{}",
            if checked_files == 1 { "" } else { "s" }
        ));
    }
    if unverified_files > 0 {
        parts.push(format!("{unverified_files} unverified"));
    }
    if checked_files == 0 && unverified_files == 0 && references > 0 {
        parts.push(format!(
            "{references} cached reference{}",
            if references == 1 { "" } else { "s" }
        ));
    }
    if bytes > 0 {
        parts.push(format!("{} freed", super::size_text(bytes)));
    }
    parts.join(" · ")
}

/// Plain redirected summary line for `cache rm`.
pub fn cache_rm_plain(
    all: bool,
    checked_files: usize,
    unverified_files: usize,
    references: usize,
    bytes: u64,
) -> String {
    if checked_files == 0 && unverified_files == 0 && references == 0 {
        return if all {
            "Cache is already empty".to_owned()
        } else {
            "No cached downloads matched".to_owned()
        };
    }
    let mut items = Vec::new();
    if checked_files > 0 {
        items.push(format!(
            "{checked_files} cached file{}",
            if checked_files == 1 { "" } else { "s" }
        ));
    }
    if unverified_files > 0 {
        items.push(format!(
            "{unverified_files} unverified download{}",
            if unverified_files == 1 { "" } else { "s" }
        ));
    }
    if checked_files == 0 && unverified_files == 0 && references > 0 {
        items.push(format!(
            "{references} cached reference{}",
            if references == 1 { "" } else { "s" }
        ));
    }
    let items = items.join(" and ");
    if bytes > 0 {
        format!("Removed {items} ({} freed)", super::size_text(bytes))
    } else {
        format!("Removed {items}")
    }
}

/// Shared wording for interactive and redirected cleanup summaries.
pub fn cleanup_wording(
    packages: usize,
    cache_files: usize,
    cache_references: usize,
    bytes: u64,
) -> String {
    if packages == 0 && cache_files == 0 && cache_references == 0 {
        return "Everything is already clean".to_owned();
    }
    let mut parts = Vec::new();
    if packages > 0 {
        parts.push(format!(
            "{packages} package{}",
            if packages == 1 { "" } else { "s" }
        ));
    }
    if cache_files > 0 {
        parts.push(format!(
            "{cache_files} cached file{}",
            if cache_files == 1 { "" } else { "s" }
        ));
    } else if cache_references > 0 {
        parts.push(format!(
            "{cache_references} cached reference{}",
            if cache_references == 1 { "" } else { "s" }
        ));
    }
    let parts = parts.join(" and ");
    if bytes > 0 {
        format!("Cleaned {parts} · {} freed", super::size_text(bytes))
    } else {
        format!("Cleaned {parts}")
    }
}

/// Plain batch wording shared by interactive summaries and redirected output.
pub fn batch_wording(action: BatchAction, succeeded: usize, failed: usize) -> String {
    let (past, verb, noun) = action.words();
    let total = succeeded + failed;
    let subject = format!("{noun}{}", if total == 1 { "" } else { "s" });
    if failed == 0 {
        format!("{past} {succeeded} {subject}")
    } else if succeeded == 0 {
        format!("Failed to {verb} {failed} {subject}")
    } else {
        format!("{past} {succeeded} of {total} {subject}")
    }
}

/// Summarize only work that happened, omitting zero counts and unchanged packages.
pub fn update_wording(
    updated: usize,
    installed: usize,
    failed: usize,
    buckets_failed: usize,
) -> String {
    let plural = |count: usize, one: &'static str, many: &'static str| {
        if count == 1 { one } else { many }
    };
    let mut wording = if updated > 0 {
        format!(
            "Updated {updated} {}",
            plural(updated, "package", "packages")
        )
    } else if installed > 0 {
        format!(
            "Installed {installed} {}",
            plural(installed, "dependency", "dependencies")
        )
    } else if failed > 0 {
        format!(
            "Failed to update {failed} {}",
            plural(failed, "package", "packages")
        )
    } else {
        "Everything is up to date".to_owned()
    };
    let mut notes = Vec::new();
    if updated > 0 && installed > 0 {
        notes.push(format!(
            "{installed} new {}",
            plural(installed, "dependency", "dependencies")
        ));
    }
    if failed > 0 && (updated > 0 || installed > 0) {
        notes.push(format!("{failed} failed"));
    }
    // Bucket refreshes run before package work and keep their own noun in the summary.
    if buckets_failed > 0 {
        notes.push(format!(
            "{buckets_failed} {} failed",
            plural(buckets_failed, "bucket", "buckets")
        ));
    }
    if !notes.is_empty() {
        wording = format!("{wording} ({})", notes.join(", "));
    }
    wording
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Summary wording covers real counts, partial completion and missing count information.
    #[test]
    fn outcomes_render_actions_counts_and_compact_elapsed_time() {
        let palette = Palette { colors: false };
        for (outcome, expected) in [
            (
                Outcome::SelfUpdate(Some("Updated Dokan to 1.2.3")),
                "Updated Dokan to 1.2.3 in 2.4s",
            ),
            (
                Outcome::SelfUpdate(Some("Dokan is up to date")).reporting_failed(),
                "Self-update reporting failed in 2.4s",
            ),
            (
                Outcome::Batch {
                    action: BatchAction::Install,
                    succeeded: 1,
                    failed: 0,
                },
                "Installed 1 package in 2.4s",
            ),
            (
                Outcome::Batch {
                    action: BatchAction::Install,
                    succeeded: 4,
                    failed: 0,
                },
                "Installed 4 packages in 2.4s",
            ),
            (
                Outcome::Batch {
                    action: BatchAction::Remove,
                    succeeded: 4,
                    failed: 0,
                },
                "Removed 4 packages in 2.4s",
            ),
            (
                Outcome::Batch {
                    action: BatchAction::UpdateBuckets,
                    succeeded: 1,
                    failed: 0,
                },
                "Updated 1 bucket in 2.4s",
            ),
            (
                Outcome::Batch {
                    action: BatchAction::UpdateBuckets,
                    succeeded: 2,
                    failed: 0,
                },
                "Updated 2 buckets in 2.4s",
            ),
            (
                Outcome::Batch {
                    action: BatchAction::Install,
                    succeeded: 2,
                    failed: 1,
                },
                "Installed 2 of 3 packages in 2.4s (1 failed)",
            ),
            (
                Outcome::Batch {
                    action: BatchAction::Remove,
                    succeeded: 1,
                    failed: 2,
                },
                "Removed 1 of 3 packages in 2.4s (2 failed)",
            ),
            (
                Outcome::Batch {
                    action: BatchAction::UpdateBuckets,
                    succeeded: 1,
                    failed: 1,
                },
                "Updated 1 of 2 buckets in 2.4s (1 failed)",
            ),
            (
                Outcome::Batch {
                    action: BatchAction::Install,
                    succeeded: 0,
                    failed: 1,
                },
                "Failed to install 1 package in 2.4s",
            ),
            (
                Outcome::Batch {
                    action: BatchAction::Remove,
                    succeeded: 0,
                    failed: 4,
                },
                "Failed to remove 4 packages in 2.4s",
            ),
            (
                Outcome::Batch {
                    action: BatchAction::UpdateBuckets,
                    succeeded: 0,
                    failed: 2,
                },
                "Failed to update 2 buckets in 2.4s",
            ),
            (
                Outcome::Bucket {
                    change: BucketChange::Add,
                    name: "extras",
                    succeeded: true,
                },
                "Added bucket 'extras' in 2.4s",
            ),
            (
                Outcome::Bucket {
                    change: BucketChange::Remove,
                    name: "extras",
                    succeeded: true,
                },
                "Removed bucket 'extras' in 2.4s",
            ),
            (
                Outcome::Bucket {
                    change: BucketChange::Add,
                    name: "extras",
                    succeeded: false,
                },
                "Failed to add bucket 'extras' in 2.4s",
            ),
            (
                Outcome::Bucket {
                    change: BucketChange::Remove,
                    name: "extras",
                    succeeded: false,
                },
                "Failed to remove bucket 'extras' in 2.4s",
            ),
            (
                Outcome::Update {
                    updated: 2,
                    installed: 0,
                    failed: 0,
                    buckets_failed: 0,
                },
                "Updated 2 packages in 2.4s",
            ),
            (
                Outcome::Update {
                    updated: 2,
                    installed: 1,
                    failed: 0,
                    buckets_failed: 0,
                },
                "Updated 2 packages (1 new dependency) in 2.4s",
            ),
            (
                Outcome::Update {
                    updated: 2,
                    installed: 1,
                    failed: 1,
                    buckets_failed: 0,
                },
                "Updated 2 packages (1 new dependency, 1 failed) in 2.4s",
            ),
            (
                Outcome::Update {
                    updated: 2,
                    installed: 0,
                    failed: 1,
                    buckets_failed: 0,
                },
                "Updated 2 packages (1 failed) in 2.4s",
            ),
            (
                Outcome::Update {
                    updated: 0,
                    installed: 1,
                    failed: 0,
                    buckets_failed: 0,
                },
                "Installed 1 dependency in 2.4s",
            ),
            (
                Outcome::Update {
                    updated: 0,
                    installed: 0,
                    failed: 1,
                    buckets_failed: 0,
                },
                "Failed to update 1 package in 2.4s",
            ),
            (
                Outcome::Update {
                    updated: 0,
                    installed: 0,
                    failed: 2,
                    buckets_failed: 0,
                },
                "Failed to update 2 packages in 2.4s",
            ),
            (
                Outcome::Update {
                    updated: 0,
                    installed: 0,
                    failed: 0,
                    buckets_failed: 0,
                },
                "Everything is up to date in 2.4s",
            ),
            (
                Outcome::CheckUpdates {
                    available: 1,
                    unknown: 0,
                    failed: 0,
                    skipped: 0,
                    buckets_failed: 0,
                    buckets_outdated: 0,
                },
                "Found 1 available update in 2.4s",
            ),
            (
                Outcome::CheckUpdates {
                    available: 2,
                    unknown: 0,
                    failed: 0,
                    skipped: 0,
                    buckets_failed: 0,
                    buckets_outdated: 0,
                },
                "Found 2 available updates in 2.4s",
            ),
            (
                Outcome::CheckUpdates {
                    available: 0,
                    unknown: 0,
                    failed: 0,
                    skipped: 0,
                    buckets_failed: 0,
                    buckets_outdated: 0,
                },
                "Everything is up to date in 2.4s",
            ),
            (
                Outcome::CheckUpdates {
                    available: 0,
                    unknown: 0,
                    failed: 0,
                    skipped: 0,
                    buckets_failed: 0,
                    buckets_outdated: 1,
                },
                "No available updates (1 bucket out of date) in 2.4s",
            ),
            (
                Outcome::CheckUpdates {
                    available: 0,
                    unknown: 0,
                    failed: 0,
                    skipped: 8,
                    buckets_failed: 4,
                    buckets_outdated: 0,
                },
                "Update check incomplete (4 buckets failed, 8 apps skipped) in 2.4s",
            ),
            (
                Outcome::CheckUpdates {
                    available: 1,
                    unknown: 0,
                    failed: 0,
                    skipped: 1,
                    buckets_failed: 1,
                    buckets_outdated: 0,
                },
                "Found 1 available update. Update check incomplete (1 bucket failed, 1 app skipped) in 2.4s",
            ),
            (
                Outcome::Update {
                    updated: 1,
                    installed: 0,
                    failed: 0,
                    buckets_failed: 2,
                },
                "Updated 1 package (2 buckets failed) in 2.4s",
            ),
            (
                Outcome::Update {
                    updated: 1,
                    installed: 0,
                    failed: 1,
                    buckets_failed: 1,
                },
                "Updated 1 package (1 failed, 1 bucket failed) in 2.4s",
            ),
            (
                Outcome::Update {
                    updated: 0,
                    installed: 0,
                    failed: 0,
                    buckets_failed: 1,
                },
                "Everything is up to date (1 bucket failed) in 2.4s",
            ),
            (
                Outcome::Failed(BatchAction::Install),
                "Failed to install packages in 2.4s",
            ),
            (
                Outcome::Failed(BatchAction::Remove),
                "Failed to remove packages in 2.4s",
            ),
            (
                Outcome::Failed(BatchAction::UpdateBuckets),
                "Failed to update buckets in 2.4s",
            ),
            (Outcome::NoBuckets, "No managed buckets to update (2.4s)"),
            (
                Outcome::BucketsFresh { count: 1 },
                "Bucket synced recently (use --force to refresh) in 2.4s",
            ),
            (
                Outcome::BucketsFresh { count: 3 },
                "All buckets synced recently (use --force to refresh) in 2.4s",
            ),
        ] {
            let line = outcome.line(palette, Duration::from_millis(2400));
            assert_eq!(line, expected);
            assert_eq!(line.lines().count(), 1);
            assert!(!line.contains("Done") && !line.contains("Retry with"));
            assert!(!line.contains('\x1b'));
        }
    }

    /// Report failures keep their action but cannot claim successful completion.
    #[test]
    fn reporting_failure_removes_success_wording() {
        let palette = Palette { colors: false };
        let outcome = Outcome::Batch {
            action: BatchAction::Remove,
            succeeded: 4,
            failed: 0,
        };
        assert_eq!(
            outcome.reporting_failed().line(palette, Duration::ZERO),
            "Failed to remove packages in 0.0s"
        );
        let outcome = Outcome::Bucket {
            change: BucketChange::Add,
            name: "extras",
            succeeded: true,
        };
        assert_eq!(
            outcome.reporting_failed().line(palette, Duration::ZERO),
            "Failed to add bucket 'extras' in 0.0s"
        );
    }

    /// Redirected output shares batch wording with the interactive summary.
    #[test]
    fn batch_wording_matches_summary_text() {
        assert_eq!(
            batch_wording(BatchAction::UpdateBuckets, 2, 2),
            "Updated 2 of 4 buckets"
        );
        assert_eq!(
            batch_wording(BatchAction::Install, 0, 1),
            "Failed to install 1 package"
        );
        assert_eq!(
            batch_wording(BatchAction::Remove, 3, 0),
            "Removed 3 packages"
        );
    }

    /// Outcome coloring does not bleed into dim elapsed time or omit partial failures.
    #[test]
    fn summary_colors_separate_status_from_elapsed_time() {
        let palette = Palette { colors: true };
        let success = Outcome::Batch {
            action: BatchAction::Install,
            succeeded: 1,
            failed: 0,
        }
        .line(palette, Duration::from_millis(2400));
        assert!(
            success.contains("\x1b[32mInstalled 1 package\x1b[0m"),
            "{success:?}"
        );
        assert!(success.contains("\x1b[2min 2.4s\x1b[0m"), "{success:?}");
        let check = Outcome::CheckUpdates {
            available: 0,
            unknown: 0,
            failed: 0,
            skipped: 0,
            buckets_failed: 0,
            buckets_outdated: 0,
        }
        .line(palette, Duration::from_millis(2400));
        assert!(
            check.contains("\x1b[32mEverything is up to date\x1b[0m"),
            "{check:?}"
        );
        assert!(check.contains("\x1b[2min 2.4s\x1b[0m"), "{check:?}");
        let available = Outcome::CheckUpdates {
            available: 1,
            unknown: 0,
            failed: 0,
            skipped: 0,
            buckets_failed: 0,
            buckets_outdated: 0,
        }
        .line(palette, Duration::from_millis(2400));
        assert!(
            available.contains("\x1b[32mFound 1 available update\x1b[0m"),
            "{available:?}"
        );
        assert!(available.contains("\x1b[2min 2.4s\x1b[0m"), "{available:?}");
        let partial = Outcome::Batch {
            action: BatchAction::Install,
            succeeded: 1,
            failed: 1,
        }
        .line(palette, Duration::from_millis(2400));
        assert!(
            partial.contains("\x1b[31mInstalled 1 of 2 packages\x1b[0m"),
            "{partial:?}"
        );
        assert!(
            partial.contains("\x1b[31m (1 failed)\x1b[0m"),
            "{partial:?}"
        );
    }

    /// Durations under a minute keep tenths while longer runs switch to compact units.
    #[test]
    fn elapsed_text_switches_format_at_one_minute() {
        assert_eq!(elapsed_text(Duration::from_millis(0)), "0.0s");
        assert_eq!(elapsed_text(Duration::from_millis(2400)), "2.4s");
        assert_eq!(elapsed_text(Duration::from_millis(59_900)), "59.9s");
        assert_eq!(elapsed_text(Duration::from_secs(60)), "1m 00s");
        assert_eq!(elapsed_text(Duration::from_secs(308)), "5m 08s");
        assert_eq!(elapsed_text(Duration::from_secs(3725)), "1h 02m");

        let rendered = Outcome::Update {
            updated: 38,
            installed: 0,
            failed: 1,
            buckets_failed: 0,
        }
        .line(Palette { colors: false }, Duration::from_secs(308));
        assert!(rendered.ends_with("in 5m 08s"), "{rendered:?}");
    }

    /// Cache removal and cleanup wording handles empty, singular, plural and byte totals.
    #[test]
    fn cache_rm_and_cleanup_wording_and_outcomes() {
        let palette = Palette { colors: false };
        let elapsed = Duration::from_millis(200);
        assert_eq!(
            cache_rm_detail(14, 2, 16, 1024 * 1024),
            "14 cached files · 2 unverified · 1.00 MiB freed"
        );
        assert_eq!(cache_rm_detail(0, 0, 2, 0), "2 cached references");
        assert_eq!(cache_rm_plain(true, 0, 0, 0, 0), "Cache is already empty");
        assert_eq!(
            cache_rm_plain(false, 0, 0, 0, 0),
            "No cached downloads matched"
        );
        assert_eq!(
            cache_rm_plain(false, 1, 1, 2, 2048),
            "Removed 1 cached file and 1 unverified download (2.00 KiB freed)"
        );
        assert_eq!(cleanup_wording(0, 0, 0, 0), "Everything is already clean");
        assert_eq!(
            cleanup_wording(2, 1, 1, 1536),
            "Cleaned 2 packages and 1 cached file · 1.50 KiB freed"
        );
        assert_eq!(cleanup_wording(0, 0, 3, 0), "Cleaned 3 cached references");
        assert_eq!(
            Outcome::CacheRm {
                all: true,
                checked_files: 3,
                unverified_files: 0,
                references: 3,
                bytes: 1024,
            }
            .line(palette, elapsed),
            "Cleared cache in 0.2s"
        );
        assert_eq!(
            Outcome::CacheRm {
                all: false,
                checked_files: 1,
                unverified_files: 1,
                references: 2,
                bytes: 1024,
            }
            .line(palette, elapsed),
            "Removed 2 files · 1.00 KiB freed in 0.2s"
        );
        assert_eq!(
            Outcome::Cleanup {
                packages: 1,
                cache_files: 0,
                cache_references: 0,
                bytes: 512,
            }
            .line(palette, elapsed),
            "Cleaned 1 package · 512 B freed in 0.2s"
        );
        assert_eq!(
            Outcome::CacheRm {
                all: true,
                checked_files: 0,
                unverified_files: 0,
                references: 0,
                bytes: 0,
            }
            .reporting_failed()
            .line(palette, elapsed),
            "Failed to clear caches in 0.2s"
        );
        assert_eq!(
            Outcome::Cleanup {
                packages: 0,
                cache_files: 0,
                cache_references: 0,
                bytes: 0,
            }
            .reporting_failed()
            .line(palette, elapsed),
            "Failed to clean packages in 0.2s"
        );
    }
}
