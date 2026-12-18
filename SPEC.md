# Product specification
## Goal
Always-visible remaining Codex limits without opening Codex Desktop. Single user, Windows 11 x64, no admin. Russian UI by default; English localization supported by resource strings.
## Functional requirements
- F01: show 5H and 7D remaining percentage, only if corresponding windows are confirmed by provider metadata. Unknown window is not silently relabeled.
- F02: show last successful update, reset countdown and local reset date in popup; no reset time or logo in taskbar widget.
- F03: primary mode Dual Bar with four positions, left, right, before app icons and beside app icons. The standard notification icon provides fallback. Primary clicks pass through the overlay. Hide on detected collision, taskbar autohide or fullscreen. Recover after Explorer restart, display or DPI change. A brief visual overlap during taskbar reflow is allowed. If geometry is uncertain, use tray.
- F04: hovering Dual Bar opens a non-activating popup. It closes after the pointer leaves Dual Bar and the popup. Left click on the tray icon toggles the popup. Escape/outside click closes an activated popup. Secondary click on visible Dual Bar or the tray icon opens the application menu with Open, Refresh, Widget, Settings, Help and Exit. About is available in Help. An outside click or a second secondary click on Dual Bar dismisses the menu. The tray and menu support keyboard use. Provide UI Automation for custom controls where feasible and document limitations.
- F05: manual refresh, default polling 120 seconds; coalesce requests, one in flight, backoff 5–300 seconds with jitter on failure. Events if supported. Countdown updates locally, no network every second.
- F06: system/light/dark themes, threshold settings, mode auto/tray, opt-in autostart and notifications. Notify on threshold crossing only, deduplicate per window/reset.
- F07: distinguish loading, refreshing, online, stale, offline, unauthorized, unsupported; stale after 300 seconds, cache expires after 24 hours (proposed defaults). Retain stale values in gray, never represent missing data as zero. Refreshing retains prior values.
- F08: Windows starts the monitor when launched without arguments. It runs once per user/session. Second launch activates the existing instance. Exit stops the owned child process, removes the tray icon and releases resources.
- F09: portable EXE; configuration beside EXE when explicitly portable and writable, otherwise LocalAppData/CodexUsageMonitor. Atomic writes, no credentials. Corrupt config falls back with diagnostic. Cache stores only normalized limits and timestamps; never mix accounts.
- F10: record live confirmed observations in local SQLite by account and workspace scope. Keep 7, 30 or 90 days. Support disabling collection and clearing history explicitly.
- F11: calculate per-window forecast, confidence, burn rate and remaining budget from fresh samples. Usage Pace requires a confirmed window start and duration.
- F12: offer Compact 340×332 DIP, Standard 400×560 DIP. Standard supports 1h and 24h step charts with confirmed resets and gaps, a prioritized Smart Insight, and a weekly budget that preserves independently known fields. Fit the selected or a smaller allowed layout to the anchor monitor work area without saving a temporary fallback.
- F13: send configurable threshold, exhaustion, reset, forecast, pace, spike and connection notifications. Persist deduplication and support local quiet hours and do-not-disturb settings.
- F14: provide five widget styles, S/M/L/Auto sizes and six color schemes. Settings hold a draft and use synthetic previews. Apply validated preferences in the current session after saving.
- F15: support Primary, Selected, All and Custom placement. Match individual overrides to an unambiguous active display identity. Verify taskbar bounds per display and preserve access through the tray when placement is unavailable.
## Nonfunctional goals
UI working set <=20 MiB excluding provider; total process tree measured separately. Idle CPU <=0.1% averaged over 5 minutes on reference PC; UI ready <=500 ms excluding network; EXE <=5 MiB stretch target. No busy polling or repaint when unchanged. Record hardware, build, DPI, measurement method. Targets may be revised after M0 evidence.
## Out of scope
Account switching from the monitor, remote telemetry, billing management, Explorer injection and Windows 10 support. No redistribution of Codex CLI.
