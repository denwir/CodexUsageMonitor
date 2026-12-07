use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::Delivery;
use crate::analytics::Observation;
use crate::domain::usage::{RemainingPercent, UsageSnapshot, WindowKind};

pub(super) const WINDOWS: [(WindowKind, &str); 2] =
    [(WindowKind::FiveHours, "5H"), (WindowKind::SevenDays, "7D")];
const SCHEMA: &str = "
    CREATE TABLE usage_samples (
        id INTEGER PRIMARY KEY,
        recorded_at INTEGER NOT NULL CHECK(recorded_at >= 0),
        scope_id TEXT NOT NULL CHECK(length(scope_id) > 0),
        window_type TEXT NOT NULL,
        window_minutes INTEGER NOT NULL CHECK(window_minutes > 0),
        remaining_percent REAL NOT NULL CHECK(remaining_percent BETWEEN 0 AND 100),
        reset_at INTEGER NOT NULL CHECK(reset_at > recorded_at),
        plan_type TEXT,
        UNIQUE(scope_id, window_type, recorded_at, reset_at, remaining_percent)
    ) STRICT;
    CREATE INDEX usage_samples_retention ON usage_samples(recorded_at);
    PRAGMA user_version = 1;
";
const CONTINUITY: &str = "
    ALTER TABLE usage_samples
      ADD COLUMN connected INTEGER NOT NULL DEFAULT 1 CHECK(connected IN (0, 1));
    PRAGMA user_version = 2;
";
const NOTIFICATIONS: &str = "
    CREATE TABLE notification_events (
        scope_id TEXT NOT NULL,
        event TEXT NOT NULL,
        window_minutes INTEGER NOT NULL,
        reset_at INTEGER NOT NULL,
        sent_at INTEGER NOT NULL,
        PRIMARY KEY(scope_id, event, window_minutes, reset_at)
    ) STRICT, WITHOUT ROWID;
    PRAGMA user_version = 3;
";

