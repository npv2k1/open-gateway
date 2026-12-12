# Review: Gateway Doctor (`feat/gateway-doctor`)

Branch: `feat/gateway-doctor` (worktree `/work/workspace/apps/open-gateway-doctor`)

## What Changed

### 1. Core Doctor Engine & Report Model
- Added `src/doctor/mod.rs`:
  - `DoctorService` holding the latest `DoctorReport` in memory (`last_report()` / `run(&self, state: &AppState, req: DoctorRunRequest)`).
  - `DoctorReport { started_at, duration_ms, score, summary: { ok, warn, error }, findings: Vec<DoctorFinding> }` with deterministic severity ordering (`error` -> `warn` -> `ok`) and score calculation (`100 - error*20 - warn*7`, clamped to `0..=100`).
  - Secret scrubbing (`collect_known_secrets` + `scrub_text` reusing `crate::llm::key_balancer::mask_key`) applied across every finding's `title`, `detail`, `fix`, and `subject` so raw API keys, pool keys, master tokens, or OAuth secrets never leak into reports.

### 2. Zero-Network Static Checks (`src/doctor/static_checks.rs`)
- Evaluates active `GatewayConfig` & OAuth state without touching the network:
  - Combos targeting missing or disabled providers (reusing `route_preview::config_exclusion`).
  - Enabled providers with zero enabled keys, no `oauth_pool`, and no usable `api_key_pool` (and missing pool references).
  - `$ENV` references resolving to empty (`api_key`, `api_keys`, `account_id`, `headers`, `api_key_pools`, `oauth_pools.client_id/client_secret`), reporting only the `$VAR_NAME`.
  - Missing/invalid `OPEN_GATEWAY_SECRET_KEY` while OAuth pools exist (`oauth.cipher().is_err()`), empty OAuth pools (`0` connections), and connections in `needs_reauth` or `error` state.
  - Broken cross-references for auto-routing (`decision_gateway`, `decision_combo`, `fast_combo`, `strong_combo`, `rules[*].combo`), Decision-backed rerank providers, and `vision_fallback_model`/`audio_fallback_model` bridges.
  - LLM combo targets missing pricing (`0.0 / 0.0` with no `prompt_cache_pricing` entry), single-target combos without fallback, and enabled `live`/`stt` groups with zero enabled providers.
  - Clean areas emit positive `ok` summary markers.

### 3. Bounded-Concurrency Live Probes (`src/doctor/live_probes.rs`)
- Runs when `live = true` (default), bounded concurrency `4` (`buffer_unordered(4)`), `15s` per-probe timeout, reusing existing clients:
  - **Provider keys:** `LlmRouter::test_provider_keys`, reporting masked hints (`sk-…abcd` or `$ENV`) and index/label.
  - **OAuth pools:** `OAuthManager::test_pool`.
  - **Chat combos (`GatewayKind::Llm`):** evaluates eligibility via `route_preview::preview` and sends one minimal request (`max_tokens = 1`, `stream = false`) via `handle_chat_completions_with_path`, recording latency (`latency_ms`) and served target (`x-open-gateway-provider` / `x-open-gateway-model` / `x-open-gateway-fallbacks`).
  - **Failure→Fix mapping (`map_failure_to_fix`):**
    - `401/403` -> invalid/revoked key fix pointing to Key Pools / Provider Keys.
    - `404` / model not found -> calls `LlmRouter::discover_provider_models` (with retry across `round_robin` keys via `DiscoveredModelsCache`) and suggests up to 5 available upstream models in `fix`.
    - `429` / quota -> rate-limit fix suggesting additional keys or fallback target.
    - Timeout / network errors -> check `base_url` / connectivity.
    - `invalid_grant` / `needs_reauth` -> click Reconnect in OAuth Pools.

### 4. API & Server Wiring
- `src/llm/key_balancer.rs`: made `mask_hint` and `mask_key` `pub(crate)`.
- `src/lib.rs`, `src/server.rs`: added `pub mod doctor;` and `pub doctor: Arc<doctor::DoctorService>` on `AppState` & `LiveGateway` (preserved across hot reloads).
- `src/ui/mod.rs`: added `POST {ui_base}/api/doctor/run` and `GET {ui_base}/api/doctor/last` behind existing admin auth.

