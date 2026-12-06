# Architecture
Single binary, modular crate initially; split workspace only when justified.
```
src/main.rs
src/app.rs
src/domain/{mod.rs,usage.rs,state.rs,clock.rs}
src/provider/{mod.rs,app_server.rs,protocol.rs,mock.rs}
src/platform/{mod.rs,win32.rs,taskbar.rs,tray.rs,dpi.rs,autostart.rs}
src/ui/{mod.rs,widget.rs,popup.rs,settings.rs,theme.rs,layout.rs}
src/storage/{mod.rs,config.rs,cache.rs}
tests/
```
Dependencies to validate: windows, serde, serde_json, tokio (process/io/time/sync), toml, tracing, tracing-subscriber, thiserror, chrono or time. Minimize features. No WebView. Use Cargo.lock. Target x86_64-pc-windows-msvc.
## Data flow
Provider worker -> validated UsageSnapshot -> state reducer -> bounded/coalescing latest-value queue -> WM_APP notification -> UI thread -> invalidation only if changed. UI commands go back via channel. Never send raw pointers across messages. Clock abstraction for deterministic tests.

Smart Monitor also sends validated observations to a bounded history worker before provider updates are coalesced for the UI. The worker owns SQLite, applies retention and calculates immutable analytics snapshots tagged with the originating monotonic observation. The UI accepts analytics only for the current fresh reading. The same worker reserves notification events transactionally before delivery to the tray. Storage errors leave provider monitoring available. The UI performs no SQLite operations.
## Domain
UsageSnapshot contains optional short/long LimitWindow { duration_seconds, remaining_percent, reset_at_utc }, observed_at_utc, source/account scope (non-secret), connection status. Validate finite values in [0,100], unknown fields tolerated; invalid window becomes unknown. Derive display integer floor (never round a nonzero fraction to 100; show <1% if positive below 1). Keep raw values for thresholds. Use monotonic time for freshness while running, wall clock for reset dates. On reset deadline show “Ожидается обновление”, request refresh, never fabricate 100%.
## Windows
Per-monitor DPI awareness V2 before window creation (manifest preferred). UI message loop on main thread. GDI double buffer with DIB; layered window alpha requires premultiplied BGRA. Restore selected GDI objects before destruction. Direct2D/DirectWrite popup resources on UI thread, recreate on target loss; handle WM_DPICHANGED, WM_DISPLAYCHANGE, WM_SETTINGCHANGE, WM_THEMECHANGED. Use documented Shell_NotifyIconW, NOTIFYICON_VERSION_4, TaskbarCreated re-registration. Use monitor work area for popup. Custom overlay is separate tool window, not a taskbar child; no Explorer injection or SetParent. Investigate UI Automation bounds of app group and tray; if unavailable/ambiguous fall back. No claim that Windows reserves overlay space. Detect fullscreen and collisions; fail closed. Settings can use native controls for accessibility.
## Lifecycle
Initialize config, single instance, UI/tray, then worker. Shutdown cancels worker, closes owned stdio, waits bounded time then terminates owned child only. Do not kill existing Codex processes. Resource ownership via RAII. Logs rotate locally and redact protocol payloads. Use a job object for owned child cleanup if validated.
## Reference
https://github.com/microsoft/windows-rs
https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shell_notifyiconw
https://learn.microsoft.com/en-us/windows/win32/direct2d/direct2d-portal
