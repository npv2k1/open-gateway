# Prompt Arena review

Prompt Arena lives in **Test Hub → Arena**. It compares existing LLM combos over the same prompts or complete captured chat requests and reports candidate wins, ties, losses, latency, and estimated per-request cost. A Decision or chat combo judges each pair after the answers have been randomly assigned to A and B. Each row opens a side-by-side answer diff with the judge's reason.

## Implementation

- `src/arena.rs` validates combo references, samples up to 200 requests, runs the comparisons with bounded concurrency, and produces progress and verdicts. It uses the normal in-process chat and Decision handlers, including provider failover, usage, and pricing. The default run uses up to 20 pairs with three concurrent pairs.
- `src/storage/arena.rs` persists run records and completed pairs in SQLite. Item and progress writes are atomic. Cancellation preserves completed pairs and stops queued work. The `req_arena_<run-id>_` request ID prefix groups arena traffic in Usage & Logs and excludes it from combo SLO samples.
- `src/ui/arena.rs` provides the authenticated start, list, detail, cancel, and delete endpoints under `{ui.path}/api/arena/runs`. `web/src/pages/PromptArenaPage.tsx` provides the run form, history, progress, results, and diff drawer.
- Capture sessions and filters use the existing capture list and detail queries. Arena checks each ingress part for valid, complete chat JSON. Prompt previews and judge reasons use the existing text redaction helper.

## Try it

1. Open **Test Hub → Arena**. Select a baseline, a different candidate, and either a chat or Decision judge from enabled combos.
2. Paste prompts one per line, select an existing Playground prompt set, or choose captured requests. Enter a capture session ID or narrow the selection by gateway, combo, date, or search. The newest matching complete chat requests are used first.
3. Start the run and open a completed pair from the results table. Use **Cancel run** to stop an active run and **Delete run** to remove a finished or cancelled run.

The mock integration test is `prompt_arena_runs_both_judges_replays_complete_captures_and_cancels`. It covers the full lifecycle, chat and Decision judges, capture filtering and forced non-streaming replay, pricing, cancellation, admin authorization, and SLO exclusion.

## Known limits

- Recommendations describe the sampled pairs. Win, tie, and loss rates use judged pairs. Model latency and cost comparisons use pairs where both calls succeeded. A relative savings estimate requires positive recorded costs for both models. Decision providers that return fixed choices give the reason as a category.
- The judge sees bounded answer text and conversation context. Media stays in the requests sent to the compared combos and is omitted from the judge's transcript. Replays use the stored, possibly redacted capture and retain the ingress protocol's normal provider compatibility rules.
- Cancellation cannot undo a call already accepted upstream. The run retains its completed rows and stops starting work once cancellation is observed. Interrupted runs stay available as history.

## Verification

- `cargo fmt` and `cargo fmt -- --check` passed. `cargo clippy --offline -- -D warnings` passed.
- `cargo test --offline --no-fail-fast` passed all 209 tests, including Arena unit and mock integration tests. The Rust commands used the shared target and the requested debug profiles.
- `bun test` passed all 59 web tests. TypeScript passed with `bun ./node_modules/typescript/bin/tsc --noEmit`.
- The Vite build passed under Node 24 and reported a bundle size warning. Bun 1.4.5 stopped the esbuild service while loading the Vite config.
