# Review: Alerts & Notifications (Telegram / Webhook)

Branch: `feat/alerts` (worktree `/work/workspace/apps/open-gateway-alerts`)

## What Changed

### 1. Configuration (`[alerts]`, hot-reloadable)
- Added `src/config/alerts.rs` with `AlertsConfig`, `AlertChannelConfig`, `AlertChannelKind` (`telegram` | `webhook`), `AlertRuleConfig`, and `AlertRuleKind` (`combo_slo_breach`, `provider_keys_exhausted`, `oauth_refresh_failed`, `quota_threshold`, `gateway_error_rate`).
- Preserves raw `$ENV` strings during config load/save; resolves secrets at delivery time via `crate::llm::resolve_env_value`.
- `telegram` channels support `bot_token`, `chat_id`, and optional `telegram_api_base` (defaults to `https://api.telegram.org`, overridable for local mock server testing).
- Added validation in `GatewayConfig::validate()` for duplicate/empty channel IDs, required channel fields (`bot_token` & `chat_id` for `telegram`; `url` for `webhook`), rule channel references, and numeric bounds (`check_interval_secs > 0`, `0 < threshold_pct <= 100`, `0 < error_rate <= 1`).
- Exposed `"alerts"` in `src/config/preview.rs`.

### 2. SQLite Storage
- Added `src/storage/alerts.rs` and wired schema initialization in `src/storage/mod.rs`:
  - `alert_events (id, at, kind, subject, status, message, channels, delivery_result)` with descending `at` index.
  - `insert_alert_event` & `list_alert_events` for event history persistence.
  - `gateway_error_rate_stats(window_secs)` querying `llm_usage_logs` directly.

### 3. Alert Engine, Dedupe & Delivery
- `src/alerts/mod.rs`:
  - `AlertManager` with non-blocking bounded `mpsc::channel(256)` event ingestion (`emit()`), periodic evaluation loop, and hot-reload updates via `update_runtime()`.
  - `AlertDedupeTracker` enforcing per-`(kind, subject)` state: `firing` suppresses repeats within `cooldown_secs`; `resolved` emits only when transitioning out of an active `firing` state.
  - `firing_state()` returning active firing alerts plus last transitions; `send_test()` exercising live channel delivery and persisting test records.
- `src/alerts/evaluator.rs`:
  - Reads existing state without parallel bookkeeping:
    - `combo_slo_breach` via `storage::combo_slo` (`compute_combo_slo` status `breach` -> firing, `ok` -> resolved).
    - `provider_keys_exhausted` via `LlmRouter::key_balancer().health_snapshot(...)` (all enabled inline/pool keys of a provider in cooldown -> firing, recovered when any key leaves cooldown).
    - `quota_threshold` via upstream quota counters vs limits (`used / limit * 100 >= threshold_pct`).
    - `gateway_error_rate` via `storage.gateway_error_rate_stats(window_secs)` when `total_requests >= min_requests` and `err / total >= error_rate`.
- `src/alerts/delivery.rs`:
  - Telegram `sendMessage` with HTML `parse_mode`, HTML escaping (`&`, `<`, `>`, `"`), status emoji + title + subject + details + clickable UI link built from `oauth.public_base_url` + `{ui.base_path()}/observe/alerts`.
  - Generic webhook JSON POST (`{kind, status, subject, message, details, at}`).
  - 10s HTTP request timeout, 1 retry on transport/5xx failure, and `redact_secrets()` scrubbing resolved tokens / URLs / `/bot<token>` paths before returning errors or writing `alert_events`.