pub(super) struct Store(Connection);

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_millis(100))?;
        db.pragma_update(None, "trusted_schema", false)?;
        db.pragma_update(None, "secure_delete", true)?;
        let version: u32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != 3 {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            match tx.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))? {
                0 => {
                    tx.execute_batch(SCHEMA)?;
                    tx.execute_batch(CONTINUITY)?;
                    tx.execute_batch(NOTIFICATIONS)?;
                }
                1 => {
                    tx.execute_batch(CONTINUITY)?;
                    tx.execute_batch(NOTIFICATIONS)?;
                }
                2 => tx.execute_batch(NOTIFICATIONS)?,
                3 => {}
                _ => return Err(rusqlite::Error::InvalidQuery),
            }
            tx.commit()?;
        }
        db.prepare("SELECT recorded_at, scope_id, window_type, window_minutes, remaining_percent, reset_at, plan_type, connected FROM usage_samples LIMIT 0")?;
        Ok(Self(db))
    }

    pub fn record(
        &mut self,
        snapshot: &UsageSnapshot,
        scope: &str,
        plan: Option<&str>,
        checkpoint: u16,
        connected: [bool; 2],
    ) -> rusqlite::Result<()> {
        let Some(now) = timestamp(snapshot.observed_at_utc) else {
            return Ok(());
        };
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for ((kind, label), connected) in WINDOWS.into_iter().zip(connected) {
            let Some(window) = snapshot.window(kind) else {
                continue;
            };
            let Some(reset) = window
                .reset_at_utc
                .and_then(timestamp)
                .filter(|reset| *reset > now)
            else {
                continue;
            };
            let remaining = window.remaining.percent();
            let previous: Option<(i64, i64, f64)> = tx
                .query_row(
                    "SELECT recorded_at, reset_at, remaining_percent FROM usage_samples
                 WHERE scope_id = ?1 AND window_type = ?2 AND recorded_at <= ?3
                 ORDER BY recorded_at DESC, id DESC LIMIT 1",
                    params![scope, label, now],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            if connected
                && previous.is_some_and(|(at, previous_reset, previous_remaining)| {
                    reset == previous_reset
                        && remaining == previous_remaining
                        && now - at < i64::from(checkpoint)
                })
            {
                continue;
            }
            tx.execute(
                "INSERT INTO usage_samples
                 (recorded_at, scope_id, window_type, window_minutes, remaining_percent, reset_at, plan_type, connected)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(scope_id, window_type, recorded_at, reset_at, remaining_percent)
                    DO UPDATE SET connected = min(usage_samples.connected, excluded.connected)
                    WHERE usage_samples.connected != excluded.connected",
                params![now, scope, label, kind.duration().as_secs() as i64 / 60, remaining, reset, plan, connected],
            )?;
        }
        tx.commit()
    }

    pub fn prune(&self, now: SystemTime, days: u8) -> rusqlite::Result<()> {
        if let Some(now) = timestamp(now) {
            self.0.execute(
                "DELETE FROM usage_samples WHERE recorded_at < ?1",
                [now - i64::from(days) * 86_400],
            )?;
        }
        Ok(())
    }

    pub fn prune_notifications(&self, now: SystemTime) -> rusqlite::Result<()> {
        if let Some(now) = timestamp(now) {
            self.0.execute(
                "DELETE FROM notification_events WHERE sent_at < ?1",
                [now - 90 * 86_400],
            )?;
        }
        Ok(())
    }

    pub fn reserve(&self, delivery: &Delivery) -> rusqlite::Result<bool> {
        let Some(now) = timestamp(delivery.at) else {
            return Ok(false);
        };
        let notice = delivery.notice;
        let reset = notice.reset.and_then(timestamp).unwrap_or(0);
        let window_minutes = notice
            .window
            .map_or(0, |kind| kind.duration().as_secs() as i64 / 60);
        let cooldown = notice
            .event
            .cooldown(notice.window)
            .map(|cooldown| now.saturating_sub(cooldown.as_secs() as i64));
        self.0.execute(
            "INSERT INTO notification_events (scope_id, event, window_minutes, reset_at, sent_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(scope_id, event, window_minutes, reset_at)
                DO UPDATE SET sent_at = excluded.sent_at WHERE sent_at <= ?6",
            params![delivery.scope, notice.event.key(), window_minutes, reset, now, cooldown],
        ).map(|changed| changed != 0)
    }

    pub fn clear(&self) -> rusqlite::Result<()> {
        self.0.execute("DELETE FROM usage_samples", [])?;
        Ok(())
    }

    pub fn observations(
        &self,
        scope: &str,
        label: &str,
        from: i64,
        through: i64,
    ) -> rusqlite::Result<Vec<Observation>> {
        let mut query = self.0.prepare(
            "SELECT recorded_at, reset_at, remaining_percent, connected FROM usage_samples
             WHERE scope_id = ?1 AND window_type = ?2 AND recorded_at BETWEEN ?3 AND ?4
             ORDER BY recorded_at, id",
        )?;
        let rows = query.query_map(params![scope, label, from, through], |row| {
            let value: f64 = row.get(2)?;
            let remaining = RemainingPercent::new(value).ok_or(rusqlite::Error::InvalidQuery)?;
            Ok(Observation {
                at: row.get(0)?,
                reset: row.get(1)?,
                remaining,
                connected: row.get(3)?,
            })
        })?;
        let mut points = Vec::<Observation>::new();
        for row in rows {
            let mut point = row?;
            if points
                .last()
                .is_some_and(|previous| previous.at == point.at)
            {
                point.connected &= points.pop().is_some_and(|previous| previous.connected);
            }
            points.push(point);
        }
        Ok(points)
    }
}

pub(super) fn timestamp(time: SystemTime) -> Option<i64> {
    time.duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs()
        .try_into()
        .ok()
}

