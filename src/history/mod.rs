mod sqlite;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::watch;

use crate::analytics::{self, Forecast, Observation, Policy, WindowAnalytics};
use crate::config::HistoryConfig;
use crate::domain::clock::TimeSample;
use crate::domain::notifications::Notice;
use crate::domain::usage::UsageSnapshot;

use sqlite::Store;

const RETRY: Duration = Duration::from_secs(30);
const DAY: Duration = Duration::from_secs(86_400);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Disabled,
    Saving,
    Ready,
    Unavailable,
    ClearPending,
    Cleared,
}

#[derive(Clone, Copy)]
struct Control {
    config: HistoryConfig,
    notifications: bool,
    clear: u64,
    generation: u64,
    stop: bool,
}

enum Event {
    Wake,
    Reserve(Delivery),
    Sample {
        generation: u64,
        continuity: u64,
        snapshot: UsageSnapshot,
        observed: TimeSample,
        stale_after: u64,
        scope: String,
        plan: Option<&'static str>,
    },
}

pub(crate) struct Delivery {
    pub notice: Notice,
    pub scope: String,
    pub at: SystemTime,
    pub observation: Option<Instant>,
}

#[derive(Clone)]
pub(crate) struct Capture {
    events: SyncSender<Event>,
    control: watch::Receiver<Control>,
    key: Arc<OnceLock<[u8; 32]>>,
    continuity: Arc<AtomicU64>,
    pub stale_after: u64,
}

impl Capture {
    pub fn generation(&self) -> Option<u64> {
        let control = *self.control.borrow();
        if !control.config.enabled || control.stop {
            return None;
        }
        Some(control.generation)
    }

    pub fn identity_key(&self) -> Option<&[u8; 32]> {
        self.key.get()
    }

    pub fn record(
        &self,
        generation: u64,
        observed: TimeSample,
        snapshot: UsageSnapshot,
        scope: String,
        plan: Option<&'static str>,
    ) {
        if self
            .events
            .try_send(Event::Sample {
                generation,
                continuity: self.continuity.load(Ordering::Relaxed),
                snapshot,
                observed,
                stale_after: self.stale_after,
                scope,
                plan,
            })
            .is_err()
        {
            self.interrupt();
        }
    }

    pub fn interrupt(&self) {
        self.continuity.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Debug)]
pub(crate) struct AnalyticsSnapshot {
    pub observed_at: Instant,
    pub utc: i64,
    pub windows: [WindowAnalytics; 2],
}

pub(crate) struct History {
    control: watch::Sender<Control>,
    pub capture: Capture,
    status: watch::Receiver<Status>,
    analytics: watch::Receiver<Option<Arc<AnalyticsSnapshot>>>,
    deliveries: Receiver<Delivery>,
    thread: Option<JoinHandle<()>>,
}

impl History {
    pub fn start(
        path: Option<PathBuf>,
        config: HistoryConfig,
        notifications: bool,
        notify: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_inner(path, config, notifications, RETRY, notify)
    }

    fn start_inner(
        path: Option<PathBuf>,
        config: HistoryConfig,
        notifications: bool,
        retry_interval: Duration,
        notify: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        // The path is immutable for this process. Without one there is no
        // possible clear target or persistent notification reservation. Let
        // the caller use the storage-unavailable UI and legacy tray fallback.
        let path = path
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No history database path"))?;
        let (events, incoming) = mpsc::sync_channel(16);
        let (control, settings) = watch::channel(Control {
            config,
            notifications,
            clear: 0,
            generation: 0,
            stop: false,
        });
        let (publish, status) = watch::channel(if config.enabled {
            Status::Saving
        } else {
            Status::Disabled
        });
        let (analyze, analytics) = watch::channel(None);
        let (deliver, deliveries) = mpsc::sync_channel(16);
        let key = Arc::new(OnceLock::new());
        let capture = Capture {
            events,
            control: settings.clone(),
            key: Arc::clone(&key),
            continuity: Arc::new(AtomicU64::new(0)),
            stale_after: 300,
        };
        let thread = thread::Builder::new()
            .name("usage-history".into())
            .spawn(move || {
                run(
                    &path,
                    incoming,
                    settings,
                    (publish, analyze, deliver),
                    &key,
                    retry_interval,
                    notify,
                )
            })?;
        Ok(Self {
            control,
            capture,
            status,
            analytics,
            deliveries,
            thread: Some(thread),
        })
    }

