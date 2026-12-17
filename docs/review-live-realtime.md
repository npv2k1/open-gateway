# Live Realtime review

Live gateway clients can open `GET {live-prefix}/realtime?model=<combo-or-alias>` or use the SDK alias `GET /v1/realtime?model=<combo-or-alias>`. The gateway uses the default enabled Live group for the alias. The existing `{live-prefix}/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent` and `/v1/live` continue to speak the Gemini-native protocol.

The WebSocket upgrade checks gateway and model access and reserves a Live session slot. It accepts an Authorization header, a Live query credential, or the browser's `openai-insecure-api-key.<key>` subprotocol. Only the `realtime` subprotocol is returned. The gateway tries the combo's ordered targets and eligible provider keys before setup completes, within its configured retry budget. The selected upstream stays fixed for the session.

The Live Playground defaults to **OpenAI Realtime (standard)** and captures 24 kHz PCM for that protocol. Switch to **Gemini native** for the native setup, 16 kHz microphone stream, camera, or screen sharing. The Live group's Quick Start section includes a copyable browser WebSocket snippet.

## Configuration

```toml
[gateways.live]
kind = "live"
path = "/live/v1"
default = true
enabled = true

[gateways.live.providers.gemini]
format = "gemini"
base_url = "https://generativelanguage.googleapis.com"
api_key = "$GEMINI_API_KEY"

[gateways.live.providers.openai]
format = "openai"
base_url = "https://api.openai.com/v1"
api_key = "$OPENAI_API_KEY"

[[gateways.live.combos]]
id = "voice"
aliases = ["assistant"]
strategy = "priority"
max_retries = 1

[[gateways.live.combos.targets]]
provider = "gemini"
model = "gemini-4-live"
priority = 1

[[gateways.live.combos.targets]]
provider = "openai"
model = "gpt-realtime"
priority = 2
```

