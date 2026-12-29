use std::time::{Duration, Instant};

use super::{columns::Stats, ratio_text};

const TAU: f64 = 2.0;
const MIN_SPAN: Duration = Duration::from_millis(500);
const MIN_RATE: f64 = 1024.0;

/// Snapshot of transfer progress passed to batch row formatters.
#[derive(Clone, Copy)]
pub(super) struct Transfer {
    pub bytes: u64,
    pub total: Option<u64>,
    pub rate: Option<f64>,
}

/// Exponentially smoothed byte rate computed from throttled transfer snapshots.
#[derive(Default, Clone, Copy)]
pub(super) struct Rate {
    last: Option<(Instant, u64)>,
    first: Option<Instant>,
    ewma: Option<f64>,
}

impl Rate {
    /// Record one cumulative byte snapshot, treating the first sample as a baseline.
    pub fn sample(&mut self, now: Instant, bytes: u64) {
        let Some((prev_time, prev_bytes)) = self.last else {
            self.first = Some(now);
            self.last = Some((now, bytes));
            return;
        };
        let dt = now.saturating_duration_since(prev_time).as_secs_f64();
        if dt <= 0.0 {
            return;
        }
        if bytes < prev_bytes {
            self.first = Some(now);
            self.last = Some((now, bytes));
            self.ewma = None;
            return;
        }
        let inst = (bytes - prev_bytes) as f64 / dt;
        let alpha = 1.0 - (-dt / TAU).exp();
        self.ewma = Some(self.ewma.map_or(inst, |prev| prev + alpha * (inst - prev)));
        self.last = Some((now, bytes));
    }

    /// Return the smoothed rate once snapshots span at least the minimum window.
    pub fn per_second(&self) -> Option<f64> {
        let (first, (last, _)) = (self.first?, self.last?);
        (last.saturating_duration_since(first) >= MIN_SPAN).then_some(self.ewma?)
    }
}

/// Estimate remaining transfer time rounded up to whole seconds.
pub(super) fn eta(remaining: u64, rate: f64) -> Option<Duration> {
    if !rate.is_finite() || rate < MIN_RATE {
        return None;
    }
    let secs = (remaining as f64 / rate).ceil();
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    Some(Duration::from_secs(secs.min(u64::MAX as f64) as u64))
}

/// Format an estimated duration concisely, omitting seconds past one hour.
pub(super) fn duration_text(duration: Duration) -> String {
    let total = duration.as_secs();
    if total < 60 {
        format!("{total}s")
    } else if total < 3600 {
        format!("{}m {:02}s", total / 60, total % 60)
    } else {
        format!("{}h {:02}m", total / 3600, (total % 3600) / 60)
    }
}

/// Format a binary transfer rate with one decimal, such as `14.3 MiB/s`.
pub(super) fn speed_text(rate: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = rate.max(0.0);
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}/s", UNITS[unit])
}

/// Format received bytes with no decimals for bytes and one decimal above 1 KiB.
pub(super) fn received_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Build fixed-width transfer statistics for the selected column tier.
pub(super) fn transfer_stats(
    stats: Stats,
    bytes: u64,
    total: Option<u64>,
    rate: Option<f64>,
) -> String {
    let remaining = total
        .zip(rate)
        .and_then(|(total, rate)| eta(total.saturating_sub(bytes), rate));
    stats_with_eta(stats, bytes, total, rate, remaining)
}

