//! Lightweight UTC timestamp with RFC 3339 serialization and local-time display formatting.

use std::{
    fmt,
    str::FromStr,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

// RFC 3339 bounds (-9999-01-01T00:00:00Z ..= 9999-12-31T23:59:59Z).
const MIN_SECOND: i64 = -377_705_116_800;
const MAX_SECOND: i64 = 253_402_300_799;
const SECS_PER_DAY: i64 = 86_400;
const NANOS_PER_SEC: u32 = 1_000_000_000;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid timestamp: {0}")]
pub struct TimestampError(&'static str);

/// UTC instant stored as signed Unix seconds and subsecond nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp {
    secs: i64,
    nanos: u32,
}

impl Timestamp {
    /// Capture the current UTC instant from the system clock.
    pub fn now() -> Self {
        Self::try_from(SystemTime::now()).unwrap_or(Self { secs: 0, nanos: 0 })
    }

    /// Construct a UTC timestamp from signed Unix seconds within RFC 3339 bounds.
    pub fn from_second(secs: i64) -> Result<Self, TimestampError> {
        Ok(Self {
            secs: check_bounds(secs)?,
            nanos: 0,
        })
    }

    /// Return the signed Unix second component of this timestamp.
    pub fn as_second(self) -> i64 {
        self.secs
    }

    /// Return the non-negative elapsed duration since `earlier`, or `None` if `self < earlier`.
    pub fn elapsed_since(self, earlier: Self) -> Option<Duration> {
        let mut secs = self.secs.checked_sub(earlier.secs)?;
        let nanos = if self.nanos >= earlier.nanos {
            self.nanos - earlier.nanos
        } else {
            secs = secs.checked_sub(1)?;
            NANOS_PER_SEC + self.nanos - earlier.nanos
        };
        u64::try_from(secs)
            .ok()
            .map(|secs| Duration::new(secs, nanos))
    }

    /// Format this instant as `YYYY-MM-DD HH:MM` using a fixed UTC offset in minutes.
    pub fn format_offset_minute(self, offset_minutes: i32) -> String {
        let shifted = self.secs.saturating_add(i64::from(offset_minutes) * 60);
        let (year, month, day, hour, minute, _) = split_utc(shifted);
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
    }

    /// Format this instant as `YYYY-MM-DD HH:MM` in the host's local time zone.
    #[cfg(windows)]
    pub fn format_local_minute(self) -> String {
        use windows::Win32::{
            Foundation::SYSTEMTIME, System::Time::SystemTimeToTzSpecificLocalTime,
        };

        if std::env::var_os("TZ").is_some_and(|tz| tz == "UTC" || tz == "Etc/UTC" || tz == "GMT") {
            return self.format_offset_minute(0);
        }
        let (year, month, day, hour, minute, second) = split_utc(self.secs);
        if !(1601..=30827).contains(&year) {
            return self.format_offset_minute(0);
        }
        let utc = SYSTEMTIME {
            wYear: year as u16,
            wMonth: u16::from(month),
            wDayOfWeek: 0,
            wDay: u16::from(day),
            wHour: u16::from(hour),
            wMinute: u16::from(minute),
            wSecond: u16::from(second),
            wMilliseconds: (self.nanos / 1_000_000) as u16,
        };
        let mut local = SYSTEMTIME::default();
        // SAFETY: Both SYSTEMTIME pointers refer to initialized stack values for this call.
        let ok = unsafe { SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_ok() };
        if !ok {
            return self.format_offset_minute(0);
        }
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
        )
    }

    /// Format this instant as `YYYY-MM-DD HH:MM` in UTC on non-Windows targets.
    #[cfg(not(windows))]
    pub fn format_local_minute(self) -> String {
        self.format_offset_minute(0)
    }
}

impl TryFrom<SystemTime> for Timestamp {
    type Error = TimestampError;

