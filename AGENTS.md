# Instructions for Codex
- Read README, SPEC, ARCHITECTURE, UI_SPEC, PROTOCOL, ROADMAP and TEST_PLAN before editing. Use design/tokens.json as visual source of truth.
- Work in milestones, start M0. Report evidence, assumptions, changed files, commands, results, blockers and next steps. Maintain docs/STATUS.md and docs/DECISIONS.md.
- Use stable Rust 2024, MSVC x64. Pin resolved dependencies with Cargo.lock. Verify API against installed CLI and crate docs; never invent methods or claim unrun tests passed.
- Keep domain independent of Win32 and protocol. UI thread owns HWND, GDI and Direct2D resources; worker sends immutable snapshots via queue + PostMessage. Never block window procedure on I/O.
- Isolate unsafe in platform modules; document SAFETY invariants; RAII for handles, COM, HICON, GDI selections. Never unwind across FFI. No global mutable unsynchronized state.
- No token extraction, private HTTP endpoints, credential logging, telemetry, injection into Explorer, undocumented memory access, elevation or modification of system taskbar settings. No copying GPL reference code without explicit license decision.
- Do not overwrite unrelated files, commit secrets, push, publish, install global dependencies or change registry without approval. Autostart is opt-in.
- Run cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace; cargo build --release. Report platform-dependent tests separately.
- Run local tests and GUI verification builds with the default Cargo profile (`cargo test`, `cargo build`, `cargo run`) so they share `target/debug`. Do not override `--target-dir`, `CARGO_TARGET_DIR`, or `CARGO_BUILD_TARGET_DIR` for local verification. Use `target/release` for release builds.
- Use mock provider and deterministic clock for tests. Keep tray fallback available. No continuous render loop. Implement only current milestone; stop at failed gates.
- Optional parallel agents: protocol research, Win32 feasibility, UI review, tests. Assign disjoint files; lead integrates and reviews. Do not assume subagent feature exists; sequential fallback.

## CI/CD rules
- Before opening a PR, run cargo fmt --all -- --check, cargo clippy --locked --all-targets --all-features -- -D warnings, cargo test --locked --all-features and cargo build --locked --release on Windows x64 MSVC where available.
- Require green Windows Quality Gate and Rust Security Audit before merge. Report actual check status and never suppress failures or weaken gates to obtain a green build.
- CI uses mock data and fixtures only; never use real Codex credentials, tokens or live account requests. GUI/taskbar and authenticated CLI tests remain manual on Windows 11.
- Do not merge PRs, publish releases or create release tags without explicit approval. Match release tags to Cargo.toml version and keep Cargo.lock synchronized.
- Review dependency and workflow updates; prefer immutable full commit SHA pins for third-party actions. Report any checks not executed.

- Keep Cargo.toml and Cargo.lock versions synchronized; validate release tags with scripts/check-release-version.py before creating tags. Never move a published tag or replace published assets silently.
- Pin workflow actions to verified full commit SHAs and retain version comments. Keep the Rust toolchain pinned; review upgrades through PRs.
- Treat all security warnings as review items. Never expose real account data in logs, screenshots, artifacts or issues.
