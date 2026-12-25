use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use std::{env, ffi::OsStr};

use serde_json::json;
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

use crate::config::ProviderConfig;
use crate::domain::{
    clock::Clock,
    state::{Connection, Failure, UsageState},
};

use super::protocol::{self, Account, Wire};
#[cfg(windows)]
use crate::history::Capture;

const EVENT_COOLDOWN: Duration = Duration::from_secs(5);
// Keep a manual retry responsive without letting repeated clicks defeat backoff.
const MANUAL_RETRY_COOLDOWN: Duration = Duration::from_secs(15);
const CHILD_GRACE: Duration = Duration::from_millis(750);
const NPM_CODEX_VENDOR: &str =
    "node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderError {
    ExecutableNotFound,
    CannotStart,
    EndOfStream,
    Transport,
    Timeout,
    InvalidMessage,
    FrameTooLarge,
    Unauthorized,
    UnsupportedAccount,
    Unsupported,
    AccountChanged,
    Server(i64),
}

impl ProviderError {
    fn failure(self) -> Failure {
        match self {
            Self::Unauthorized => Failure::Unauthorized,
            Self::ExecutableNotFound | Self::UnsupportedAccount | Self::Unsupported => {
                Failure::Unsupported
            }
            _ => Failure::Offline,
        }
    }

    fn invalidate_account(self) -> bool {
        matches!(
            self,
            Self::Unauthorized
                | Self::UnsupportedAccount
                | Self::Unsupported
                | Self::AccountChanged
        )
    }
}

#[derive(Clone, Default)]
pub struct ProviderUpdate {
    pub state: UsageState,
    pub error: Option<ProviderError>,
    pub account_epoch: u64,
    pub plan: Option<&'static str>,
    pub confirmed_at: Option<std::time::Instant>,
    pub notification_scope: Option<String>,
    /// Authoritative account changes survive watch-channel coalescing. A transient
    /// absence of corroborating fields does not advance this generation.
    pub subscription_revocation: u64,
    pub subscription_scope: Option<crate::subscription::Scope>,
    pub subscription_checked_at: Option<std::time::SystemTime>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    Manual,
    Scheduled,
}

struct MetadataSinks {
    subscription: Arc<AtomicBool>,
    #[cfg(windows)]
    history: Option<Capture>,
}