    fn try_from(time: SystemTime) -> Result<Self, Self::Error> {
        let (secs, nanos) = match time.duration_since(UNIX_EPOCH) {
            Ok(delta) => (
                i64::try_from(delta.as_secs()).map_err(|_| TimestampError("seconds overflow"))?,
                delta.subsec_nanos(),
            ),
            Err(error) => {
                let delta: Duration = error.duration();
                let whole = i64::try_from(delta.as_secs())
                    .map_err(|_| TimestampError("seconds overflow"))?;
                let sub = delta.subsec_nanos();
                if sub == 0 {
                    (-whole, 0)
                } else {
                    (-whole - 1, NANOS_PER_SEC - sub)
                }
            }
        };
        Ok(Self {
            secs: check_bounds(secs)?,
            nanos,
        })
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day, hour, minute, second) = split_utc(self.secs);
        if year < 0 {
            write!(
                f,
                "-{:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}",
                year.unsigned_abs()
            )?;
        } else {
            write!(
                f,
                "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}"
            )?;
        }
        if self.nanos != 0 {
            let mut frac = format!("{:09}", self.nanos);
            while frac.ends_with('0') {
                frac.pop();
            }
            write!(f, ".{frac}")?;
        }
        f.write_str("Z")
    }
}

impl FromStr for Timestamp {
    type Err = TimestampError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let bytes = input.as_bytes();
        let (negative, rest) = match bytes.first() {
            Some(b'-') => (true, &bytes[1..]),
            Some(b'+') => (false, &bytes[1..]),
            _ => (false, bytes),
        };
        if rest.len() < 20 {
            return Err(TimestampError("expected RFC 3339 timestamp"));
        }
        let year_mag = parse_digits(&rest[0..4])?;
        let year = if negative {
            -(year_mag as i64)
        } else {
            year_mag as i64
        };
        if rest[4] != b'-' || rest[7] != b'-' {
            return Err(TimestampError("expected date separator '-'"));
        }
        let month = parse_digits(&rest[5..7])?;
        let day = parse_digits(&rest[8..10])?;
        if !matches!(rest[10], b'T' | b't' | b' ') {
            return Err(TimestampError("expected date/time separator"));
        }
        if rest[13] != b':' || rest[16] != b':' {
            return Err(TimestampError("expected time separator ':'"));
        }
        let hour = parse_digits(&rest[11..13])?;
        let minute = parse_digits(&rest[14..16])?;
        let second = parse_digits(&rest[17..19])?;

        if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
            return Err(TimestampError("invalid calendar date"));
        }
        if hour > 23 || minute > 59 || second > 59 {
            return Err(TimestampError("invalid clock time"));
        }

        let mut cursor = &rest[19..];
        let mut nanos = 0_u32;
        if let Some(after_dot) = cursor.strip_prefix(b".") {
            let digits = after_dot.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits == 0 {
                return Err(TimestampError("expected fractional digits"));
            }
            let mut scale = 100_000_000_u32;
            for &b in &after_dot[..digits.min(9)] {
                nanos += u32::from(b - b'0') * scale;
                scale /= 10;
            }
            cursor = &after_dot[digits..];
        }

        let offset_secs = match cursor {
            [b'Z' | b'z'] => 0_i64,
            [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
                let oh = parse_digits(&[*h1, *h2])?;
                let om = parse_digits(&[*m1, *m2])?;
                if oh > 23 || om > 59 {
                    return Err(TimestampError("offset out of range"));
                }
                let mag = i64::from(oh) * 3600 + i64::from(om) * 60;
                if *sign == b'-' { -mag } else { mag }
            }
            _ => return Err(TimestampError("expected UTC offset")),
        };

        let days = days_from_civil(year, month, day);
        let local_secs = days * SECS_PER_DAY
            + i64::from(hour) * 3600
            + i64::from(minute) * 60
            + i64::from(second);
        let secs = local_secs - offset_secs;
        Ok(Self {
            secs: check_bounds(secs)?,
            nanos,
        })
    }
}

/// Enforce the shared RFC 3339 signed-second bounds across constructors and parsers.
fn check_bounds(secs: i64) -> Result<i64, TimestampError> {
    if !(MIN_SECOND..=MAX_SECOND).contains(&secs) {
        return Err(TimestampError("seconds out of range"));
    }
    Ok(secs)
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(de::Error::custom)
    }
}

