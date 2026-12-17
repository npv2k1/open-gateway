# Task: Alerts & Notifications (Telegram / webhook)

Worktree: `/work/workspace/apps/open-gateway-alerts` (branch `feat/alerts`). Work ONLY here.

## Goal
The gateway tells the owner when something goes wrong instead of the owner discovering it in logs:
a Telegram message (or generic webhook POST) when a combo breaches its SLO, all keys of a provider are in
cooldown, an OAuth connection fails to refresh, or an upstream quota/budget crosses a threshold.

## Scope
1. **Config** (hot-reloadable, top level):
   ```toml
   [alerts]
   enabled = true
   check_interval_secs = 60          # evaluator loop period
   cooldown_secs = 1800              # same alert key not re-sent within this window
   [[alerts.channels]]
   id = "tg"
   kind = "telegram"                 # telegram | webhook
   bot_token = "$TELEGRAM_BOT_TOKEN" # $ENV references, resolved with the existing resolve_opt_env helper
   chat_id = "$TELEGRAM_CHAT_ID"
   [[alerts.channels]]
   id = "hook"
   kind = "webhook"
   url = "$ALERT_WEBHOOK_URL"
   [[alerts.rules]]
   kind = "combo_slo_breach"          # combo_slo_breach | provider_keys_exhausted | oauth_refresh_failed |
                                      # quota_threshold | gateway_error_rate
   channels = ["tg"]
   # optional per-kind params, e.g. threshold_pct = 80 for quota_threshold,
   # error_rate = 0.5 + min_requests = 20 + window_secs = 300 for gateway_error_rate
   ```
   Validate (unknown channel ids, missing params). Never serialize resolved secrets back (keep `$ENV` text).
2. **Event sources** — reuse existing state, do not invent parallel bookkeeping:
   - `combo_slo_breach`: `storage/combo_slo.rs::compute_combo_slo` status `breach` (also send a "recovered" message
     when it returns to ok).
   - `provider_keys_exhausted`: `llm/key_balancer.rs` — every key of a provider in cooldown (recovered when one is
     back).
   - `oauth_refresh_failed`: hook in `oauth/mod.rs::refresh_connection_inner` failure path (event push, not poll).
   - `quota_threshold`: `storage/upstream_quota.rs` usage vs limit >= threshold_pct.
   - `gateway_error_rate`: from usage logs over a window.
   Implement as an `AlertManager` (new `src/alerts/` module) with an evaluator task + an `emit(event)` API for
   push-style sources. Dedupe by alert key (`kind:subject`), respect `cooldown_secs`, track firing/resolved state.
3. **Delivery**: Telegram `sendMessage` (HTML parse mode, escaped, concise: emoji + title + subject + key numbers +
   link to the UI page using `oauth.public_base_url` if set). Webhook: JSON `{kind, status: firing|resolved,
   subject, message, details, at}`. Timeouts 10s, 1 retry, failures logged (redacted) and stored.
4. **Storage**: SQLite table `alert_events` (id, at, kind, subject, status, message, channels, delivery result).
5. **Admin API** (existing admin router + auth): `GET /api/alerts/events?limit=`, `GET /api/alerts/state`
   (currently firing), `POST /api/alerts/test {channel}` sends a test message.
6. **UI**: new page "Alerts": channel list with "Send test" button, rules editor (edits the draft config like other
   pages do), currently-firing panel, event history table. Follow existing conventions.

## Rules
- Do NOT commit, push, deploy, touch `/work/workspace/prod`, or use port 18089. Use any free port >= 18400 for
  local runs. Never call the real Telegram API in tests — mock HTTP server (see existing integration tests).
- No secrets in code/tests/logs; bot tokens must be redacted in any log/error string (token appears in the URL!).
- Alerts must never block or slow the request path (bounded channel / spawn).
- Tests: unit tests for dedupe/cooldown/state transitions and message formatting; integration test with a mock
  Telegram + webhook server proving firing → cooldown suppression → resolved.
- Before finishing run: `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`, `cd web && bun test`,
  `bun ./node_modules/typescript/bin/tsc --noEmit`, `bun ./node_modules/vite/bin/vite.js build`.
- When done, write `docs/notes/review-alerts.md` (what changed, files, how to test, known limits) and end with
  "DONE alerts".
