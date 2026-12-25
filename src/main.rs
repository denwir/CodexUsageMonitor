use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use codex_usage_monitor::{
    config::{Config, Locale, ProviderConfig},
    domain::{
        clock::{Clock, SystemClock},
        state::{Connection, UsageState},
        usage::WindowKind,
    },
    provider::{
        app_server::{ProviderError, Worker},
        mock,
    },
};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1).peekable();
    let live = args.next_if_eq("--live").is_some();
    let tray = args.next_if_eq("--tray").is_some();
    let portable = args.next_if_eq("--portable").is_some();
    let explicit = args.next().map(PathBuf::from);
    if (live && tray) || args.next().is_some() {
        eprintln!("codex-usage-monitor [--live | --tray] [--portable] [config.toml]");
        return ExitCode::FAILURE;
    }
    let default_gui = cfg!(windows) && !live && explicit.is_none();
    let (config_path, (config, issue), is_portable) = if let Some(path) = explicit {
        let loaded = Config::load(&path);
        let is_portable = portable || loaded.0.general.portable;
        (Some(path), loaded, is_portable)
    } else {
        let fallback = env::var_os("LOCALAPPDATA")
            .filter(|path| !path.is_empty())
            .map(|path| {
                PathBuf::from(path)
                    .join("CodexUsageMonitor")
                    .join("config.toml")
            });
        let profile = fallback.as_deref().map(Config::load).unwrap_or_default();
        let beside_exe = if portable || profile.0.general.portable {
            env::current_exe()
                .ok()
                .and_then(|exe| codex_usage_monitor::config::writable_portable_path(&exe))
        } else {
            None
        };
        match beside_exe {
            Some(path) => {
                let loaded = Config::load(&path);
                (Some(path), loaded, true)
            }
            None => (fallback, profile, false),
        }
    };
    if let Some(issue) = issue {
        eprintln!("Настройки недоступны ({issue:?}); история и уведомления временно выключены.");
    }
    if tray || default_gui {
        #[cfg(windows)]
        {
            if !tray {
                codex_usage_monitor::platform::detach_console();
            }
            return match codex_usage_monitor::platform::run_tray(
                config,
                config_path,
                issue,
                is_portable,
            ) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Область уведомлений недоступна ({error}).");
                    ExitCode::FAILURE
                }
            };
        }
        #[cfg(not(windows))]
        {
            let _ = (config_path, is_portable);
            eprintln!("Режим области уведомлений доступен в Windows.");
            return ExitCode::FAILURE;
        }
    }

    let stale_after = Duration::from_secs(config.provider.stale_seconds);
    let expires_after = Duration::from_secs(config.provider.cache_expiry_seconds);
    let state = if live {
        match read_live(config.provider) {
            Ok(state) => state,
            Err(error) => {
                if error == ProviderError::ExecutableNotFound {
                    eprintln!(
                        "Укажите путь к Codex EXE в provider.executable или добавьте CLI в PATH."
                    );
                } else {
                    eprintln!("Лимиты Codex недоступны ({error:?}).");
                }
                return ExitCode::FAILURE;
            }
        }
    } else {
        let now = SystemClock.now();
        let mut state = UsageState::default();
        state.refreshed(mock::read(now), now.monotonic);
        state
    };
    let view = state.view(SystemClock.now().monotonic, stale_after, expires_after);
    let display = |kind| {
        view.snapshot
            .and_then(|snapshot| snapshot.window(kind))
            .map_or_else(|| "—".to_owned(), |window| window.remaining.to_string())
    };
    let title = match (live, config.ui.locale) {
        (true, Locale::Russian) => "Лимиты Codex",
        (true, Locale::English) => "Codex limits",
        (false, Locale::Russian) => "Демонстрационные данные",
        (false, Locale::English) => "Demo data",
    };
    println!(
        "{title}    5H {}    7D {}",
        display(WindowKind::FiveHours),
        display(WindowKind::SevenDays)
    );
    ExitCode::SUCCESS
}

fn read_live(config: ProviderConfig) -> Result<UsageState, ProviderError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| ProviderError::CannotStart)?;
    runtime.block_on(async {
        let mut worker = Worker::start(config, SystemClock);
        let result = loop {
            let update = worker.updates.borrow_and_update().clone();
            if let Some(error) = update.error {
                break Err(error);
            }
            if update.state.connection() == Connection::Online {
                break Ok(update.state);
            }
            if worker.updates.changed().await.is_err() {
                break Err(ProviderError::Transport);
            }
        };
        worker
            .shutdown()
            .await
            .map_err(|_| ProviderError::Transport)?;
        result
    })
}
