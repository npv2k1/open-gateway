# Task: Search grounding + provider-native tools injection

Worktree: `/work/workspace/apps/og-native-tools` (branch `feat/native-tools-grounding`, base latest main).

## Goal
Clients using the OpenAI-compatible API get web-search grounding and other provider-native (server-side) tools
from any provider that supports them, and the owner can turn native tools on by default per provider / combo target.

## Scope
1. **Capability matrix** (code, one place, e.g. `src/llm/native_tools.rs`): per provider format which native tools
   exist and how they are encoded upstream. At least:
   - Gemini (`generateContent`, incl. Code Assist / gemini_cli where the upstream accepts it):
     `google_search` → `{"googleSearch": {}}`, `url_context` → `{"urlContext": {}}`,
     `code_execution` → `{"codeExecution": {}}` in `tools`.
   - OpenAI-compatible upstreams: `web_search` only where the upstream supports it (e.g. `web_search_options` for
     search-capable chat models); otherwise unsupported.
   - Anthropic format (if the gateway has it): `web_search` → server tool `{"type":"web_search_20250305", "name":"web_search"}`.
   - Unknown/unsupported → skipped (never sent), with a debug log.
2. **Request-level** (OpenAI chat completions in): accept `tools: [{"type":"web_search"}]`,
   `{"type":"google_search"}`, `{"type":"url_context"}`, `{"type":"code_execution"}` and `web_search_options`,
   mixed with normal function tools; translate in `src/llm/translate.rs` to the target format. Unsupported on the
   chosen target → skip it (do not 400) and add response header `x-og-native-tools-skipped: <names>`.
   Check whether the upstream allows native + function tools together; if not, document and pick a safe behavior.
3. **Default injection**: config `native_tools = ["google_search", "url_context"]` on provider and on combo target
   (target overrides provider; `[]` disables). Injected only when supported; request-level tools win.
4. **Grounding in responses**: Gemini `groundingMetadata` (+ `urlContextMetadata`) → OpenAI message `annotations`
   (`type: "url_citation"`, url, title, start/end index when available) and raw passthrough under an extension
   field (e.g. `grounding_metadata`). Streaming: attach on the final chunk. Code execution parts → append
   readable text (code + result) to content.
5. **Usage**: count grounded requests / native tool calls in usage logs if cheap (a column or JSON meta) so cost can
   be added later; document.
6. **UI**: provider editor + combo target editor: "Native tools" multi-select showing only supported tools for the
   format; Playground: toggles for web search / url context / code execution.
7. **Tests**: translation unit tests (each tool, mixed with functions, unsupported skip), grounding → annotations
   mapping (non-stream + stream), injection precedence, integration test with mock Gemini upstream.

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
Done token: `DONE native-tools`
