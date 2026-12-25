//! Optional, account-scoped subscription presentation. Official account metadata
//! contains a plan, but no paid-through date. Only the owner can supply that date.
mod cache;
mod date;

use crate::{domain::state::Connection, provider::app_server::ProviderUpdate};
pub use date::{EndDate, format_utc, period_progress};
use sha2::{Digest, Sha256};
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime},
};

const CACHE_INTERVAL: Duration = Duration::from_secs(6 * 3600);

/// In-memory only; the worker creates a separate, randomized on-disk tag.
/// Deliberately no Debug/Display or serialization for identity material.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Scope([u8; 32]);
impl Scope {
    pub fn from_identity(workspace: &str, email: &str) -> Option<Self> {
        if [workspace, email]
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 1024 || s.chars().any(char::is_control))
        {
            return None;
        }
        let mut digest = Sha256::new();
        digest.update(b"CodexUsageMonitor subscription identity v1");
        for s in [workspace, email] {
            digest.update((s.len() as u64).to_le_bytes());
            digest.update(s.as_bytes());
        }
        Some(Self(digest.finalize().into()))
    }
}

fn known_plan(s: &str) -> Option<&'static str> {
    [
        "ChatGPT Free",
        "ChatGPT Go",
        "ChatGPT Plus",
        "ChatGPT Pro",
        "ChatGPT Team",
        "ChatGPT Business",
        "ChatGPT Enterprise",
        "ChatGPT Edu",
    ]
    .into_iter()
    .find(|p| *p == s)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Disabled,
    Unknown,
    Free,
    Manual,
    Stale,
    Error,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DateSource {
    #[default]
    Unknown,
    Manual,
}