fn parse_digits(bytes: &[u8]) -> Result<u32, TimestampError> {
    let mut value = 0_u32;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return Err(TimestampError("expected ASCII digit"));
        }
        value = value * 10 + u32::from(b - b'0');
    }
    Ok(value)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Convert Unix seconds to UTC `(year, month, day, hour, minute, second)`.
fn split_utc(secs: i64) -> (i64, u8, u8, u8, u8, u8) {
    let days = secs.div_euclid(SECS_PER_DAY);
    let rem = secs.rem_euclid(SECS_PER_DAY);
    let (year, month, day) = civil_from_days(days);
    let hour = (rem / 3600) as u8;
    let minute = ((rem % 3600) / 60) as u8;
    let second = (rem % 60) as u8;
    (year, month, day, hour, minute, second)
}

// Howard Hinnant's civil calendar conversion algorithms.
fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m as u8, d as u8)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_rfc3339_offsets_and_fractional_seconds() {
        let cases = [
            ("1970-01-01T00:00:00Z", 0, 0),
            ("2000-02-29T23:59:59Z", 951_868_799, 0),
            ("2024-02-29T12:34:56.789Z", 1_709_210_096, 789_000_000),
            ("2026-10-27T04:15:37+06:00", 1_793_052_937, 0),
            ("1969-12-31T23:59:59Z", -1, 0),
        ];
        for (text, secs, nanos) in cases {
            let parsed: Timestamp = text.parse().unwrap();
            assert_eq!((parsed.secs, parsed.nanos), (secs, nanos), "{text}");
            let reparsed: Timestamp = parsed.to_string().parse().unwrap();
            assert_eq!(reparsed, parsed);
        }
        let ts: Timestamp = "2026-10-26T22:15:37Z".parse().unwrap();
        assert_eq!(ts.format_offset_minute(0), "2026-10-26 22:15");
        assert_eq!(ts.format_offset_minute(360), "2026-10-27 04:15");
        assert_eq!(ts.format_offset_minute(-330), "2026-10-26 16:45");
    }

    #[test]
    fn rejects_invalid_dates_times_and_bounds() {
        for bad in [
            "",
            "2023-02-29T00:00:00Z",
            "2024-13-01T00:00:00Z",
            "2024-01-01T24:00:00Z",
            "2024-01-01T00:00:00",
            "2024-01-01T00:00:00+25:00",
            "2024-01-01T00:00:00.Z",
        ] {
            assert!(bad.parse::<Timestamp>().is_err(), "{bad}");
        }
        assert!(Timestamp::from_second(MIN_SECOND - 1).is_err());
        assert!(Timestamp::from_second(MAX_SECOND + 1).is_err());
        assert_eq!(
            Timestamp::try_from(UNIX_EPOCH - Duration::from_millis(250)).unwrap(),
            Timestamp {
                secs: -1,
                nanos: 750_000_000
            }
        );
    }

    #[test]
    fn serde_round_trips_as_rfc3339_string() {
        let ts: Timestamp = "2026-10-26T22:15:37.12Z".parse().unwrap();
        let json = serde_json::to_string(&ts).unwrap();
        assert_eq!(json, "\"2026-10-26T22:15:37.12Z\"");
        let decoded: Timestamp = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, ts);
    }

    /// Verify elapsed_since handles equal times, subsecond borrows, and clock rollback.
    #[test]
    fn elapsed_since_handles_subseconds_and_clock_rollback() {
        let earlier: Timestamp = "2026-10-26T10:00:00.750Z".parse().unwrap();
        let later: Timestamp = "2026-10-26T10:00:02.250Z".parse().unwrap();
        assert_eq!(earlier.elapsed_since(earlier), Some(Duration::ZERO));
        assert_eq!(
            later.elapsed_since(earlier),
            Some(Duration::new(1, 500_000_000))
        );
        let exact_later: Timestamp = "2026-10-26T10:00:01.900Z".parse().unwrap();
        assert_eq!(
            exact_later.elapsed_since(earlier),
            Some(Duration::new(1, 150_000_000))
        );
        assert_eq!(earlier.elapsed_since(later), None);
    }
}
