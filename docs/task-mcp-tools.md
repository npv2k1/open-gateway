# Task: Gateway-side MCP tool loop (server-side agent for any chat request)

Worktree: `/work/workspace/apps/og-mcp-tools` (branch `feat/mcp-tool-loop`, base latest main).
Approved by Nguyên (2026-12-07), plan item B2.

## Goal
A client sends a normal chat request (OpenAI chat, Anthropic messages, and the Responses ingress when it lands)
and the gateway gives the model tools from registered MCP servers (`src/mcp/`, MCP Gateway page), executes the tool
calls itself via `McpGateway::call_tool_on_server`/`call_tool_direct`, feeds results back and loops until a final
answer. The client receives only the final answer (plus optional trace).

## Config / enabling
- Per combo: `mcp_tools = { servers = ["github", "search"], tools = ["allow list, optional"], max_steps = 8,
  step_timeout_seconds = 60, parallel_tool_calls = true, expose_trace = false }`.
- Per request override: `"mcp": {"servers": [...], "max_steps": n}` (stripped before upstream), allowed only if the
  virtual key's policy permits (add `allowed_mcp_servers` to virtual keys; master token unrestricted).
- Client-provided function tools still work: if the model calls a client tool, stop the loop and return the tool
  call to the client as usual (mixed mode).

## Behaviour
- Tool schemas from MCP `tools/list` (cached, namespaced names like the MCP gateway already does), converted to the
  upstream format through the existing translate layer.
- Loop: call model → if tool calls for MCP tools: run them (parallel, bounded), append results → repeat; stop at
  final answer, max_steps (return last answer + `finish_reason: "tool_limit"`), or total deadline.
- Streaming: stream only the final step's tokens; emit optional `x-og-tool-step` SSE comments / trace events when
  `expose_trace`. Non-stream: optional `og_trace` field with steps (tool, args size, duration, ok/error).
- Usage logs: one row per upstream call linked by a parent id (reuse the Split `split_parent_id` pattern or add
  `tool_loop_parent_id`); total cost on the parent. Capture covers each step.
- Safety: tool errors are returned to the model as tool results (not fatal); tool output size cap; never forward
  gateway auth headers to MCP servers beyond what the MCP config defines.

## UI
Combo editor: "MCP tools" section (pick servers/tools, max steps). Playground: toggle "Use MCP tools" + step trace
panel. Usage log detail shows the tool steps.

## Tests
Mock MCP server (JSON-RPC over HTTP/SSE, as existing MCP tests do) + mock LLM upstream that first asks for a tool then
answers: single tool, parallel tools, error tool result, max_steps reached, client tool passthrough (mixed), VK
not allowed → 403, streaming final answer, usage rows linked.

Done token: `DONE mcp-tools`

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
