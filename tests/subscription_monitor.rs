//! Black-box checks at the app's public configuration, provider and subscription boundaries.
//! All accounts, responses and dates are synthetic. Do not use the installed Codex or a real profile.
use codex_usage_monitor::{
    config::Config,
    domain::{clock::TimeSample, state::Failure},
    provider::{
        app_server::{ProviderError, ProviderUpdate},
        mock,
    },
    subscription::{DateSource, EndDate, Scope, Service, State},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn checked_at() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_831_464_000)
}

fn account(workspace: &str, email: &str, epoch: u64) -> ProviderUpdate {
    let now = TimeSample {
        monotonic: Instant::now(),
        utc: checked_at(),
    };
    let mut update = ProviderUpdate {
        account_epoch: epoch,
        plan: Some("ChatGPT Plus"),
        confirmed_at: Some(now.monotonic),
        subscription_scope: Scope::from_identity(workspace, email),
        subscription_checked_at: Some(now.utc),
        ..Default::default()
    };
    update.state.refreshed(mock::read(now), now.monotonic);
    update
}

#[test]
fn legacy_config_requires_opt_in_and_explicit_disable_overrides_feature() {
    assert!(!Config::parse("").unwrap().subscription.enabled);
    assert!(
        !Config::parse("[subscription]\nenabled=false")
            .unwrap()
            .subscription
            .enabled
    );
    assert!(
        Config::parse("[subscription]\nenabled=true")
            .unwrap()
            .subscription
            .enabled
    );
    let account = account("test-workspace", "a@example.invalid", 1);
    let mut service = Service::start(None, || {}).unwrap();
    service.observe(false, 0, &account);
    let view = service.view(checked_at());
    assert!(!view.enabled);
    assert!(view.plan.is_none());
    assert!(view.manual_end.is_none());
    assert!(service.edit_key().is_none());
}

#[test]
fn date_is_exclusive_midnight_utc_even_at_dst_and_leap_boundaries() {
    fn parse(s: &str) -> EndDate {
        EndDate::parse(s).unwrap()
    }
    let one_day = Duration::from_secs(86_400);
    for (a, b) in [
        ("2000-02-29", "2000-03-01"),
        ("2024-03-10", "2024-03-11"),
        ("2024-11-03", "2024-11-04"),
        ("2100-02-28", "2100-03-01"),
    ] {
        assert_eq!(
            parse(b).utc().duration_since(parse(a).utc()).unwrap(),
            one_day
        );
    }
    assert_eq!(parse("1970-01-01").utc(), UNIX_EPOCH);
    assert_eq!(parse("9999-12-31").to_string(), "9999-12-31");
    for invalid in [
        "",
        " 2024-01-01",
        "2024-01-01Z",
        "2024-2-29",
        "2100-02-29",
        "2025-02-29",
        "2026-04-31",
        "2026-00-01",
        "2026-01-00",
        "２０２６-01-01",
        "1969-12-31",
        "2026-12-31T23:59:59",
    ] {
        assert!(EndDate::parse(invalid).is_none(), "{invalid}");
    }
}

#[test]
fn legacy_unscoped_plan_does_not_bind_manual_end_or_guess_billing_terms() {
    let mut update = account("test-workspace", "a@example.invalid", 1);
    update.subscription_scope = None;
    let mut service = Service::start(None, || {}).unwrap();
    service.observe(true, 1, &update);
    let view = service.view(checked_at());
    assert_eq!(view.plan, Some("ChatGPT Plus"));
    assert!(view.checked_at.is_some());
    assert!(service.edit_key().is_none());
    assert!(view.manual_end.is_none());
    assert!(view.remaining.is_none());
    assert!(view.elapsed_percent.is_none());
    assert!(view.auto_renew.is_none());
}

#[test]
fn identity_invalidation_removes_plan_and_disables_editing() {
    for (reason, failure) in [
        (ProviderError::Unauthorized, Failure::Unauthorized),
        (ProviderError::UnsupportedAccount, Failure::Unsupported),
        (ProviderError::AccountChanged, Failure::Offline),
    ] {
        let mut service = Service::start(None, || {}).unwrap();
        service.observe(true, 1, &account("test-workspace", "a@example.invalid", 1));
        let mut invalid = ProviderUpdate {
            account_epoch: 2,
            error: Some(reason),
            ..Default::default()
        };
        invalid.state.refresh_failed(failure);
        service.observe(true, 2, &invalid);
        let view = service.view(checked_at());
        assert!(view.plan.is_none());
        assert!(view.manual_end.is_none());
        assert!(view.checked_at.is_none());
        assert!(service.edit_key().is_none());
    }
}

