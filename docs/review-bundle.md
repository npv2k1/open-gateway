# Night-shift bundle review

The bundle worktree is on `feat/night-shift-bundle`, based on `536cbc5`. It contains Alerts, Response Cache, Gateway Doctor, Prompt Arena, and Cost Forecast in the approved source order. Each feature's task and review documents are included.

Each source was exported as a read-only Git diff plus its non-ignored untracked files. Tracked overlaps were combined using the common base. Source checks compared each worktree's HEAD, branch, index digest, status, and exported file digests before and after integration. The bundle uses the existing shared `target/` symlink.

## Conflict resolutions

| Stage | Files | Resolution |
| --- | --- | --- |
| Alerts and Response Cache | Shared config, storage, UI routes, tests, and frontend files | The common-base merge combined the changes without conflicting hunks. |
| Gateway Doctor | `src/lib.rs`, `src/server.rs` | Kept both services in the application state and preserved their initialization and lifetime across reloads. |
| Gateway Doctor | `src/ui/mod.rs` | Kept both sets of admin routes and handlers for Alerts and Doctor, alongside the cache routes. |
| Gateway Doctor | `tests/ai_gateway_features_integration.rs` (two constructors), `cloudflare_clef_integration.rs`, `combo_slo_integration.rs`, `decision_rerank_integration.rs`, `gateway_groups_integration.rs`, `gemini_tools_integration.rs`, `live_gateway_integration.rs`, `llm_router_integration.rs`, `phase_d_cache_and_logs.rs`, `phase_e_auto_combo.rs`, `phase_f_decision_unified.rs`, `phase_g_capture.rs`, `phase_i_oauth_core.rs`, and `phase_j_oauth_mcp.rs` | Each conflicting test state constructor now provides both Alerts and Doctor. The standalone Alerts, Doctor, and Forecast fixtures also provide both services. |
| Gateway Doctor | `web/src/App.tsx`, `web/src/lib/api.ts`, `web/src/types.ts` | Kept both the Response Cache and Doctor page renderers, and combined the Alerts and Doctor API methods and types. |
| Prompt Arena | `src/storage/mod.rs`, `src/ui/mod.rs` | Kept the Alerts and Arena storage modules, the Arena and Response Cache admin modules, and both sets of route registrations. |
| Prompt Arena | `tests/gateway_groups_integration.rs`, `web/src/lib/api.ts`, `web/src/types.ts` | Kept both appended integration tests, both sets of frontend API imports, and the Alerts, Doctor, and Arena types. |
| Cost Forecast | `src/config/mod.rs`, `src/config/preview.rs`, `src/lib.rs`, `src/ui/mod.rs` | Retained the Alerts and Budget modules, exports, fields, defaults, and preview keys. Kept Doctor and Forecast modules and all Alerts, Doctor, and Forecast handlers. |
| Cost Forecast | `web/src/App.tsx`, `web/src/lib/api.ts`, `web/src/pages/OverviewPage.tsx` | Kept the Doctor and Forecast page imports, combined the API types and methods, and retained both overview cards with their icons, types, and data-loading hooks. |

The sidebar and route mapping combined without textual conflicts. Alerts, Response Cache, Gateway Doctor, and Cost Forecast are reachable under Observe, and Prompt Arena remains in the Test Hub.

## Integration behavior

- **Live checks and comparisons.** Doctor sends `x-og-cache: bypass` on chat probes. Arena retains the same bypass header. Regression tests warm a cache entry and verify that both features still reach the mock upstream. Doctor does not read historical usage aggregates.
- **Health metrics.** The Alerts gateway error-rate calculation and combo SLO exclude Arena's `req_arena_` requests and Response Cache hits. A hit is identified by provider `cache` and a populated `saved_cost_usd` value, including zero. Ordinary traffic to a real upstream provider named `cache` still counts. Usage history, cache statistics, and quota accounting remain available independently.
- **Forecast.** Daily totals and all four dimensions exclude `req_arena_` requests from spend, request counts, and savings. Response Cache hits remain zero-cost requests in Forecast. Their `saved_cost_usd` is added to upstream prompt-cache savings and stays separate from actual spend. The SQLite migration supplies the savings column for existing databases.
- The mock tests cover upstream errors behind a warm cache, Arena and cache-hit exclusion from health samples, and Forecast totals and breakdowns with both savings sources.

## Verification

- `cargo fmt`, `cargo fmt -- --check`, and `cargo clippy --offline -- -D warnings` passed.
- `cargo test --offline --no-fail-fast` passed all 232 tests with mock upstreams. Rust built through the shared target symlink with `CARGO_PROFILE_DEV_DEBUG=0` and `CARGO_PROFILE_TEST_DEBUG=0`.
- `bun test` passed all 59 web tests. TypeScript passed with `bun ./node_modules/typescript/bin/tsc --noEmit`.
- Vite built successfully under Node 24 and emitted a bundle-size warning. Bun 1.4.5 stopped its esbuild service while loading the Vite config.
- The bundle index is unchanged, all 10 copied feature documents match their sources, and all five source snapshots verified. No commit, push, deployment, production access, or use of port 18089.

## QA fixes

- Doctor skips groups synthesized during config normalization in both static checks and live probes. Explicit Live groups still receive both checks. Provider findings are capped at warning when no enabled combo references the provider through an enabled target. Integration tests cover an implicit and an explicit Live group, plus disabled combos and targets.
- A scalar `api_key` now records request outcomes and cooldowns in provider key health. The dashboard health endpoint exposes a masked slot, and `provider_keys_exhausted` fires when the key cools down and resolves after a gateway-scoped reset. The scalar quota label and ID remain stable. The regression exercises a real mock upstream 429, the health endpoint, and both alert transitions. Existing tests cover inline keys and shared pools.
- OpenAI chat echoes `x-og-cache: bypass` on explicit bypass requests. The cache regression checks JSON and streamed responses, including a mixed-case directive. Bypass reaches upstream without reading or writing the cache, and refresh still reports `miss`.

QA verification passed with `cargo fmt -- --check`, `cargo clippy --offline -- -D warnings`, and all 235 tests from `cargo test --offline --no-fail-fast`. Cargo used debug-off profiles and the shared target symlink. All 59 web tests and TypeScript checks passed. The Vite build passed under Node 24 with a bundle-size warning.