pub struct Worker {
    subscription: Arc<AtomicBool>,
    pub updates: watch::Receiver<ProviderUpdate>,
    refresh: mpsc::Sender<Refresh>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Worker {
    pub fn start(config: ProviderConfig, clock: impl Clock + Send + Sync + 'static) -> Self {
        Self::start_inner(
            config,
            clock,
            MetadataSinks {
                subscription: Arc::default(),
                #[cfg(windows)]
                history: None,
            },
        )
    }

    #[cfg(windows)]
    pub(crate) fn start_with_history(
        config: ProviderConfig,
        clock: impl Clock + Send + Sync + 'static,
        history: Option<Capture>,
        subscription: Arc<AtomicBool>,
    ) -> Self {
        Self::start_inner(
            config,
            clock,
            MetadataSinks {
                history,
                subscription,
            },
        )
    }

    fn start_inner(
        config: ProviderConfig,
        clock: impl Clock + Send + Sync + 'static,
        sinks: MetadataSinks,
    ) -> Self {
        let interval = Duration::from_secs(config.refresh_seconds);
        let deadline = Duration::from_secs(config.request_timeout_seconds);
        let executable = config.executable;
        Self::spawn(
            interval,
            deadline,
            clock,
            move || {
                let path = find_executable(executable.as_deref())?;
                let mut command = Command::new(path);
                command.args([
                    "app-server",
                    "--listen",
                    "stdio://",
                    "-c",
                    "analytics.enabled=false",
                ]);
                Session::spawn(command)
            },
            sinks,
        )
    }

    fn spawn(
        interval: Duration,
        deadline: Duration,
        clock: impl Clock + Send + Sync + 'static,
        connect: impl FnMut() -> Result<Session, ProviderError> + Send + 'static,
        sinks: MetadataSinks,
    ) -> Self {
        let (refresh, requests) = mpsc::channel(1);
        let (stop, stopped) = oneshot::channel();
        let (publish, updates) = watch::channel(ProviderUpdate::default());
        let subscription = Arc::clone(&sinks.subscription);
        let worker = WorkerLoop {
            interval,
            deadline,
            clock,
            connect,
            requests,
            stopped,
            publish,
            sinks,
        };
        let task = tokio::spawn(worker.run());
        Self {
            subscription,
            updates,
            refresh,
            stop,
            task,
        }
    }

    /// Enables scope derivation for subsequent existing polls; does not launch a new request.
    pub fn set_subscription_enabled(&self, enabled: bool) {
        self.subscription.store(enabled, Ordering::Relaxed);
    }

    pub fn request_refresh(&self, request: Refresh) {
        let _ = self.refresh.try_send(request);
    }

    pub async fn shutdown(self) -> Result<(), tokio::task::JoinError> {
        let _ = self.stop.send(());
        self.task.await
    }
}

fn find_executable(configured: Option<&Path>) -> Result<PathBuf, ProviderError> {
    if let Some(path) = configured {
        return path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
            .then(|| std::path::absolute(path).ok())
            .flatten()
            .filter(|path| path.is_file())
            .ok_or(ProviderError::ExecutableNotFound);
    }
    find_on_path(&env::var_os("PATH").unwrap_or_default()).ok_or(ProviderError::ExecutableNotFound)
}

fn find_on_path(paths: &OsStr) -> Option<PathBuf> {
    env::split_paths(paths)
        .filter(|directory| directory.is_absolute())
        .flat_map(|directory| {
            let vendor = directory.join(NPM_CODEX_VENDOR);
            [
                directory.join("codex.exe"),
                vendor.join("bin/codex.exe"),
                vendor.join("codex/codex.exe"),
            ]
        })
        .find(|path| path.is_file())
}

struct Session {
    child: Child,
    wire: Wire<BufReader<ChildStdout>, ChildStdin>,
}

impl Session {
    fn spawn(mut command: Command) -> Result<Self, ProviderError> {
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| ProviderError::CannotStart)?;
        let stdout = child.stdout.take().ok_or(ProviderError::CannotStart)?;
        let stdin = child.stdin.take().ok_or(ProviderError::CannotStart)?;
        Ok(Self {
            child,
            wire: Wire::new(BufReader::new(stdout), stdin),
        })
    }

    async fn shutdown(self) {
        let Self { mut child, wire } = self;
        drop(wire);
        if !matches!(timeout(CHILD_GRACE, child.wait()).await, Ok(Ok(_))) {
            let _ = child.start_kill();
            let _ = timeout(CHILD_GRACE, child.wait()).await;
        }
    }
}

struct WorkerLoop<C, F> {
    interval: Duration,
    deadline: Duration,
    clock: C,
    connect: F,
    requests: mpsc::Receiver<Refresh>,
    stopped: oneshot::Receiver<()>,
    publish: watch::Sender<ProviderUpdate>,
    sinks: MetadataSinks,
}