fn persisted(path: &std::path::Path) -> (Service, std::sync::mpsc::Receiver<()>) {
    let (tx, rx) = std::sync::mpsc::channel();
    (
        Service::start(Some(path.to_owned()), move || {
            let _ = tx.send(());
        })
        .unwrap(),
        rx,
    )
}

fn replied(rx: &std::sync::mpsc::Receiver<()>) {
    rx.recv_timeout(Duration::from_secs(10))
        .expect("subscription worker must acknowledge job");
}

#[test]
fn no_cache_path_keeps_the_official_plan_but_never_pretends_to_save() {
    let mut service = Service::start(None, || {}).unwrap();
    service.observe(true, 1, &account("A", "a@example.invalid", 1));
    let view = service.view(checked_at());
    assert_eq!(view.plan, Some("ChatGPT Plus"));
    assert_eq!(view.state, State::Error);
    assert!(view.manual_end.is_none() && service.edit_key().is_none());
}

#[test]
fn manual_date_survives_restart_only_after_current_account_is_verified() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metadata.json");
    let (mut service, rx) = persisted(&path);
    let account = account("CODEX-SYNTHETIC-WORKSPACE", "unit@example.invalid", 1);
    service.observe(true, 1, &account);
    replied(&rx);
    let date = EndDate::parse("2032-03-14").unwrap();
    let key = service.edit_key().unwrap();
    assert!(service.set_manual(&key, Some(date)));
    replied(&rx);
    let bytes = std::fs::read_to_string(&path).unwrap();
    assert!(
        !bytes.contains("CODEX-SYNTHETIC-WORKSPACE") && !bytes.contains("unit@example.invalid")
    );
    assert!(!bytes.contains("access_token") && !bytes.contains("id_token"));
    drop(service);

    let (mut restarted, rx) = persisted(&path);
    for e in [
        ProviderError::ExecutableNotFound,
        ProviderError::Timeout,
        ProviderError::Transport,
    ] {
        let mut offline = ProviderUpdate {
            error: Some(e),
            ..Default::default()
        };
        offline.state.refresh_failed(Failure::Offline);
        restarted.observe(true, 1, &offline);
        let v = restarted.view(checked_at());
        assert!(v.plan.is_none() && v.checked_at.is_none() && v.manual_end.is_none());
        assert!(restarted.edit_key().is_none());
    }
    restarted.observe(true, 1, &account);
    replied(&rx);
    let view = restarted.view(date.utc() - Duration::from_secs(38 * 3600 + 3599));
    assert_eq!(view.manual_end, Some(date));
    assert_eq!(view.source, DateSource::Manual);
    assert_eq!(view.remaining, Some((1, 14)));
    assert!(
        view.period_start.is_none()
            && view.billing_period.is_none()
            && view.elapsed_percent.is_none()
    );
    assert!(view.auto_renew.is_none());
    assert_eq!(restarted.view(date.utc()).remaining, Some((0, 0)));
    let expired = restarted.view(date.utc() + Duration::from_secs(1));
    assert_eq!(expired.remaining, Some((0, 0)));
    assert_eq!(expired.plan, Some("ChatGPT Plus")); // manual annotation isn't an official expiry.
    assert!(expired.auto_renew.is_none());
    let extended = EndDate::parse("2032-04-14").unwrap();
    assert!(restarted.set_manual(&restarted.edit_key().unwrap(), Some(extended)));
    replied(&rx);
    let next = restarted.view(date.utc());
    assert_eq!(next.manual_end, Some(extended));
    assert!(next.auto_renew.is_none() && next.period_start.is_none());
    assert!(restarted.set_manual(&restarted.edit_key().unwrap(), None));
    replied(&rx);
    assert!(restarted.view(checked_at()).manual_end.is_none());
}

#[test]
fn old_queued_edit_cannot_reappear_under_a_different_account_or_free_tier() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metadata.json");
    let (mut service, rx) = persisted(&path);
    let a = account("A", "a@example.invalid", 1);
    let b = account("A", "b@example.invalid", 2);
    service.observe(true, 1, &a);
    replied(&rx);
    let old = service.edit_key().unwrap();
    let date = EndDate::parse("2032-03-14");
    assert!(service.set_manual(&old, date)); // immediately switch without waiting for the worker
    service.observe(true, 1, &b);
    assert!(!service.set_manual(&old, date));
    assert!(service.view(checked_at()).manual_end.is_none());
    replied(&rx);
    replied(&rx);
    assert!(service.view(checked_at()).manual_end.is_none());
    let mut changed_plan = b.clone();
    changed_plan.plan = Some("ChatGPT Free");
    service.observe(true, 1, &changed_plan);
    replied(&rx);
    let free = service.view(checked_at());
    assert_eq!(free.state, State::Free);
    assert!(free.remaining.is_none() && free.auto_renew.is_none() && service.edit_key().is_none());
    service.observe(true, 1, &a);
    replied(&rx);
    assert!(service.view(checked_at()).manual_end.is_none());
    assert!(!service.set_manual(&old, date));
}

