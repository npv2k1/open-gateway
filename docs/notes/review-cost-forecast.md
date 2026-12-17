# Review: Cost Forecast & Monthly Budget (`feat/cost-forecast`)

Branch: `feat/cost-forecast` (worktree `/work/workspace/apps/open-gateway-cost-forecast`)

## What Changed

### 1. Configuration (`[budget]`)
- Added `src/config/budget.rs` (`BudgetConfig`, `BudgetScopeConfig`, `BudgetScopeKind`: `virtual_key` | `combo` | `gateway`, `monthly_usd`, `warn_pct` defaulting to `80.0`, optional per-scope `warn_pct`).
- Wired `budget: BudgetConfig` onto `GatewayConfig` in `src/config/mod.rs` (with `validate()` checking positive finite USD targets, `(0, 100]` warn percentages, non-empty scope IDs, and duplicate scope detection) and `"budget"` in `src/config/preview.rs`.
- Informational only — never blocks gateway traffic.

### 2. SQLite Daily Aggregates (`src/storage/forecast.rs`)
- Added SQL `GROUP BY` daily cost queries (`daily_cost_totals` and `daily_cost_by_dimension` for `Gateway`, `Combo`, `Provider`, `VirtualKey`) over `llm_usage_logs` using UTC day prefixes `substr(timestamp, 1, 10)` without loading raw rows.
- Gracefully checks `PRAGMA table_info(llm_usage_logs)` for `saved_cost_usd` and combines it with `json_extract(prompt_cache_json, '$.cache_savings_estimate_usd')` so cache savings work cleanly regardless of whether `saved_cost_usd` exists on this branch.
- Wired module & re-exports in `src/storage/mod.rs`.

### 3. Forecast Engine (`src/forecast/mod.rs`)
- Exposed `pub mod forecast;` in `src/lib.rs`.
- **Day boundary convention:** UTC calendar days (`YYYY-MM-DD`), returned explicitly as `timezone: "UTC"`.
- **Projection formula:**
  - `mtd_usd` + `remaining_days * blended_daily_rate`.
  - Mid-month (`elapsed_days >= 3`): `blended_daily_rate = 0.7 * last_7d_avg + 0.3 * mtd_avg`.
  - Start-of-month (`elapsed_days < 3`): marks `low_confidence = true`; if the previous month's final 7 calendar days have spend > 0, sets `used_prev_month_fallback = true` and uses that 7-day average, otherwise falls back to MTD average.
  - Historical month (`remaining_days == 0`): projected equals actual MTD. Zero usage returns zero projection with `low_confidence = true`.
- **Confidence band:** population `stddev_14d_usd` over the trailing 14 calendar days ending `as_of_day`; cumulative band widens with `stddev_14d_usd * sqrt(remaining_days)` (lower bound clamped to `>= mtd_usd`).
- **Breakdowns (`gateways`, `combos`, `providers`, `virtual_keys`):** MTD, projected spend, cache savings, request counts, trailing 7d vs previous 7d spend, and `% change`.
- **Budget states (`ok | warn | over | exceeded`):** evaluates `[budget]` global target and `[[budget.scopes]]`, estimating `estimated_cross_date` (`YYYY-MM-DD`) both when already `exceeded` (actual day crossed) and when projected `over` (`as_of + ceil((monthly - mtd) / rate)` days).

### 4. Admin API & Integration Test
- Registered `GET {ui_base}/api/forecast?month=YYYY-MM` in `src/ui/mod.rs` (`forecast_handler`, protected by master access token guard, returns `400` on invalid `month`).
- Added `tests/cost_forecast_integration.rs` seeding `llm_usage_logs` (multiple days, virtual key, combo, gateway, provider, `PromptCacheAccounting` savings) and verifying auth, bad-month `400`, projection math, daily series length, confidence band, breakdown movers, cache savings, and global/scoped budget states.

### 5. Web UI
- Added TypeScript types (`web/src/types.ts`), API helper (`web/src/lib/api.ts`: `getCostForecast`), `/observe/forecast` route & `/forecast` alias (`web/src/lib/router.ts`, `web/tests/router.test.ts`), and `Cost Forecast` nav item under `OBSERVE` (`web/src/components/Layout.tsx`).
- Extended `web/src/components/MiniCharts.tsx` with `ForecastCumulativeChart` SVG chart (solid actual cumulative line, dashed projected line, shaded 14d σ confidence band, optional horizontal dashed budget limit line).
- Created `web/src/pages/CostForecastPage.tsx` (month selector, headline pace banner, budget gauge & scope badges, `ForecastCumulativeChart`, tabbed breakdown tables with `▲`/`▼` 7d change movers & cache savings, and draft `[budget]` config editor).
- Added compact Cost Forecast summary tile on `web/src/pages/OverviewPage.tsx` linking to `/observe/forecast` and wired tab in `web/src/App.tsx`.

