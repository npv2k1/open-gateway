# Review: Edge TTS & Google Cloud TTS (`feat/tts-edge-google`)

## Summary of Changes

1. **Config & Provider Formats (`src/config/mod.rs`, `src/config/gateways.rs`, `src/config/migration.rs`, `src/doctor/static_checks.rs`)**
   - Added `edge_tts` and `google_tts` to `TaskAdapter` and `GatewayProviderFormat`, plus `GatewayKind::Tts::valid_formats()`.
   - Added optional `chromium_version` on `GatewayProviderConfig`, forwarded into task target `static_params`.
   - Defaulted empty `base_url` to `https://speech.platform.bing.com` (`edge_tts`) and `https://texttospeech.googleapis.com` (`google_tts`); allowed `ws://`/`wss://` URLs on `edge_tts` during validation.
   - Exempted keyless `edge_tts` providers from Doctor `no_keys` errors while keeping Doctor quiet on valid keyless setups.

2. **Edge TTS Adapter (`src/tasks/edge_tts.rs`)**
   - Implements Microsoft Edge Read Aloud WebSocket synthesis (`wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1`) with `Sec-MS-GEC` SHA-256 token generation (Windows FILETIME ticks rounded to 5 minutes + `TRUSTED_CLIENT_TOKEN`, uppercase hex), `Sec-MS-GEC-Version=1-<chromium_version>`, `Origin`, and `User-Agent`.
   - Handles HTTP `403` clock skew by parsing the upstream `Date` header, adjusting `EDGE_CLOCK_SKEW_SECS`, and retrying the handshake once.
   - Escapes XML control characters/entities for SSML, maps OpenAI voices (`alloy`, `echo`, etc.) to neural defaults while passing through native Edge voices (e.g. `vi-VN-HoaiMyNeural`), converts numeric `speed` to SSML `rate` (`+25%`, `-20%`), chunks long text safely under 3,000 escaped bytes per WS turn, and concatenates MP3 frames.
   - Rejects non-`mp3` `response_format` values with HTTP `400` (`AdapterFailureKind::ClientInvalid`).
   - Fetches and caches `voices/list` in memory for 1 hour per base URL.

