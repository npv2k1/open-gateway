# Task: "Split" combo mode — plan → parallel workers → merge

Worktree: `/work/workspace/apps/og-split-job` (branch `feat/split-job-mode`, base latest main).

## Idea (from Nguyên)
A new combo mode: a planner LLM decomposes the request into N sub-requests → they run IN PARALLEL on a smaller /
faster "worker" model → a big LLM merges the results. Benefits: (1) go beyond one model's max output tokens by
joining the worker outputs, (2) faster generation (parallel), (3) a tighter final answer.

## Design (follow it; adjust only with a reason written in the review doc)
Per Nguyên's rule, routing modes are combo strategies configured in the admin UI (like priority / round_robin /
weighted / auto in `LlmRoutingStrategy`, `src/config/mod.rs`), not a separate virtual model.
1. **Config** — `strategy = "split"` on an LLM combo plus:
   ```toml
   [gateways.llm.combos.split]
   planner = "smart"          # combo id (same gateway) that decomposes the request
   worker = "fast"            # combo id used for every sub-request
   merge = "aggregate"        # "aggregate" = aggregator LLM writes the final answer; "join" = concatenate in plan order
   aggregator = "smart"       # combo id, required for aggregate
   max_subtasks = 8           # hard cap (1..=32)
   max_parallel = 4           # bounded concurrency
   subtask_max_tokens = 4096  # optional per sub-request cap
   timeout_secs = 300         # whole pipeline
   ```
   Validate: referenced combos exist, no self/cyclic reference to a split combo, sane bounds.
2. **Plan** — call the planner through the normal in-process path (`call_helper_chat` / `execute_chat`, so failover,
   pricing, usage logs work) with a JSON response_format; schema
   `{"mode":"split"|"direct","subtasks":[{"id","title","prompt"}],"merge_instructions":string}`; parse leniently.
   `direct` or 1 subtask or invalid plan → skip the split and send the original request to the aggregator
   (aggregate) / worker (join). For `join`, the planner must produce an ordered outline whose sections concatenate
   into the full answer; every worker prompt gets the original request + full outline + "write ONLY section k".
3. **Workers** — run sub-requests in parallel (bounded by `max_parallel`), `stream:false`, original system prompt
   + sampling params kept; retry a failed subtask once, then mark it failed (aggregate: tell the aggregator; join:
   insert a short placeholder) — never fail the whole request unless all fail.
4. **Merge** — `join`: concatenate in plan order (no extra LLM call, beats max-output limits). `aggregate`: aggregator
   gets the original request + merge_instructions + every subtask output, writes the final answer.
5. **Streaming** (`stream:true`): during plan/work send SSE keep-alive comments (and optionally progress as
   `reasoning_content`); `join` streams section 1 as soon as it is done, then each next section in order (buffer
   out-of-order completions) → first token arrives early; `aggregate` streams the aggregator output.
6. **Accounting** — every internal call is logged with a parent link (a `split_parent_id` meta or request-id prefix
   via task-local like Arena's `req_arena_`); top-level response usage = sum of all calls; SLO samples / alerts
   error-rate count only the top-level request (exclude the internal calls like Arena traffic); response cache
   applies to the top-level only. Response headers: `x-og-split-subtasks`, `x-og-split-plan-ms`,
   `x-og-split-work-ms`, `x-og-split-merge-ms`; extension field `split` with the plan (titles) + per-subtask
   status/latency/tokens.
7. **UI** — combo editor: strategy "Split (plan → parallel → merge)" with planner / worker / aggregator pickers,
   merge mode, limits; Playground / Request Simulator: show the plan, per-subtask timing bars and cost when the
   chosen combo is split; Usage logs: group child calls under the parent.
8. **Tests** — unit: plan parsing (valid / lenient / invalid → direct), join ordering, config validation (cycles).
   Integration with mock upstreams: aggregate end-to-end, join end-to-end with output longer than the worker
   max_tokens, concurrency bound respected, subtask failure + retry, planner failure fallback, streaming order and
   early first chunk, usage parent links, SLO exclusion of internal calls.

## Rules (all night-2 tasks)
- Work ONLY in your worktree. Do NOT commit, push, deploy, touch `/work/workspace/prod`, or use port 18089. The PM
  (Claude, pane 0.0) reviews, commits and pushes. Local runs: 127.0.0.1 ports 18800–18899 only.
- Build with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` (disk). Your worktree has its own `target/`.
- No real keys or secrets in code/tests/logs; tests use mock upstreams (see existing `tests/*_integration.rs`).
- Coding: minimal change, reuse existing helpers (translate.rs, tasks adapters, catalog, key balancer, usage logs),
  no over-engineering, state edge cases explicitly in the review doc.
- Before finishing run: `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cd web && bun test`,
  `bun ./node_modules/typescript/bin/tsc --noEmit`, `node ./node_modules/vite/bin/vite.js build`.
  (Run `bun install` in `web/` first if `node_modules` is missing.)
- Write `docs/review-<task>.md` (what changed, config examples, API examples with curl, tests, known limits), then
  print the done token on its own line.
Done token: `DONE split-job`
