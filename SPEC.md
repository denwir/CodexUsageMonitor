# Product specification
## Goal
Always-visible remaining Codex limits without opening Codex Desktop. Single user, Windows 11 x64, no admin. Russian UI by default; English localization supported by resource strings.
## Functional requirements
- F01: show 5H and 7D remaining percentage, only if corresponding windows are confirmed by provider metadata. Unknown window is not silently relabeled.
- F02: show last successful update, reset countdown and local reset date in popup; no reset time or logo in taskbar widget.
- F03: primary mode overlay beside central application group; fallback standard notification icon. The overlay never intercepts input. Hide on detected collision, taskbar autohide or fullscreen; recover after Explorer restart, display or DPI change. A brief visual overlap during taskbar reflow is allowed. If geometry is uncertain, use tray.
- F04: left click toggles popup; Escape/outside click closes; right click menu: open, refresh, settings, exit. Keyboard-accessible tray/menu; UI Automation for custom controls where feasible, documented limitations otherwise.
- F05: manual refresh, default polling 120 seconds; coalesce requests, one in flight, backoff 5–300 seconds with jitter on failure. Events if supported. Countdown updates locally, no network every second.
- F06: system/light/dark themes, threshold settings, mode auto/tray, opt-in autostart and notifications. Notify on threshold crossing only, deduplicate per window/reset.
- F07: distinguish loading, refreshing, online, stale, offline, unauthorized, unsupported; stale after 300 seconds, cache expires after 24 hours (proposed defaults). Retain stale values in gray, never represent missing data as zero. Refreshing retains prior values.
- F08: single instance per user/session; second launch activates existing instance. Exit stops owned child process, removes tray icon and releases resources.
- F09: portable EXE; configuration beside EXE when explicitly portable and writable, otherwise LocalAppData/CodexUsageMonitor. Atomic writes, no credentials. Corrupt config falls back with diagnostic. Cache stores only normalized limits and timestamps; never mix accounts.
## Nonfunctional goals
UI working set <=20 MiB excluding provider; total process tree measured separately. Idle CPU <=0.1% averaged over 5 minutes on reference PC; UI ready <=500 ms excluding network; EXE <=5 MiB stretch target. No busy polling or repaint when unchanged. Record hardware, build, DPI, measurement method. Targets may be revised after M0 evidence.
## Out of scope
Account switching, historical analytics, remote telemetry, billing management, Explorer injection, Windows 10 support. No redistribution of Codex CLI in MVP.