### 4. Push Hook, Server Wiring & Admin API
- `src/oauth/mod.rs`: added optional `AlertManager` reference (`set_alerts`) and non-blocking `emit_refresh_alert()` calls in `refresh_connection_inner` and `handle_invalid_grant` (`oauth_refresh_failed` firing on refresh failure / `invalid_grant`, resolved on refresh success).
- `src/lib.rs` & `src/server.rs`: added `alerts: Arc<alerts::AlertManager>` on `AppState`, wired runtime updates on hot reload (`build_router_for_config`), connected `OAuthManager`, and started background evaluation/consumer tasks.
- `src/ui/mod.rs`: registered `{ui_base}/api/alerts/events?limit=`, `{ui_base}/api/alerts/state`, and `{ui_base}/api/alerts/test` (all behind master access token auth).

### 5. Web UI
- Added `/observe/alerts` route (alias `/alerts`) and `Alerts` item under `OBSERVE` in sidebar (`web/src/lib/router.ts`, `web/src/components/Layout.tsx`, `web/src/App.tsx`).
- Added TypeScript config/response types (`web/src/types.ts`) and API helpers (`web/src/lib/api.ts`: `getAlertEvents`, `getAlertState`, `testAlertChannel`).
- Created `web/src/pages/AlertsPage.tsx` with:
  - Currently Firing banner/panel + refresh button.
  - Global `[alerts]` settings (`enabled`, `check_interval_secs`, `cooldown_secs`) integrated into the existing draft config save/apply flow.
  - Channels editor (`telegram` / `webhook`, `$ENV` token/chat guidance, inline `"Send test"` button against saved config).
  - Rules editor (`combo_slo_breach`, `provider_keys_exhausted`, `oauth_refresh_failed`, `quota_threshold`, `gateway_error_rate` + per-rule parameters and channel bindings).
  - Persistent Event History table showing timestamp, rule kind, status, subject, message, and redacted delivery summary.

## Files Added / Modified

**Added:**
- `src/alerts/mod.rs`
- `src/alerts/delivery.rs`
- `src/alerts/evaluator.rs`
- `src/config/alerts.rs`
- `src/storage/alerts.rs`
- `tests/alerts_integration.rs`
- `web/src/pages/AlertsPage.tsx`
- `docs/notes/review-alerts.md`

**Modified:**
- `src/config/mod.rs`
- `src/config/preview.rs`
- `src/lib.rs`
- `src/oauth/mod.rs`
- `src/server.rs`
- `src/storage/mod.rs`
- `src/ui/mod.rs`
- `tests/ai_gateway_features_integration.rs`, `tests/cloudflare_clef_integration.rs`, `tests/combo_slo_integration.rs`, `tests/decision_rerank_integration.rs`, `tests/gateway_groups_integration.rs`, `tests/gemini_tools_integration.rs`, `tests/live_gateway_integration.rs`, `tests/llm_router_integration.rs`, `tests/phase_d_cache_and_logs.rs`, `tests/phase_e_auto_combo.rs`, `tests/phase_f_decision_unified.rs`, `tests/phase_g_capture.rs`, `tests/phase_i_oauth_core.rs`, `tests/phase_j_oauth_mcp.rs` (added `alerts` field to `AppState` test harnesses)
- `web/src/App.tsx`
- `web/src/components/Layout.tsx`
- `web/src/lib/api.ts`
- `web/src/lib/router.ts`
- `web/src/types.ts`
- `web/tests/router.test.ts`

## How to Test

From `/work/workspace/apps/open-gateway-alerts`:

```bash
# Rust formatting & strict clippy (including alerts integration tests)
cargo fmt --all -- --check
cargo clippy -- -D warnings
cargo clippy --test alerts_integration -- -D warnings

# Targeted alerts unit & integration tests (uses mock local HTTP server, never real Telegram API)
cargo test --lib alerts
cargo test --test alerts_integration

# Full Rust suite
cargo test

# Web tests, TypeScript check, and production Vite bundle
cd web
bun test
bun ./node_modules/typescript/bin/tsc --noEmit
bun ./node_modules/vite/bin/vite.js build
```

For manual local verification against a mock endpoint without hitting real Telegram: configure a `webhook` channel pointing to a local HTTP listener or set `telegram_api_base` on a `telegram` channel to a mock server implementing `/bot<token>/sendMessage`, then click **Send test** on the Alerts page or call `POST /_gateway/api/alerts/test`.