/// Use the same transfer columns for individual and parallel download estimates.
pub(super) fn stats_with_eta(
    stats: Stats,
    bytes: u64,
    total: Option<u64>,
    rate: Option<f64>,
    remaining: Option<Duration>,
) -> String {
    let known_total = total.filter(|total| *total > 0);
    let pct = match known_total {
        Some(total) => format!("{:>3}%", ((bytes as u128 * 100) / total as u128).min(100)),
        None => "    ".to_owned(),
    };
    let amount = match known_total {
        Some(total) => ratio_text(bytes, total),
        None => received_text(bytes),
    };
    let speed = rate.map(speed_text).unwrap_or_default();
    let eta_text = known_total
        .and(remaining)
        .map(duration_text)
        .unwrap_or_default();
    let raw = match stats {
        Stats::Full => format!("{pct}  {amount:>17}  {speed:>11}  {eta_text:>7}"),
        Stats::NoEta => format!("{pct}  {amount:>17}  {speed:>11}"),
        Stats::Sizes => format!("{pct}  {amount:>17}"),
        Stats::Received => format!("{pct}  {:>9}", received_text(bytes)),
        Stats::Percent => {
            if known_total.is_some() {
                format!("{}  {amount}", pct.trim())
            } else {
                amount
            }
        }
    };
    raw.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    /// Steady throughput converges within five percent after the warmup span.
    #[test]
    fn rate_tracks_steady_stream_and_respects_warmup() {
        let t0 = Instant::now();
        let mut rate = Rate::default();
        rate.sample(t0, 0);
        assert!(rate.per_second().is_none());
        for step in 1..=4 {
            rate.sample(t0 + Duration::from_millis(step * 100), step * MIB);
            assert!(rate.per_second().is_none());
        }
        for step in 5..=30 {
            rate.sample(t0 + Duration::from_millis(step * 100), step * MIB);
        }
        let expected = 10.0 * MIB as f64;
        let got = rate.per_second().unwrap();
        assert!(
            (got - expected).abs() / expected < 0.05,
            "expected ~{expected}, got {got}"
        );
    }

    /// Initial resumed bytes never inflate the reported transfer rate.
    #[test]
    fn rate_treats_first_sample_as_resume_baseline() {
        let t0 = Instant::now();
        let mut rate = Rate::default();
        rate.sample(t0, 5 * MIB);
        for step in 1..=10 {
            rate.sample(t0 + Duration::from_millis(step * 100), (5 + step) * MIB);
        }
        let expected = 10.0 * MIB as f64;
        let got = rate.per_second().unwrap();
        assert!(
            (got - expected).abs() / expected < 0.05,
            "expected ~{expected}, got {got}"
        );
    }

    /// A stalled stream decays below ten percent of its peak within six seconds.
    #[test]
    fn rate_decays_on_stall_and_resets_on_decrease() {
        let t0 = Instant::now();
        let mut rate = Rate::default();
        for step in 0..=10 {
            rate.sample(t0 + Duration::from_millis(step * 100), step * MIB);
        }
        let peak = rate.per_second().unwrap();
        for step in 11..=70 {
            rate.sample(t0 + Duration::from_millis(step * 100), 10 * MIB);
        }
        let stalled = rate.per_second().unwrap();
        assert!(
            stalled < peak * 0.10,
            "expected < {}, got {stalled}",
            peak * 0.10
        );
        rate.sample(t0 + Duration::from_millis(7100), MIB);
        assert!(rate.per_second().is_none());
    }

    /// ETA, duration, speed and received helpers match the expected formats.
    #[test]
    fn formatting_helpers_handle_boundaries() {
        assert_eq!(
            eta(10 * MIB, 5.0 * MIB as f64),
            Some(Duration::from_secs(2))
        );
        assert_eq!(eta(10 * MIB, 512.0), None);
        assert_eq!(eta(0, 5.0 * MIB as f64), Some(Duration::from_secs(0)));

        assert_eq!(duration_text(Duration::from_secs(0)), "0s");
        assert_eq!(duration_text(Duration::from_secs(8)), "8s");
        assert_eq!(duration_text(Duration::from_secs(84)), "1m 24s");
        assert_eq!(duration_text(Duration::from_secs(3725)), "1h 02m");

        assert_eq!(speed_text(512.0), "512.0 B/s");
        assert_eq!(speed_text(14.3 * MIB as f64), "14.3 MiB/s");
        assert_eq!(speed_text(1000.0 * 1024.0), "1.0 MiB/s");

        assert_eq!(received_text(512), "512 B");
        assert_eq!(received_text((150.1 * MIB as f64) as u64), "150.1 MiB");
        assert_eq!(received_text((1023.9 * MIB as f64) as u64), "1.0 GiB");
    }

    /// Tier formatting shows known percentages, hides missing data and fits reserved cells.
    #[test]
    fn transfer_stats_respects_tiers_and_width_invariants() {
        let bytes = 78 * MIB;
        let total = 100 * MIB;
        let rate = 5.0 * MIB as f64;
        for stats in [Stats::Full, Stats::NoEta, Stats::Sizes, Stats::Received] {
            let line = transfer_stats(stats, bytes, Some(total), Some(rate));
            assert!(line.contains("78%"), "{stats:?}: {line:?}");
            assert!(
                console::measure_text_width(&line) <= stats.cells(),
                "{stats:?}: {line:?}"
            );
            let unknown = transfer_stats(stats, bytes, None, None);
            assert!(!unknown.contains('%'), "{stats:?}: {unknown:?}");
            assert!(unknown.contains("78.0 MiB"), "{stats:?}: {unknown:?}");
            let no_rate = transfer_stats(stats, bytes, Some(total), None);
            assert!(!no_rate.contains("/s"), "{stats:?}: {no_rate:?}");
            let longest = transfer_stats(
                stats,
                (1023.9 * MIB as f64) as u64,
                Some((1023.9 * MIB as f64) as u64),
                Some(999.9 * MIB as f64),
            );
            assert!(
                console::measure_text_width(&longest) <= stats.cells(),
                "{stats:?}: {longest:?} ({})",
                console::measure_text_width(&longest)
            );
        }
        assert!(transfer_stats(Stats::Full, bytes, Some(total), Some(rate)).contains("5s"));
        assert!(!transfer_stats(Stats::NoEta, bytes, Some(total), Some(rate)).contains("5s"));
        assert!(!transfer_stats(Stats::Sizes, bytes, Some(total), Some(rate)).contains("/s"));
        assert!(
            transfer_stats(Stats::Received, bytes, Some(total), Some(rate)).contains("78.0 MiB")
        );
        assert_eq!(
            transfer_stats(Stats::Percent, bytes, Some(total), Some(rate)),
            "78%  78.0/100.0 MiB"
        );
        assert_eq!(
            transfer_stats(Stats::Percent, bytes, None, None),
            "78.0 MiB"
        );
    }
}
