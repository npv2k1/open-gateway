# Task: TTS providers — Edge TTS and Google Cloud TTS

Worktree: `/work/workspace/apps/og-tts` (branch `feat/tts-edge-google`, base latest main).

## Goal
Two new TTS adapters usable everywhere TTS already works (task gateway, `/v1/audio/speech` OpenAI shorthand,
combos/failover, usage logs, Test Hub), next to existing `OpenaiTts`, `ElevenlabsTts`, `GeminiTts`
(`src/config/mod.rs` `TaskAdapter`, `src/tasks/mod.rs`).

## 1. Edge TTS (`edge_tts`, no API key)
- Microsoft Edge "Read Aloud" WebSocket:
  `wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1?TrustedClientToken=6A5AA1D4EAFF4E9FB37E23D68491D6F4&Sec-MS-GEC=<token>&Sec-MS-GEC-Version=1-<chromium version>&ConnectionId=<uuid>`
  Implement the protocol as the `edge-tts` Python project does (speech.config message, SSML message with voice /
  rate / pitch / volume, read `Path:audio` binary frames until `Path:turn.end`, Sec-MS-GEC = SHA256 of
  ticks-rounded-to-5-min + token, uppercase hex; clock-skew retry on 403). Required headers (Origin
  `chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold`, User-Agent Edge). Make the Chromium version a config value.
- Voices: `https://speech.platform.bing.com/consumer/speech/synthesize/readaloud/voices/list?trustedclienttoken=...`
  → expose for the UI voice picker (cache it).
- Map OpenAI `/v1/audio/speech`: `input`, `voice` (Edge voice name like `vi-VN-HoaiMyNeural`; map OpenAI voice
  names alloy/echo/... to sensible defaults), `speed` → rate, `response_format` mp3 (native
  `audio-24khz-48kbitrate-mono-mp3`); other formats → 400 with a clear message unless trivial.
- Long input: split into SSML-safe chunks (escape XML), concatenate MP3.
- Catalog: mark "unofficial / no SLA" in the description. No key → key balancer must allow keyless provider.

## 2. Google Cloud Text-to-Speech (`google_tts`, API key)
- `POST https://texttospeech.googleapis.com/v1/text:synthesize` with `x-goog-api-key` header; body
  `{"input":{"text"|"ssml"}, "voice":{"languageCode","name"}, "audioConfig":{"audioEncoding":"MP3"|"OGG_OPUS"|"LINEAR16","speakingRate"}}`
  → base64 `audioContent`. Voices: `GET https://texttospeech.googleapis.com/v1/voices`.
- Map OpenAI speech request (voice name → `name` + derive `languageCode` from it; response_format mp3/opus/wav).
- Input limit 5000 bytes per request → chunk.
- Pricing per character in catalog if the pricing model supports it; usage logs record characters.

## Both
- Catalog entries + UI (provider presets, voice picker in Test Hub TTS tester), docs examples.
- Tests: unit (SSML escaping, chunking, Sec-MS-GEC generation with fixed clock, voice mapping), integration with
  mock upstreams (a local WS server for Edge, HTTP mock for Google) through `/v1/audio/speech`.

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
Done token: `DONE tts`
