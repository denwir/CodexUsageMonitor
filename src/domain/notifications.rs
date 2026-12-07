use std::time::{Duration, Instant, SystemTime};

use crate::analytics::{Confidence, Pace, WindowAnalytics};
use crate::config::SmartNotifications;

use super::state::Connection;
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
            if let Some(old) = tracked.previous
                && severity < old
                && available.percent()
                    < 3.0
                        + if old == 2 {
                            thresholds.critical()
                        } else {
                            thresholds.warning()
                        }
            {
                return None;
            }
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Warning,
    Critical,
    Exhausted,
    Reset,
    ForecastRisk { minutes: u64, reset_minutes: u64 },
    HighPace(f64),
    Spike(f64),
    ConnectionLost,
    ConnectionRestored,
}

impl Event {
    pub fn enabled(self, rules: SmartNotifications) -> bool {
        match self {
            Self::Warning | Self::Critical => true,
            Self::Exhausted => rules.limit_exhausted,
            Self::Reset => rules.limit_reset,
            Self::ForecastRisk { .. } => rules.forecast_risk,
            Self::HighPace(_) => rules.high_usage_pace,
            Self::Spike(_) => rules.usage_spike,
            Self::ConnectionLost => rules.connection_lost,
            Self::ConnectionRestored => rules.connection_restored,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Warning => "LIMIT_WARNING",
            Self::Critical => "LIMIT_CRITICAL",
            Self::Exhausted => "LIMIT_EXHAUSTED",
            Self::Reset => "LIMIT_RESET",
            Self::ForecastRisk { .. } => "FORECAST_RISK",
            Self::HighPace(_) => "HIGH_USAGE_PACE",
            Self::Spike(_) => "USAGE_SPIKE",
            Self::ConnectionLost => "CONNECTION_LOST",
            Self::ConnectionRestored => "CONNECTION_RESTORED",
        }
    }

