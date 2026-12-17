# Gemini Live Transcribe review

The port adds the `gemini_live_transcribe_stt` provider format and task adapter on main base `2bc86f1`. The STT gateway and legacy task WebSockets use the shared Gemini connector, wait for `setupComplete`, and use the existing native STT key, target cooldown, quota, and usage paths. JSON frames in both WebSocket encodings map interim hypotheses to `partial` events and finalized segments to `final` events. A `flush` sends an upstream end-of-audio signal and emits `flushed` while the final transcript arrives asynchronously. See the [Gemini Live Transcribe protocol](https://aistudio.google.com/docs/live-api/live-transcribe).

The provider and model are available in the STT catalog and preset picker. The STT Playground is a file-upload tester. Live Playground uses the raw Gemini Live gateway, which has a separate client protocol.

## Configure

```toml
[gateways.stt]
kind = "stt"
path = "/stt/v1"

[gateways.stt.providers.gemini-transcribe]
format = "gemini_live_transcribe_stt"
base_url = "https://generativelanguage.googleapis.com"
api_key = "$GEMINI_API_KEY"

[[gateways.stt.combos]]
id = "dictation"
targets = [{ provider = "gemini-transcribe", model = "gemini-3.5-transcribe-live" }]
```

## Call

Check the error from a non-WebSocket request using a local gateway on port 18800. Omit the Authorization header if local authentication is disabled.

```sh
curl -i 'http://127.0.0.1:18800/stt/v1/audio/transcriptions' \
  -H "Authorization: Bearer ${OG_TOKEN}" \
  -H 'Content-Type: application/json' \
  -d '{"model":"dictation","audio_base64":"AID/fw==","format":"wav"}'
```

Connect a WebSocket client to either URL with the same Authorization header.

- `ws://127.0.0.1:18800/stt/v1/audio/stream?model=dictation&language=vi-VN`
- `ws://127.0.0.1:18800/v1/tasks/dictation/stream?language=vi-VN`

Wait for `ready`, then send raw mono 16 kHz signed little-endian PCM as binary frames. Send `{"type":"flush"}` as a text frame and keep reading for `final`. Replace the displayed interim text on every `partial` event and append each finalized segment. Omit `language` to use upstream language detection.

## Limits

The adapter uses VERBATIM mode and defaults to 16 kHz PCM. Clients supply PCM at the declared sample rate. A healthy connection emits `ready` only after upstream setup. Key and target failover run during setup. An interrupted stream requires a fresh client connection. Per-session usage follows the existing native STT duration-based path.

## Verification

The local mock exercises a rejected API key, upstream setup rejection and timeout, successful fallback, binary setup and interim events, final text after flush, both routes, the HTTP 400, and usage records.

- `cargo fmt -- --check` and all 236 Rust tests passed.
- Strict Clippy passed for the library, binaries, and gateway integration test. The all-target run reported eight existing lints in `tests/phase_g_capture.rs` for default-field reassignment and redundant borrows.
- All 60 web tests, TypeScript, and the Node Vite build passed. Vite emitted its bundle-size warning.
