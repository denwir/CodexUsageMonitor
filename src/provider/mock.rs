use crate::domain::{
    clock::TimeSample,
    usage::{LimitWindow, RemainingPercent, UsageSnapshot, WindowKind},
};

pub fn read(now: TimeSample) -> UsageSnapshot {
    let window = |kind: WindowKind, percent| {
        RemainingPercent::new(percent).map(|remaining| LimitWindow {
            remaining,
            reset_at_utc: now.utc.checked_add(kind.duration() / 2),
        })
    };
    UsageSnapshot {
        short: window(WindowKind::FiveHours, 72.0),
        long: window(WindowKind::SevenDays, 38.0),
        observed_at_utc: now.utc,
        source: "mock",
        account_scope: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::clock::Clock;
    use std::time::{Instant, UNIX_EPOCH};

    struct FixedClock(TimeSample);

    impl Clock for FixedClock {
        fn now(&self) -> TimeSample {
            self.0
        }
    }

    #[test]
    fn same_clock_sample_produces_the_same_mock_reading() {
        let clock = FixedClock(TimeSample {
            monotonic: Instant::now(),
            utc: UNIX_EPOCH,
        });
        let snapshot = read(clock.now());
        assert_eq!(snapshot, read(clock.now()));
        assert_eq!(snapshot.observed_at_utc, UNIX_EPOCH);
        let short = snapshot.window(WindowKind::FiveHours).unwrap();
        assert_eq!(short.remaining.to_string(), "72%");
        assert_eq!(
            short.reset_at_utc,
            Some(UNIX_EPOCH + WindowKind::FiveHours.duration() / 2)
        );
    }
}