#[test]
fn cli_unavailable_hides_saved_date_but_confirmed_logout_actually_revokes_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metadata.json");
    let (mut service, rx) = persisted(&path);
    let mut a = account("A", "a@example.invalid", 1);
    service.observe(true, 1, &a);
    replied(&rx);
    let date = EndDate::parse("2032-03-14").unwrap();
    assert!(service.set_manual(&service.edit_key().unwrap(), Some(date)));
    replied(&rx);
    for unavailable in [
        ProviderError::ExecutableNotFound,
        ProviderError::Unsupported,
    ] {
        let mut missing = ProviderUpdate {
            error: Some(unavailable),
            account_epoch: a.account_epoch + 1,
            ..Default::default()
        };
        missing.state.refresh_failed(Failure::Unsupported);
        service.observe(true, 1, &missing);
        assert!(service.view(checked_at()).manual_end.is_none() && service.edit_key().is_none());
        a.account_epoch = missing.account_epoch + 1;
        service.observe(true, 1, &a);
        replied(&rx);
        assert_eq!(service.view(checked_at()).manual_end, Some(date));
    }
    let mut logged_out = ProviderUpdate {
        error: Some(ProviderError::Unauthorized),
        account_epoch: a.account_epoch + 1,
        ..Default::default()
    };
    logged_out.state.refresh_failed(Failure::Unauthorized);
    service.observe(true, 1, &logged_out);
    assert!(service.view(checked_at()).manual_end.is_none() && service.edit_key().is_none());
    drop(service);
    assert!(!path.exists());
    let (mut restored, rx) = persisted(&path);
    restored.observe(true, 1, &a);
    replied(&rx);
    assert!(restored.view(checked_at()).manual_end.is_none());
}

#[test]
fn stale_checkpoint_and_offline_never_advance_official_verification_time() {
    let dir = tempfile::tempdir().unwrap();
    let (mut service, rx) = persisted(&dir.path().join("metadata.json"));
    let online = account("A", "a@example.invalid", 1);
    service.observe(true, 1, &online);
    replied(&rx);
    assert!(
        !service
            .view(checked_at() + Duration::from_secs(6 * 3600 - 1))
            .stale
    );
    assert!(
        service
            .view(checked_at() + Duration::from_secs(6 * 3600))
            .stale
    );
    assert!(service.view(checked_at() - Duration::from_secs(1)).stale);
    for transport in [
        ProviderError::Timeout,
        ProviderError::Transport,
        ProviderError::Server(429),
        ProviderError::Server(503),
    ] {
        let mut failed = online.clone();
        failed.error = Some(transport);
        failed.state.refresh_failed(Failure::Offline);
        service.observe(true, 1, &failed);
        let view = service.view(checked_at());
        assert!(view.stale);
        assert_eq!(view.state, State::Stale);
        assert_eq!(view.checked_at, Some(checked_at()));
        assert!(service.edit_key().is_none());
        let mut retrying = failed;
        retrying.state.begin_refresh();
        service.observe(true, 1, &retrying);
        let pending = service.view(checked_at());
        assert_eq!(pending.state, State::Stale);
        assert!(pending.stale && service.edit_key().is_none());
    }
    service.observe(true, 1, &online);
    assert!(!service.view(checked_at()).stale);
}

#[test]
fn corrupted_future_oversized_and_foreign_files_survive_load_and_opt_out() {
    for invalid in [
        b"broken".to_vec(),
        b"[unrelated_app]\nkeep = true".to_vec(),
        br#"{"version":99,"future":true}"#.to_vec(),
        vec![b'x'; 4097],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.json");
        std::fs::write(&path, &invalid).unwrap();
        let (mut service, rx) = persisted(&path);
        let a = account("A", "a@example.invalid", 1);
        service.observe(true, 1, &a);
        replied(&rx);
        let v = service.view(checked_at());
        assert_eq!(v.state, State::Error);
        assert_eq!(v.plan, Some("ChatGPT Plus"));
        assert!(v.manual_end.is_none() && service.edit_key().is_none());
        assert_eq!(std::fs::read(&path).unwrap(), invalid);
        service.observe(false, 1, &a);
        assert_eq!(service.view(checked_at()).state, State::Disabled);
        drop(service);
        assert_eq!(std::fs::read(&path).unwrap(), invalid);
    }
}