3. **Google Cloud TTS Adapter (`src/tasks/google_tts.rs`)**
   - Implements Google Cloud Text-to-Speech v1 `POST /v1/text:synthesize` with `x-goog-api-key` auth (and OAuth/pool header/query-key compatibility via `ResolvedProviderKey`).
   - Supports plain text and `<speak>` SSML input, maps OpenAI voices or uses native voice IDs (deriving BCP-47 `languageCode`, e.g., `vi-VN` from `vi-VN-Wavenet-A`), maps `mp3`/`opus`/`wav` to `MP3`/`OGG_OPUS`/`LINEAR16`, chunks plain text under 4,500 UTF-8 bytes per request (capped well below Google's 5,000-byte limit), and stitches multi-chunk WAV RIFF/WAVE headers + sizes cleanly.
   - Fetches and caches `GET /v1/voices` for 1 hour.

4. **Task Execution, Usage Logs, Cost & Catalog (`src/tasks/mod.rs`, `src/llm/catalog.rs`)**
   - Recorded input characters in `prompt_tokens` / `total_tokens` in usage logs for `TaskType::TextToAudio`.
   - Supported per-character pricing in `compute_task_unit_cost` / `TaskGateway::new_for_gateway` using explicit `unit_cost`, `input_cost_per_million / 1_000_000.0`, or built-in catalog pricing (`lookup_model_pricing`).
   - Added `edge-tts` (`requires_api_key = false`, marked `unofficial / no SLA`) and `google-tts` (per-1M-char Neural2/WaveNet/Standard/Chirp3-HD pricing) to `builtin_provider_catalog()`.

5. **UI Backend & Frontend (`src/ui/mod.rs`, `web/src/`)**
   - Added `GET {ui.path}/api/gateways/:gw/voices?combo=<id>&provider=<name>&refresh=<bool>` returning normalized cached voice lists (`TtsVoiceInfo`) for Edge, Google, OpenAI, and Gemini TTS providers.
   - Updated catalog presets/filters (`web/src/lib/gatewayMeta.ts`, `web/src/types.ts`, `web/src/lib/api.ts`), added optional `chromium_version` input + keyless note in `GatewayGroupPage.tsx`, and added a Voice picker (`datalist` + Refresh), Format selector (`mp3`/`opus`/`wav`), and Speed input (`0.25..4.0`) in `PlaygroundPage.tsx`.

## Config Example (`open-gateway.toml`)

```toml
[gateways.tts]
kind = "tts"
path = "/tts/v1"
default = true

[gateways.tts.providers.edge]
format = "edge_tts"
chromium_version = "130.0.2849.68"
# No API key required (unofficial / no SLA)

[gateways.tts.providers.google]
format = "google_tts"
api_key = "$GOOGLE_CLOUD_TTS_API_KEY"

[[gateways.tts.combos]]
id = "tts-default"
strategy = "priority"

[[gateways.tts.combos.targets]]
provider = "edge"
model = "vi-VN-HoaiMyNeural"
priority = 1

[[gateways.tts.combos.targets]]
provider = "google"
model = "vi-VN-Wavenet-A"
priority = 2
```

## API Examples

Synthesize Vietnamese MP3 via Edge TTS (`/tts/v1/audio/speech` or `/v1/audio/speech`):

```bash
curl http://127.0.0.1:18820/v1/audio/speech \
  -H "Authorization: Bearer YOUR_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "tts-default",
    "input": "Xin chào từ Open Gateway!",
    "voice": "vi-VN-HoaiMyNeural",
    "speed": 1.15,
    "response_format": "mp3"
  }' --output speech.mp3
```

Synthesize WAV via Google Cloud TTS and fetch voices:

```bash
curl http://127.0.0.1:18820/tts/v1/audio/speech \
  -H "Authorization: Bearer YOUR_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "tts-default",
    "input": "Google Cloud TTS test audio",
    "voice": "en-US-Neural2-C",
    "response_format": "wav"
  }' --output google.wav

curl "http://127.0.0.1:18820/_gateway/api/gateways/tts/voices?combo=tts-default" \
  -H "Authorization: Bearer YOUR_KEY"
```

## Verification Run

- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo fmt`: passed.
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo clippy --lib --bins --test tts_edge_google_integration -- -D warnings`: passed (0 warnings).
  - Note: running `cargo clippy --all-targets -- -D warnings` hit 8 pre-existing lints inside untouched `tests/phase_g_capture.rs` (`clippy::field_reassign_with_default`, `clippy::needless_borrows_for_generic_args`).
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo test`: all unit tests (`164 passed`) and all integration test suites (including `tests/tts_edge_google_integration.rs`, `2 passed`) passed with 0 failures.
- `cd web && bun test`: `60 passed, 0 failed` (`237 expect()` calls across 7 files, including `edge_tts` / `google_tts` preset tests).
- `cd web && bun ./node_modules/typescript/bin/tsc --noEmit`: passed.
- `cd web && bun ./node_modules/vite/bin/vite.js build`: passed (`dist/index.html`, `dist/assets/index-C6JlBXgF.js`).

## Known Limits & Edge Cases

- **Edge TTS unofficial / no SLA:** Uses Microsoft Edge Read Aloud endpoint (`TrustedClientToken` + `Sec-MS-GEC`); Microsoft may rotate Chromium version requirements (overridable via `chromium_version` on the provider config) or block traffic without notice. Configure a fallback target (e.g. `google_tts`) in production combos.
- **Edge TTS MP3 only:** Requests with `response_format != "mp3"` return HTTP `400` (`ClientInvalid`), which halts combo failover immediately rather than falling back to `google_tts`.
- **Google Cloud TTS SSML limit:** Plain text inputs longer than 4,500 UTF-8 bytes are automatically chunked and stitched, whereas `<speak>` SSML inputs exceeding Google's 5,000-byte limit return HTTP `400` rather than splitting arbitrary SSML markup.
- **Voices cache:** `/_gateway/api/gateways/:gw/voices` caches live Edge and Google voice lists in memory for 1 hour (`?refresh=true` bypasses cache) and returns small static fallback lists with `warnings` if upstream voice discovery is unreachable.
