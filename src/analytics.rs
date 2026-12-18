use crate::domain::usage::{RemainingPercent, WindowKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confidence {
    Insufficient,
    Low,
    Medium,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Forecast {
    Collecting,
    Stable,
    Safe,
    AtRisk,
    Critical { hours: f64 },
    Exhausted,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaceBand {
    Economical,
    Balanced,
    Elevated,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pace {
    Unavailable,
    Collecting,
    Measured {
        ratio: f64,
        elapsed_percent: f64,
        used_percent: f64,
        band: PaceBand,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Observation {
    pub at: i64,
    pub reset: i64,
    pub remaining: RemainingPercent,
    pub connected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrendPoint {
    pub at: i64,
    pub remaining: RemainingPercent,
    pub connected: bool,
    pub reset: bool,
}

#[derive(Debug)]
pub struct WindowAnalytics {
    pub forecast: Forecast,
    pub confidence: Confidence,
    pub pace: Pace,
    pub trend: Vec<TrendPoint>,
    pub trend_drop: Option<f64>,
    pub burn_rate_per_hour: Option<f64>,
    pub budget_per_hour: Option<f64>,
    pub budget_per_day: Option<f64>,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TrendDirection {
    #[default]
    Unknown,
    Stable,
    Decreasing,
    Accelerating,
    Reset,
}

impl WindowAnalytics {
    pub(crate) fn reliable_burn_rate(&self) -> Option<f64> {
        let reliable = matches!(self.confidence, Confidence::Medium | Confidence::High);
        self.burn_rate_per_hour
            .filter(|rate| reliable && *rate > 0.05)
    }

    #[cfg(any(windows, test))]
    pub(crate) fn trend_direction(&self) -> TrendDirection {
        let [.., previous, current] = self.trend.as_slice() else {
            return TrendDirection::Unknown;
        };
        if current.reset {
            return TrendDirection::Reset;
        }
        if !current.connected || current.at <= previous.at {
            return TrendDirection::Unknown;
        }
        let drop = previous.remaining.percent() - current.remaining.percent();
        if drop < 0.0 {
            return TrendDirection::Unknown;
        }
        if drop == 0.0 {
            return TrendDirection::Stable;
        }
        let latest_rate = drop * 3600.0 / (current.at - previous.at) as f64;
        if self
            .reliable_burn_rate()
            .is_some_and(|baseline| rate_spiked(latest_rate, baseline))
        {
            TrendDirection::Accelerating
        } else {
            TrendDirection::Decreasing
        }
    }
}

pub(crate) fn rate_spiked(rate: f64, baseline: f64) -> bool {
    rate >= (baseline * 2.0).max(baseline + 4.0)
}

pub(crate) fn remaining_budget_per_hour(remaining: RemainingPercent, seconds: f64) -> Option<f64> {
    (seconds > 0.0).then(|| remaining.percent() * 3600.0 / seconds)
}

impl Default for WindowAnalytics {
    fn default() -> Self {
        Self {
            forecast: Forecast::Unavailable,
            confidence: Confidence::Insufficient,
            pace: Pace::Unavailable,
            trend: Vec::new(),
            trend_drop: None,
            burn_rate_per_hour: None,
            budget_per_hour: None,
            budget_per_day: None,
        }
    }
}

pub struct Policy {
    pub horizon: i64,
    min_duration: i64,
    min_samples: usize,
    half_life: f64,
}

impl Policy {
    pub fn for_window(kind: WindowKind) -> Self {
        match kind {
            WindowKind::FiveHours => Self {
                horizon: 3600,
                min_duration: 900,
                min_samples: 5,
                half_life: 1800.0,
            },
            WindowKind::SevenDays => Self {
                horizon: 86_400,
                min_duration: 7200,
                min_samples: 12,
                half_life: 43_200.0,
            },
        }
    }
}

pub fn pace(
    remaining: RemainingPercent,
    now: i64,
    start: Option<i64>,
    reset: i64,
    duration: i64,
) -> Pace {
    let Some(start) = start else {
        return Pace::Unavailable;
    };
    if duration <= 0 || reset.checked_sub(start) != Some(duration) || now <= start || now >= reset {
        return Pace::Unavailable;
    }
    let elapsed_percent = 100.0 * (now - start) as f64 / duration as f64;
    if elapsed_percent < 5.0 {
        return Pace::Collecting;
    }
    let used_percent = 100.0 - remaining.percent();
    let ratio = used_percent / elapsed_percent;
    let band = if ratio < 0.8 {
        PaceBand::Economical
    } else if ratio <= 1.2 {
        PaceBand::Balanced
    } else if ratio <= 1.5 {
        PaceBand::Elevated
    } else {
        PaceBand::High
    };
    Pace::Measured {
        ratio,
        elapsed_percent,
        used_percent,
        band,
    }
}

pub fn analyze(
    kind: WindowKind,
    observations: &[Observation],
    now: i64,
    window_start: Option<i64>,
    stale_after: i64,
    maximum_gap: i64,
) -> WindowAnalytics {
    let Some(last) = observations.last().copied() else {
        return WindowAnalytics::default();
    };
    if last.at > now || now.saturating_sub(last.at) >= stale_after {
        return WindowAnalytics::default();
    }
    let policy = Policy::for_window(kind);
    let points = &observations
        [observations.partition_point(|p| p.at < now.saturating_sub(policy.horizon))..];
    let mut previous: Option<Observation> = None;
    let mut trend_drop = None;
    let trend = points
        .iter()
        .map(|&point| {
            let reset = previous.is_some_and(|p| point.reset > p.reset && point.at >= p.reset);
            let connected =
                previous.is_some_and(|p| adjacent(p, point, maximum_gap) && point.reset == p.reset);
            if connected && let Some(previous) = previous {
                *trend_drop.get_or_insert(0.0) +=
                    (previous.remaining.percent() - point.remaining.percent()).max(0.0);
            }
            previous = Some(point);
            TrendPoint {
                at: point.at,
                remaining: point.remaining,
                connected,
                reset,
            }
        })
        .collect();
    let reset_seconds = last.reset.saturating_sub(now);
    let budget_per_hour = remaining_budget_per_hour(last.remaining, reset_seconds as f64);
    let mut result = WindowAnalytics {
        pace: pace(
            last.remaining,
            now,
            window_start,
            last.reset,
            kind.duration().as_secs() as i64,
        ),
        trend,
        trend_drop,
        budget_per_hour,
        budget_per_day: budget_per_hour
            .filter(|_| kind == WindowKind::SevenDays)
            .map(|per_hour| per_hour * 24.0),
        ..WindowAnalytics::default()
    };
    if last.remaining.percent() == 0.0 {
        result.forecast = Forecast::Exhausted;
        return result;
    }
    if reset_seconds <= 0 {
        return result;
    }
    let mut weight = 0.0;
    let mut first_moment = 0.0;
    let mut second_moment = 0.0;
    let mut seen = 1;
    let mut duration = 0;
    for pair in points.windows(2).rev() {
        let [before, after] = [pair[0], pair[1]];
        let drop = before.remaining.percent() - after.remaining.percent();
        if !adjacent(before, after, maximum_gap) || drop < 0.0 || before.reset != after.reset {
            break;
        }
        let seconds = after.at - before.at;
        let rate = drop * 3600.0 / seconds as f64;
        let weighted_time =
            seconds as f64 * (-(last.at - after.at) as f64 / policy.half_life).exp2();
        weight += weighted_time;
        first_moment += weighted_time * rate;
        second_moment += weighted_time * rate * rate;
        seen += 1;
        duration += seconds;
    }
    if duration < policy.min_duration || seen < policy.min_samples {
        result.forecast = Forecast::Collecting;
        return result;
    }
    let rate = first_moment / weight;
    result.burn_rate_per_hour = Some(rate);
    let stability = (second_moment / weight - rate * rate).max(0.0).sqrt() / rate.max(0.05);
    result.confidence = if stability > 1.0 || now - last.at > stale_after / 2 {
        Confidence::Low
    } else if stability <= 0.5
        && duration >= 2 * policy.min_duration
        && seen >= 2 * policy.min_samples
    {
        Confidence::High
    } else {
        Confidence::Medium
    };
    result.forecast = if rate <= 0.05 {
        Forecast::Stable
    } else {
        let hours = last.remaining.percent() / rate;
        let ratio = hours * 3600.0 / reset_seconds as f64;
        if ratio > 1.2 {
            Forecast::Safe
        } else if ratio < 0.9 {
            Forecast::Critical { hours }
        } else {
            Forecast::AtRisk
        }
    };
    result
}

fn adjacent(before: Observation, after: Observation, gap: i64) -> bool {
    after.connected
        && after.at > before.at
        && after.at.saturating_sub(before.at) <= gap
        && before.at < before.reset
        && after.at < after.reset
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observed_trend_distinguishes_spikes_resets_and_disconnected_points() {
        let point = |at, remaining| TrendPoint {
            at,
            remaining: RemainingPercent::new(remaining).unwrap(),
            connected: true,
            reset: false,
        };
        let mut data = WindowAnalytics {
            confidence: Confidence::Medium,
            burn_rate_per_hour: Some(5.0),
            trend: vec![point(0, 80.0), point(360, 80.0)],
            ..Default::default()
        };
        assert_eq!(data.trend_direction(), TrendDirection::Stable);
        data.trend[1] = point(360, 79.5);
        assert_eq!(data.trend_direction(), TrendDirection::Decreasing);
        data.trend[1] = point(360, 78.0);
        assert_eq!(data.trend_direction(), TrendDirection::Accelerating);
        data.confidence = Confidence::Low;
        assert_eq!(data.trend_direction(), TrendDirection::Decreasing);
        data.trend[1].connected = false;
        assert_eq!(data.trend_direction(), TrendDirection::Unknown);
        data.trend[1].reset = true;
        assert_eq!(data.trend_direction(), TrendDirection::Reset);
    }

    fn observation(at: i64, remaining: f64, reset: i64) -> Observation {
        Observation {
            at,
            remaining: RemainingPercent::new(remaining).unwrap(),
            reset,
            connected: true,
        }
    }

    fn short(points: &[Observation]) -> WindowAnalytics {
        analyze(WindowKind::FiveHours, points, 1800, None, 300, 600)
    }

    #[test]
    fn uniform_and_irregular_5h_observations_produce_the_same_exhaustion_forecast() {
        for intervals in [
            [0, 300, 600, 900, 1200, 1500, 1800],
            [0, 120, 480, 610, 900, 1400, 1800],
        ] {
            let points = intervals.map(|at| observation(at, 50.0 - at as f64 / 180.0, 12_600));
            let result = short(&points);
            assert!((result.burn_rate_per_hour.unwrap() - 20.0).abs() < 1e-10);
            let Forecast::Critical { hours } = result.forecast else {
                panic!("{:?}", result.forecast)
            };
            assert!((hours - 2.0).abs() < 1e-10);
            assert_eq!(result.confidence, Confidence::Medium);
            assert_eq!(result.pace, Pace::Unavailable);
            assert!((result.budget_per_hour.unwrap() - 40.0 / 3.0).abs() < 1e-10);
        }
    }

    #[test]
    fn recent_intervals_have_more_weight() {
        let build = |remaining: [f64; 7]| {
            let points = std::array::from_fn::<_, 7, _>(|index| {
                observation(index as i64 * 300, remaining[index], 3600)
            });
            short(&points).burn_rate_per_hour.unwrap()
        };
        assert!(build([90.0, 89.0, 88.0, 87.0, 85.0, 82.0, 78.0]) > 24.0);
        assert!(build([90.0, 86.0, 83.0, 81.0, 80.0, 79.0, 78.0]) < 24.0);
    }

    #[test]
    fn forecast_respects_confidence_boundaries_and_reset_proximity() {
        let run = |reset| {
            short(
                &(0..10)
                    .map(|i| observation(i * 200, 50.0 - i as f64 * 10.0 / 9.0, reset))
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(run(7200).forecast, Forecast::Safe);
        assert_eq!(run(9000).forecast, Forecast::AtRisk);
        assert_eq!(run(9000).confidence, Confidence::High);
        let flat = (0..7)
            .map(|i| observation(i * 300, 40.0, 9000))
            .collect::<Vec<_>>();
        assert_eq!(short(&flat).forecast, Forecast::Stable);
        assert_eq!(
            short(&[observation(1800, 0.0, 9000)]).forecast,
            Forecast::Exhausted
        );
        assert_eq!(
            short(&[observation(1490, 0.0, 9000)]).forecast,
            Forecast::Unavailable
        );
        assert_eq!(short(&[]).forecast, Forecast::Unavailable);
    }

    #[test]
    fn reset_recovery_and_gaps_cut_off_previous_forecast_data() {
        let points = std::array::from_fn::<_, 6, _>(|index| {
            observation(index as i64 * 300, 60.0 - index as f64, 9000)
        });
        for point in [
            observation(1800, 90.0, 9000),
            observation(1800, 52.0, 12_000),
            Observation {
                connected: false,
                ..observation(1800, 52.0, 9000)
            },
        ] {
            let mut rows = points.to_vec();
            rows.push(point);
            assert_eq!(short(&rows).forecast, Forecast::Collecting);
        }
        let disconnected = short(&[points[0], points[1], observation(1800, 20.0, 9000)]);
        assert!(!disconnected.trend.last().unwrap().connected);
        assert_eq!(disconnected.trend_drop, Some(1.0));
        let reset = short(&[
            observation(1500, 3.0, 1600),
            observation(1800, 99.0, 19_600),
        ]);
        assert!(reset.trend[1].reset && !reset.trend[1].connected);
        assert_eq!(reset.trend_drop, None);
    }

    #[test]
    fn weekly_observation_minimum_and_remaining_budget() {
        let points = (0..=24)
            .map(|i| observation(i * 300, 75.0 - i as f64, 93_600))
            .collect::<Vec<_>>();
        let weekly =
            |points: &[Observation]| analyze(WindowKind::SevenDays, points, 7200, None, 300, 600);
        assert_eq!(weekly(&points[1..]).forecast, Forecast::Collecting);
        let result = weekly(&points);
        let Forecast::Critical { hours } = result.forecast else {
            panic!("{:?}", result.forecast)
        };
        assert!((hours - 4.25).abs() < 1e-10);
        assert_eq!(result.budget_per_day, Some(51.0));
    }

    #[test]
    fn pace_requires_confirmed_boundaries_and_classifies_inclusive_limits() {
        let calculate = |remaining, now, start| {
            pace(
                RemainingPercent::new(remaining).unwrap(),
                now,
                start,
                100,
                100,
            )
        };
        assert_eq!(calculate(80.0, 50, None), Pace::Unavailable);
        assert_eq!(calculate(80.0, 0, Some(0)), Pace::Unavailable);
        assert_eq!(calculate(98.0, 2, Some(0)), Pace::Collecting);
        for (remaining, now, expected, expected_band) in [
            (80.0, 50, 0.4, PaceBand::Economical),
            (60.0, 40, 1.0, PaceBand::Balanced),
            (28.0, 40, 1.8, PaceBand::High),
            (100.0, 50, 0.0, PaceBand::Economical),
            (60.0, 50, 0.8, PaceBand::Balanced),
            (40.0, 50, 1.2, PaceBand::Balanced),
            (25.0, 50, 1.5, PaceBand::Elevated),
        ] {
            let Pace::Measured { ratio, band, .. } = calculate(remaining, now, Some(0)) else {
                panic!()
            };
            assert_eq!((ratio, band), (expected, expected_band));
        }
    }
}