pub(super) fn load_key(path: &Path) -> io::Result<[u8; 32]> {
    let read = || -> io::Result<_> {
        use std::io::Read;
        let mut file = std::fs::File::open(path)?;
        let mut key = [0; 32];
        file.read_exact(&mut key)?;
        if file.read(&mut [0])? != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid history key",
            ));
        }
        Ok(key)
    };
    match read() {
        Ok(key) => Ok(key),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut key = [0; 32];
            getrandom::fill(&mut key)
                .map_err(|_| io::Error::other("could not generate history key"))?;
            let directory = path
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let mut file = tempfile::NamedTempFile::new_in(directory)?;
            file.write_all(&key)?;
            file.as_file().sync_all()?;
            match file.persist_noclobber(path) {
                Ok(_) => Ok(key),
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => read(),
                Err(error) => Err(error.error),
            }
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::usage::{LimitWindow, RemainingPercent};

    fn sample(at: u64, remaining: f64, reset: u64) -> UsageSnapshot {
        let short = RemainingPercent::new(remaining).map(|remaining| LimitWindow {
            remaining,
            reset_at_utc: Some(UNIX_EPOCH + Duration::from_secs(reset)),
        });
        UsageSnapshot {
            short,
            long: None,
            observed_at_utc: UNIX_EPOCH + Duration::from_secs(at),
            source: "synthetic",
            account_scope: None,
        }
    }

    #[test]
    fn stores_scoped_observations_and_prunes_after_reopening() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        let mut db = Store::open(&path).unwrap();
        let version: u32 =
            db.0.pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
        assert_eq!(version, 3);
        for (at, remaining, reset, scope) in [
            (100, 40.0, 1000, "a"),
            (100, 40.0, 1000, "a"),
            (399, 40.0, 1000, "a"),
            (400, 40.0, 1000, "a"),
            (401, 35.0, 1000, "a"),
            (402, 35.0, 1100, "a"),
            (402, 35.0, 1100, "b"),
            (403, 101.0, 1100, "a"),
            (404, 20.0, 404, "a"),
        ] {
            db.record(&sample(at, remaining, reset), scope, None, 300, [true; 2])
                .unwrap();
        }
        drop(db);
        let db = Store::open(&path).unwrap();
        let observations = db.observations("a", "5H", 390, 402).unwrap();
        assert_eq!(
            observations
                .iter()
                .map(|point| point.at)
                .collect::<Vec<_>>(),
            [400, 401, 402]
        );
        assert!(db.observations("a", "7D", 0, 500).unwrap().is_empty());
        let count = || {
            db.0.query_row("SELECT count(*) FROM usage_samples", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
        };
        assert_eq!(count(), 5);
        db.prune(UNIX_EPOCH + Duration::from_secs(7 * 86_400 + 401), 7)
            .unwrap();
        assert_eq!(count(), 3);
        db.clear().unwrap();
        assert_eq!(count(), 0);
    }

    #[test]
    fn reports_busy_unknown_and_corrupt_databases_without_overwriting_them() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        let mut db = Store::open(&path).unwrap();
        let mut other = Store::open(&path).unwrap();
        let lock = other
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let error = db
            .record(&sample(100, 50.0, 200), "scope", None, 300, [true; 2])
            .unwrap_err();
        assert_eq!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        drop(lock);
        db.record(&sample(100, 50.0, 200), "scope", None, 300, [true; 2])
            .unwrap();
        db.0.pragma_update(None, "user_version", 4).unwrap();
        drop(db);
        drop(other);
        assert!(Store::open(&path).is_err());
        std::fs::write(&path, "corrupt data").unwrap();
        assert!(Store::open(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"corrupt data");
    }

    #[test]
    fn scope_key_survives_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.key");
        assert_eq!(load_key(&path).unwrap(), load_key(&path).unwrap());
        std::fs::write(&path, [0; 33]).unwrap();
        assert!(load_key(&path).is_err());
    }

    #[test]
    fn migration_preserves_existing_observations() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute(
            "INSERT INTO usage_samples VALUES (1, 100, 'a', '5H', 300, 50, 200, NULL)",
            [],
        )
        .unwrap();
        drop(db);
        let db = Store::open(&path).unwrap();
        let rows = db.observations("a", "5H", 0, 150).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].connected);
    }

    #[test]
    fn notification_reservations_survive_restart_and_respect_scope_and_cooldown() {
        use crate::domain::notifications::{Event, Notice};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        let now = UNIX_EPOCH + Duration::from_secs(50_000);
        let mut delivery = Delivery {
            notice: Notice {
                event: Event::ForecastRisk {
                    minutes: 30,
                    reset_minutes: 120,
                },
                window: Some(WindowKind::FiveHours),
                remaining: RemainingPercent::new(20.0),
                reset: Some(now + Duration::from_secs(7200)),
            },
            scope: "scope-a".into(),
            at: now,
            observation: None,
        };
        assert!(Store::open(&path).unwrap().reserve(&delivery).unwrap());
        let db = Store::open(&path).unwrap();
        assert!(!db.reserve(&delivery).unwrap());
        delivery.at += Duration::from_secs(3600);
        assert!(db.reserve(&delivery).unwrap());
        delivery.scope = "scope-b".into();
        assert!(db.reserve(&delivery).unwrap());
        delivery.notice.event = Event::Exhausted;
        assert!(db.reserve(&delivery).unwrap());
        delivery.at += Duration::from_secs(3600);
        assert!(!db.reserve(&delivery).unwrap());
    }
}
