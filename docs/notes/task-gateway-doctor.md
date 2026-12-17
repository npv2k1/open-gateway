# Task: Gateway Doctor (one-click health check with fix suggestions)

Worktree: `/work/workspace/apps/open-gateway-doctor` (branch `feat/gateway-doctor`). Work ONLY here.

## Goal
One button ("Run checkup") that checks the whole gateway and gives a report like a doctor: each finding has
a severity (ok / warn / error), what's wrong in plain language, and a concrete fix ("Key #2 of provider `openai`
returns 401 → replace it in Key Pools"; "OAuth connection X needs re-auth → click Reconnect"; "Combo `smart`
target `gpt-x` model not found upstream → pick one of: …"). Clicking a finding links to the UI page that fixes it.

## Scope
1. **Static checks (no network)** over the active config: combos pointing at missing/disabled providers;
   providers with zero enabled keys and no oauth_pool; `$ENV` references that resolve to empty; OAuth pools with
   no connections or all `needs_reauth`; `OPEN_GATEWAY_SECRET_KEY` missing while OAuth pools exist; auto-routing
   / rerank / decision references to missing gateways or combos; pricing missing for models used in combos
   (cost tracking blind spot); combos with a single target and no fallback (warn); live/stt groups with no
   providers. Reuse validation helpers that already exist; do not duplicate config parsing.
2. **Live probes (opt-in toggle, default on, bounded concurrency 4, per-probe timeout 15s)** — reuse existing
   code, do not write new upstream clients:
   - provider keys: `LlmRouter::test_provider_keys` / the `/api/gateways/:gw/providers/test-keys` logic;
   - OAuth pools: `OAuthManager::test_pool`;
   - combos: resolve targets (route preview) and, for chat combos, one tiny real completion (`max_tokens: 1`)
     through the normal execution path so failover is exercised; record latency + which target served.
   Map failure signatures to fixes: 401/403 → bad/revoked key; 404 model → model not found (list models from
   `discover_provider_models` when available as suggestions); 429/quota → rate-limited, suggest more keys or a
   fallback target; timeouts → base_url/network; `invalid_grant` → reconnect OAuth.
3. **API** (existing admin router + auth): `POST /api/doctor/run {live: bool, gateway?: string}` →
   `{started_at, duration_ms, summary: {ok, warn, error}, findings: [{id, severity, area, subject, title,
   detail, fix, ui_path}]}`; keep the last report in memory and `GET /api/doctor/last`.
   Never include secrets in findings (mask keys like `sk-…abcd`, reuse existing masking helpers).
4. **UI**: "Doctor" page (top of the Observe section or Overview): big health score (e.g. 0–100 from
   severities), "Run checkup" button with live toggle, findings grouped by area with severity badges, fix text,
   and a "Go fix" link to `ui_path`. Also a small health-score badge on the Overview page linking to it.

## Rules
- Do NOT commit, push, deploy, touch `/work/workspace/prod`, or use port 18089. Use a free port >= 18500 locally.
  Tests use mock upstreams only (see existing integration tests); no real keys.
- No secrets in code/tests/logs/findings.
- Tests: unit tests for each static check and the failure→fix mapping; an integration test with a mock upstream
  where one key 401s, one model 404s and one combo fails over successfully, asserting the findings.
- Before finishing run: `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`, `cd web && bun test`,
  `bun ./node_modules/typescript/bin/tsc --noEmit`, `bun ./node_modules/vite/bin/vite.js build`.
- When done write `docs/notes/review-gateway-doctor.md` and end with "DONE doctor".
