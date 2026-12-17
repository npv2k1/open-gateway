# Task: Gemini Antigravity agent (Interactions API) support

Worktree: `/work/workspace/apps/og-antigravity` (branch `feat/antigravity-agent`, base latest main).
Docs: https://aistudio.google.com/docs/antigravity-agent?codelanguage=rest (read it; summary below).

## The upstream API (Gemini API, base `https://generativelanguage.googleapis.com/v1beta`, header `x-goog-api-key`)
- `POST /interactions` create. Body: `agent` = `"antigravity-preview-09-2026"`, `input` (string | array of
  `{"type":"text","text"}` / `{"type":"image","data","mime_type"}` / `{"type":"function_result","name","call_id","result"}`),
  `environment` (`"remote"` | `"env_..."` id | `{"type":"remote","network":{"allowlist":[{"domain","credential"?,"transform"?}]}}`),
  `tools` (`code_execution`, `google_search`, `url_context`, `{"type":"function",name,description,parameters}`,
  `{"type":"mcp_server",name,url,headers?,allowed_tools?}`), `background` (bool), `previous_interaction_id`,
  `agent_config` `{"type":"antigravity","model","max_total_tokens"}` (models: gemini-4-hydrogen default,
  gemini-4-carbon, gemini-4-neon, gemini-3.8-flash, gemini-3.6-flash, gemini-3.5-flash-lite).
  Some examples send header `Api-Revision: 2026-05-20` — pass it through / make it configurable.
- `GET /interactions/{id}` poll; `POST /interactions/{id}:cancel`.
- Response: `id`, `status` (`in_progress` | `completed` | `failed` | `requires_action` | `incomplete`), `steps[]`
  (`function_call` {id,name,arguments} / `function_result` {call_id} ...), `environment_id`, `output_text`, `usage.total_tokens`.
- Unsupported params → upstream 400: temperature, top_p, top_k, stop_sequences, max_output_tokens, thinking_*.
- Triggers API (`/triggers`) exists — OUT OF SCOPE tonight (note it in the review doc).
Treat unknown fields as passthrough (`serde_json::Value`): this is a preview API.

## Build
1. **Provider**: new provider format/adapter (e.g. `gemini_interactions`) reusing Gemini key pools / key balancer
   (failover + cooldown on create only; never retry a create that may have started work unless upstream returned
   a pre-execution error like 401/403/429/5xx before an id).
2. **Native passthrough** on the LLM gateway (gateway auth, virtual keys, usage logs):
   `POST {llm_prefix}/v1beta/interactions`, `GET .../interactions/:id`, `POST .../interactions/:id:cancel`
   (watch axum routing of the `:cancel` suffix). Remember which upstream key created an interaction (SQLite table
   `agent_interactions`: id, gateway, combo, provider, key id, status, created_at, updated_at, usage, caller)
   so polls/cancel go to the same key.
3. **OpenAI-compatible wrapper**: a combo whose target model is the agent (e.g. model `antigravity-preview-09-2026`)
   works through `/v1/chat/completions`: build `input` from the messages (system + transcript as text, images as
   image parts), create with `background: true`, poll (interval 3–5 s, configurable total timeout, default 15 min),
   cancel upstream on client disconnect/timeout, return `output_text` as the assistant message, and expose
   `interaction_id` / `environment_id` / `status` in an extension field + response headers. Request extension
   `antigravity: {environment, previous_interaction_id, tools, agent_config}` for follow-ups. Strip unsupported
   sampling params instead of letting upstream 400. `stream: true` → SSE: periodic progress (e.g. one chunk per new
   step as `reasoning_content` or SSE comments) then the final content chunk and `[DONE]`.
   `requires_action` (client function tools) → return OpenAI `tool_calls`; the follow-up request with tool results
   becomes `function_result` inputs with `previous_interaction_id`.
4. **Usage/cost**: log tokens from `usage`; pricing via catalog model price if present; Arena/SLO exclusions unchanged.
5. **UI**: catalog preset "Gemini Antigravity Agent"; an "Agents" view (Test Hub tab or Observe page) listing recent
   interactions (status, duration, tokens, environment id) with poll/cancel buttons and the final output.
6. **Tests**: mock upstream (create → in_progress → completed; failed; requires_action; cancel), passthrough routes,
   wrapper non-stream + stream, unsupported-param stripping, key affinity for polls.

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
Done token: `DONE antigravity`