    pub fn cooldown(self, kind: Option<WindowKind>) -> Option<Duration> {
        let seconds = match self {
            Self::ForecastRisk { .. } => {
                if kind == Some(WindowKind::FiveHours) {
                    3600
                } else {
                    21_600
                }
            }
            Self::HighPace(_) | Self::Spike(_) => 7200,
            Self::ConnectionLost | Self::ConnectionRestored => 300,
            _ => return None,
        };
        Some(Duration::from_secs(seconds))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Notice {
    pub event: Event,
    pub window: Option<WindowKind>,
    pub reset: Option<SystemTime>,
    pub remaining: Option<RemainingPercent>,
}

#[derive(Default)]
struct SmartWindow {
    raw: Option<(SystemTime, RemainingPercent)>,
    forecast_confirmations: u8,
    high_pace: bool,
    last_rate: Option<f64>,
    risk: Option<Instant>,
    pace: Option<Instant>,
    spike: Option<Instant>,
}

#[derive(Default)]
pub struct SmartAlerts {
    windows: [SmartWindow; 2],
    calculated_at: Option<Instant>,
    offline_at: Option<Instant>,
    prolonged: bool,
}

impl SmartAlerts {
    pub fn forget_usage(&mut self) {
        self.windows = Default::default();
        self.calculated_at = None;
    }

    pub fn interrupt_analytics(&mut self) {
        for window in &mut self.windows {
            window.forecast_confirmations = 0;
            window.last_rate = None;
        }
    }

    pub fn connection(
        &mut self,
        now: Instant,
        state: Connection,
        rules: SmartNotifications,
    ) -> Option<Notice> {
        let event = match state {
            Connection::Online => {
                self.offline_at = None;
                let prolonged = std::mem::take(&mut self.prolonged);
                (prolonged && rules.connection_restored).then_some(Event::ConnectionRestored)
            }
            Connection::Offline | Connection::Unauthorized | Connection::Unsupported => {
                self.interrupt_analytics();
                let since = *self.offline_at.get_or_insert(now);
                if self.prolonged || now.saturating_duration_since(since) < Duration::from_secs(300)
                {
                    return None;
                }
                self.prolonged = true;
                rules.connection_lost.then_some(Event::ConnectionLost)
            }
            _ => None,
        }?;
        Some(Notice {
            event,
            window: None,
            reset: None,
            remaining: None,
        })
    }

    pub fn limits(&mut self, sample: &UsageSnapshot, rules: SmartNotifications) -> Vec<Notice> {
        let mut notices = Vec::new();
        for (kind, track) in kinds().into_iter().zip(&mut self.windows) {
            let current = sample
                .window(kind)
                .and_then(|window| Some((window.reset_at_utc?, window.remaining)))
                .filter(|(reset, _)| *reset > sample.observed_at_utc);
            let old = std::mem::replace(&mut track.raw, current);
            if current.is_none() {
                track.forecast_confirmations = 0;
                track.last_rate = None;
            }
            let Some(((reset, remaining), (previous_reset, previous))) = current.zip(old) else {
                continue;
            };
            if reset != previous_reset {
                *track = SmartWindow {
                    raw: current,
                    ..SmartWindow::default()
                };
                if rules.limit_reset
                    && reset > previous_reset
                    && (sample.observed_at_utc >= previous_reset
                        || remaining.percent() > previous.percent() + 3.0)
                {
                    notices.push(window_notice(Event::Reset, kind, reset, remaining));
                }
            } else if rules.limit_exhausted
                && remaining.percent() == 0.0
                && previous.percent() > 0.0
            {
                notices.push(window_notice(Event::Exhausted, kind, reset, remaining));
            }
        }
        notices
    }

    pub fn analytics(
        &mut self,
        sample: &UsageSnapshot,
        analysis: &[WindowAnalytics; 2],
        confirmed_at: Instant,
        rules: SmartNotifications,
    ) -> Vec<Notice> {
        if self.calculated_at.is_some_and(|last| confirmed_at <= last) {
            return Vec::new();
        }
        self.calculated_at = Some(confirmed_at);
        let mut notices = Vec::new();
        for ((kind, track), data) in kinds().into_iter().zip(&mut self.windows).zip(analysis) {
            let Some((reset, remaining)) = track.raw else {
                continue;
            };
            let Ok(until_reset) = reset.duration_since(sample.observed_at_utc) else {
                continue;
            };
            let reliable = matches!(data.confidence, Confidence::Medium | Confidence::High);
            let rate = data
                .burn_rate_per_hour
                .filter(|rate| reliable && *rate > 0.05);
            if let Some(rate) = rate {
                let seconds = remaining.percent() * 3600.0 / rate;
                let ratio = seconds / until_reset.as_secs_f64();
                if remaining.percent() > 0.0 && ratio < 1.0 {
                    track.forecast_confirmations =
                        track.forecast_confirmations.saturating_add(1).min(2);
                    let event = Event::ForecastRisk {
                        minutes: (seconds / 60.0).ceil() as u64,
                        reset_minutes: (until_reset.as_secs_f64() / 60.0).ceil() as u64,
                    };
                    if rules.forecast_risk
                        && track.forecast_confirmations == 2
                        && allowed(event, kind, confirmed_at, &mut track.risk)
                    {
                        notices.push(window_notice(event, kind, reset, remaining));
                    }
                } else if ratio >= 1.1 || track.forecast_confirmations < 2 {
                    track.forecast_confirmations = 0;
                }
                let event = Event::Spike(rate);
                if rules.usage_spike
                    && track
                        .last_rate
                        .is_some_and(|before| rate >= (before * 2.0).max(before + 4.0))
                    && allowed(event, kind, confirmed_at, &mut track.spike)
                {
                    notices.push(window_notice(event, kind, reset, remaining));
                }
            } else {
                track.forecast_confirmations = 0;
            }
            track.last_rate = rate;
            if let Pace::Measured { ratio, .. } = data.pace {
                if ratio <= 1.4 {
                    track.high_pace = false;
                } else if ratio > 1.5
                    && !std::mem::replace(&mut track.high_pace, true)
                    && rules.high_usage_pace
                {
                    let event = Event::HighPace(ratio);
                    if allowed(event, kind, confirmed_at, &mut track.pace) {
                        notices.push(window_notice(event, kind, reset, remaining));
                    }
                }
            }
        }
        notices
    }
}

fn kinds() -> [WindowKind; 2] {
    [WindowKind::FiveHours, WindowKind::SevenDays]
}

fn window_notice(
    event: Event,
    kind: WindowKind,
    reset: SystemTime,
    remaining: RemainingPercent,
) -> Notice {
    Notice {
        event,
        window: Some(kind),
        reset: Some(reset),
        remaining: Some(remaining),
    }
}

fn allowed(event: Event, kind: WindowKind, now: Instant, sent: &mut Option<Instant>) -> bool {
    if sent.is_some_and(|last| {
        event
            .cooldown(Some(kind))
            .is_some_and(|cooldown| now.saturating_duration_since(last) < cooldown)
    }) {
        return false;
    }
    *sent = Some(now);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::usage::LimitWindow;
    use std::time::{Duration, UNIX_EPOCH};

    fn sample(at: u64, remaining: f64, reset: u64) -> UsageSnapshot {
        UsageSnapshot {
            short: Some(LimitWindow {
                remaining: RemainingPercent::new(remaining).unwrap(),
                reset_at_utc: Some(UNIX_EPOCH + Duration::from_secs(reset)),
            }),
            long: None,
            observed_at_utc: UNIX_EPOCH + Duration::from_secs(at),
            source: "synthetic",
            account_scope: None,
        }
    }

    #[test]
    fn forecast_requires_two_valid_confirmations_and_respects_cooldown() {
        let start = Instant::now();
        let mut engine = SmartAlerts::default();
        let rules = SmartNotifications::default();
        let windows = [
            WindowAnalytics {
                confidence: Confidence::Medium,
                burn_rate_per_hour: Some(60.0),
                ..WindowAnalytics::default()
            },
            WindowAnalytics::default(),
        ];
        let run = |engine: &mut SmartAlerts, seconds| {
            let reading = sample(seconds, 30.0, 15_000);
            engine.limits(&reading, rules);
            engine.analytics(
                &reading,
                &windows,
                start + Duration::from_secs(seconds),
                rules,
            )
        };
        assert!(run(&mut engine, 1).is_empty());
        assert!(run(&mut engine, 1).is_empty());
        engine.interrupt_analytics();
        assert!(run(&mut engine, 2).is_empty());
        assert!(matches!(
            run(&mut engine, 3)[0].event,
            Event::ForecastRisk { minutes: 30, .. }
        ));
        assert!(run(&mut engine, 3602).is_empty());
        assert_eq!(run(&mut engine, 3603).len(), 1);
        engine.forget_usage();
        assert!(run(&mut engine, 3604).is_empty());
    }

    #[test]
    fn distinguishes_connection_loss_and_recovery_from_quota_changes() {
        let start = Instant::now();
        let mut engine = SmartAlerts::default();
        let rules = SmartNotifications {
            connection_lost: true,
            connection_restored: true,
            ..SmartNotifications::default()
        };
        assert_eq!(engine.connection(start, Connection::Offline, rules), None);
        assert_eq!(
            engine.connection(start + Duration::from_secs(299), Connection::Offline, rules),
            None
        );
        assert_eq!(
            engine
                .connection(start + Duration::from_secs(300), Connection::Offline, rules)
                .unwrap()
                .event,
            Event::ConnectionLost
        );
        assert_eq!(
            engine.connection(start + Duration::from_secs(301), Connection::Offline, rules),
            None
        );
        assert_eq!(
            engine
                .connection(start + Duration::from_secs(302), Connection::Online, rules)
                .unwrap()
                .event,
            Event::ConnectionRestored
        );
        assert!(engine.limits(&sample(20, 1.0, 600), rules).is_empty());
        assert_eq!(
            engine.limits(&sample(21, 0.0, 600), rules)[0].event,
            Event::Exhausted
        );
        assert!(engine.limits(&sample(22, 0.0, 600), rules).is_empty());
        assert_eq!(
            engine.limits(&sample(600, 100.0, 20_000), rules)[0].event,
            Event::Reset
        );
        engine.forget_usage();
        assert!(engine.limits(&sample(601, 0.0, 20_000), rules).is_empty());
    }

    #[test]
    fn pace_rearms_below_its_hysteresis_band_and_spikes_have_a_cooldown() {
        let start = Instant::now();
        let mut engine = SmartAlerts::default();
        let rules = SmartNotifications {
            forecast_risk: false,
            high_usage_pace: true,
            usage_spike: true,
            ..SmartNotifications::default()
        };
        let run = |engine: &mut SmartAlerts, seconds, rate, ratio| {
            let reading = sample(seconds, 30.0, 20_000);
            engine.limits(&reading, rules);
            let windows = [
                WindowAnalytics {
                    confidence: Confidence::Medium,
                    burn_rate_per_hour: Some(rate),
                    pace: Pace::Measured {
                        ratio,
                        elapsed_percent: 40.0,
                        used_percent: ratio * 40.0,
                        band: crate::analytics::PaceBand::High,
                    },
                    ..WindowAnalytics::default()
                },
                WindowAnalytics::default(),
            ];
            engine.analytics(
                &reading,
                &windows,
                start + Duration::from_secs(seconds),
                rules,
            )
        };
        assert!(run(&mut engine, 1, 3.0, 1.5).is_empty());
        let alerts = run(&mut engine, 2, 8.0, 1.6);
        assert!(alerts.iter().any(|alert| alert.event == Event::Spike(8.0)));
        assert!(
            alerts
                .iter()
                .any(|alert| alert.event == Event::HighPace(1.6))
        );
        assert!(run(&mut engine, 7300, 8.0, 1.45).is_empty());
        assert!(run(&mut engine, 7301, 8.0, 1.6).is_empty());
        assert!(run(&mut engine, 7302, 8.0, 1.4).is_empty());
        assert_eq!(
            run(&mut engine, 7303, 8.0, 1.6)[0].event,
            Event::HighPace(1.6)
        );
    }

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
