# QA Report — Open Gateway Bundle (`feat/night-shift-bundle`)

- **Date (UTC):** 2026-12-06 (`13:01 UTC` end-to-end verification run)
- **Branch / Worktree:** `feat/night-shift-bundle` in `/work/workspace/apps/open-gateway-bundle`
- **Ports Used:** `127.0.0.1:18700` (gateway), `127.0.0.1:18711` (stdlib mock upstream) — port `18089` and `/work/workspace/prod` untouched
- **Constraints Respected:** Zero edits to `src/` or `web/src/`; `target/` symlink preserved; demo processes cleanly stopped after run

## Summary

| Area | Status | Notes |
| --- | --- | --- |
| Build & Startup | PASS | `bun ./node_modules/vite/bin/vite.js build` (`web/dist`), `CARGO_PROFILE_DEV_DEBUG=0 cargo build` (`target/debug/open-gateway`), `validate` + `start` on `127.0.0.1:18700` |
| 1. Response Cache | PASS | Exact `miss` -> `hit`, `semantic-hit` (`0.967180`), `bypass`, `refresh`, SSE `stream: true` miss & hit, `/_gateway/api/cache/stats`, and `DELETE /_gateway/api/cache/entries/:key` |
| 2. Alerts & Notifications | PASS | Telegram + webhook manual tests, `provider_keys_exhausted` firing + `resolved` recovery after `/_gateway/api/gateways/llm/cooldown/reset`, `gateway_error_rate` firing, zero bot-token leaks |
| 3. Gateway Doctor | PASS (with finding) | Detected 401 masked key (`sk-d…0001`), 404 model suggestions, 429 warning, 503 failover recovery (`fallbacks=1`). False-positive `live:gemini` errors lower score to `0` (see Findings #1) |
| 4. Prompt Arena | PASS | `POST /_gateway/api/arena/runs` (`202`) -> `completed` (2 judged items + verdict); SLO samples and Forecast MTD/request counts completely isolated |
| 5. Cost Forecast | PASS | Multi-day history + live spend + cache savings (`saved_cost_mtd_usd: 0.025`), `today_remaining_fraction: 0.4571`, all 4 breakdowns, global `ok` + combo `smart` `warn` budget states |
| 6. Web UI & APIs | PASS | All 6 SPA pages, 2 compiled assets (`index-C2WZbzGR.js`, `index-CZJWKbag.css`), and 9 API endpoints returned HTTP `200` |

## Test Environment & Repro Harness

All QA files live under `qa/`:
- `qa/mock_upstream.py` — Python stdlib HTTP server (`127.0.0.1:18711`) implementing `/health`, `/v1/models`, `/v1/chat/completions` (non-streaming + SSE streaming + `mock-401`, `mock-404`, `mock-429`, `mock-flaky`, `mock-judge`), `/v1/embeddings` (deterministic 16-d topic vectors), Fake Telegram (`/bot<token>/sendMessage`), and `/webhook` logging redacted payloads to `qa/received.log`
- `qa/demo-config.toml` — Gateway config on `127.0.0.1:18700` with `[gateways.emb]`, `[gateways.llm]`, `[alerts]`, `[budget]`, and `master_access_token = ["Bearer demo-token", "demo-token"]`
- `qa/run-demo.sh` / `qa/stop-demo.sh` — Start/seed/stop helpers
- `qa/verify_bundle.py` — Automated HTTP end-to-end suite producing `qa/qa-results.json`

Verification command executed:

```bash
cd /work/workspace/apps/open-gateway-bundle
./qa/run-demo.sh && QA_DEMO_TG_BOT_TOKEN=999888:DEMO-SECRET-BOT-TOKEN-XYZ python3 qa/verify_bundle.py
STATUS=$?
./qa/stop-demo.sh
exit $STATUS
```

## Detailed Results

### 1. Response Cache

- **Exact & Semantic Hits (`/llm/v1/chat/completions`, combo `cached-chat`):**
  - Fresh prompt -> HTTP `200`, `x-og-cache: miss`
  - Repeated identical prompt -> HTTP `200`, `x-og-cache: hit`
  - Semantic paraphrase (`"Explain how caching improves latency for a rust gateway!"` vs `"Why does caching help latency in rust gateway architecture?"`) -> HTTP `200`, `x-og-cache: semantic-hit`, `x-og-cache-similarity: 0.967180`
- **Cache Control Headers:**
  - `x-og-cache: bypass` -> HTTP `200`, served upstream (`x-og-cache` response header omitted)
  - `x-og-cache: refresh` -> HTTP `200`, re-evaluated upstream (`x-og-cache: miss`)
- **Streaming Cache (`"stream": true`):**
  - First streamed request -> HTTP `200`, `x-og-cache: miss`, SSE payload contained `[DONE]`
  - Repeated streamed request -> HTTP `200`, `x-og-cache: hit`, SSE payload contained `[DONE]`
- **Stats & Entry Management:**
  - `GET /_gateway/api/cache/stats` -> HTTP `200`, `entries: 4`, `hits: 5`, `misses: 5`, `hit_rate: 0.5`, `tokens_saved: 1368`, `saved_cost_usd: 0.02504`
  - `GET /_gateway/api/cache/entries?gateway=llm&combo=cached-chat&limit=10` -> HTTP `200`, 4 entries
  - `DELETE /_gateway/api/cache/entries/ebd074e0853841dea16daf647a45ea49dbfdb27c26a8b0a8cd0c9f477b623b3a` -> HTTP `200`

### 2. Alerts & Notifications

- **Channel Test Delivery (`POST /_gateway/api/alerts/test`):**
  - `{"channel": "tg"}` -> HTTP `200`, `{"ok": true, "results": [{"channel_id": "tg", "kind": "telegram", "ok": true, "status_code": 200}]}`
  - `{"channel": "hook"}` -> HTTP `200`, `{"ok": true, "results": [{"channel_id": "hook", "kind": "webhook", "ok": true, "status_code": 200}]}`
- **Firing & Recovery Transitions:**
  - Sent 5 requests to `rate-limited` (`mock_rate_limited/mock-429`, HTTP `429`) -> within ~3s (`check_interval_secs = 2`), two alerts fired:
    - `provider_keys_exhausted` (`subject: "llm:mock_rate_limited"`, `All 1/1 enabled keys for provider 'mock_rate_limited' are in cooldown (max remaining 58s)`) delivered to `["tg", "hook"]` (`ok: true`)
    - `gateway_error_rate` (`subject: "llm"`, `6/13 requests over last 300s >= 40.0%`, `46.2%`) delivered to `["hook"]` (`ok: true`)
  - Called `POST /_gateway/api/gateways/llm/cooldown/reset` -> evaluator emitted `provider_keys_exhausted` with `"status": "resolved"` (`Provider 'mock_rate_limited' has healthy key(s) available (1 total, 0 cooling)`) to `["tg", "hook"]`, and `GET /_gateway/api/alerts/state` removed `provider_keys_exhausted:llm:mock_rate_limited` from `firing`.
- **Secret Redaction Check:**
  - Inspected all 5 alert events in `GET /_gateway/api/alerts/events?limit=30`, `qa/gateway.log` (23 lines), and `qa/received.log` (7 lines): zero occurrences of `999888:DEMO-SECRET-BOT-TOKEN-XYZ` (`path` logged as `/bot***REDACTED***/sendMessage`).

### 3. Gateway Doctor

- `POST /_gateway/api/doctor/run` (`{"live": true}`) -> HTTP `200`; `GET /_gateway/api/doctor/last` -> HTTP `200` matching `started_at`.
- `score: 0`, `summary: {"ok": 11, "warn": 7, "error": 4}`:
  - `error` — `probe_key_fail:llm:mock_main:0`: detected revoked key (`HTTP 401`), masked as `sk-d…0001`. Neither `sk-demo-401-revoked-key-0001` nor `sk-demo-good-key-0002` appeared anywhere in the Doctor response.
  - `error` — `combo_fail:llm:broken`: `HTTP 404` on `mock-404`, fix message listed available models `mock-chat, mock-embed-v1, mock-judge, mock-smart`.
  - `error` (x2, unintended default) — `env_unset:live:gemini:$GEMINI_API_KEY` and `probe_key_fail:live:gemini:0` (see Findings #1).
  - `warn` — `combo_target_fail:llm:rate-limited:mock_rate_limited:mock-429` (`HTTP 429`).
  - `warn` + `ok` failover — `combo_failover_target:llm:smart:mock_clean:mock-flaky` (`HTTP 503`) followed by `combo_ok:llm:smart` (`Combo 'smart' succeeded via failover to mock_clean/mock-smart (93ms)`, `fallbacks=1`).
  - `ok` — `combo_ok:llm:cached-chat`, `combo_ok:llm:judge`, `probe_key_ok:emb:mock_emb:0`, `probe_key_ok:llm:mock_clean:0`, `probe_key_ok:llm:mock_main:1`, `probe_key_ok:llm:mock_rate_limited:0`, plus static checks (`oauth`, `pricing`, `providers`, `routing`).

### 4. Prompt Arena & Isolation

- `POST /_gateway/api/arena/runs` comparing `baseline: llm/cached-chat` vs `candidate: llm/smart` judged by `llm/judge` over 2 prompts -> HTTP `202`, `run_id: "9206031f75cd40e98ee5e42a4b2252b5"`.
- `GET /_gateway/api/arena/runs/9206031f75cd40e98ee5e42a4b2252b5` -> `status: "completed"`, `items_count: 2` (both judged cleanly with non-null answers, latencies, costs, and reasons):
  - `wins: 1`, `ties: 0`, `losses: 1`, `judge_cost_usd: 0.00802`, `savings_pct: -20.0`, `verdict: "Candidate wins 50%, ties 0%, and loses 50% at 20% higher cost. Review the quality and cost trade-off before switching."`
- **Isolation Verified:**
  - `GET /_gateway/api/llm/slo?hours=24` samples before == after (`cached-chat: 7`, `smart: 2`, `broken: 2`, `judge: 1`, `rate-limited: 6`, `mock-embed: 7`, `gemini-live: 0`).
  - `GET /_gateway/api/forecast` totals before == after (`mtd_usd: 0.5363`, `requests_mtd: 35`).

### 5. Cost Forecast

- `GET /_gateway/api/forecast` -> HTTP `200`, `month: "2026-12"`, `timezone: "UTC"`:
  - `totals`: `mtd_usd: 0.5363`, `projected_usd: 2.7358`, `band_low_usd: 2.4817`, `band_high_usd: 2.9898`, `blended_daily_rate_usd: 0.0864`, `mtd_daily_avg_usd: 0.098`, `last_7d_daily_avg_usd: 0.0814`, `prev_month_last_7d_daily_avg_usd: 0.0114`, `stddev_14d_usd: 0.0504`, `saved_cost_mtd_usd: 0.025`, `requests_mtd: 35`, `elapsed_days: 5`, `remaining_days: 25`, `today_remaining_fraction: 0.4571`, `days_in_month: 31`, `low_confidence: false`, `used_prev_month_fallback: false`.
  - `breakdowns`: `gateways` (`llm`, `emb`), `combos` (`smart`, `cached-chat`, `judge`, `broken`, `mock-embed`, `rate-limited`), `providers` (`mock_clean`, `cache`, `mock_emb`, `mock_main`, `mock_rate_limited`), `virtual_keys` (`vk_demo` / `demo-team`).
  - `budgets`: global (`$5.00`, `projected_pct: 54.7`, `state: "ok"`), `gateway:llm` (`$4.50`, `60.8%`, `ok`), `combo:smart` (`$2.00`, `mtd_usd: 0.3496`, `projected_usd: 1.9382`, `projected_pct: 96.9`, `state: "warn"`).

### 6. Web UI Pages, Assets & APIs

- **SPA routes (`GET`, unauthenticated shell, all HTTP `200`, `<div id="root">` + `window.__OPEN_GATEWAY_BASE__` present):**
  - `/_gateway/`
  - `/_gateway/observe/cache`
  - `/_gateway/observe/alerts`
  - `/_gateway/observe/doctor`
  - `/_gateway/playground?tab=arena`
  - `/_gateway/observe/forecast`
- **Built Assets (all HTTP `200`):**
  - `/_gateway/assets/index-C2WZbzGR.js` (`1,168,185` bytes)
  - `/_gateway/assets/index-CZJWKbag.css` (`91,842` bytes)
- **Feature API Endpoints (all HTTP `200` with `Bearer demo-token`):**
  - `/_gateway/api/status`, `/_gateway/api/cache/stats`, `/_gateway/api/cache/entries?limit=5`, `/_gateway/api/alerts/events?limit=5`, `/_gateway/api/alerts/state`, `/_gateway/api/doctor/last`, `/_gateway/api/arena/runs`, `/_gateway/api/forecast`, `/_gateway/api/llm/slo?hours=24`.

## Bugs & Findings Observed (No `src/` Edits Made)

1. **Doctor flags auto-created `[gateways.live]` (`$GEMINI_API_KEY`) as two `error`s even when Live gateway was not configured**
   - **Repro:** Start gateway with `qa/demo-config.toml` (which defines only `[gateways.emb]` and `[gateways.llm]`, no `[gateways.live]`) and `GEMINI_API_KEY` unset, then call `POST /_gateway/api/doctor/run` with `{"live": true}`.
   - **Expected:** Either default auto-created `[gateways.live]` starts disabled until configured or unconfigured default live provider does not penalize health score with `error`s.
   - **Actual:** Server startup logs `Gateway group 'live' (live) at /live/v1/*`, and Doctor emits two `error` findings (`env_unset:live:gemini:$GEMINI_API_KEY` and `probe_key_fail:live:gemini:0`), driving `score` to `0`.
   - **Suspected files:** `src/config/gateways.rs` (auto-default `[gateways.live]` creation), `src/doctor/` (env & probe checks on auto-created/unused live gateway).

2. **`provider_keys_exhausted` alert ignores providers configured with scalar `api_key = "..."`**
   - **Repro:** Configure a provider with single `api_key = "sk-demo-good-key-0002"` (without `[[...api_keys]]`) and send repeated requests returning HTTP `429`.
   - **Expected:** `provider_keys_exhausted` either tracks single-key cooldown state uniformly or documents that multi-key `[[api_keys]]` is required.
   - **Actual:** `KeyBalancer::health_snapshot` (`src/llm/key_balancer.rs:437-500`) only inspects `p_cfg.api_keys` (and `api_key_pool`), omitting scalar `p_cfg.api_key` cooldowns, so `evaluate_provider_keys_exhausted` (`src/alerts/evaluator.rs:286-350`) sees 0 tracked keys and never fires. Configuring `[[...api_keys]]` triggers firing/recovery as expected.
   - **Suspected files:** `src/llm/key_balancer.rs` (`health_snapshot`), `src/alerts/evaluator.rs` (`evaluate_provider_keys_exhausted`).

3. **API / Header Notes**
   - **Gateway vs legacy cooldown reset route:** `POST /_gateway/api/llm/cooldown/reset` (`src/ui/mod.rs:780`) only clears the legacy root `[llm]` router (`disabled` in gateway-group configs). Gateway-group cooldowns require `POST /_gateway/api/gateways/llm/cooldown/reset` (`src/ui/mod.rs:912`).
   - **Cache control response headers:** `x-og-cache: bypass` omits the `x-og-cache` response header, and `x-og-cache: refresh` returns `x-og-cache: miss` (`src/llm/response_cache.rs`).

## Morning Demo Guide

Start the standalone demo stack (`127.0.0.1:18700` gateway, `127.0.0.1:18711` mock upstream, seeded SQLite DB + initial traffic):

```bash
cd /work/workspace/apps/open-gateway-bundle
./qa/run-demo.sh
```

- **Web UI:** `http://127.0.0.1:18700/_gateway/`
- **Token:** `demo-token` (`Authorization: Bearer demo-token`)
- **Useful pages:** `/_gateway/observe/cache`, `/_gateway/observe/alerts`, `/_gateway/observe/doctor`, `/_gateway/playground?tab=arena`, `/_gateway/observe/forecast`

Run the automated end-to-end check anytime while demo is running (or standalone):

```bash
QA_DEMO_TG_BOT_TOKEN=999888:DEMO-SECRET-BOT-TOKEN-XYZ python3 qa/verify_bundle.py
```

Stop both demo processes cleanly:

```bash
cd /work/workspace/apps/open-gateway-bundle
./qa/stop-demo.sh
```

## Re-test (Post-Fix Verification — 2026-12-06 `13:23 UTC`)

Rebuilt binary cleanly with `CARGO_PROFILE_DEV_DEBUG=0 cargo build`, switched `mock_rate_limited` in `qa/demo-config.toml` back to scalar `api_key = "sk-demo-good-key-0002"`, updated `qa/verify_bundle.py` with explicit fix assertions, and re-ran the full end-to-end suite (`./qa/run-demo.sh && QA_DEMO_TG_BOT_TOKEN=999888:DEMO-SECRET-BOT-TOKEN-XYZ python3 qa/verify_bundle.py; ./qa/stop-demo.sh`, exit code `0`).

### Verified Fixes

| Bug Fix | Re-test Check | Observed Result | Status |
| --- | --- | --- | --- |
| 1. Doctor skips auto-created unconfigured `[gateways.live]` | `doctor_score_gt_zero` & `doctor_no_live_gemini` | `score: 11` (`ok: 12, warn: 7, error: 2`); `live:gemini` findings absent (only intentional `llm:broken` 404 & `llm:mock_main:0` 401 remain) | FIXED |
| 2. Scalar `api_key` cooldown tracked by `provider_keys_exhausted` | `scalar_key_exhausted_fired_and_resolved` | `mock_rate_limited` with scalar `api_key` fired `provider_keys_exhausted` (`status: "firing"`, 1/1 in cooldown) on HTTP 429 and transitioned to `status: "resolved"` after `POST /_gateway/api/gateways/llm/cooldown/reset` (`firing_state_after_reset` clear) | FIXED |
| 3. `x-og-cache: bypass` response header echoed | `bypass_echo_ok` | `POST /llm/v1/chat/completions` with `x-og-cache: bypass` returned HTTP `200` and response header `x-og-cache: bypass` | FIXED |

### Full Regression Check Summary (`qa/qa-results.json` -> `"failures": []`)

- **All 10 assertions passed (`failures: []`):** `bypass_echo_ok`, `scalar_key_exhausted_fired_and_resolved`, `doctor_score_gt_zero`, `doctor_no_live_gemini`, `cache_miss_hit_sem_ok`, `cache_stream_and_delete_ok`, `alerts_test_and_no_leaks`, `doctor_no_secret_leak`, `arena_completed_and_isolated`, `ui_assets_api_all_200`.
- **Response Cache:** `miss` (`200`), exact `hit` (`200`), `semantic-hit` (`0.967180`), `bypass` (`x-og-cache: bypass`), `refresh` (`miss`), streaming SSE `miss` + `hit` (`[DONE]`), `DELETE /_gateway/api/cache/entries/:key` (`200`).
- **Alerts:** 5 events recorded, `tg` & `hook` test notifications `ok: true`, zero bot-token leaks across events, `gateway.log`, and `received.log`.
- **Prompt Arena & Forecast:** Arena `status: "completed"` (`wins: 2, losses: 0, ties: 0`, SLO samples & Forecast `mtd_usd: 0.5363`, `requests_mtd: 35` completely unchanged); Forecast `projected_usd: 2.7345`, `saved_cost_mtd_usd: 0.025`, `today_remaining_fraction: 0.4422`.
- **UI & APIs:** All 6 SPA routes (`200`), assets (`index-Du9lrGEz.js` `1,168,191` bytes, `index-CZJWKbag.css` `91,842` bytes, `200`), and 9 API endpoints (`200`). Demo processes stopped (`ss -ltn` clean on `18700`/`18711`).