## Files Added / Modified

**Added:**
- `src/config/budget.rs`
- `src/storage/forecast.rs`
- `src/forecast/mod.rs`
- `tests/cost_forecast_integration.rs`
- `web/src/pages/CostForecastPage.tsx`
- `docs/notes/review-cost-forecast.md`

**Modified:**
- `src/config/mod.rs`, `src/config/preview.rs`, `src/lib.rs`, `src/storage/mod.rs`, `src/ui/mod.rs`
- `web/src/App.tsx`, `web/src/components/Layout.tsx`, `web/src/components/MiniCharts.tsx`, `web/src/lib/api.ts`, `web/src/lib/router.ts`, `web/src/pages/OverviewPage.tsx`, `web/src/types.ts`, `web/tests/router.test.ts`

## How to Test

From `/work/workspace/apps/open-gateway-cost-forecast` (keeping symlinked `target/`, building with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`):

```bash
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo fmt --all -- --check
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo clippy -- -D warnings
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo clippy --test cost_forecast_integration -- -D warnings
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo test
cd web && bun test && bun ./node_modules/typescript/bin/tsc --noEmit && bun ./node_modules/vite/bin/vite.js build
```

## Verification Results

- `cargo fmt --all -- --check`: passed (exit 0).
- `cargo clippy -- -D warnings` & `cargo clippy --test cost_forecast_integration -- -D warnings`: passed (exit 0).
- `cargo test`: passed (exit 0) — 138 unit tests + 72 integration tests across all 18 suites (including `tests/cost_forecast_integration.rs`: 1 passed).
- Web (`bun install --offline --frozen-lockfile`): `bun test` passed 59/59 across 7 files (229 expects, 0 failed); `tsc --noEmit` passed (exit 0); `vite.js build` passed (exit 0, 1660 modules built cleanly).

## Known Limits

- All daily grouping, month boundaries, and `as_of_day` calculations use **UTC calendar days** (`YYYY-MM-DD`); local timezone offsets are not applied in SQL grouping.
- Virtual-key budgets match `virtual_key_id` or `virtual_key_name` (`label`) against historical `llm_usage_logs`; logs with no virtual key (`NULL`/empty) are excluded from the `Virtual Keys` breakdown but remain in global/gateway/combo/provider totals.
- Budgets edited in the UI modify the draft configuration and take effect after Save & Reload, and remain strictly informational (never throttling requests).

## PM Review Fix (Intraday UTC Bias)

Fixed the partial-day bias in `src/forecast/mod.rs`:

1. **Completed UTC days for rates & volatility:** `last_7d_daily_avg_usd`, `prev_7d_usd`, `mtd_daily_avg_usd`, and `stddev_14d_usd` are now computed strictly across **completed** UTC calendar days ending yesterday UTC (`elapsed_days = today.day() - 1`), so early-in-the-day timestamps (e.g. `01:00 UTC` with `$0` spent so far today) never dilute the 7-day or MTD daily averages downward.
2. **Actual MTD + remaining fraction of today:** `projected_usd` adds `blended_daily_rate * (remaining_days + today_remaining_fraction)` onto actual MTD spend (which includes partial spend already incurred today), where `today_remaining_fraction = (86400 - secs_since_midnight_utc) / 86400`.
3. **Start-of-month preserved:** When `completed_days < 3` (including day 1 of the month when `completed_days == 0`), the forecast continues to mark `low_confidence = true` and fall back to the previous month's final 7 completed days when available.
4. **Tests & Verification (`CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`):**
   - Added unit test `forecast::tests::intraday_01_utc_does_not_drag_projection_down` proving a `01:00 UTC` check preserves exact `$2.00/day` pace (`$61.92` at `$0` spent so far today, `$62.00` at `$2/24` spent so far) rather than diluting down to `~$55`.
   - Updated `tests/cost_forecast_integration.rs` trailing-7d assertion to completed days.
   - `cargo fmt --all -- --check`: passed (exit 0).
   - `cargo clippy -- -D warnings` & `cargo clippy --test cost_forecast_integration -- -D warnings`: passed (exit 0).
   - `cargo test`: passed (exit 0) — 139 unit tests + 72 integration tests across 18 suites (0 failed).