    pub fn configure(&self, config: HistoryConfig, notifications: bool) {
        self.control.send_modify(|current| {
            if current.config.enabled != config.enabled {
                current.generation = current.generation.wrapping_add(1);
            }
            current.config = config;
            current.notifications = notifications;
        });
        let _ = self.capture.events.try_send(Event::Wake);
    }

    pub fn clear(&self) {
        self.control.send_modify(|current| {
            current.clear = current.clear.wrapping_add(1);
            current.generation = current.generation.wrapping_add(1);
        });
        let _ = self.capture.events.try_send(Event::Wake);
    }

    pub fn status(&self) -> Status {
        let control = *self.control.borrow();
        let status = *self.status.borrow();
        if !control.config.enabled && status == Status::Ready {
            Status::Disabled
        } else {
            status
        }
    }

    pub fn analytics(&self, observed_at: Instant) -> Option<Arc<AnalyticsSnapshot>> {
        self.analytics
            .borrow()
            .as_ref()
            .filter(|snapshot| snapshot.observed_at == observed_at)
            .map(Arc::clone)
    }

    pub fn reserve(&self, notice: Delivery) {
        let _ = self.capture.events.try_send(Event::Reserve(notice));
    }

    pub fn take_deliveries(&self) -> Vec<Delivery> {
        self.deliveries.try_iter().collect()
    }
}

