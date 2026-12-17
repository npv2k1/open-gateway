# Task: System-wide request/response logging switch

Worktree: `/work/workspace/apps/og-capture-global` (branch `feat/capture-global`, base latest main).
Requested by Nguyên (2026-12-07): "Log có thể bật toàn hệ thống tự log request response lại."

## Today
`src/capture/` already records ingress/attempt request+response when `[capture] enabled = true` (no rules = all) or a
time-limited capture session (≤60 min) is active. There is no simple global switch in the UI and some traffic
types bypass capture.

## Do
1. **Global switch**: Settings page (or Captures page header) toggle "Log all requests & responses" bound to
   `[capture].enabled` with options: include stream chunks, include binary (audio/images, size-capped), only errors,
   retention days, max storage MB, max body KB. Applies hot (no restart) via the existing config save flow
   (`update_config`). Show current storage used and a "Purge all" button (confirm dialog).
2. **Coverage**: make sure every traffic type is captured when the switch is on, with one capture record per
   client request plus upstream attempts:
   - chat/completions, responses, messages, embeddings (check existing),
   - task gateways: TTS, STT, image, rerank, decision (`src/tasks/`),
   - Antigravity interactions (`src/llm/interactions.rs`): create/get/cancel,
   - Split mode: parent + child calls linked by `split_parent_id`,
   - MCP gateway tool calls (`src/mcp/`),
   - live WebSocket sessions (`src/live/`): one capture per session with metadata frames as parts; text frames
     included; audio/video frames only when include_binary is on (store byte counts otherwise).
   Add a "type" column/filter (chat, embedding, tts, stt, live, agent, mcp, …) to CapturesPage.
3. **Safety**: redaction stays on (headers, JSON paths, patterns) for every path; queue overflow drops records
   (counter + metric) instead of blocking requests; body cap respected for streams; cleanup job enforces retention
   and storage cap.
4. Keep capture sessions working; when global is on, the Captures page says so.

## Tests
Integration tests with mock upstreams proving capture rows for each traffic type above with the switch on, none
with it off, redaction applied, binary excluded by default, hot toggle without restart.

Done token: `DONE capture-global`

## Rules (all night-3 tasks)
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