#[test]
fn unchanged_fresh_updates_do_not_repeat_disk_writes_and_opt_out_clears_queued_edits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metadata.json");
    let (mut service, rx) = persisted(&path);
    let mut a = account("A", "a@example.invalid", 1);
    service.observe(false, 1, &a);
    assert!(!path.exists());
    service.observe(true, 1, &a);
    replied(&rx);
    let key = service.edit_key().unwrap();
    for minute in 1..360 {
        a.subscription_checked_at = Some(checked_at() + Duration::from_secs(minute * 60));
        service.observe(true, 1, &a);
    }
    assert!(service.set_manual(&key, EndDate::parse("2032-03-14")));
    service.observe(false, 1, &a);
    assert!(!service.set_manual(&key, EndDate::parse("2032-03-15")));
    drop(service); // drains accepted operations before shutdown, so callback count is deterministic
    assert_eq!(rx.into_iter().count(), 1);
    assert!(!path.exists());
}

mod wire {
    use super::*;
    use codex_usage_monitor::{
        config::ProviderConfig,
        domain::{clock::SystemClock, state::Connection},
        provider::app_server::Worker,
    };
    use serde_json::{Value, json};
    use std::{
        fs,
        path::{Path, PathBuf},
        process::Command,
    };
    // Build the executable directly in its own fixture directory. Copying/reopening executable
    // bytes in the multithreaded test process can race concurrent child creation on Unix.
    fn synthetic_executable(dir: &Path) -> PathBuf {
        let path = dir.join("codex.exe");
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/subscription-server.rs");
        let output = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .args(["--edition=2024", "-C", "debuginfo=0", "-C", "strip=symbols"])
            .arg(fixture)
            .arg("-o")
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "fixture compiler: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        path
    }

