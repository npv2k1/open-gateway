# Task: One standard live protocol for every provider (OpenAI Realtime as the common wire format)

Worktree: `/work/workspace/apps/og-live-realtime` (branch `feat/live-realtime-protocol`, base latest main).
Decision by Nguyên (2026-12-07): "Làm 1 giao thức live chuẩn có thể dùng chung nhiều nền tảng".

## Goal
Clients speak ONE protocol to the gateway — the OpenAI Realtime WebSocket protocol (GA event schema) — and the
gateway routes the session through a `live` combo to any provider, translating events in both directions.
Existing Gemini-native passthrough (`src/live/`, `.../BidiGenerateContent`) must keep working unchanged.

## Endpoint
- `GET {live prefix}/realtime?model=<combo|alias>` and alias `GET /v1/realtime?model=...` (OpenAI SDK default URL).
  Today `{prefix}/realtime` is a Gemini passthrough alias: move that to the new protocol (Gemini native stays on the
  BidiGenerateContent path). Auth exactly as live routes do now (Authorization / `?key=` / subprotocol
  `openai-insecure-api-key.<key>` used by browsers), plus `allowed_gateways`/`allowed_models`, session limits.
- Reuse `LiveSessionTracker`, combo resolution, target/key failover before the session is established.

## Upstream adapters (trait, one file each under `src/live/realtime/`)
1. `gemini` (Gemini Live API): translate OpenAI events ⇄ Gemini `BidiGenerateContent` messages:
   - `session.update` (instructions, voice, modalities, input/output audio format, tools, turn_detection,
     input_audio_transcription) → Gemini `setup` (systemInstruction, speechConfig, responseModalities,
     tools.functionDeclarations, realtimeInputConfig automaticActivityDetection, inputAudioTranscription/outputAudioTranscription).
     Changes after setup that Gemini cannot apply live → send `error` event, don't crash.
   - `input_audio_buffer.append` (base64 pcm16 24 kHz) → resample to 16 kHz → `realtimeInput.audio`.
     `input_audio_buffer.commit`/`clear`, `conversation.item.create` (text / function_call_output) →
     `clientContent` / `toolResponse`. `response.create` → turnComplete-triggered generation. `response.cancel`.
   - Server: `serverContent.modelTurn` audio (24 kHz pcm) → `response.output_audio.delta`; text →
     `response.output_text.delta`; transcriptions → `conversation.item.input_audio_transcription.delta/completed`
     and `response.output_audio_transcript.delta`; `interrupted` → `input_audio_buffer.speech_started`;
     `turnComplete` → `response.done` with usage from `usageMetadata`; `toolCall` → function_call items +
     `response.function_call_arguments.done`; `goAway`/resumption handled internally (transparent resume if cheap).
   - Emit `session.created` / `session.updated`, `response.created`, `response.output_item.added/done`,
     `rate_limits.updated` where sensible. Unknown events → `error` with `type: invalid_request_error`.
2. `openai` (OpenAI Realtime / Azure-compatible base_url): near-passthrough; rewrite model, auth header, keep events.
3. Leave a clear extension point for more adapters; document the mapping table in the review doc.

## Usage, logs
- Write a usage log row at session end (model, target, durations, audio in/out seconds, tokens from upstream usage,
  status), same table/kind as live sessions now. Never log audio or transcript (capture task handles opt-in).

## UI
- Live Playground: add a protocol switch "OpenAI Realtime (standard)" / "Gemini native", default standard.
- Show the client snippet (OpenAI SDK / plain WebSocket) for the standard endpoint on the live group page.

## Tests
- Mock upstream Gemini Live WS + mock OpenAI Realtime WS; integration tests for: session.update→setup,
  audio append/resample, text turn, audio deltas, transcription events, tool call round trip, cancel, error on
  unknown event, failover to second target on connect failure, auth/allowed_models rejection.
- Unit tests for the 24k↔16k resampler and event mappers.

Done token: `DONE live-realtime`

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
