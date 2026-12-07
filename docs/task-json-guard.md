# Task: Structured output guarantee (JSON schema guard + auto-repair)

Worktree: `/work/workspace/apps/og-json-guard` (branch `feat/json-schema-guard`, base latest main).
Approved by Nguyên (2026-12-07), plan item B3.

## Goal
When a request asks for structured output (OpenAI `response_format: {type: json_schema, json_schema:{schema,strict}}`
or `{type: json_object}`; Anthropic messages with a tool-forced schema is out of scope), the gateway guarantees the
returned content is valid JSON that validates against the schema, for ANY provider (cheap/local models included).

## Behaviour
- Per combo `json_guard = { enabled = true, max_repairs = 2, repair_strategy = "same_then_next" }` (default enabled
  when the request carries json_schema; `off` per combo or per request `"og_json_guard": false`, stripped upstream).
- After a non-stream response: extract JSON (strip ```json fences / leading prose), parse, validate with a JSON
  Schema validator crate (draft 2020-12; add `jsonschema` crate if not present). If invalid:
  1. repair turn to the same target: append assistant output + user message with the validation errors, ask for
     corrected JSON only (temperature 0);
  2. still invalid → next target in the combo (normal failover ordering);
  3. give up after max_repairs → return the last output with `finish_reason` unchanged plus header
     `x-og-json-guard: failed` and an `og_json_guard` field listing errors (do not 500).
  Success after repair → header `x-og-json-guard: repaired`; first-try valid → `valid`.
- Providers that natively support json_schema keep receiving it (translate layer already maps for Gemini
  `responseSchema`); guard still validates.
- Streaming: buffer when guard active and the request is stream=true → validate at end; if valid, replay as SSE
  chunks; if repair needed, run repair non-stream and emit the final content as SSE. Document latency tradeoff.
- Usage logs: repair calls linked to the parent (reuse split_parent_id-style link or a `repair_of` column); cost
  summed. Capture covers repairs.
- Also works on the new Responses ingress (`text.format`) if present on main by then — otherwise document.

## UI
Combo editor: JSON guard section. Playground: when response_format set, show guard status badge
(valid / repaired / failed + errors).

## Tests
Mock upstream returning: fenced JSON (strip → valid), invalid then valid after repair, invalid twice then valid on
next target, always invalid → failed header, json_object mode (parse only), streaming path, guard disabled per request.

Done token: `DONE json-guard`

## Rules (all night-3 tasks)
- Work ONLY in your worktree. Do NOT commit, push, deploy, touch `/work/workspace/prod`, or use port 18089. The PM
  (Claude, pane 0.0) reviews, commits and pushes. Local runs: 127.0.0.1 ports 18800–18899 only.
- Build with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` (disk). Your worktree has its own `target/`.
- No real keys or secrets in code/tests/logs; tests use mock upstreams (see existing `tests/*_integration.rs`).
- Coding: minimal change, reuse existing helpers (translate.rs, tasks adapters, catalog, key balancer, usage logs),
  no over-engineering, state edge cases explicitly in the review doc.
- Before finishing run: `cargo fmt`, `cargo clippy -- -D warnings` (`--all-targets` has pre-existing lint errors in tests/phase_g_capture.rs; ignore those), `cargo test`, `cd web && bun test`,
  `bun ./node_modules/typescript/bin/tsc --noEmit`, `node ./node_modules/vite/bin/vite.js build`.
  (Run `bun install` in `web/` first if `node_modules` is missing.)
- Write `docs/review-<task>.md` (what changed, config examples, API examples with curl, tests, known limits), then
  print the done token on its own line.
