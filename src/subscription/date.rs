//! Civil dates use Gregorian UTC boundaries. No current timezone or guessed billing month.
use std::{
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EndDate {
    year: u32,
    month: u8,
    day: u8,
}

fn year_start(year: u32) -> u64 {
    fn before(year: u32) -> u64 {
        let y = u64::from(year - 1);
        y * 365 + y / 4 - y / 100 + y / 400
    }
    before(year) - before(1970)
}

fn month_days(year: u32, month: u8) -> u8 {
    match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl EndDate {
    /// Date is exclusive: 2030-07-12 means 00:00 UTC on July 12.
    pub fn parse(text: &str) -> Option<Self> {
        let b = text.as_bytes();
        if b.len() != 10
            || b[4] != b'-'
            || b[7] != b'-'
            || !b
                .iter()
                .enumerate()
                .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
        {
            return None;
        }
        let year = text[..4].parse().ok()?;
        let month = text[5..7].parse().ok()?;
        let day = text[8..].parse().ok()?;
        ((1970..=9999).contains(&year)
            && (1..=12).contains(&month)
            && (1..=month_days(year, month)).contains(&day))
        .then_some(Self { year, month, day })
    }

    pub fn utc(self) -> SystemTime {
        let days = year_start(self.year)
            + u64::from(self.day - 1)
            + (1..self.month)
                .map(|m| u64::from(month_days(self.year, m)))
                .sum::<u64>();
        UNIX_EPOCH + Duration::from_secs(days * 86400)
    }

    fn from_days(days: u64) -> Option<Self> {
        if days >= year_start(10_000) {
            return None;
        }
        let (mut lo, mut hi) = (1970u32, 10_000u32);
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if year_start(mid) <= days {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let mut day = days - year_start(lo);
        for month in 1..=12 {
            let n = u64::from(month_days(lo, month));
            if day < n {
                return Some(Self {
                    year: lo,
                    month,
                    day: (day + 1) as u8,
                });
            }
            day -= n;
        }
        None
    }
}

impl fmt::Display for EndDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

pub fn format_utc(time: SystemTime) -> Option<String> {
    let n = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let date = EndDate::from_days(n / 86400)?;
    Some(format!(
        "{date} {:02}:{:02}",
        (n / 3600) % 24,
        (n / 60) % 60
    ))
}

pub fn period_progress(
    start: Option<SystemTime>,
    end: Option<SystemTime>,
    now: SystemTime,
) -> Option<u8> {
    let start = start?;
    let length = end?.duration_since(start).ok()?.as_nanos();
    if length == 0 {
        return None;
    }
    let elapsed = now
        .duration_since(start)
        .unwrap_or_default()
        .as_nanos()
        .min(length);
    Some((elapsed * 100 / length) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn progress_requires_both_bounds_and_clamps_to_the_paid_period_only() {
        let start = UNIX_EPOCH + Duration::from_secs(60);
        let end = start + Duration::from_secs(40);
        assert_eq!(period_progress(None, Some(end), start), None);
        assert_eq!(period_progress(Some(start), None, end), None);
        assert_eq!(period_progress(Some(end), Some(start), start), None);
        assert_eq!(period_progress(Some(start), Some(start), start), None);
        for (now, expected) in [
            (UNIX_EPOCH, 0),
            (start, 0),
            (start + Duration::from_secs(10), 25),
            (end, 100),
            (end + Duration::from_secs(1), 100),
        ] {
            assert_eq!(period_progress(Some(start), Some(end), now), Some(expected));
        }
    }
}
