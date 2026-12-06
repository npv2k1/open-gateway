# Task: Gemini Live Transcribe STT (finish + land on latest main)

Worktree: `/work/workspace/apps/og-live-transcribe` (branch `feat/gemini-live-transcribe`, base = latest main 2bc86f1).

## Context
An earlier, UNCOMMITTED implementation exists in `/work/workspace/apps/open-gateway-stt-live-transcribe`
(base c8a6f86, 19 commits behind main). Do NOT modify that worktree; read it with
`git -C /work/workspace/apps/open-gateway-stt-live-transcribe diff` and port it here.

It adds: `TaskAdapter::GeminiLiveTranscribeStt` (dedicated realtime transcription model
`gemini-3.5-transcribe-live`), the native WS bridge in `src/tasks/realtime.rs` reusing
`crate::live::upstream::connect_and_setup`, catalog provider "Gemini Live Transcribe", UI meta, tests.

## Do
1. Port the diff onto current main, resolving conflicts with code that landed since (live gateway, live playground,
   night-shift bundle: response cache, alerts, doctor, arena, forecast).
2. Make sure: STT gateway `WS .../audio/stream` and `WS /v1/tasks/<id>/stream` work with the new adapter; non-WS
   call returns the clear 400; key failover/cooldown and usage logging work like `gemini_live_stt`.
3. Live Playground / Test Hub: if there is a realtime STT tester, make the new adapter selectable.
4. Tests: integration test with a mock Gemini Live WS upstream proving transcript frames reach the client.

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
Done token: `DONE live-transcribe`
