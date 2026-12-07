# Task: Stateful OpenAI Responses API for every model

Worktree: `/work/workspace/apps/og-responses-api` (branch `feat/responses-stateful`, base latest main).
Approved by Nguyên (2026-12-07), plan item B1.

## Goal
Add an OpenAI **Responses API** ingress (`POST {llm prefix}/responses`, `GET/DELETE {prefix}/responses/{id}`,
`GET {prefix}/responses/{id}/input_items`, `POST {prefix}/responses/{id}/cancel` for background) that works with
any combo/provider (OpenAI, Anthropic, Gemini, OpenAI-compatible, local), with gateway-side conversation state.
Today there is no Responses ingress (`IngressFormat` = OpenAi/Anthropic/Gemini/GeminiDecision).

## Behaviour
- Request: `model`, `input` (string or items: message/input_text/input_image/input_file, function_call_output),
  `instructions`, `previous_response_id`, `store` (default true), `stream`, `tools` (function tools; built-in
  `web_search` → reuse native tools/grounding from `src/llm/native_tools.rs` where supported), `tool_choice`,
  `text.format` (json_schema), `reasoning.effort`, `max_output_tokens`, `temperature`, `metadata`, `background`.
- Translate to the internal OpenAI chat IR, run through the normal routing/failover/usage pipeline, translate back to
  Responses output items (`message`/`output_text`, `function_call`, `reasoning` summary if available) with `usage`.
- **State**: store each response (input items, output items, model, usage, status, owner virtual key) in SQLite
  (new table, migration). `previous_response_id` rebuilds the conversation from the chain so clients send only the
  new turn. Ownership like Antigravity interactions: a virtual key can only read/chain/delete its own responses
  (404 otherwise), master token sees all. Retention setting (days) + cleanup job.
- Streaming: Responses SSE events (`response.created`, `response.output_item.added`, `response.output_text.delta`,
  `response.function_call_arguments.delta`, `response.output_item.done`, `response.completed`, errors).
- Responses ingress against an OpenAI upstream that natively supports `/responses`: may pass through, but state must
  still work when the chain mixes providers (gateway state is the source of truth).
- Interop: response cache, capture, usage logs (`ingress=responses`), allowed_models, Split combos (reject or support,
  document).

## UI
Playground: format option "OpenAI Responses (stateful)" that sends only the new message with
`previous_response_id`; show the response id chain. Usage log filter by ingress.

## Tests
Mock upstreams (OpenAI chat, Anthropic, Gemini): basic text, chain of 3 turns with previous_response_id across two
different providers, function call round trip, json_schema format, streaming event order, ownership 404, delete,
retention cleanup, store=false not persisted.

Done token: `DONE responses-api`

## Rules (all night-3 tasks)
- Work ONLY in your worktree. Do NOT commit, push, deploy, touch `/work/workspace/prod`, or use port 18089. The PM
  (Claude, pane 0.0) reviews, commits and pushes. Local runs: 127.0.0.1 ports 18800–18899 only.
- Build with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` (disk). Your worktree has its own `target/`.
- No real keys or secrets in code/tests/logs; tests use mock upstreams (see existing `tests/*_integration.rs`).
- Coding: minimal change, reuse existing helpers (translate.rs, tasks adapters, catalog, key balancer, usage logs),
  no over-engineering, state edge cases explicitly in the review doc.
- Before finishing run: `cargo fmt`, `cargo clippy -- -D warnings` (`--all-targets` has pre-existing lint errors in old tests; do not fix those), `cargo test`, `cd web && bun test`,
  `bun ./node_modules/typescript/bin/tsc --noEmit`, `node ./node_modules/vite/bin/vite.js build`.
  (Run `bun install` in `web/` first if `node_modules` is missing.)
- Write `docs/review-<task>.md` (what changed, config examples, API examples with curl, tests, known limits), then
  print the done token on its own line.
