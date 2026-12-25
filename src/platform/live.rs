use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use tokio::sync::{mpsc, watch};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::PostMessageW,
};

use crate::{
    config::ProviderConfig,
    domain::{clock::SystemClock, state::Failure},
    history::Capture,
    provider::app_server::{ProviderError, ProviderUpdate, Refresh, Worker},
};

use super::USAGE_CHANGED;

pub(super) struct Live {
    subscription: Arc<AtomicBool>,
    config: Option<watch::Sender<(u64, ProviderConfig)>>,
    refresh: mpsc::Sender<Refresh>,
    updates: watch::Receiver<(u64, ProviderUpdate)>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Live {
    pub fn start(
        hwnd: HWND,
        config: ProviderConfig,
        history: Option<Capture>,
        subscription_enabled: bool,
    ) -> std::io::Result<Self> {
        let handle = hwnd.0 as isize;
        let subscription = Arc::new(AtomicBool::new(subscription_enabled));
        let gate = Arc::clone(&subscription);
        let (config, mut settings) = watch::channel((0, config));
        let (refresh, mut requests) = mpsc::channel(1);
        let (latest, updates) = watch::channel((0, ProviderUpdate::default()));
        let thread = thread::Builder::new()
            .name("codex-usage".into())
            .spawn(move || {
                let publish = |revision, update| {
                    latest.send_replace((revision, update));
                    // SAFETY: The UI joins this thread before destroying the window. No pointers
                    // are passed in the message; the window reads a copy from the watch channel.
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(handle as *mut _)),
                            USAGE_CHANGED,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                };
                let offline = |error| {
                    let mut update = ProviderUpdate::default();
                    update.state.refresh_failed(Failure::Offline);
                    update.error = Some(error);
                    update
                };
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    publish(0, offline(ProviderError::CannotStart));
                    return;
                };
                runtime.block_on(async {
                    loop {
                        let (revision, config) = settings.borrow_and_update().clone();
                        let history = history.clone().map(|mut history| {
                            history.stale_after = config.stale_seconds;
                            history
                        });
                        let mut worker = Worker::start_with_history(
                            config,
                            SystemClock,
                            history,
                            Arc::clone(&gate),
                        );
                        let next = loop {
                            tokio::select! {
                                biased;
                                config = settings.changed() => break config,
                                Some(request) = requests.recv() => worker.request_refresh(request),
                                update = worker.updates.changed() => {
                                    if update.is_err() {
                                        publish(revision, offline(ProviderError::Transport));
                                        break settings.changed().await;
                                    }
                                    publish(revision, worker.updates.borrow_and_update().clone());
                                }
                            }
                        };
                        let _ = worker.shutdown().await;
                        if next.is_err() {
                            break;
                        }
                    }
                });
            })?;
        Ok(Self {
            subscription,
            config: Some(config),
            refresh,
            updates,
            thread: Some(thread),
        })
    }

    pub fn set_subscription_enabled(&self, enabled: bool) {
        self.subscription.store(enabled, Ordering::Relaxed);
    }

    pub fn reconfigure(&self, revision: u64, config: ProviderConfig) {
        if let Some(settings) = &self.config {
            let _ = settings.send((revision, config));
        }
    }

    pub fn request_refresh(&self, request: Refresh) {
        let _ = self.refresh.try_send(request);
    }

    pub fn take_update(&mut self, revision: u64) -> Option<ProviderUpdate> {
        if !self
            .updates
            .has_changed()
            .unwrap_or_else(|_| self.updates.borrow().0 == revision)
        {
            return None;
        }
        let update = self.updates.borrow_and_update();
        if update.0 != revision {
            return None;
        }
        Some(update.1.clone())
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.config.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
