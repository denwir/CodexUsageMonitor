use std::time::SystemTime;

use serde::Deserialize;

use crate::{
    analytics::{Confidence, Forecast, Pace, PaceBand, WindowAnalytics, remaining_budget_per_hour},
    config::{AnalyticsConfig, DashboardConfig, DashboardMode},
    domain::{
        state::{Connection, Freshness, UsageView},
        usage::{RemainingPercent, ResetStatus, WindowKind},
    },
};

use super::{Rect, px};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Dashboard {
    compact_size: (i32, i32),
    standard_size: (i32, i32),
    compact_radius: i32,
    radius: i32,
    pub card_radius: f32,
    pub card_padding: f32,
    pub padding: i32,
    pub card_gap: f32,
    pub chart_height: f32,
    pub ring_diameter: f32,
    pub ring_stroke: f32,
    pub display: (f32, u16),
    pub heading: (f32, u16),
    pub body: (f32, u16),
}

pub(crate) struct WeeklyBudget {
    pub remaining: Option<RemainingPercent>,
    pub allowance_per_day: Option<f64>,
    pub elapsed: Option<f64>,
    pub pace: Option<(f64, PaceBand)>,
}

impl WeeklyBudget {
    pub fn from_view(
        view: &UsageView<'_>,
        analytics: Option<&WindowAnalytics>,
        now: SystemTime,
    ) -> Self {
        let weekly = view.snapshot.and_then(|sample| sample.long);
        let window = weekly
            .filter(|_| {
                view.freshness == Freshness::Fresh
                    && matches!(view.connection, Connection::Online | Connection::Refreshing)
            })
            .and_then(|window| match window.reset_status(now) {
                ResetStatus::Remaining(duration) => Some((window.remaining, duration)),
                _ => None,
            });
        let data = window.and(analytics);
        let allowance_per_day = data.and_then(|window| window.budget_per_day).or_else(|| {
            let (remaining, duration) = window?;
            remaining_budget_per_hour(remaining, duration.as_secs_f64()).map(|rate| rate * 24.0)
        });
        let (elapsed, pace) = match data.map(|window| window.pace) {
            Some(Pace::Measured {
                elapsed_percent,
                ratio,
                band,
                ..
            }) => (Some(elapsed_percent), Some((ratio, band))),
            _ => (None, None),
        };
        Self {
            remaining: weekly.map(|window| window.remaining),
            allowance_per_day,
            elapsed,
            pace,
        }
    }
}

impl Dashboard {
    pub fn size(&self, mode: DashboardMode) -> (i32, i32) {
        match mode {
            DashboardMode::Compact => self.compact_size,
            DashboardMode::Standard => self.standard_size,
        }
    }

    pub fn radius(&self, mode: DashboardMode) -> i32 {
        if mode == DashboardMode::Compact {
            self.compact_radius
        } else {
            self.radius
        }
    }

    pub fn fit(&self, config: DashboardConfig, work: Rect, dpi: u32) -> Option<DashboardMode> {
        use DashboardMode::{Compact, Standard};
        let modes: &[_] = match config.mode {
            Compact => &[Compact],
            Standard => &[Standard, Compact],
        };
        (dpi > 0).then_some(())?;
        modes
            .iter()
            .copied()
            .take(if config.adaptive_layout {
                modes.len()
            } else {
                1
            })
            .find(|&mode| {
                let (width, height) = self.size(mode);
                px(width, dpi) <= work.width() && px(height, dpi) <= work.height()
            })
    }

    pub fn buttons(&self, mode: DashboardMode) -> [Rect; 2] {
        let (width, height) = self.size(mode);
        if mode == DashboardMode::Compact {
            [
                button(width - 48, 20, 32),
                button(width - 44, height - 44, 28),
            ]
        } else {
            let last = width - self.padding - 32;
            [button(last - 40, 16, 32), button(last, 16, 32)]
        }
    }
}

