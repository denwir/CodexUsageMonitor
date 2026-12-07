use std::fmt;
use std::time::{Duration, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowKind {
    FiveHours,
    SevenDays,
}

impl WindowKind {
    pub const fn duration(self) -> Duration {
        match self {
            Self::FiveHours => Duration::from_secs(5 * 60 * 60),
            Self::SevenDays => Duration::from_secs(7 * 24 * 60 * 60),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RemainingPercent(f64);

impl RemainingPercent {
    pub fn new(value: f64) -> Option<Self> {
        (0.0..=100.0).contains(&value).then_some(Self(value))
    }

    pub fn fraction(self) -> f64 {
        self.0 / 100.0
    }

    pub fn percent(self) -> f64 {
        self.0
    }
}

impl fmt::Display for RemainingPercent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 > 0.0 && self.0 < 1.0 {
            return formatter.write_str("<1%");
        }
        write!(formatter, "{}%", self.0 as u8)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitBand {
    Unknown,
    Exhausted,
    Critical,
    Warning,
    Healthy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thresholds {
    warning: u8,
    critical: u8,
}

impl Thresholds {
    pub const fn new(warning: u8, critical: u8) -> Option<Self> {
        if critical < warning && warning <= 100 {
            Some(Self { warning, critical })
        } else {
            None
        }
    }

    pub fn classify(self, remaining: Option<RemainingPercent>) -> LimitBand {
        match remaining {
            None => LimitBand::Unknown,
            Some(RemainingPercent(0.0)) => LimitBand::Exhausted,
            Some(RemainingPercent(value)) if value <= f64::from(self.critical) => {
                LimitBand::Critical
            }
            Some(RemainingPercent(value)) if value <= f64::from(self.warning) => LimitBand::Warning,
            Some(_) => LimitBand::Healthy,
        }
    }

    pub fn warning(self) -> f64 {
        f64::from(self.warning)
    }

    pub fn critical(self) -> f64 {
        f64::from(self.critical)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetStatus {
    Unknown,
    Remaining(Duration),
    AwaitingRefresh,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LimitWindow {
    pub remaining: RemainingPercent,
    pub reset_at_utc: Option<SystemTime>,
}

impl LimitWindow {
    pub fn reset_status(self, now_utc: SystemTime) -> ResetStatus {
        let Some(reset_at) = self.reset_at_utc else {
            return ResetStatus::Unknown;
        };
        match reset_at.duration_since(now_utc) {
            Ok(remaining) if !remaining.is_zero() => ResetStatus::Remaining(remaining),
            _ => ResetStatus::AwaitingRefresh,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct UsageSnapshot {
    pub short: Option<LimitWindow>,
    pub long: Option<LimitWindow>,
    pub observed_at_utc: SystemTime,
    pub source: &'static str,
    pub account_scope: Option<String>,
}

impl UsageSnapshot {
    pub fn window(&self, kind: WindowKind) -> Option<LimitWindow> {
        match kind {
            WindowKind::FiveHours => self.short,
            WindowKind::SevenDays => self.long,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn validates_and_displays_remaining_percent() {
        for (value, display) in [
            (-0.0, "0%"),
            (0.1, "<1%"),
            (15.1, "15%"),
            (99.999, "99%"),
            (100.0, "100%"),
        ] {
            assert_eq!(RemainingPercent::new(value).unwrap().to_string(), display);
        }
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.1, 100.1] {
            assert_eq!(RemainingPercent::new(value), None);
        }
    }

    #[test]
    fn classifies_raw_values_at_exact_boundaries() {
        let thresholds = Thresholds::new(40, 15).unwrap();
        for (value, band) in [
            (0.0, LimitBand::Exhausted),
            (0.1, LimitBand::Critical),
            (15.0, LimitBand::Critical),
            (15.1, LimitBand::Warning),
            (40.0, LimitBand::Warning),
            (40.1, LimitBand::Healthy),
            (100.0, LimitBand::Healthy),
        ] {
            assert_eq!(thresholds.classify(RemainingPercent::new(value)), band);
        }
        assert_eq!(thresholds.classify(None), LimitBand::Unknown);
    }

    #[test]
    fn reset_across_midnight_waits_for_a_new_sample_at_deadline() {
        let reset = UNIX_EPOCH + Duration::from_secs(86_401);
        let window = LimitWindow {
            remaining: RemainingPercent::new(0.1).unwrap(),
            reset_at_utc: Some(reset),
        };
        let two_seconds = Duration::from_secs(2);
        assert_eq!(
            window.reset_status(reset - two_seconds),
            ResetStatus::Remaining(two_seconds)
        );
        assert_eq!(window.reset_status(reset), ResetStatus::AwaitingRefresh);
        assert_eq!(
            window.reset_status(reset + Duration::from_secs(60)),
            ResetStatus::AwaitingRefresh
        );
        assert_eq!(window.remaining.to_string(), "<1%");
    }
}