impl Drop for History {
    fn drop(&mut self) {
        self.control.send_modify(|current| current.stop = true);
        let _ = self.capture.events.try_send(Event::Wake);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

// A zero-content sidecar lives outside SQLite so a locked DB cannot swallow a
// deletion request. The worker is its only writer. A crash between DELETE and
// unlink can only repeat an empty DELETE: no new samples pass this barrier.
#[derive(Default)]
struct ClearBarrier {
    inspected: bool,
    marked: bool,
    committed: bool,
    acknowledged: u64,
}

fn prepare_parent(path: &Path) -> io::Result<()> {
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    Ok(())
}

impl ClearBarrier {
    fn advance(
        &mut self,
        path: &Path,
        request: u64,
        store: &mut Option<Store>,
    ) -> Result<bool, Status> {
        if self.inspected && !self.marked && request == self.acknowledged {
            return Ok(false);
        }
        let marker = path.with_extension("clear-pending");
        if !self.inspected {
            self.marked = marker.try_exists().map_err(|_| Status::Unavailable)?;
            self.inspected = true;
        }
        if !self.marked {
            if request == self.acknowledged {
                return Ok(false);
            }
            prepare_parent(&marker).map_err(|_| Status::Unavailable)?;
            std::fs::File::options()
                .create(true)
                .append(true)
                .open(&marker)
                .and_then(|file| file.sync_all())
                .map_err(|_| Status::Unavailable)?;
            self.marked = true;
        }
        if !self.committed {
            let db = match store {
                Some(db) => db,
                None => store.insert(Store::open(path).map_err(|_| Status::ClearPending)?),
            };
            // Keep a healthy connection on SQLITE_BUSY, but retry opening on
            // other errors (for example after a database is restored).
            if let Err(error) = db.clear() {
                if !matches!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) {
                    *store = None;
                }
                return Err(Status::ClearPending);
            }
            self.committed = true;
        }
        std::fs::remove_file(&marker).map_err(|_| Status::ClearPending)?;
        self.marked = false;
        self.committed = false;
        self.acknowledged = request;
        Ok(true)
    }
}

fn run(
    path: &Path,
    incoming: Receiver<Event>,
    settings: watch::Receiver<Control>,
    outputs: (
        watch::Sender<Status>,
        watch::Sender<Option<Arc<AnalyticsSnapshot>>>,
        SyncSender<Delivery>,
    ),
    key: &OnceLock<[u8; 32]>,
    retry_interval: Duration,
    notify: impl Fn(),
) {
    let (status, analysis, deliver) = outputs;
    let mut store = None;
    let mut barrier = ClearBarrier::default();
    let mut last_attempt = None::<Instant>;
    let mut usage_prune = None::<(u8, Instant)>;
    let mut notice_prune = None::<Instant>;
    let mut previous: Option<Seen> = None;
    let mut interrupted = false;
    let mut event = Event::Wake;
    loop {
        let control = *settings.borrow();
        let clear = match barrier.advance(path, control.clear, &mut store) {
            Ok(cleared) => cleared,
            Err(pending) => {
                let changed = status.send_if_modified(|current| {
                    let changed = *current != pending;
                    *current = pending;
                    changed
                });
                let invalidated = analysis.send_replace(None).is_some();
                if changed || invalidated {
                    notify();
                }
                // Do not dequeue or persist inputs across an uncommitted clear.
                // Keep the current input and bounded channel intact; accepted
                // inputs are processed in order and re-check their generation.
                // Shutdown wakes this wait without consuming the durable intent.
                if settings.borrow().stop {
                    break;
                }
                thread::park_timeout(retry_interval);
                continue;
            }
        };
        if clear {
            previous = None;
            interrupted = true;
        }
        let now = Instant::now();
        let retry =
            last_attempt.is_none_or(|attempt| now.duration_since(attempt) >= retry_interval);
        let mut analysis_changed = false;
        let mut delivery_ready = false;
        let next = if control.config.enabled || control.notifications || clear {
            let result = (|| -> Result<(), ()> {
                if store.is_none() && (retry || clear) {
                    last_attempt = Some(now);
                    prepare_parent(path).map_err(|_| ())?;
                    store = Some(Store::open(path).map_err(|_| ())?);
                }
                let db = store.as_mut().ok_or(())?;
                if (control.config.enabled || control.notifications) && key.get().is_none() {
                    let scope_key =
                        sqlite::load_key(&path.with_extension("key")).map_err(|_| ())?;
                    let _ = key.set(scope_key);
                }
                let days = control.config.retention_days;
                if control.config.enabled
                    && usage_prune.is_none_or(|(last_days, at)| {
                        days < last_days || now.duration_since(at) >= DAY
                    })
                {
                    db.prune(SystemTime::now(), days).map_err(|_| ())?;
                    usage_prune = Some((days, now));
                } else if control.config.enabled
                    && let Some((last_days, _)) = &mut usage_prune
                {
                    *last_days = days;
                }
                if control.notifications
                    && notice_prune.is_none_or(|at| now.duration_since(at) >= DAY)
                {
                    db.prune_notifications(SystemTime::now()).map_err(|_| ())?;
                    notice_prune = Some(now);
                }
                if control.notifications
                    && let Event::Reserve(ref delivery) = event
                    && db.reserve(delivery).map_err(|_| ())?
                {
                    let Event::Reserve(delivery) = std::mem::replace(&mut event, Event::Wake)
                    else {
                        unreachable!()
                    };
                    delivery_ready = deliver.try_send(delivery).is_ok();
                }
                if let Event::Sample {
                    generation,
                    continuity,
                    snapshot,
                    observed,
                    stale_after,
                    scope,
                    plan,
                } = &event
                    && control.config.enabled
                    && *generation == control.generation
                {
                    let valid = sqlite::WINDOWS.map(|(kind, _)| {
                        snapshot
                            .window(kind)
                            .and_then(|window| window.reset_at_utc)
                            .is_some_and(|reset| reset > observed.utc)
                    });
                    let connected = if interrupted {
                        [false; 2]
                    } else if let Some(last) = &previous {
                        if last.scope == *scope
                            && last.generation == *generation
                            && last.continuity == *continuity
                            && same_clock(last.observed, *observed)
                        {
                            last.valid
                        } else {
                            [false; 2]
                        }
                    } else {
                        [true; 2]
                    };
                    db.record(
                        snapshot,
                        scope,
                        *plan,
                        control.config.checkpoint_seconds,
                        connected,
                    )
                    .map_err(|_| ())?;
                    let result = analyze_snapshot(
                        db,
                        snapshot,
                        scope,
                        *observed,
                        *stale_after,
                        control.config.checkpoint_seconds,
                        connected,
                    )
                    .map_err(|_| ())?;
                    analysis.send_replace(result.map(Arc::new));
                    analysis_changed = true;
                    previous = Some(Seen {
                        scope: scope.clone(),
                        generation: *generation,
                        continuity: *continuity,
                        observed: *observed,
                        valid,
                    });
                    interrupted = false;
                }
                Ok(())
            })();
            match result {
                Ok(()) if clear => Status::Cleared,
                Ok(()) if !control.config.enabled => Status::Disabled,
                Ok(()) => Status::Ready,
                Err(()) => {
                    store = None;
                    interrupted = true;
                    Status::Unavailable
                }
            }
        } else {
            interrupted = true;
            Status::Disabled
        };
        if matches!(
            next,
            Status::Cleared | Status::Disabled | Status::Unavailable | Status::ClearPending
        ) && analysis.borrow().is_some()
        {
            analysis.send_replace(None);
            analysis_changed = true;
        }
        let status_changed = status.send_if_modified(|current| {
            if *current == next
                || (*current == Status::Cleared
                    && matches!(next, Status::Ready | Status::Disabled)
                    && !matches!(event, Event::Sample { .. }))
            {
                return false;
            }
            *current = next;
            true
        });
        if status_changed || analysis_changed || delivery_ready {
            notify();
        }
        event = if control.stop {
            match incoming.try_recv() {
                Ok(event) => event,
                Err(_) => break,
            }
        } else {
            match incoming.recv_timeout(retry_interval) {
                Ok(event) => event,
                Err(mpsc::RecvTimeoutError::Timeout) => Event::Wake,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        };
    }
}

struct Seen {
    scope: String,
    generation: u64,
    continuity: u64,
    observed: TimeSample,
    valid: [bool; 2],
}

fn same_clock(before: TimeSample, after: TimeSample) -> bool {
    let elapsed = after.monotonic.saturating_duration_since(before.monotonic);
    after
        .utc
        .duration_since(before.utc)
        .is_ok_and(|wall| wall.abs_diff(elapsed) <= Duration::from_secs(10))
}

fn analyze_snapshot(
    db: &Store,
    snapshot: &UsageSnapshot,
    scope: &str,
    observed: TimeSample,
    stale_after: u64,
    checkpoint: u16,
    connected: [bool; 2],
) -> rusqlite::Result<Option<AnalyticsSnapshot>> {
    let Some(utc) = sqlite::timestamp(observed.utc) else {
        return Ok(None);
    };
    let stale_after = i64::try_from(stale_after).unwrap_or(i64::MAX);
    let maximum_gap = (2 * i64::from(checkpoint)).min(stale_after.saturating_mul(2));
    let mut windows = [WindowAnalytics::default(), WindowAnalytics::default()];
    for (index, (kind, label)) in sqlite::WINDOWS.into_iter().enumerate() {
        let Some(window) = snapshot.window(kind) else {
            continue;
        };
        let Some(reset) = window.reset_at_utc.and_then(sqlite::timestamp) else {
            if window.remaining.percent() == 0.0 {
                windows[index].forecast = Forecast::Exhausted;
            }
            continue;
        };
        let mut points = db.observations(
            scope,
            label,
            utc.saturating_sub(Policy::for_window(kind).horizon),
            utc,
        )?;
        let mut current = Observation {
            at: utc,
            reset,
            remaining: window.remaining,
            connected: connected[index],
        };
        if points.last().is_some_and(|point| point.at == utc) {
            current.connected &= points.pop().is_some_and(|duplicate| duplicate.connected);
        }
        points.push(current);
        windows[index] = analytics::analyze(kind, &points, utc, None, stale_after, maximum_gap);
    }
    Ok(Some(AnalyticsSnapshot {
        observed_at: observed.monotonic,
        utc,
        windows,
    }))
}

pub(crate) fn path(
    config: Option<&Path>,
    local_app_data: Option<&Path>,
    portable: bool,
) -> Option<PathBuf> {
    if portable {
        config.map(|path| path.with_file_name("history.sqlite3"))
    } else {
        Some(
            local_app_data?
                .join("CodexUsageMonitor")
                .join("history.sqlite3"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn no_history_path_never_creates_a_worker_or_clear_queue() {
        // The tray starts even without LOCALAPPDATA or a portable config path.
        for portable in [false, true] {
            for enabled in [false, true] {
                let config = HistoryConfig {
                    enabled,
                    ..HistoryConfig::default()
                };
                let result = History::start(path(None, None, portable), config, true, || {});
                assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::NotFound));
            }
        }
    }

    #[test]
    fn disabled_history_preserves_existing_rows_and_can_be_cleared() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        let mut db = Store::open(&path).unwrap();
        let snapshot = UsageSnapshot {
            short: Some(crate::domain::usage::LimitWindow {
                remaining: crate::domain::usage::RemainingPercent::new(50.0).unwrap(),
                reset_at_utc: Some(UNIX_EPOCH + Duration::from_secs(200)),
            }),
            long: None,
            observed_at_utc: UNIX_EPOCH + Duration::from_secs(100),
            source: "synthetic",
            account_scope: None,
        };
        db.record(&snapshot, "scope", None, 300, [true; 2]).unwrap();
        drop(db);
        let config = HistoryConfig {
            enabled: false,
            ..HistoryConfig::default()
        };
        let count = || {
            rusqlite::Connection::open(&path)
                .unwrap()
                .query_row("SELECT count(*) FROM usage_samples", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap()
        };
        let (notify, updates) = mpsc::channel();
        let history = History::start_inner(
            Some(path.clone()),
            config,
            false,
            Duration::from_millis(150),
            move || {
                let _ = notify.send(());
            },
        )
        .unwrap();
        assert!(history.capture.generation().is_none());
        assert_eq!(count(), 1);
        let lock = rusqlite::Connection::open(&path).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        history.clear();
        updates.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(history.status() == Status::ClearPending);
        assert_eq!(count(), 1);
        lock.execute_batch("ROLLBACK").unwrap();
        // No second user command or provider event; the worker retries by itself.
        updates.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(history.status() == Status::Cleared);
        assert!(history.capture.generation().is_none());
        drop(history);
        assert_eq!(count(), 0);
    }

    #[test]
    fn busy_clear_survives_worker_restart_while_disabled() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        drop(Store::open(&path).unwrap());
        let lock = rusqlite::Connection::open(&path).unwrap();
        lock.execute_batch("INSERT INTO usage_samples(recorded_at,scope_id,window_type,window_minutes,remaining_percent,reset_at) VALUES(unixepoch(),'old','5H',300,50,unixepoch()+3600); BEGIN IMMEDIATE").unwrap();
        let start = || {
            let (send, recv) = mpsc::channel();
            let history = History::start_inner(
                Some(path.clone()),
                HistoryConfig {
                    enabled: false,
                    ..HistoryConfig::default()
                },
                false,
                Duration::from_millis(300),
                move || {
                    let _ = send.send(());
                },
            )
            .unwrap();
            (history, recv)
        };
        let (one, before) = start();
        one.clear();
        before.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(one.status() == Status::ClearPending);
        drop(one);
        let marker = path.with_extension("clear-pending");
        assert_eq!(std::fs::metadata(&marker).unwrap().len(), 0);
        let (two, after) = start();
        after.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(two.status() == Status::ClearPending);
        lock.execute_batch("ROLLBACK").unwrap();
        after.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(two.status() == Status::Cleared);
        assert!(!marker.exists());
        assert_eq!(
            lock.query_row("SELECT COUNT(*) FROM usage_samples", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn busy_clear_preserves_accepted_post_clear_sample_and_reservation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        let (send, updates) = mpsc::channel();
        let history = History::start_inner(
            Some(path.clone()),
            HistoryConfig::default(),
            true,
            Duration::from_millis(500),
            move || {
                let _ = send.send(());
            },
        )
        .unwrap();
        updates.recv_timeout(Duration::from_secs(5)).unwrap();
        let lock = rusqlite::Connection::open(&path).unwrap();
        lock.execute_batch("INSERT INTO usage_samples(recorded_at,scope_id,window_type,window_minutes,remaining_percent,reset_at) VALUES(unixepoch(),'old','5H',300,50,unixepoch()+3600); BEGIN IMMEDIATE").unwrap();
        let old_generation = history.capture.generation().unwrap();
        history.clear();
        updates.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(history.status() == Status::ClearPending);
        let observed = TimeSample {
            monotonic: Instant::now(),
            utc: SystemTime::now(),
        };
        for (generation, scope) in [
            (old_generation, "stale"),
            (history.capture.generation().unwrap(), "new"),
        ] {
            history.capture.record(
                generation,
                observed,
                UsageSnapshot {
                    short: Some(crate::domain::usage::LimitWindow {
                        remaining: crate::domain::usage::RemainingPercent::new(80.0).unwrap(),
                        reset_at_utc: Some(observed.utc + Duration::from_secs(3600)),
                    }),
                    long: None,
                    observed_at_utc: observed.utc,
                    source: "synthetic",
                    account_scope: None,
                },
                scope.to_owned(),
                None,
            );
        }
        history.reserve(Delivery {
            notice: Notice {
                event: crate::domain::notifications::Event::ConnectionRestored,
                window: None,
                reset: None,
                remaining: None,
            },
            scope: "new".into(),
            at: observed.utc,
            observation: None,
        });
        lock.execute_batch("ROLLBACK").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while history.take_deliveries().is_empty() {
            assert!(
                Instant::now() < deadline,
                "accepted reservation was discarded during backoff"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let rows: Vec<_> = lock
            .prepare("SELECT scope_id,connected FROM usage_samples")
            .unwrap()
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, vec![("new".to_owned(), false)]);
    }

    #[test]
    fn committed_clear_is_not_replayed_after_a_key_error() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        drop(Store::open(&path).unwrap());
        let db = rusqlite::Connection::open(&path).unwrap();
        let seed = || {
            db.execute_batch("INSERT INTO usage_samples(recorded_at,scope_id,window_type,window_minutes,remaining_percent,reset_at) VALUES(unixepoch(),'scope','5H',300,50,unixepoch()+3600)").unwrap()
        };
        let count = || {
            db.query_row("SELECT count(*) FROM usage_samples", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
        };
        seed();
        std::fs::write(path.with_extension("key"), b"invalid").unwrap();
        let (notify, updates) = mpsc::channel();
        let history = History::start_inner(
            Some(path.clone()),
            HistoryConfig::default(),
            false,
            Duration::from_millis(100),
            move || {
                let _ = notify.send(());
            },
        )
        .unwrap();
        updates.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(history.status() == Status::Unavailable);
        history.clear();
        let deadline = Instant::now() + Duration::from_secs(5);
        while count() != 0 {
            assert!(Instant::now() < deadline, "key failure blocked deletion");
            thread::sleep(Duration::from_millis(10));
        }
        seed();
        std::fs::write(path.with_extension("key"), [0; 32]).unwrap();
        updates.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(history.status() == Status::Ready);
        assert_eq!(count(), 1);
    }

    #[test]
    fn reducing_retention_prunes_without_waiting_a_day() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        drop(Store::open(&path).unwrap());
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("INSERT INTO usage_samples(recorded_at,scope_id,window_type,window_minutes,remaining_percent,reset_at) VALUES(unixepoch()-864000,'scope','5H',300,50,unixepoch())").unwrap();
        let count = || {
            db.query_row("SELECT count(*) FROM usage_samples", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
        };
        let (notify, updates) = mpsc::channel();
        let config = HistoryConfig::default();
        let history = History::start(Some(path), config, false, move || {
            let _ = notify.send(());
        })
        .unwrap();
        updates.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(count(), 1);
        history.configure(
            HistoryConfig {
                retention_days: 7,
                ..config
            },
            false,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while count() != 0 {
            assert!(
                Instant::now() < deadline,
                "retention change was not applied"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn database_location_follows_the_actual_portable_mode() {
        let config = Path::new("portable").join("settings.toml");
        let profile = Path::new("profile");
        assert_eq!(
            path(Some(&config), Some(profile), true),
            Some(Path::new("portable").join("history.sqlite3"))
        );
        assert_eq!(
            path(Some(&config), Some(profile), false),
            Some(profile.join("CodexUsageMonitor").join("history.sqlite3"))
        );
        assert!(path(None, Some(profile), true).is_none());
    }
}
