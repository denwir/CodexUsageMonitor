# Acceptance and verification
## Automated
- Normalize 0, 0.1, 15, 15.1, 40, 40.1, 100, missing, NaN/out-of-range; threshold boundaries and independent missing windows.
- Reset countdown across midnight/DST, expired reset, clock changes; stale at 300s, expiry at 24h; never fabricate quota.
- JSON-RPC fixtures: unknown fields, error, notification, out-of-order ID, malformed line, timeout, EOF, cancellation; reconnect and one in-flight request.
- Config invalid/missing/read-only, atomic persistence, no credentials; cache account mismatch; notification deduplication.
- Geometry tests 96/120/144/192 DPI, negative monitor origin, no space, popup clamping, fractional pixel rounding.
- Smart Monitor history migrations and restart, lock contention, corruption, account/workspace separation, retention, no duplicates, disabled collection and portable path.
- Forecast and Pace on deterministic series, including rate acceleration, gaps, resets, stale data and confirmed versus unavailable window boundaries.
- Chart extrema and gaps after thinning, compact fallback at high DPI, notification restart deduplication, two forecast confirmations, cooldown, connection recovery and quiet hours crossing midnight.
## Manual Windows matrix
- Windows 11 current installed build and at least one other supported build if available; record exact builds. Test 100/125/150/200% DPI, mixed monitors, light/dark/high contrast.
- Center and left taskbar alignment, many apps, search/task view, tray expansion, autohide, fullscreen, Explorer restart, sleep/resume, display disconnect. Detect occupied bounds, verify the overlay hides on collision, and verify pointer input still reaches the taskbar during reflow.
- Repeatedly hover over a pinned app that is closed, wait for the app name tooltip, then move away. Verify that Dual Bar stays visible without flickering during opening and dismissal, provided the tooltip does not cover the widget.
- Popup clicks, Escape, keyboard, screen reader, settings, refresh, 0/100/unknown/stale. Compare screenshots against UI_SPEC. Verify tray tooltip and icon visibility guidance.
- Open the context menu from Dual Bar and from the tray. Verify outside left/right click, repeated right click on Dual Bar, Escape, loss of activation and selection. Check arrow navigation into both submenus, selection with left click only, centered icons and labels, Widget checkmarks and position persistence, the displayed build version, and the About repository and close buttons.
- CLI absent, unauthenticated, desktop closed/open, network loss, provider crash, account change. Compare live limits with Codex UI.
- Exit/relaunch 50 times; repeated popup open/close and theme switches; track GDI/USER handle counts and child processes. No monotonic leak.
## Performance
Release build; idle 5 min after warmup; record working set/private bytes, CPU normalized to machine capacity, provider process tree separately, EXE size and UI startup latency (10 runs). Report hardware, OS, CLI version. Targets in SPEC are goals; deviations documented, not hidden.
## Release gate
fmt/clippy/test/build pass on Windows; manual matrix results with evidence; no known critical defects, no secrets, no unsafe overlay. Portable ZIP contains EXE, README, licenses and checksum. Signing status explicitly documented (unsigned may trigger SmartScreen).
