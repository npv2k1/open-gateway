# Task: Cost Forecast & Monthly Budget

Worktree: `/work/workspace/apps/open-gateway-cost-forecast` (branch `feat/cost-forecast`). Work ONLY here.
`target/` is a symlink to the alerts worktree's target — keep it; build with
`CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` (disk is tight).

## Goal
"At this pace you will spend $47.20 this month (budget $40 → over by ~Dec 26)". The owner sees spend so far,
a projection to month end per gateway / combo / virtual key / provider, and which combo is driving the growth.

## Scope
1. **Forecast engine** (`src/forecast/` or inside storage, reuse `storage` usage queries such as
   `get_usage_timeseries` / `get_usage_summary`; add an efficient daily aggregate SQL query over `llm_usage_logs`
   rather than loading rows): month-to-date cost per day; projection = MTD + (remaining days × blended daily rate),
   blended rate = weighted mix of last-7-day average (weight 0.7) and MTD average (0.3); simple confidence band
   from the stddev of the last 14 daily costs. Handle: start of month (< 3 days data → use last 7 days of the
   previous month if present, flag low confidence), zero usage, timezone (use the server's configured/UTC day
   boundary consistently, document it).
2. **Breakdown**: top movers — dimensions gateway, combo (requested_model), provider, virtual key; for each:
   MTD, projected, last-7-day vs previous-7-day % change. Cache-hit savings (`saved_cost_usd` if the column
   exists on this branch; skip gracefully if not).
3. **Budget**: optional config
   ```toml
   [budget]
   monthly_usd = 40.0
   warn_pct = 80
   [[budget.scopes]]            # optional per-scope budgets
   kind = "virtual_key"         # virtual_key | combo | gateway
   id = "team-a"
   monthly_usd = 10.0
   ```
   Validate; expose state ok / warn (projected ≥ warn_pct) / over (projected ≥ 100%) / exceeded (MTD ≥ 100%) and
   the estimated date the budget is crossed. Informational only — do NOT block requests (existing quotas do that).
4. **API** (existing admin router + auth): `GET /api/forecast?month=YYYY-MM` → totals, daily series (actual +
   projected), band, breakdowns, budget states.
5. **UI**: "Cost Forecast" page under Observe: headline projection with budget gauge and crossing date, a
   daily cumulative chart (actual solid line, projection dashed with band) using the existing chart components
   in `MiniCharts.tsx` (extend if needed, no new chart library), breakdown tables with ▲▼ movers, budget editor
   that edits the draft config like other pages. Small projection tile on the Overview page.

## Rules
- Do NOT commit, push, deploy, touch `/work/workspace/prod`, or use port 18089.
- No secrets in code/tests/logs.
- Tests: unit tests for projection math (mid-month, start-of-month fallback, zero usage, band), budget states and
  crossing-date; integration test seeding usage logs over several days and asserting `/api/forecast`.
- Before finishing run: `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`, `cd web && bun test`,
  `bun ./node_modules/typescript/bin/tsc --noEmit`, vite build.
- When done write `docs/notes/review-cost-forecast.md` and end with "DONE forecast".