impl<C: Clock, F: FnMut() -> Result<Session, ProviderError>> WorkerLoop<C, F> {
    async fn run(mut self) {
        let mut session = None;
        let mut account_key = None;
        let mut update = ProviderUpdate::default();
        let mut failures = 0_u32;
        let mut last_manual_retry: Option<Instant> = None;
        let jitter = RandomState::new();

        'work: loop {
            if update.state.connection() != Connection::Loading {
                update.state.begin_refresh();
            }
            update.error = None;
            self.publish.send_replace(update.clone());
            let result = tokio::select! {
                biased;
                _ = &mut self.stopped => break,
                result = timeout(self.deadline, Self::poll(
                    &mut self.connect, &self.clock, &self.publish, &mut session, &mut account_key, &mut update,
                    &self.sinks,
                )) => {
                    result.unwrap_or(Err(ProviderError::Timeout))
                },
            };
            // Drain in-flight requests before publishing completion to the consumer.
            let _ = self.requests.try_recv();
            if let Err(error) = result {
                #[cfg(windows)]
                if let Some(history) = &self.sinks.history {
                    history.interrupt();
                }
                if error.invalidate_account() {
                    account_key = None;
                }
                if !account_key.as_ref().is_some_and(Account::identifiable) {
                    update.state.clear_reading();
                }
                failures = failures.saturating_add(1);
                fail(&mut update, error);
                self.publish.send_replace(update.clone());
                if let Some(owned) = session.take() {
                    owned.shutdown().await;
                }
            } else {
                failures = 0;
                self.publish.send_replace(update.clone());
            }

            let delay = if failures == 0 {
                self.interval
            } else {
                retry_delay(failures, jitter.hash_one(failures))
            };
            let next_poll = sleep(delay);
            tokio::pin!(next_poll);
            let completed = Instant::now();

            loop {
                tokio::select! {
                    biased;
                    _ = &mut self.stopped => break 'work,
                    message = async {
                        match session.as_mut() {
                            Some(active) => active.wire.receive().await,
                            None => std::future::pending().await,
                        }
                    } => match message {
                        Ok(message) if protocol::account_changed(&message) => {
                            #[cfg(windows)]
                            if let Some(history) = &self.sinks.history {
                                history.interrupt();
                            }
                            account_key = None;
                            update.revoke_subscription();
                            update.clear_account();
                            continue 'work;
                        },
                        Ok(message) => {
                            if protocol::notification(&message) == Some("account/rateLimits/updated")
                                && completed.elapsed() >= EVENT_COOLDOWN
                            {
                                continue 'work;
                            }
                        },
                        Err(error) => {
                            #[cfg(windows)]
                            if let Some(history) = &self.sinks.history {
                                history.interrupt();
                            }
                            if !account_key.as_ref().is_some_and(Account::identifiable) {
                                update.state.clear_reading();
                            }
                            fail(&mut update, error);
                            self.publish.send_replace(update.clone());
                            failures = failures.saturating_add(1);
                            next_poll.as_mut().reset(Instant::now() + retry_delay(failures, jitter.hash_one(failures)));
                            if let Some(owned) = session.take() {
                                owned.shutdown().await;
                            }
                        }
                    },
                    _ = &mut next_poll => {
                        let _ = self.requests.try_recv();
                        continue 'work;
                    },
                    Some(request) = self.requests.recv() => {
                        if failures == 0 {
                            continue 'work;
                        }
                        if request == Refresh::Manual
                            && last_manual_retry.is_none_or(|last| last.elapsed() >= MANUAL_RETRY_COOLDOWN)
                        {
                            last_manual_retry = Some(Instant::now());
                            continue 'work;
                        }
                    },
                }
            }
        }
        if let Some(owned) = session {
            owned.shutdown().await;
        }
    }

    async fn poll(
        connect: &mut F,
        clock: &C,
        publish: &watch::Sender<ProviderUpdate>,
        session: &mut Option<Session>,
        account_key: &mut Option<Account>,
        update: &mut ProviderUpdate,
        sinks: &MetadataSinks,
    ) -> Result<(), ProviderError> {
        #[cfg(windows)]
        let history = sinks.history.as_ref();
        #[cfg(windows)]
        let capture = history.and_then(|history| Some((history, history.generation()?)));
        let new_session = session.is_none();
        let active = match session {
            Some(active) => active,
            slot => slot.insert(connect()?),
        };
        if new_session {
            active.wire.initialize().await?;
        }
        let result = active
            .wire
            .request("account/read", Some(json!({"refreshToken": false})))
            .await?;
        let account = protocol::account(&result)?;
        if account_key
            .as_ref()
            .is_some_and(|previous| account.confirms_change(previous))
        {
            update.revoke_subscription();
        }
        if !account.can_retain(account_key.as_ref()) {
            update.clear_account();
            publish.send_replace(update.clone());
        }
        update.plan = account.display_plan();
        let account = account_key.insert(account);
        let limits = active.wire.request("account/rateLimits/read", None).await?;
        account.check_workspace(&limits)?;
        let observed = clock.now();
        let snapshot = protocol::normalize(&limits, observed.utc)?;
        #[cfg(windows)]
        {
            update.notification_scope =
                history.and_then(|history| account.history_scope(&limits, history.identity_key()?));
            if let Some((history, generation)) = capture
                && history.generation() == Some(generation)
                && let Some(scope) = &update.notification_scope
            {
                history.record(
                    generation,
                    observed,
                    snapshot.clone(),
                    scope.clone(),
                    update.plan,
                );
            } else if let Some(history) = history {
                history.interrupt();
            }
        }
        if sinks.subscription.load(Ordering::Relaxed) {
            update.subscription_scope = account.subscription_scope(&limits);
            update.subscription_checked_at = Some(observed.utc);
        } else {
            update.subscription_scope = None;
            update.subscription_checked_at = None;
        }
        update.confirmed_at = Some(observed.monotonic);
        update.state.refreshed(snapshot, observed.monotonic);
        Ok(())
    }
}