For Azure GA use `format = "openai"`, an HTTPS or WSS `base_url` ending in `/openai/v1`, and the deployment name as the target model. Azure hostnames use the `api-key` header for API keys and Bearer authorization for OAuth. A custom gateway hostname can set the header with `header_name = "api-key"` on its key pool. OpenAI-compatible endpoints can provide a full `/realtime` WebSocket URL instead. [Azure Realtime WebSocket configuration](https://learn.microsoft.com/en-us/azure/foundry/openai/how-to/realtime-audio-websockets)

## API examples

Check the model and credential at upgrade time. An authorized request returns HTTP 101. This curl command exits after two seconds because it performs only the handshake.

```sh
curl --http1.1 --include --max-time 2 \
  -H "Authorization: Bearer ${OG_VIRTUAL_KEY}" \
  -H 'Connection: Upgrade' -H 'Upgrade: websocket' \
  -H 'Sec-WebSocket-Version: 13' \
  -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' \
  'http://127.0.0.1:18800/v1/realtime?model=voice'
```

Send a text turn with a WebSocket client.

```js
const ws = new WebSocket('ws://127.0.0.1:18800/live/v1/realtime?model=voice', [
  'realtime',
  'openai-insecure-api-key.YOUR_VIRTUAL_KEY',
]);
const send = (event) => ws.send(JSON.stringify(event));
ws.onopen = () => send({
  type: 'session.update',
  session: { type: 'realtime', output_modalities: ['audio'], instructions: 'Respond briefly.' },
});
ws.onmessage = ({ data }) => {
  const event = JSON.parse(data);
  if (event.type === 'session.updated') {
    send({
      type: 'conversation.item.create',
      item: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'Hello!' }] },
    });
    send({ type: 'response.create' });
  }
  if (event.type === 'response.output_audio.delta') {
    // Decode event.delta as base64 PCM16LE and pass it to your audio player at 24 kHz.
  }
};
```

## Adapter mapping

| Realtime event | Gemini behavior | OpenAI behavior |
| --- | --- | --- |
| `session.update` | First update builds setup with instructions, voice, modality, PCM settings, transcription, function declarations, and activity detection. `setupComplete` yields `session.updated`. A later change receives an error. | Forward GA event and pin any session model field to the target deployment. |
| `input_audio_buffer.append` | Resample 24 kHz PCM16LE to 16 kHz. Automatic detection streams immediately. Manual detection buffers up to 30 seconds. | Forward and measure the input audio. |
| `input_audio_buffer.commit` / `clear` | Commit in automatic mode sends `audioStreamEnd`. Manual commit creates an audio item and holds it for `response.create`. Clear discards pending manual audio. | Forward. |
| `conversation.item.create` | Stage text for the next turn, or send the matching `toolResponse` for a function result. | Forward. |
| `response.create` | Flush pending text with `clientContent.turnComplete`, or use live text input on Gemini 3.1 Flash Live. Manual audio sends an activity start, PCM chunks, and activity end. Gemini continues automatically after receiving all requested tool results. | Forward. |
| `response.cancel` | Emit a cancelled `response.done` and suppress the remainder until Gemini completes that turn. | Forward. |
| Model turn and transcription | Emit response and item lifecycle events, audio and text deltas, and input/output transcription events. An interruption emits `input_audio_buffer.speech_started` and cancels the active client response. | Forward GA events, including `rate_limits.updated` when sent. |
| Gemini `toolCall` / `turnComplete` | Function call items carry their arguments and call IDs. The turn emits `response.done` with available usage. | Forward `response.done` and count upstream usage. |
| Gemini `goAway` | Use the latest safe resumption handle on the same provider and key when available. | OpenAI owns the connection lifecycle. |

The relay in `src/live/realtime/mod.rs` owns transport, limits, routing and accounting. A new provider implements the `Adapter` JSON translation methods and plugs its connector and setup handshake into the same relay. [OpenAI GA client events](https://developers.openai.com/api/reference/resources/realtime/client-events) · [OpenAI GA server events](https://developers.openai.com/api/reference/resources/realtime/server-events) · [Gemini Live WebSockets](https://aistudio.google.com/api-reference/live)

## Usage and limits

- One `live` usage row is written for each established session. It includes the requested model or alias, selected provider/model, key label, fallback count, session and setup durations, status, upstream tokens, and input/output audio seconds. Two nullable columns preserve existing rows and appear in JSON and CSV. Audio duration measures wire media and can differ from billable provider audio. No audio, transcript, setup payload, or function arguments are persisted.
- Gemini translates the listed event subset. Model-specific voice and output modality availability still applies. Use `audio.input.turn_detection: null` for explicit audio commit and generation. Automatic VAD already sends input upstream, so a subsequent clear cannot recall audio. Gemini's transcription engine is upstream-defined even when the OpenAI transcription object specifies an OpenAI model name.
- Explicit Gemini cancellation stops client delivery. Gemini has no equivalent standalone upstream cancellation event, so upstream work may continue until that turn ends. Gemini has no GA rate-limit payload to translate. Video capture uses the Gemini-native Playground mode.
- Resumption is best-effort at a safe checkpoint. Any subsequent outbound frame invalidates that checkpoint. Without a safe handle, the gateway closes and the client can start a new session. Switching providers and replaying client content after establishment would lose state or repeat work.
- The OpenAI adapter expects the GA event schema. A legacy Azure URL can use `api-version` and the `deployment` parameter for connection routing, with GA events still required upstream.

## Verification

- `cargo fmt`, `cargo fmt -- --check`, and `cargo clippy --offline --all-targets -- -D warnings` passed. Strict Clippy also required fixture initializer and needless-borrow cleanup in the existing capture integration tests.
- `cargo test --offline --no-fail-fast` passed all 270 tests with debug info disabled. The mock listeners used `127.0.0.1` ports 18800–18899. A local test runner in the build directory mapped legacy port-zero binds into that range.
- Gemini mock coverage includes setup, PCM resampling, transcription, text turns, tool results, cancellation, resumption, failed-target failover, usage, and payload-free logs. The OpenAI-compatible mock covers the SDK alias, browser protocol and model authorization, deployment and key rewriting, and GA event passthrough. The Gemini-native regression suite also passed.
- All 64 web tests and the TypeScript check passed. Vite built successfully with a bundle-size warning.
