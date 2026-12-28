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
- Dashboard mode migration and DPI-dependent fallback, Smart Insights precedence, independently available budget fields, and Direct2D output for each mode in the light and dark palettes.
- Monitor mode migration, field-level inheritance, missing and conflicting display identities, and secondary taskbar bounds at negative screen coordinates.
- Autostart: current/absent/outdated/foreign shortcut, portable launch arguments, exact rollback, disabled and unknown Windows approval and elevation fixture decoding. No real Startup folder or registry writes in app tests.

- Shell gating: verified Start/Search protected image paths vs lookalikes, regular fullscreen/notification modes, NULL/unknown focus, immutable bounded visual lease, different DPI/Explorer identity and topmost-to-non-topmost insertion.

## Manual Windows matrix

- Cold-start Auto beside a taskbar child that repeatedly calls SetWindowPos with identical bounds (for example BatteryHub). Verify that the first scan is eventually accepted and the widget is drawn; then move/resize or hide/show the child and confirm collision fallback and recovery. Identical LOCATIONCHANGE must not cancel every scan; CREATE/SHOW/HIDE, unavailable bounds and actual motion must still invalidate the layout.

- Issue #41: on Windows 11 with mock provider, open/close Start via mouse and Win key, then Search, ten cycles; repeat over borderless/exclusive fullscreen and two mixed-DPI displays. Verify that the widget follows its own panel and never comes over Start, a flyout or fullscreen; when geometry is unavailable the tray remains usable. Check popup/secondary click and recovery after close, taskbar reflow/autohide, Explorer restart. For diagnosis launch a separate QA process with `CODEX_USAGE_MONITOR_TRACE_TASKBAR=1` and capture its debugger output (only finite gate/hide/reuse codes; no titles, paths, IDs or usage data).

- With an isolated Windows profile and mock provider, enable startup, sign out/in, verify one resident process with the selected profile and no persistent console. Delete/move the owned shortcut/EXE, verify status and explicit sync, disable Startup Apps in Windows and verify sync preserves OFF. Check portable history directory, turn off autostart and sign out/in to verify absence. Foreign shortcut and existing real profiles must remain untouched.

- Use a disposable profile: decline recovery of an invalid TOML, confirm history stays off and the original is unchanged; explicitly reset and confirm the backup and normal defaults.
- On an idle verified Auto widget, measure GUI and taskbar worker CPU separately. In a separate opt-in diagnostic session count `scan-uia-tree` and `widget-paint`; an unchanged frame must not be redrawn continuously. Recheck a crowded panel after pinning/unpinning, and confirm a right click fails closed on expired geometry, even if a visible frame is retained. Verify that a pending slow scan or foreground change is not postponed by stable-layout backoff. A failed UIA context initialization retries on the next request, a failed read invalidates that context, and hidden/unrendered widgets do not permit stable-layout backoff. Hide a rendered child, reconfirm identical fresh normal layout, and verify the frame is rebuilt at the same size without a configuration change; shell/transition leases must not repaint it.
- With Explorer focused, trigger a layout change and delay a new geometry scan. Right-click must return to Explorer once the verified hit area's deadline expires, even if the image is still shown. Verify recovery after a fresh scan.
- Switch Auto → Tray → Auto. In closed Tray, verify no widget timer or taskbar scan thread; open Settings and check monitor names and DPI, close and confirm discovery stops. Exercise Explorer restart, tray menu and both Dashboard entry points. Measure CPU/WS separately from this functional check.

- Windows 11 current installed build and at least one other supported build if available; record exact builds. Test 100/125/150/200% DPI, mixed monitors, light/dark/high contrast.
- Center and left taskbar alignment, many apps, search/task view, tray expansion, autohide, fullscreen, Explorer restart, sleep/resume, display disconnect. Detect occupied bounds, verify the overlay hides on collision, and verify pointer input still reaches the taskbar during reflow.
- On two physical monitors at different DPI, exercise Primary, Selected, All and Custom, then switch the primary display, disconnect the selected monitor and reconnect it. Verify safe fallback on a secondary monitor without a verified taskbar. Open one Dashboard from each widget and the tray. Check the rectangle, DPI, theme and monitor-scoped context menu actions.
- Repeatedly hover over a pinned app that is closed, wait for the app name tooltip, then move away. Verify that Dual Bar stays visible without flickering during opening and dismissal, provided the tooltip does not cover the widget.
- With a moving native child of the taskbar, sample overlay visibility through several motion cycles. Motion outside the verified overlay footprint must preserve visibility. Keep the collision, fullscreen and tray-fallback checks for uncertain placement.
- Compare percentages in Dual Bar, Dual Ring, and Minimal with the installed BatteryHub on the same taskbar at its reported DPI. Use the same percentage and capture the native pixels. Check compact values including 100% and <1% for clipping and overlap.
- Click the sidebar in light and dark themes and check the button background on release. Verify keyboard focus, fixed-size framing, and all controls and dashboard previews without page scrollbars. Check that the fixed layout fits a smaller monitor work area. Reopen profiles saved on the old Widget and Smart Monitor pages and verify the respective merged controls.
- In General, toggle usage history off and on by keyboard. Check the dependency hint and disabled controls in both languages and themes. Confirm that Cancel leaves history unchanged and clearing remains available with collection off.
- Popup clicks, Escape, keyboard, screen reader, settings, refresh, 0/100/unknown/stale. Compare screenshots against UI_SPEC. Verify tray tooltip and icon visibility guidance.
- Open the context menu from Dual Bar and from the tray. Verify outside left/right click, repeated right click on Dual Bar, Escape, loss of activation and selection. Check arrow navigation into both submenus, selection with left click only, centered icons and labels, Widget checkmarks and position persistence, the displayed build version, and the About repository and close buttons.
- CLI absent, unauthenticated, desktop closed/open, network loss, provider crash, account change. Compare live limits with Codex UI.
- Exit/relaunch 50 times; repeated popup open/close and theme switches; track GDI/USER handle counts and child processes. No monotonic leak.
## Performance
Release build; idle 5 min after warmup; record working set/private bytes, CPU normalized to machine capacity, provider process tree separately, EXE size and UI startup latency (10 runs). Report hardware, OS, CLI version. Targets in SPEC are goals; deviations documented, not hidden.

For M8.6, use separate portable fixture profiles with the same taskbar position, appearance, history settings, display and provider executable. Record widget and Dashboard visibility in each sample. Measure cached Dashboard and preview to the first changed pixels, and widget switching to the first visible geometry for the requested style. Record handle counts and private bytes after repeated UI cycles with the windows closed. Report restart and fixture shutdown checks separately from graphics handle counts.
## Release gate
fmt/clippy/test/build pass on Windows; manual matrix results with evidence; no known critical defects, no secrets, no unsafe overlay. Portable ZIP contains EXE, README, licenses and checksum. Signing status explicitly documented (unsigned may trigger SmartScreen).

Validate the version argument against Cargo.toml and Cargo.lock. Confirm that the Windows EXE is x64 and its file and product versions match. Verify the archive and EXE checksums, then run the extracted executable with `config.example.toml` for the mock smoke check. Record the status of hosted Windows Quality Gate and Rust Security Audit separately from local checks.
