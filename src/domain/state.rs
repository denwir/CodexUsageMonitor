use std::time::{Duration, Instant, SystemTime};

use super::usage::UsageSnapshot;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Connection {
    #[default]
    Loading,
    Refreshing,
    Online,
    Offline,
    Unauthorized,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Offline,
    Unauthorized,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness {
    Missing,
    Fresh,
    Stale,
    Expired,
}

pub struct UsageView<'a> {
    pub connection: Connection,
    pub freshness: Freshness,
    pub snapshot: Option<&'a UsageSnapshot>,
    pub last_success: Option<SystemTime>,
}

#[derive(Clone, Default)]
pub struct UsageState {
    connection: Connection,
    reading: Option<(UsageSnapshot, Instant)>,
}

impl UsageState {
    pub fn connection(&self) -> Connection {
        self.connection
    }

    pub fn begin_refresh(&mut self) {
        self.connection = Connection::Refreshing;
    }

    pub fn refreshed(&mut self, snapshot: UsageSnapshot, received_at: Instant) {
        self.connection = Connection::Online;
        self.reading = Some((snapshot, received_at));
    }

    pub fn refresh_failed(&mut self, failure: Failure) {
        self.connection = match failure {
            Failure::Offline => Connection::Offline,
            Failure::Unauthorized => Connection::Unauthorized,
            Failure::Unsupported => Connection::Unsupported,
        };
    }

    pub fn clear_reading(&mut self) {
        self.reading = None;
    }

    pub fn view(
        &self,
        now: Instant,
        stale_after: Duration,
        expires_after: Duration,
    ) -> UsageView<'_> {
        let (freshness, snapshot) = match &self.reading {
            None => (Freshness::Missing, None),
            Some((snapshot, received_at)) => {
                let age = now.saturating_duration_since(*received_at);
                if age >= expires_after {
                    (Freshness::Expired, None)
                } else if age >= stale_after {
                    (Freshness::Stale, Some(snapshot))
                } else {
                    (Freshness::Fresh, Some(snapshot))
                }
            }
        };
        UsageView {
            connection: self.connection,
            freshness,
            snapshot,
            last_success: self
                .reading
                .as_ref()
                .map(|(snapshot, _)| snapshot.observed_at_utc),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::usage::{LimitWindow, RemainingPercent, WindowKind};
    use std::time::UNIX_EPOCH;

    #[test]
    fn failed_refresh_retains_reading_until_expiry_and_can_recover() {
        let now = Instant::now();
        let stale = Duration::from_secs(300);
        let expiry = Duration::from_secs(86_400);
        let mut state = UsageState::default();
        let initial = state.view(now, stale, expiry);
        assert_eq!(initial.connection, Connection::Loading);
        assert_eq!(initial.freshness, Freshness::Missing);
        assert!(initial.snapshot.is_none());

        let snapshot = UsageSnapshot {
            short: Some(LimitWindow {
                remaining: RemainingPercent::new(55.0).unwrap(),
                reset_at_utc: None,
            }),
            long: None,
            observed_at_utc: UNIX_EPOCH,
            source: "test",
            account_scope: None,
        };
        state.refreshed(snapshot.clone(), now);
        let just_before_stale = now + stale - Duration::from_millis(1);
        let latest = state.view(just_before_stale, stale, expiry);
        assert_eq!(latest.freshness, Freshness::Fresh);
        assert!(
            latest
                .snapshot
                .unwrap()
                .window(WindowKind::SevenDays)
                .is_none()
        );

        state.begin_refresh();
        let refreshing = state.view(just_before_stale, stale, expiry);
        assert_eq!(refreshing.connection, Connection::Refreshing);
        assert_eq!(refreshing.snapshot, Some(&snapshot));

        state.refresh_failed(Failure::Offline);
        let at_stale = state.view(now + stale, stale, expiry);
        assert_eq!(at_stale.connection, Connection::Offline);
        assert_eq!(at_stale.freshness, Freshness::Stale);
        assert_eq!(at_stale.snapshot, Some(&snapshot));
        let expired = state.view(now + expiry, stale, expiry);
        assert_eq!(expired.freshness, Freshness::Expired);
        assert!(expired.snapshot.is_none());
        assert_eq!(expired.last_success, Some(snapshot.observed_at_utc));

        state.refreshed(snapshot, now + expiry);
        let recovered = state.view(now + expiry, stale, expiry);
        assert_eq!(recovered.connection, Connection::Online);
        assert_eq!(recovered.freshness, Freshness::Fresh);
    }

    #[test]
    fn failures_without_a_reading_have_no_quota() {
        let now = Instant::now();
        let mut state = UsageState::default();
        for (failure, connection) in [
            (Failure::Offline, Connection::Offline),
            (Failure::Unauthorized, Connection::Unauthorized),
            (Failure::Unsupported, Connection::Unsupported),
        ] {
            state.refresh_failed(failure);
            let view = state.view(now, Duration::from_secs(300), Duration::from_secs(86_400));
            assert_eq!(view.connection, connection);
            assert_eq!(view.freshness, Freshness::Missing);
            assert!(view.snapshot.is_none());
        }
    }
}
