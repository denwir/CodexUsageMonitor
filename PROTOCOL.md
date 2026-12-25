# Provider discovery and contract
Reference: https://github.com/openai/codex/tree/main/codex-rs/app-server
M0: record `codex --version`, `codex app-server --help`, inspect matching protocol documentation/schema. Check executable discovery via PATH or explicit user path. Candidate methods: initialize, account/read, account/rateLimits/read; candidate notification account/rateLimits/updated. Verify names, handshake, transport, response fields and availability without active session. Do not assume an existing desktop server is reachable. Verify actual 5h/7d windows and account type; use provider metadata rather than field position.
Prefer owned `codex app-server` subprocess over documented stdio if supported, with existing CLI authorization. Do not read auth files or intercept tokens. Never automatically initiate login. If CLI missing, show actionable status. Do not use private endpoints as fallback.
Implement JSON-RPC framing exactly as verified (newline JSON only if documented). Correlate IDs, distinguish responses/notifications/errors, bounded message size and timeout (proposed 15s), drain stderr without logging secrets. Handle malformed messages and EOF. Test process restart, cancellation and backoff. Compare normalized values with Codex UI manually. Store redacted synthetic fixtures only.
M0 gate: successful authenticated read, verified mapping and reset semantics, measured child memory, documented behavior when desktop is closed. If unavailable, continue only mock UI work after reporting blocker; never present mock values as live.

The owner authorized live values in the local Windows GUI on 4 December 2026 after successful authenticated reads. The Desktop-closed scenario and visual comparison with Codex remain in the release acceptance matrix. The GUI uses the validated provider state, including unknown values when no reading is available.

## Smart Monitor history

The existing `account/read` and `account/rateLimits/read` calls supply the history inputs. The provider accepts a persistent scope when the selected `workspaceRouting.chatgptAccountId` and the rate-limit response `accountId` match and the account has an identified user. It derives a local HMAC from that pair using an installation-specific key. Only the derived scope and normalized window observations reach SQLite. The scope was verified on the installed CLI 0.174.0. Older or incomplete replies can still display valid limits, with history available once the required scope fields are present.

## Subscription Monitor

The optional monitor reuses `account/read` (`refreshToken: false`) and `account/rateLimits/read`; it does not add a billing request. The investigated upstream public contract provides a plan type, not a paid-period end or automatic-renewal status. A manual date is restricted to the verified matching account and workspace (and current plan), independently of history, with local metadata only. Quota reset timestamps and token expiry are not billing dates. Unknown values stay unknown. See the [Subscription Monitor contract and acceptance checklist](docs/SUBSCRIPTION_MONITOR.md) for precise references, UTC semantics, cache handling, and privacy constraints.