#[derive(Clone, Debug, Default)]
pub struct View {
    pub enabled: bool,
    pub plan: Option<&'static str>,
    pub manual_end: Option<EndDate>,
    pub remaining: Option<(u64, u8)>,
    pub elapsed_percent: Option<u8>,
    pub auto_renew: Option<bool>,
    /// Last official account confirmation; this is not billing verification.
    pub checked_at: Option<SystemTime>,
    pub state: State,
    pub stale: bool,
    pub period_start: Option<SystemTime>,
    pub period_end: Option<SystemTime>,
    pub billing_period: Option<Duration>,
    pub source: DateSource,
}
impl View {
    pub fn unavailable(enabled: bool) -> Self {
        Self {
            enabled,
            state: if enabled {
                State::Error
            } else {
                State::Disabled
            },
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct EditKey {
    scope: Scope,
    rev: u64,
    epoch: u64,
    plan: &'static str,
    generation: u64,
}

#[derive(Clone, Copy)]
enum Job {
    Sync {
        key: EditKey,
        checked: SystemTime,
        edit: Option<Option<EndDate>>,
    },
    Purge,
    RetryErase,
}
#[derive(Clone, Copy)]
struct Answer {
    key: EditKey,
    date: Result<Option<EndDate>, ()>,
}

/// The UI owns authority; the worker owns only restricted metadata I/O. Replies
/// include the whole authority generation. A late reply cannot unmask an old date.
pub struct Service {
    submit: Option<mpsc::Sender<Job>>,
    answer: Arc<Mutex<Option<Answer>>>,
    worker: Option<thread::JoinHandle<()>>,
    enabled: bool,
    key: Option<EditKey>,
    identity: Option<(u64, u64, u64)>,
    bound_record: Option<(Scope, &'static str)>,
    generation: u64,
    plan: Option<&'static str>,
    checked: Option<SystemTime>,
    connection: Connection,
    last_sync: Option<SystemTime>,
    can_persist: bool,
    last_confirmed: Option<std::time::Instant>,
    invalidated: bool,
    retrying_failed_probe: bool,
    cleanup_failed: Arc<AtomicBool>,
}
impl Service {
    pub fn start(
        cache_path: Option<PathBuf>,
        notify: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let can_persist = cache_path.is_some();
        let (send, recv) = mpsc::channel();
        let answer = Arc::new(Mutex::new(None));
        let reply = Arc::clone(&answer);
        let cleanup_failed = Arc::new(AtomicBool::new(false));
        let failure = Arc::clone(&cleanup_failed);
        let worker = thread::Builder::new()
            .name("subscription-metadata".into())
            .spawn(move || {
                let Some(path) = cache_path else {
                    return;
                };
                // There is no polling when healthy. A blocked erase is retried
                // with bounded backoff, then again before any later metadata IO.
                const RETRIES: [u64; 4] = [1, 4, 16, 60];
                let mut barrier = false;
                let mut retry_sync = None;
                let mut attempt = 0;
                loop {
                    let job = if barrier && attempt < RETRIES.len() {
                        match recv.recv_timeout(Duration::from_secs(RETRIES[attempt])) {
                            Ok(job) => job,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                attempt += 1;
                                Job::RetryErase
                            }
                        }
                    } else {
                        match recv.recv() {
                            Ok(job) => job,
                            Err(_) => break,
                        }
                    };
                    if matches!(job, Job::Purge) {
                        retry_sync = None;
                    }
                    let must_erase = matches!(job, Job::Purge | Job::RetryErase) || barrier;
                    let erased = if must_erase {
                        cache::purge(&path)
                    } else {
                        // Never re-adopt an invalidated date after restart, even
                        // if Windows kept the old file open during logout.
                        cache::pending(&path)
                            .and_then(|pending| if pending { cache::purge(&path) } else { Ok(()) })
                    };
                    barrier = erased.is_err();
                    if !barrier {
                        attempt = 0;
                    }
                    if failure.swap(barrier, Ordering::Relaxed) != barrier {
                        notify();
                    }
                    let resumed = if matches!(job, Job::RetryErase) && !barrier {
                        retry_sync.take()
                    } else {
                        None
                    };
                    let job = resumed.unwrap_or(job);
                    if let Job::Sync { key, checked, edit } = job {
                        retry_sync = if barrier { Some(job) } else { None };
                        let date = erased
                            .and_then(|()| cache::apply(&path, &key.scope, key.plan, checked, edit))
                            .map_err(|_| ());
                        *reply.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(Answer { key, date });
                        notify();
                    }
                }
            })?;
        Ok(Self {
            submit: Some(send),
            answer,
            worker: Some(worker),
            enabled: false,
            key: None,
            identity: None,
            bound_record: None,
            generation: 0,
            plan: None,
            checked: None,
            connection: Connection::Loading,
            last_sync: None,
            can_persist,
            last_confirmed: None,
            invalidated: false,
            retrying_failed_probe: false,
            cleanup_failed,
        })
    }

    fn send(&self, job: Job) {
        if let Some(tx) = &self.submit {
            let _ = tx.send(job);
        }
    }

    fn clear(&mut self, purge: bool) {
        self.key = None;
        self.generation = self.generation.wrapping_add(1);
        self.plan = None;
        self.checked = None;
        self.last_sync = None;
        self.last_confirmed = None;
        self.retrying_failed_probe = false;
        if purge {
            self.bound_record = None;
            if self.can_persist {
                self.send(Job::Purge);
            }
        }
    }

    pub fn observe(&mut self, enabled: bool, provider_revision: u64, update: &ProviderUpdate) {
        if !enabled {
            if self.enabled {
                self.clear(true);
            }
            self.enabled = false;
            self.identity = None;
            return;
        }
        self.enabled = true;
        let previous = self.identity.replace((
            provider_revision,
            update.account_epoch,
            update.subscription_revocation,
        ));
        // A missing executable, transport failure or new provider process does
        // not prove logout. Only an authoritative invalidation erases the record.
        use crate::provider::app_server::ProviderError;
        self.connection = update.state.connection();
        let revoked = self.connection == Connection::Unauthorized
            || matches!(
                update.error,
                Some(
                    ProviderError::Unauthorized
                        | ProviderError::UnsupportedAccount
                        | ProviderError::AccountChanged
                )
            );
        if revoked {
            if !self.invalidated {
                self.clear(true);
                self.invalidated = true;
            }
            return;
        }
        let reconfigured = previous.is_some_and(|(r, _, _)| r != provider_revision);
        let epoch_changed = previous.is_some_and(|(_, e, _)| e != update.account_epoch);
        let revoked_since_last = previous
            .is_some_and(|(r, _, g)| r == provider_revision && g != update.subscription_revocation);
        if revoked_since_last && !self.invalidated {
            self.clear(true);
            self.invalidated = true;
        } else if reconfigured || epoch_changed {
            // Invalidate in-flight edits immediately, without deleting a record
            // merely because the next RPC no longer includes a workspace ID.
            self.clear(false);
        }
        if self.connection == Connection::Unsupported {
            self.clear(false);
            return;
        }
        if self.connection == Connection::Offline {
            self.retrying_failed_probe = true;
        }
        if self.connection != Connection::Online {
            return;
        }
        let Some(checked) = update.subscription_checked_at else {
            self.clear(false);
            return;
        };
        self.invalidated = false;
        self.retrying_failed_probe = false;
        let plan = update.plan.and_then(known_plan);
        let pair = update.subscription_scope.zip(plan);
        match (self.bound_record, pair) {
            (Some(old), Some(new)) if old != new => self.clear(true),
            (_, None) if self.key.is_some() => self.clear(false),
            _ => {}
        }
        self.plan = plan;
        self.checked = Some(checked);
        self.last_confirmed = update.confirmed_at;
        let Some((scope, plan)) = pair else {
            return;
        };
        self.bound_record = Some((scope, plan));
        let key = EditKey {
            scope,
            rev: provider_revision,
            epoch: update.account_epoch,
            plan,
            generation: self.generation,
        };
        let changed = self.key != Some(key);
        self.key = Some(key);
        let due = self.last_sync.is_none_or(|last| {
            checked
                .duration_since(last)
                .map_or(true, |d| d >= CACHE_INTERVAL)
        });
        if self.can_persist && (changed || due) {
            self.last_sync = Some(checked);
            self.send(Job::Sync {
                key,
                checked,
                edit: None,
            });
        }
    }

    fn result_for(&self, key: EditKey) -> Option<Result<Option<EndDate>, ()>> {
        (*self.answer.lock().unwrap_or_else(|e| e.into_inner()))
            .filter(|a| a.key == key)
            .map(|a| a.date)
    }

    pub fn cleanup_failed(&self) -> bool {
        self.cleanup_failed.load(Ordering::Relaxed)
    }

    pub fn edit_key(&self) -> Option<EditKey> {
        let key = self.key?;
        (self.enabled
            && self.can_persist
            && !self.retrying_failed_probe
            && key.plan != "ChatGPT Free"
            && matches!(self.connection, Connection::Online | Connection::Refreshing)
            && self
                .last_confirmed
                .is_some_and(|t| t.elapsed() < CACHE_INTERVAL)
            && self.result_for(key).is_some_and(|r| r.is_ok()))
        .then_some(key)
    }

    pub fn set_manual(&mut self, key: &EditKey, date: Option<EndDate>) -> bool {
        if self.edit_key().as_ref() != Some(key) {
            return false;
        }
        let Some(checked) = self.checked else {
            return false;
        };
        self.send(Job::Sync {
            key: *key,
            checked,
            edit: Some(date),
        });
        true
    }

    pub fn view(&self, now: SystemTime) -> View {
        if !self.enabled {
            return View::default();
        }
        let stale = self
            .checked
            .is_some_and(|t| now.duration_since(t).map_or(true, |d| d >= CACHE_INTERVAL))
            || (self.checked.is_some() && self.retrying_failed_probe);
        let result = self.key.and_then(|k| self.result_for(k));
        let manual_end = result.and_then(|s| s.ok().flatten());
        let end = manual_end.map(EndDate::utc);
        let remaining = end.map(|end| {
            let sec = end.duration_since(now).unwrap_or_default().as_secs();
            (sec / 86400, ((sec / 3600) % 24) as u8)
        });
        let state = if self.cleanup_failed() {
            State::Error
        } else if stale {
            State::Stale
        } else if self.plan == Some("ChatGPT Free") {
            State::Free
        } else if matches!(result, Some(Err(())))
            || (!self.can_persist && self.key.is_some())
            || (self.checked.is_none()
                && matches!(
                    self.connection,
                    Connection::Offline | Connection::Unsupported
                )
                && !self.invalidated)
        {
            State::Error
        } else if manual_end.is_some() {
            State::Manual
        } else {
            State::Unknown
        };
        View {
            enabled: true,
            plan: self.plan,
            manual_end,
            remaining,
            checked_at: self.checked,
            state,
            stale,
            source: if end.is_some() {
                DateSource::Manual
            } else {
                DateSource::Unknown
            },
            period_end: end,
            elapsed_percent: period_progress(None, end, now),
            ..View::default()
        }
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        self.submit.take();
        // Drain explicit edits/opt-out before normal process shutdown.
        if let Some(t) = self.worker.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{domain::clock::TimeSample, provider::mock};
    #[test]
    fn temporary_loss_of_scope_hides_date_but_skipped_authoritative_revocation_erases_it() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let mut service = Service::start(Some(dir.path().join("metadata.json")), move || {
            let _ = tx.send(());
        })
        .unwrap();
        let now = TimeSample {
            utc: SystemTime::now(),
            monotonic: std::time::Instant::now(),
        };
        let mut update = ProviderUpdate {
            account_epoch: 1,
            plan: Some("ChatGPT Plus"),
            confirmed_at: Some(now.monotonic),
            subscription_scope: Scope::from_identity("demo", "bound@example.invalid"),
            subscription_checked_at: Some(now.utc),
            ..Default::default()
        };
        update.state.refreshed(mock::read(now), now.monotonic);
        let reply = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
        service.observe(true, 1, &update);
        reply();
        let old_key = service.edit_key().unwrap();
        let date = EndDate::parse("2032-03-14");
        assert!(service.set_manual(&old_key, date));
        reply();
        let mut unscoped = update.clone();
        unscoped.account_epoch += 1;
        unscoped.subscription_scope = None;
        service.observe(true, 1, &unscoped);
        assert!(service.view(now.utc).manual_end.is_none() && service.edit_key().is_none());
        update.account_epoch += 2;
        service.observe(true, 1, &update);
        reply();
        assert_eq!(service.view(now.utc).manual_end, date);
        assert!(!service.set_manual(&old_key, None));
        // A logout followed by login can be coalesced by tokio::watch. The next
        // snapshot can claim precisely the same user, but its revocation count changed.
        update.account_epoch += 2;
        update.subscription_revocation += 1;
        service.observe(true, 1, &update);
        reply();
        assert!(service.view(now.utc).manual_end.is_none());
    }
}
