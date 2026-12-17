# Split combo review

Split is an LLM combo strategy. The planner chooses whether to split, workers run within the configured parallel limit, and the gateway either joins the sections in plan order or sends them to an aggregator. The same chat router handles stage calls and applies provider fallback, pricing, and the caller's usage accounting. The combo editor exposes the stages and limits. Playground displays the outline, worker timings, attempts, and reported cost. Route Preview shows the stage combos without running a planner.

## Configure

The referenced ordinary chat combos must exist in the same gateway.

```toml
[[gateways.llm.combos]]
id = "long-answer"
strategy = "split"

[gateways.llm.combos.split]
planner = "smart"
worker = "fast"
merge = "aggregate"
aggregator = "smart"
max_subtasks = 8
max_parallel = 4
subtask_max_tokens = 4096
timeout_secs = 300
```

For a long answer assembled from sections, set `merge = "join"` and omit `aggregator`. Each worker gets the original messages, its assigned section, and the full outline. Aggregate mode gives the final model the original messages, merge instructions, and ordered worker results. Both modes retry a failed section once. When at least one succeeds, join inserts placeholders and aggregate receives status on each result. If all workers fail, the pipeline returns an error. A failed planner, an unusable plan, or a direct plan sends the original request to the merge target.

## Call

```sh
curl -i 'http://127.0.0.1:18800/llm/v1/chat/completions' \
  -H "Authorization: Bearer ${OG_TOKEN}" \
  -H 'Content-Type: application/json' \
  -d '{"model":"long-answer","messages":[{"role":"user","content":"Write a guide comparing three local backup strategies"}]}'

curl -i -N 'http://127.0.0.1:18800/llm/v1/chat/completions' \
  -H "Authorization: Bearer ${OG_TOKEN}" \
  -H 'Content-Type: application/json' \
  -d '{"model":"long-answer","stream":true,"messages":[{"role":"user","content":"Write a guide comparing three local backup strategies"}]}'
```

The JSON response includes total stage token usage and a `split` report. Completed JSON responses and replayed cache hits include `x-og-split-subtasks`, `x-og-split-plan-ms`, `x-og-split-work-ms`, and `x-og-split-merge-ms`. For live streams those headers start as `pending` because HTTP headers are sent before planning completes. The final SSE result carries the measured values and total usage. Keep-alive comments are sent while the pipeline runs. Join sends each contiguous ready section and holds later sections until their turn. Aggregate forwards the final model's stream. An error discovered after the stream starts appears as an SSE JSON error with a Split report.

## Accounting and limits

- Usage logs group stage requests by `split_parent_id`. The request drawer can load the linked stages independently of the current table page. The parent row holds the request outcome and latency. Child rows hold the spend and tokens so billing totals count the work once. SLO and gateway error-rate evaluation use the parent and exclude child requests. The parent response includes the sum of recorded stage usage, including retries. A cancelled stage without reported usage is recorded with zero tokens and cost.
- The response cache applies at the parent. Fresh stage calls bypass it, and partial results with failed subtasks are not stored. A parent cache hit replays the stored report and records the savings on the parent.
- Stage references must point to enabled ordinary chat combos. Split and Auto references are rejected to keep the graph nonrecursive. A caller authorised for the Split combo can use its configured stages even when those combo IDs are not separately granted for direct calls. Each stage still runs within the caller's budget and upstream key limits.
- Split uses the OpenAI chat ingress. Join assembles one text completion for a split plan. Worker calls retain system messages and sampling settings. Worker output is plain section text, so client tool definitions and response-format constraints apply only to the final or direct model call. Aggregate output is subject to the final model's limits. Join can exceed the token cap on a single worker call.
- The mock verification uses local upstreams. A real provider's structured-output reliability and model limits will affect planner and worker behavior.

## Verification

The tests exercise plan parsing, validation, ordering, aggregate and join, fallback after planner failure, worker retries and partial failure, the parallel bound, early streaming, parent links, cache behavior, whole-pipeline timeout, and SLO/error-rate exclusion.

- `cargo fmt -- --check` and all 239 Rust tests passed.
- Strict Clippy passed for the library, binaries, and changed integration tests. The all-target run reported eight existing lints in `tests/phase_g_capture.rs` for default-field reassignment and redundant borrows.
- All 60 web tests, TypeScript, and the Node Vite build passed. Vite emitted its bundle-size warning.