## Verification Results

- `cargo fmt --all -- --check`: passed (exit 0).
- `cargo clippy -- -D warnings`: passed (exit 0).
- `cargo clippy --test alerts_integration -- -D warnings`: passed (exit 0).
- `cargo test`: passed (exit 0) — 137 lib unit tests passed + 72 integration tests passed across all 18 integration test suites (including `tests/alerts_integration.rs`: 1 passed, covering admin test delivery + HTML escaping + UI link, `combo_slo_breach` + `gateway_error_rate` firing/cooldown/resolved, real `/chat/completions` `quota_threshold` firing, 429 `provider_keys_exhausted` firing/resolved, `oauth_refresh_failed` push fail/resolved, and bot token redaction on Telegram delivery error).
- `web`: `bun test` passed 59/59 across 7 test files (228 expects, 0 failed); `tsc --noEmit` passed (exit 0); `vite.js build` passed (exit 0, 1660 modules built cleanly).

## Known Limits

- Active firing and cooldown dedupe state (`AlertDedupeTracker`) is held in memory: a gateway restart clears active cooldown timers so a still-breaching condition may fire once on the next check tick after restart. Event history in SQLite `alert_events` persists across restarts.
- Pull-based rules (`combo_slo_breach`, `provider_keys_exhausted`, `quota_threshold`, `gateway_error_rate`) run on the configured `check_interval_secs` cadence (default 60s), whereas `oauth_refresh_failed` is pushed immediately when OAuth refresh runs.
- `Send test` tests the saved/active server config channel ID; after adding or editing a channel in the Web UI, save & apply config before clicking `Send test`.
- `web/node_modules` was installed offline (`bun install --offline --frozen-lockfile`) in the fresh worktree (gitignored) and `web/dist` was built locally.

## PM Review Fixes

All 4 items raised in PM review were fixed and re-verified:

1. **HTML double-quote escaping (`src/alerts/delivery.rs`):** `escape_html` now escapes `"` to `&quot;` so attribute contexts such as `<a href="...">` cannot break out on URLs containing quotes. Covered by `redacts_bot_tokens_and_urls_and_escapes_html`.
2. **Multi-URL `/bot` redaction (`src/alerts/delivery.rs`):** `redact_secrets` now uses a forward `search_from` cursor instead of restarting at index 0 and breaking on the first `***REDACTED***`, scrubbing every `/bot<token>` URL segment in a message. Covered by new unit test `redacts_multiple_bot_urls_in_same_error_string`.
3. **Per-rule `quota_threshold` isolation (`src/alerts/mod.rs`, `src/alerts/evaluator.rs`):** Removed the global `min_thresh` collapse across `QuotaThreshold` rules. Each enabled rule now evaluates with its own `threshold_pct`, tracks an isolated rule-scoped dedupe key (`alert_key_scope = "rule{idx}"`), and delivers exclusively to its configured `target_channels`. Covered in `tests/alerts_integration.rs` with 80% (`hook`) vs 95% (`hook_crit`) rules at 90% quota usage.
4. **No cooldown suppression on total delivery failure (`src/alerts/mod.rs`):** `TrackedAlert` now leaves `last_notified_instant` / `last_notified_at` empty on `evaluate()` and sets them via `record_notified()` only when `results.iter().any(|r| r.ok)`. `Resolved` only fires if `Firing` was actually delivered at least once. Covered by unit test `failed_delivery_does_not_engage_cooldown` and integration retry assertion in `tests/alerts_integration.rs`.

**Updated Verification (`CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`):**
- `cargo fmt --all -- --check`: passed (exit 0).
- `cargo clippy -- -D warnings`: passed (exit 0).
- `cargo clippy --test alerts_integration -- -D warnings`: passed (exit 0).
- `cargo test`: passed (exit 0) — 139 unit tests + 72 integration tests across 18 suites (0 failed).
