# Task: Night-3 bundle — merge all reviewed branches into one

Worktree: `/work/workspace/apps/og-night3-bundle` (branch `feat/night-3-bundle`, base origin/main).

Merge (git merge, no squash, keep history) these reviewed, pushed branches in this order:
1. `origin/fix/config-weak-etag`
2. `origin/feat/capture-global`
3. `origin/feat/live-realtime-protocol`  — conflicts expected in `src/live/*` with capture-global
4. `origin/feat/responses-stateful`
5. `origin/feat/mcp-tool-loop`
6. `origin/feat/provider-presets`
(`feat/json-schema-guard` will be merged later as a separate step.)

## Integration work (not just conflict resolution)
- Keep BOTH sides of every conflict. Watch: storage migrations/columns/indexes (captures, llm_responses, usage-log
  columns such as tool-loop parent ids), router registrations, config structs (CaptureConfig, combo `mcp_tools`,
  provider `auth_header`/`auth_prefix`, responses retention), `web/src/types.ts`, Playground format options, tests that
  build struct literals (`CaptureSummary`, configs), catalog counts.
- `tests/phase_g_capture.rs` lint cleanup exists on several branches — keep one clean version.
- **Capture × live realtime**: the new OpenAI Realtime sessions (`src/live/realtime/`) must also be captured like
  Gemini-native live sessions (traffic_type `live`, metadata/text frames, binary only when include_binary), with the
  same redaction (incl. upstream URL keys).
- **Capture × Responses / MCP loop**: Responses requests get traffic_type `responses` (or `chat` with ingress shown);
  MCP loop steps captured and linked.
- **Responses × MCP tool loop**: forward the Responses request's `mcp` object into the normalized chat request so the
  gateway-side tool loop works via `/responses` too (see docs/review-mcp-tools.md "bundle" note); add an integration
  test.
- **Provider presets × live**: if the catalog has live presets, make sure OpenAI `gpt-realtime` / Azure realtime
  presets exist for the live kind or document.
- Run the full suite; fix only integration issues. Write `docs/review-night3-bundle.md` (merge log, conflicts and
  how resolved, integration changes, test counts). Do NOT commit the merge result beyond the merge commits git makes;
  do NOT push.

Done token: `DONE night3-bundle`

## Rules (all night-3 tasks)
- Work ONLY in your worktree. Do NOT push (merge commits are allowed in this bundle task), deploy, touch `/work/workspace/prod`, or use port 18089. The PM
  (Claude, pane 0.0) reviews, commits and pushes. Local runs: 127.0.0.1 ports 18800–18899 only.
- Build with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` (disk). Your worktree has its own `target/`.
- No real keys or secrets in code/tests/logs; tests use mock upstreams (see existing `tests/*_integration.rs`).
- Coding: minimal change, reuse existing helpers (translate.rs, tasks adapters, catalog, key balancer, usage logs),
  no over-engineering, state edge cases explicitly in the review doc.
- Before finishing run: `cargo fmt`, `cargo clippy --all-targets -- -D warnings` (must be clean after merging), `cargo test`, `cd web && bun test`,
  `bun ./node_modules/typescript/bin/tsc --noEmit`, `node ./node_modules/vite/bin/vite.js build`.
  (Run `bun install` in `web/` first if `node_modules` is missing.)
- Write `docs/review-<task>.md` (what changed, config examples, API examples with curl, tests, known limits), then
  print the done token on its own line.