fn fail(update: &mut ProviderUpdate, error: ProviderError) {
    if matches!(
        error,
        ProviderError::Unauthorized
            | ProviderError::UnsupportedAccount
            | ProviderError::AccountChanged
    ) {
        update.revoke_subscription();
    }
    if error.invalidate_account() {
        update.clear_account();
    }
    update.state.refresh_failed(error.failure());
    update.error = Some(error);
}

impl ProviderUpdate {
    fn revoke_subscription(&mut self) {
        self.subscription_revocation = self.subscription_revocation.wrapping_add(1);
    }

    fn clear_account(&mut self) {
        self.state.clear_reading();
        self.confirmed_at = None;
        self.notification_scope = None;
        self.subscription_scope = None;
        self.subscription_checked_at = None;
        self.plan = None;
        self.account_epoch = self.account_epoch.wrapping_add(1);
    }
}

fn retry_delay(failures: u32, random: u64) -> Duration {
    let base = (5_u64 << failures.saturating_sub(1).min(6)).min(300);
    let jitter = (base / 5).min(300 - base);
    Duration::from_secs(base + random % (jitter + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_both_npm_codex_layouts_before_later_path_entries() {
        let npm = tempfile::tempdir().unwrap();
        let later = tempfile::tempdir().unwrap();
        let direct = later.path().join("codex.exe");
        std::fs::write(&direct, []).unwrap();
        let paths = env::join_paths([npm.path(), later.path()]).unwrap();
        assert_eq!(find_on_path(&paths), Some(direct));

        for layout in ["codex/codex.exe", "bin/codex.exe"] {
            let executable = npm.path().join(NPM_CODEX_VENDOR).join(layout);
            std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
            std::fs::write(&executable, []).unwrap();
            assert_eq!(find_on_path(&paths), Some(executable));
        }
    }

    #[test]
    fn backoff_doubles_with_jitter_and_caps_at_five_minutes() {
        assert_eq!(retry_delay(1, 0), Duration::from_secs(5));
        assert_eq!(retry_delay(1, 1), Duration::from_secs(6));
        assert_eq!(retry_delay(2, 2), Duration::from_secs(12));
        assert_eq!(retry_delay(4, 0), Duration::from_secs(40));
        assert_eq!(retry_delay(50, u64::MAX), Duration::from_secs(300));
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use crate::domain::{clock::TimeSample, state::Connection};
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Instant as Monotonic, UNIX_EPOCH};

    const TEST_DEADLINE: Duration = Duration::from_secs(15);
    static NEXT_TRACE: AtomicUsize = AtomicUsize::new(0);

    struct Trace(PathBuf);

    impl Trace {
        fn new() -> Self {
            Self(env::temp_dir().join(format!(
                "codex-usage-m2-{}-{}",
                std::process::id(),
                NEXT_TRACE.fetch_add(1, Ordering::Relaxed)
            )))
        }

        fn release(&self) -> PathBuf {
            self.0.with_extension("go")
        }

        fn read(&self) -> String {
            fs::read_to_string(&self.0).unwrap_or_default()
        }

        async fn wait_for_read(&self) {
            timeout(TEST_DEADLINE, async {
                while !self.read().contains("read") {
                    sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
        }
    }

    impl Drop for Trace {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
            let _ = fs::remove_file(self.release());
        }
    }

    #[derive(Clone, Copy)]
    struct FixedClock(TimeSample);

    impl Clock for FixedClock {
        fn now(&self) -> TimeSample {
            self.0
        }
    }

    fn fixture(mode: &str, trace: Option<&Path>) -> Result<Session, ProviderError> {
        let root = PathBuf::from(env::var_os("SystemRoot").expect("Windows system directory"));
        let mut command = Command::new(root.join("System32/WindowsPowerShell/v1.0/powershell.exe"));
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("../../tests/fixtures/app-server.ps1"),
        ]);
        command.env("CODEX_USAGE_M2_FIXTURE_MODE", mode);
        if let Some(trace) = trace {
            command.env("CODEX_USAGE_M2_FIXTURE_TRACE", trace);
        }
        Session::spawn(command)
    }

    fn start(connect: impl FnMut() -> Result<Session, ProviderError> + Send + 'static) -> Worker {
        Worker::spawn(
            Duration::from_secs(120),
            TEST_DEADLINE,
            FixedClock(TimeSample {
                monotonic: Monotonic::now(),
                utc: UNIX_EPOCH,
            }),
            connect,
            MetadataSinks {
                subscription: Arc::default(),
                history: None,
            },
        )
    }

    async fn status(worker: &mut Worker, connection: Connection) -> ProviderUpdate {
        timeout(
            TEST_DEADLINE,
            worker
                .updates
                .wait_for(|update| update.state.connection() == connection),
        )
        .await
        .unwrap()
        .unwrap()
        .clone()
    }

    #[tokio::test]
    async fn confirmed_poll_reaches_local_history_and_reopens_without_duplicate_rows() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        let trace = Trace::new();
        for _ in 0..2 {
            let history = crate::history::History::start(
                Some(path.clone()),
                Default::default(),
                false,
                || {},
            )
            .unwrap();
            timeout(TEST_DEADLINE, async {
                while history.capture.identity_key().is_none() {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            let fixture_trace = trace.0.clone();
            let mut worker = Worker::spawn(
                Duration::from_secs(120),
                TEST_DEADLINE,
                FixedClock(TimeSample {
                    monotonic: Monotonic::now(),
                    utc: UNIX_EPOCH + Duration::from_secs(4_102_444_800),
                }),
                move || fixture("history", Some(&fixture_trace)),
                MetadataSinks {
                    subscription: Arc::default(),
                    history: Some(history.capture.clone()),
                },
            );
            status(&mut worker, Connection::Online).await;
            worker.shutdown().await.unwrap();
            drop(history);

            let db = rusqlite::Connection::open(&path).unwrap();
            let rows: (i64, i64, i64) = db.query_row(
                "SELECT count(*), count(DISTINCT scope_id), min(length(scope_id)) FROM usage_samples",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).unwrap();
            assert_eq!(rows, (2, 1, 64));
        }
        assert_eq!(
            trace.read().lines().filter(|line| *line == "read").count(),
            2
        );
    }

    #[tokio::test]
    async fn reconnects_after_child_eof() {
        let mut attempt = 0;
        let mut worker = start(move || {
            attempt += 1;
            fixture(if attempt == 1 { "exit" } else { "normal" }, None)
        });
        let offline = status(&mut worker, Connection::Offline).await;
        assert_eq!(offline.error, Some(ProviderError::EndOfStream));
        let online = status(&mut worker, Connection::Online).await;
        let now = Monotonic::now();
        let view = online.state.view(now, TEST_DEADLINE, TEST_DEADLINE * 2);
        let snapshot = view.snapshot.unwrap();
        assert_eq!(snapshot.observed_at_utc, UNIX_EPOCH);
        assert_eq!(snapshot.short.unwrap().remaining.to_string(), "73%");
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn routing_notifications_preserve_the_account_at_startup_and_while_idle() {
        let trace = Trace::new();
        let path = trace.0.clone();
        let mut worker = start(move || fixture("routing", Some(&path)));
        let online = status(&mut worker, Connection::Online).await;
        assert_eq!(online.account_epoch, 1);
        assert_eq!(online.plan, Some("ChatGPT Plus"));
        let view = online
            .state
            .view(Monotonic::now(), TEST_DEADLINE, TEST_DEADLINE * 2);
        let snapshot = view.snapshot.unwrap();
        assert_eq!(snapshot.short.unwrap().remaining.to_string(), "73%");
        assert_eq!(snapshot.long.unwrap().remaining.to_string(), "56%");

        fs::write(trace.release(), []).unwrap();
        timeout(TEST_DEADLINE, async {
            while !trace.read().contains("routing") {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        worker.request_refresh(Refresh::Manual);
        timeout(TEST_DEADLINE, async {
            while trace.read() != "read\nrouting\nread\n" {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            status(&mut worker, Connection::Online).await.account_epoch,
            1
        );
        worker.shutdown().await.unwrap();
        assert_eq!(trace.read(), "read\nrouting\nread\neof\n");
    }

    #[tokio::test]
    async fn logout_while_idle_clears_the_cached_limits() {
        let trace = Trace::new();
        let path = trace.0.clone();
        let mut worker = start(move || fixture("logout", Some(&path)));
        let online = status(&mut worker, Connection::Online).await;
        fs::write(trace.release(), []).unwrap();

        let signed_out = status(&mut worker, Connection::Unauthorized).await;
        assert_eq!(signed_out.error, Some(ProviderError::Unauthorized));
        assert_ne!(signed_out.account_epoch, online.account_epoch);
        assert!(signed_out.plan.is_none());
        let view = signed_out
            .state
            .view(Monotonic::now(), TEST_DEADLINE, TEST_DEADLINE * 2);
        assert!(view.snapshot.is_none());
        worker.shutdown().await.unwrap();
        assert_eq!(trace.read(), "read\neof\n");
    }

    #[tokio::test]
    async fn coalesces_requests_and_closes_stdin_on_shutdown() {
        let trace = Trace::new();
        let path = trace.0.clone();
        let mut worker = start(move || fixture("wait", Some(&path)));
        trace.wait_for_read().await;
        for _ in 0..10 {
            worker.request_refresh(Refresh::Manual);
        }
        fs::write(trace.release(), []).unwrap();
        status(&mut worker, Connection::Online).await;
        sleep(Duration::from_millis(150)).await;
        worker.shutdown().await.unwrap();
        assert_eq!(trace.read(), "read\neof\n");
    }

    #[tokio::test]
    async fn manual_refresh_bypasses_backoff_once_but_scheduled_refresh_does_not() {
        let attempts = std::sync::Arc::new(AtomicUsize::new(0));
        let counter = attempts.clone();
        let mut worker = start(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(ProviderError::CannotStart)
        });

        status(&mut worker, Connection::Offline).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        worker.request_refresh(Refresh::Scheduled);
        sleep(Duration::from_millis(100)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        worker.request_refresh(Refresh::Manual);
        timeout(
            Duration::from_secs(3),
            worker.updates.wait_for(|update| {
                update.state.connection() == Connection::Offline
                    && attempts.load(Ordering::SeqCst) == 2
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        for _ in 0..10 {
            worker.request_refresh(Refresh::Manual);
            sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn idle_notification_requests_a_fresh_read_after_the_cooldown() {
        let trace = Trace::new();
        let path = trace.0.clone();
        let mut worker = start(move || fixture("event", Some(&path)));
        status(&mut worker, Connection::Online).await;
        sleep(Duration::from_millis(150)).await;
        assert_eq!(trace.read(), "read\n");
        timeout(TEST_DEADLINE, async {
            while trace.read().lines().count() < 2 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        status(&mut worker, Connection::Online).await;
        worker.shutdown().await.unwrap();
        assert_eq!(trace.read(), "read\nread\neof\n");
    }

    #[tokio::test]
    async fn shutdown_cancels_pending_io_without_waiting_for_the_read_deadline() {
        let trace = Trace::new();
        let path = trace.0.clone();
        let worker = start(move || fixture("hang", Some(&path)));
        trace.wait_for_read().await;
        timeout(Duration::from_secs(5), worker.shutdown())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(trace.read(), "read\n");
    }

    #[tokio::test]
    async fn stalled_child_reports_the_configured_deadline() {
        let mut worker = Worker::spawn(
            Duration::from_secs(120),
            Duration::from_secs(3),
            FixedClock(TimeSample {
                monotonic: Monotonic::now(),
                utc: UNIX_EPOCH,
            }),
            || fixture("hang", None),
            MetadataSinks {
                subscription: Arc::default(),
                history: None,
            },
        );
        let offline = status(&mut worker, Connection::Offline).await;
        assert_eq!(offline.error, Some(ProviderError::Timeout));
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn account_change_discards_previous_data_even_if_the_next_read_fails() {
        for (mode, error) in [
            ("switch", ProviderError::Server(-32603)),
            ("notify-switch", ProviderError::AccountChanged),
            ("mismatch", ProviderError::AccountChanged),
        ] {
            let mut worker = start(move || fixture(mode, None));
            let online = status(&mut worker, Connection::Online).await;
            worker.request_refresh(Refresh::Manual);
            let offline = status(&mut worker, Connection::Offline).await;
            assert_eq!(offline.error, Some(error));
            assert_ne!(offline.account_epoch, online.account_epoch);
            let view = offline
                .state
                .view(Monotonic::now(), TEST_DEADLINE, TEST_DEADLINE * 2);
            assert!(view.snapshot.is_none());
            worker.shutdown().await.unwrap();
        }
    }
}
