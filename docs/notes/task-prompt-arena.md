# Task: Prompt Arena — "should I switch models?" answered with real traffic + an LLM judge

Worktree: `/work/workspace/apps/open-gateway-arena` (branch `feat/prompt-arena`). Work ONLY here.

## Goal
Before switching a combo to a cheaper/newer model, the owner runs an Arena: take N real captured chat requests
(from Captures) or a pasted prompt set, send each to the **baseline** combo and the **candidate** combo, and have a
**judge** (a Decision-gateway combo, or any chat combo) pick the better answer blind. Output: win / tie / loss
rate, average latency, cost per request, and a verdict like "candidate wins 41%, ties 38%, loses 21% at 62%
lower cost → safe to switch". Each pair can be opened to read both answers side by side with the judge's reason.

## Scope
1. **Sources**: (a) a capture session / filter (reuse `storage::captures` list/get; only chat requests whose ingress
   body is complete, not truncated); (b) an inline list of prompts (reuse `web/src/lib/promptCompare.ts` prompt
   sets where possible). Cap N (default 20, max 200).
2. **Execution** — in-process through the normal LLM execution path (same as replay / `call_helper_chat`), so
   failover, pricing and usage logs work. Force `stream: false`. Bounded concurrency (default 3). Tag the usage
   logs (e.g. request header or virtual-key-less internal caller) so arena traffic can be filtered and does not
   pollute combo SLO samples (check how combo SLO samples are taken and exclude arena runs).
3. **Judge**: pairwise, blind, order randomized per pair (A/B swap) to cancel position bias. Prompt asks for
   `{"winner": "A"|"B"|"tie", "reason": "..."}`. If the judge gateway is a Decision gateway use its structured
   output path; otherwise use a chat combo with JSON response_format and parse leniently. Record judge cost too.
4. **Storage**: SQLite `arena_runs` (id, created_at, status, baseline, candidate, judge, source, n, summary JSON)
   and `arena_items` (run_id, idx, prompt preview, baseline answer, candidate answer, winner, reason, latencies,
   costs, errors). Long answers truncated at a sane limit; previews redacted with existing redaction helpers.
5. **API** (existing admin router + auth): `POST /api/arena/runs` (start, returns id, runs in background task),
   `GET /api/arena/runs`, `GET /api/arena/runs/:id` (summary + items, live progress while running),
   `POST /api/arena/runs/:id/cancel`, `DELETE /api/arena/runs/:id`.
6. **UI**: new "Arena" tab in the Test Hub (`TestHubPage.tsx`, next to Playground / Request Simulator / Routing
   Preview): form (baseline combo, candidate combo, judge, source, N), progress bar, result card with a stacked
   win/tie/loss bar, latency + cost comparison, verdict sentence, and an items table that opens a side-by-side
   diff drawer (reuse `Drawer.tsx`).

## Rules
- Do NOT commit, push, deploy, touch `/work/workspace/prod`, or use port 18089. Free port >= 18600 for local runs.
  Tests use mock upstreams only (see existing integration tests); no real keys.
- No secrets in code/tests/logs.
- Tests: unit tests for A/B swap de-biasing → winner mapping, lenient judge JSON parsing, summary/verdict math;
  integration test with mock baseline/candidate/judge upstreams proving a full run, cancel, and that arena traffic
  is excluded from combo SLO.
- Before finishing run: `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`, `cd web && bun test`,
  `bun ./node_modules/typescript/bin/tsc --noEmit`, vite build.
- When done write `docs/notes/review-prompt-arena.md` and end with "DONE arena".