### 5. Web UI
- Added `/observe/doctor` route (`/doctor` legacy alias) and `Doctor` sidebar item under `OBSERVE` (`web/src/lib/router.ts`, `web/src/components/Layout.tsx`, `web/src/App.tsx`).
- Created `web/src/pages/DoctorPage.tsx`: Health Score card (`0–100`), error/warn/ok severity filter cards, `"Run checkup"` button, live probe toggle, gateway scope filter, grouped findings with severity badges, fix banner, and SPA `"Go fix"` link using `parseRoute` on `finding.ui_path`.
- Added compact Doctor health-score badge on `web/src/pages/OverviewPage.tsx` linking to `/observe/doctor`.

## Files Added / Modified

**Added:**
- `src/doctor/mod.rs`
- `src/doctor/static_checks.rs`
- `src/doctor/live_probes.rs`
- `tests/doctor_integration.rs`
- `web/src/pages/DoctorPage.tsx`
- `docs/notes/review-gateway-doctor.md`

**Modified:**
- `src/lib.rs`, `src/server.rs`, `src/ui/mod.rs`, `src/llm/key_balancer.rs`
- `tests/ai_gateway_features_integration.rs`, `tests/cloudflare_clef_integration.rs`, `tests/combo_slo_integration.rs`, `tests/decision_rerank_integration.rs`, `tests/gateway_groups_integration.rs`, `tests/gemini_tools_integration.rs`, `tests/live_gateway_integration.rs`, `tests/llm_router_integration.rs`, `tests/phase_d_cache_and_logs.rs`, `tests/phase_e_auto_combo.rs`, `tests/phase_f_decision_unified.rs`, `tests/phase_g_capture.rs`, `tests/phase_i_oauth_core.rs`, `tests/phase_j_oauth_mcp.rs`
- `web/src/App.tsx`, `web/src/components/Layout.tsx`, `web/src/lib/api.ts`, `web/src/lib/router.ts`, `web/src/pages/OverviewPage.tsx`, `web/src/types.ts`, `web/tests/router.test.ts`

## How to Test

From `/work/workspace/apps/open-gateway-doctor` (with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`):

```bash
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo fmt --all -- --check
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo clippy -- -D warnings
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo clippy --test doctor_integration -- -D warnings
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo test
cd web && bun test && bun ./node_modules/typescript/bin/tsc --noEmit && bun ./node_modules/vite/bin/vite.js build
```

## Verification Results

- `cargo fmt --all -- --check`: passed (exit 0).
- `cargo clippy -- -D warnings` & `cargo clippy --test doctor_integration -- -D warnings`: passed (exit 0).
- `cargo test`: passed (exit 0) — 138 unit tests + 72 integration tests across all 18 suites (including `tests/doctor_integration.rs`: 1 passed, verifying mocked 401 key with secret masking, 404 model with discovered `gpt-4o-mini` suggestions, 503 failover recovery on combo `smart` to `oa/gpt-4o-mini` with latency, and `GET /_gateway/api/doctor/last`).
- Web (`bun install --offline --frozen-lockfile`): `bun test` passed 59/59 across 7 test files (229 expects, 0 failed); `tsc --noEmit` passed (exit 0); `vite.js build` passed (exit 0).

## Known Limits

- `DoctorService` stores the last report in memory; restarting the gateway resets `/api/doctor/last` to `null` until a new checkup is run.
- Live combo completion probes are executed for enabled `GatewayKind::Llm` chat combos (using OpenAI chat completions ingress with `max_tokens: 1`). Non-chat gateway kinds rely on static config checks + provider/OAuth probes.
- Chat combo live failover in `LlmRouter` retries on statuses covered by `selector::is_retryable_status` (`401, 403, 408, 429, 500, 502, 503, 504, 529`), whereas HTTP `404` stops immediately with a model-not-found error (captured with `/models` discovery suggestions by Doctor).
- Running live probes charges minimal `max_tokens = 1` completions against live upstreams unless `live: false` is selected.