fn button(left: i32, top: i32, size: i32) -> Rect {
    Rect {
        left,
        top,
        right: left + size,
        bottom: top + size,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Insight {
    Exhausted,
    Stale,
    Unavailable,
    Partial,
    Critical { minutes: u64 },
    Risk,
    HighPace,
    OnTrack,
    Collecting,
    Disabled,
}

pub(crate) fn insight(
    view: &UsageView<'_>,
    data: [Option<&WindowAnalytics>; 2],
    options: DashboardConfig,
    analytics: AnalyticsConfig,
    now: SystemTime,
) -> Insight {
    let active = matches!(view.connection, Connection::Online | Connection::Refreshing);
    let fresh = active && view.freshness == Freshness::Fresh;
    let windows = [WindowKind::FiveHours, WindowKind::SevenDays].map(|kind| {
        view.snapshot
            .and_then(|snapshot| snapshot.window(kind))
            .filter(|window| window.reset_status(now) != ResetStatus::AwaitingRefresh)
    });
    if fresh
        && windows
            .iter()
            .flatten()
            .any(|window| window.remaining.percent() == 0.0)
    {
        return Insight::Exhausted;
    }
    if view.freshness == Freshness::Stale {
        return Insight::Stale;
    }
    if !fresh || windows.iter().all(Option::is_none) {
        return Insight::Unavailable;
    }
    if windows.iter().any(Option::is_none) {
        return Insight::Partial;
    }
    let forecast_enabled = options.show_forecast && analytics.forecast_enabled;
    let pace_enabled = options.show_pace && analytics.pace_enabled;
    let forecasts = data.map(|window| {
        window
            .filter(|w| matches!(w.confidence, Confidence::Medium | Confidence::High))
            .map(|w| w.forecast)
    });
    if forecast_enabled {
        let critical = forecasts
            .into_iter()
            .flatten()
            .filter_map(|forecast| match forecast {
                Forecast::Critical { hours } => Some((hours * 60.0).ceil() as u64),
                _ => None,
            })
            .min();
        if let Some(minutes) = critical {
            return Insight::Critical { minutes };
        }
        if forecasts.contains(&Some(Forecast::AtRisk)) {
            return Insight::Risk;
        }
    }
    if pace_enabled
        && data.into_iter().flatten().any(|window| {
            matches!(
                window.pace,
                Pace::Measured {
                    band: PaceBand::High,
                    ..
                }
            )
        })
    {
        return Insight::HighPace;
    }
    if forecast_enabled
        && forecasts
            .iter()
            .all(|forecast| matches!(forecast, Some(Forecast::Safe | Forecast::Stable)))
    {
        return Insight::OnTrack;
    }
    if forecast_enabled || pace_enabled {
        Insight::Collecting
    } else {
        Insight::Disabled
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::domain::usage::{LimitWindow, UsageSnapshot};

    fn snapshot(short: f64, long: f64) -> UsageSnapshot {
        let window = |remaining| LimitWindow {
            remaining: RemainingPercent::new(remaining).unwrap(),
            reset_at_utc: Some(UNIX_EPOCH + Duration::from_secs(2 * 86_400)),
        };
        UsageSnapshot {
            short: Some(window(short)),
            long: Some(window(long)),
            observed_at_utc: UNIX_EPOCH,
            source: "mock",
            account_scope: None,
        }
    }

    fn fresh(snapshot: &UsageSnapshot) -> UsageView<'_> {
        UsageView {
            connection: Connection::Online,
            freshness: Freshness::Fresh,
            snapshot: Some(snapshot),
            last_success: Some(snapshot.observed_at_utc),
        }
    }

    #[test]
    fn insights_choose_one_result_by_priority_and_respect_visibility_options() {
        let reading = snapshot(80.0, 60.0);
        let exhausted = snapshot(0.0, 60.0);
        let evaluate = |view: UsageView<'_>, choices, data| {
            insight(&view, data, choices, AnalyticsConfig::default(), UNIX_EPOCH)
        };
        let options = DashboardConfig::default();
        let rapid = WindowAnalytics {
            confidence: Confidence::High,
            forecast: Forecast::Critical { hours: 2.0 },
            pace: Pace::Measured {
                ratio: 1.8,
                elapsed_percent: 22.0,
                used_percent: 40.0,
                band: PaceBand::High,
            },
            ..Default::default()
        };
        let sooner = WindowAnalytics {
            confidence: Confidence::Medium,
            forecast: Forecast::Critical { hours: 0.75 },
            ..Default::default()
        };
        let both = [Some(&rapid), Some(&sooner)];
        assert_eq!(
            evaluate(fresh(&exhausted), options, both),
            Insight::Exhausted
        );
        assert_eq!(
            evaluate(
                UsageView {
                    freshness: Freshness::Stale,
                    ..fresh(&exhausted)
                },
                options,
                both
            ),
            Insight::Stale
        );
        assert_eq!(
            evaluate(fresh(&reading), options, both),
            Insight::Critical { minutes: 45 }
        );
        let risk = WindowAnalytics {
            forecast: Forecast::AtRisk,
            confidence: Confidence::High,
            pace: rapid.pace,
            ..Default::default()
        };
        assert_eq!(
            evaluate(fresh(&reading), options, [Some(&risk), None]),
            Insight::Risk
        );
        let hide_forecast = DashboardConfig {
            show_forecast: false,
            ..options
        };
        assert_eq!(
            evaluate(fresh(&reading), hide_forecast, [Some(&risk), Some(&sooner)]),
            Insight::HighPace
        );
        let stable = WindowAnalytics {
            confidence: Confidence::Medium,
            forecast: Forecast::Stable,
            ..Default::default()
        };
        assert_eq!(
            evaluate(fresh(&reading), options, [Some(&stable); 2]),
            Insight::OnTrack
        );
        assert_eq!(
            evaluate(fresh(&reading), options, [Some(&stable), None]),
            Insight::Collecting
        );
    }

    #[test]
    fn weekly_budget_preserves_allowance_without_assuming_window_start() {
        let reading = snapshot(80.0, 50.0);
        let budget = WeeklyBudget::from_view(&fresh(&reading), None, UNIX_EPOCH);
        assert_eq!(budget.remaining, RemainingPercent::new(50.0));
        assert_eq!(budget.allowance_per_day, Some(25.0));
        assert_eq!(budget.elapsed, None);
        assert_eq!(budget.pace, None);
        let measured = WindowAnalytics {
            budget_per_day: Some(25.1),
            pace: Pace::Measured {
                ratio: 1.7,
                elapsed_percent: 29.0,
                used_percent: 50.0,
                band: PaceBand::High,
            },
            ..Default::default()
        };
        let budget = WeeklyBudget::from_view(&fresh(&reading), Some(&measured), UNIX_EPOCH);
        assert_eq!(budget.allowance_per_day, Some(25.1));
        assert_eq!(budget.elapsed, Some(29.0));
        assert_eq!(budget.pace, Some((1.7, PaceBand::High)));
        let stale = UsageView {
            freshness: Freshness::Stale,
            ..fresh(&reading)
        };
        let budget = WeeklyBudget::from_view(&stale, Some(&measured), UNIX_EPOCH);
        assert!(budget.remaining.is_some());
        assert!(budget.allowance_per_day.is_none() && budget.pace.is_none());
    }
}
