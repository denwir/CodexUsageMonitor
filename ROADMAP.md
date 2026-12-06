# Milestones and gates
| Stage | Deliverable | Gate |
|---|---|---|
| M0 | Protocol and shell feasibility spikes | Live read verified or blocker documented; overlay safety assessed; no private API |
| M1 | Cargo skeleton, domain, config, mock | Unit tests, deterministic state transitions |
| M2 | Provider and lifecycle | Live integration, failure/reconnect tests, redacted fixtures |
| M3 | Tray and Premium popup | DPI/theme/keyboard tests, no resource leaks |
| M4 | Dual Bar overlay | Click-through, collision fallback, Explorer restart, autohide/fullscreen, safe tray fallback |
| M5 | Settings and notifications | Persistence, threshold deduplication, opt-in autostart |
| M6 | Release and performance | Test matrix, measured process tree, portable package, known issues |
| M7.0 | Smart Monitor design | Baseline, protocol evidence, approved design |
| M7.1 | Local history | SQLite isolation, migration, persistence and recovery |
| M7.2 | Forecast and Usage Pace | Deterministic calculations, freshness and gap checks |
| M7.3 | Smart Monitor popup | Expanded and compact layouts, mini-charts, native Windows probes |
| M7.4 | Smart notifications | Deduplication, cooldown, quiet hours and persisted suppression |
| M7.5 | v0.3.0 release candidate | Performance comparison, Windows matrix, Rust Security Audit, draft PR |

At each gate update docs/STATUS.md, run checks, report evidence and request approval before risky changes. M4 is optional if Windows cannot support safe overlay. Do not sacrifice reliable tray mode. No calendar estimates until M0.