    // Real Worker -> temporary executable -> documented stdio requests. No PATH lookup.
    async fn read(
        account_frame: Value,
        limits_frame: Value,
        collect: bool,
    ) -> (ProviderUpdate, String) {
        let dir = tempfile::tempdir().unwrap();
        let executable = synthetic_executable(dir.path());
        fs::write(
            dir.path().join("account-reply"),
            json!({"id":2,"result":account_frame}).to_string() + "\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("limits-reply"),
            json!({"id":3,"result":limits_frame}).to_string() + "\n",
        )
        .unwrap();
        let mut worker = Worker::start(
            ProviderConfig {
                executable: Some(executable),
                ..Default::default()
            },
            SystemClock,
        );
        worker.set_subscription_enabled(collect);
        let update = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                worker.updates.changed().await.unwrap();
                let update = worker.updates.borrow().clone();
                if update.state.connection() == Connection::Online || update.error.is_some() {
                    break update;
                }
            }
        })
        .await
        .unwrap();
        worker.shutdown().await.unwrap();
        let trace = fs::read_to_string(dir.path().join("trace")).unwrap_or_default();
        assert!(
            !trace.is_empty(),
            "fixture did not start: {:?}",
            update.error
        );
        (update, trace)
    }

    #[test]
    fn cli_public_entry_point_keeps_limits_and_logs_free_of_synthetic_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let executable = synthetic_executable(dir.path());
        let account_reply = dir.path().join("account-reply");
        let limits_reply = dir.path().join("limits-reply");
        let canary = "SUBSCRIPTION-FIXTURE-ONLY-NOT-A-SECRET";
        let auth_home = dir.path().join("synthetic-codex-home");
        fs::create_dir(&auth_home).unwrap();
        let stub = auth_home.join("auth.json");
        // Not a token and not a real profile. The application must never depend on this file.
        fs::write(&stub, canary).unwrap();
        let config = dir.path().join("config.toml");
        fs::write(
            &config,
            format!(
                "[provider]\nexecutable={:?}\n[subscription]\nenabled=true",
                executable.to_str().unwrap()
            ),
        )
        .unwrap();
        let run = || {
            std::process::Command::new(env!("CARGO_BIN_EXE_codex-usage-monitor"))
                .arg("--live")
                .arg(&config)
                .env("CODEX_HOME", &auth_home)
                .env("LOCALAPPDATA", dir.path())
                .output()
                .unwrap()
        };
        fs::write(&account_reply, json!({"id":2,"result":{"account":{"type":"chatgpt","planType":"plus","email":"wire@example.invalid"},"doNotLog":canary}}).to_string()+"\n").unwrap();
        fs::write(&limits_reply, json!({"id":3,"result":{"rateLimits":{"limitId":"codex","primary":{"windowDurationMins":300,"usedPercent":28},"secondary":{"windowDurationMins":10080,"usedPercent":62}},"doNotPrint":canary}}).to_string()+"\n").unwrap();
        let ok = run();
        assert!(ok.status.success());
        let limits = String::from_utf8_lossy(&ok.stdout);
        assert!(limits.contains("5H 72%") && limits.contains("7D 38%"));
        let clean_logs = |o: &std::process::Output| {
            assert!(!String::from_utf8_lossy(&o.stdout).contains(canary));
            assert!(!String::from_utf8_lossy(&o.stderr).contains(canary));
            assert!(!String::from_utf8_lossy(&o.stderr).contains("wire@example.invalid"));
        };
        clean_logs(&ok);
        // Numeric codes and sensitive messages delivered via RPC are not HTTP responses.
        for code in [401, 403, 429, 503, -32601] {
            fs::write(
                &account_reply,
                json!({"id":2,"error":{"code":code,"message":canary,"data":{"token":canary}}})
                    .to_string()
                    + "\n",
            )
            .unwrap();
            let failed = run();
            assert!(!failed.status.success());
            clean_logs(&failed);
        }
        assert_eq!(fs::read_to_string(stub).unwrap(), canary);
    }

    #[tokio::test]
    async fn official_plan_only_ignores_uncontracted_dates_renewal_and_token_expiry() {
        let (update, trace) = read(
            json!({"account":{"type":"chatgpt","email":"wire@example.invalid","planType":"plus",
                   "exp":2000000000,"chatgpt_subscription_active_until":"2033-01-02T00:00:00Z",
                   "auto_renew":true,"access_token":"FAKE-NOT-A-CREDENTIAL"},
                  "workspaceRouting":{"chatgptAccountId":"synthetic"}}),
            json!({"rateLimits":{"limitId":"codex","primary":{"windowDurationMins":300,"usedPercent":28,"resetsAt":2000000000}},
                   "accountId":"synthetic"}), true,
        ).await;
        assert_eq!(
            trace,
            "initialize\ninitialized\naccount/read\naccount/rateLimits/read\n"
        );
        assert!(update.error.is_none());
        assert!(update.subscription_scope.is_some());
        assert_eq!(update.plan, Some("ChatGPT Plus"));
        let mut service = Service::start(None, || {}).unwrap();
        service.observe(true, 1, &update);
        let view = service.view(SystemTime::now());
        assert_eq!(view.plan, Some("ChatGPT Plus"));
        assert!(view.manual_end.is_none() && view.auto_renew.is_none() && view.remaining.is_none());
        assert!(view.elapsed_percent.is_none());
    }

    #[tokio::test]
    async fn opt_out_avoids_subscription_identity_and_keeps_official_limit_requests() {
        let (update, trace) = read(
            json!({"account":{"type":"chatgpt","planType":"pro","email":"wire@example.invalid"},
                   "workspaceRouting":{"chatgptAccountId":"A"}}),
            json!({"rateLimits":{},"accountId":"A"}),
            false,
        )
        .await;
        assert!(update.error.is_none());
        assert_eq!(update.state.connection(), Connection::Online);
        assert!(update.subscription_scope.is_none() && update.subscription_checked_at.is_none());
        assert_eq!(
            trace,
            "initialize\ninitialized\naccount/read\naccount/rateLimits/read\n"
        );
    }

    #[tokio::test]
    async fn no_account_and_mismatched_workspace_do_not_publish_any_identity() {
        let (logout, trace) = read(json!({"account":null}), json!({}), true).await;
        assert_eq!(logout.error, Some(ProviderError::Unauthorized));
        assert!(logout.subscription_scope.is_none());
        assert_eq!(trace, "initialize\ninitialized\naccount/read\n");
        let (mismatch, _) = read(
            json!({"account":{"type":"chatgpt","email":"wire@example.invalid","planType":"pro"},
                   "workspaceRouting":{"chatgptAccountId":"first"}}),
            json!({"rateLimits":{},"accountId":"other"}),
            true,
        )
        .await;
        assert_eq!(mismatch.error, Some(ProviderError::AccountChanged));
        assert!(mismatch.subscription_scope.is_none());
        assert!(mismatch.plan.is_none());
    }
}
