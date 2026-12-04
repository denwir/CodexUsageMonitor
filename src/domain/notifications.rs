use std::time::SystemTime;

use super::usage::{LimitBand, RemainingPercent, Thresholds, UsageSnapshot, WindowKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Warning,
    Critical,
}

#[derive(Clone, Copy, Debug)]
pub struct Alert {
    pub kind: WindowKind,
    pub level: Level,
    pub remaining: RemainingPercent,
}

#[derive(Default)]
struct Window {
    reset: Option<SystemTime>,
    previous: Option<u8>,
    sent: u8,
}

#[derive(Default)]
pub struct Crossings {
    scope: Option<(&'static str, Option<String>)>,
    observed: Option<SystemTime>,
    windows: [Window; 2],
}

impl Crossings {
    pub fn rebase(&mut self) {
        for window in &mut self.windows {
            window.previous = None;
        }
    }

    pub fn observe(
        &mut self,
        sample: &UsageSnapshot,
        thresholds: Thresholds,
        enabled: bool,
    ) -> [Option<Alert>; 2] {
        if self.scope.as_ref().is_none_or(|(source, account)| {
            *source != sample.source || account != &sample.account_scope
        }) {
            *self = Self {
                scope: Some((sample.source, sample.account_scope.clone())),
                ..Self::default()
            };
        }
        if self
            .observed
            .is_some_and(|time| sample.observed_at_utc <= time)
        {
            return [None; 2];
        }
        self.observed = Some(sample.observed_at_utc);
        let mut windows = self.windows.iter_mut();
        [WindowKind::FiveHours, WindowKind::SevenDays].map(|kind| {
            let tracked = windows.next()?;
            let Some((available, reset)) = sample
                .window(kind)
                .and_then(|w| Some((w.remaining, w.reset_at_utc?)))
                .filter(|(_, reset)| *reset > sample.observed_at_utc)
            else {
                tracked.previous = None;
                return None;
            };
            if tracked.reset.is_some_and(|known| reset < known) {
                return None;
            }
            if tracked.reset != Some(reset) {
                *tracked = Window {
                    reset: Some(reset),
                    ..Window::default()
                };
            }
            let severity = match thresholds.classify(Some(available)) {
                LimitBand::Warning => 1,
                LimitBand::Critical | LimitBand::Exhausted => 2,
                _ => 0,
            };
            let old = tracked.previous.replace(severity)?;
            if !enabled || severity <= old || severity <= tracked.sent {
                return None;
            }
            tracked.sent = severity;
            let level = if severity == 2 {
                Level::Critical
            } else {
                Level::Warning
            };
            Some(Alert {
                kind,
                level,
                remaining: available,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::usage::LimitWindow;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn detects_crossings_once_for_each_window_and_reset() {
        let mut crossings = Crossings::default();
        let thresholds = Thresholds::new(40, 15).unwrap();
        let mut time = 1;
        let mut observe = |reset, short, long, enabled| {
            let window = |value| {
                Some(LimitWindow {
                    remaining: RemainingPercent::new(value)?,
                    reset_at_utc: Some(UNIX_EPOCH + Duration::from_secs(reset)),
                })
            };
            let snapshot = UsageSnapshot {
                short: window(short),
                long: window(long),
                source: "synthetic",
                account_scope: None,
                observed_at_utc: UNIX_EPOCH + Duration::from_secs(time),
            };
            time += 1;
            crossings
                .observe(&snapshot, thresholds, enabled)
                .map(|alert| alert.map(|a| a.level))
        };
        assert_eq!(observe(100, 80.0, 90.0, true), [None, None]);
        assert_eq!(
            observe(100, 40.0, 0.0, true),
            [Some(Level::Warning), Some(Level::Critical)]
        );
        assert_eq!(observe(100, 80.0, 80.0, true), [None, None]);
        assert_eq!(observe(100, 40.0, 39.0, true), [None, None]);
        assert_eq!(
            observe(100, 15.0, 15.0, true),
            [Some(Level::Critical), None]
        );
        assert_eq!(observe(200, 90.0, 90.0, true), [None, None]);
        assert_eq!(observe(200, 10.0, 90.0, false), [None, None]);
        assert_eq!(observe(200, 12.0, 90.0, true), [None, None]);
        assert_eq!(observe(200, 80.0, 90.0, true), [None, None]);
        assert_eq!(observe(200, 0.0, 90.0, true), [Some(Level::Critical), None]);
    }
}
