# Night 2 bundle review

The bundle starts at main `2bc86f1` on `feat/night-2-bundle`. The reviewed commits were merged in this order.

| Feature | Source commit | Conflict resolution |
| --- | --- | --- |
| Gemini Live Transcribe | `794e599` | Clean merge. The streaming adapter, catalog preset, and integration test are included. |
| Native Tools and grounding | `3b2da1e` | Both feature branches appended a test to `tests/gateway_groups_integration.rs`. Kept the Live Transcribe and Native Tools tests as separate test functions. |
| Edge and Google Cloud TTS | `3e35569` | Kept both `native_tools` and Edge TTS's `chromium_version` on provider configuration and migration. The built-in catalog retains all three added providers and its integrity test expects 28 entries. |
| Split Job | `b85e8e2` | Combined the chat router's cache guards, kept the independent integration tests, and kept both the Native Tools controls and Split stage editor. Playground preserves citations and the Split report together, including SSE events with metadata but no text. The usage type carries both `grounded` and `split_parent_id`. |

## Integration behavior

- Split stages use ordinary chat routing and inherit the selected target's native tool defaults. A planner that needs plain JSON can suppress inherited tools with `native_tools = []` on its targets. Split workers strip request-level tool declarations from section prompts. The final aggregator or direct fallback receives the caller's request-level tool declarations.
- Split children bypass the response cache, including when caching is enabled on the stage combo. The parent also bypasses lookup and storage when an applicable stage may use native tools. If an upstream returns grounding unexpectedly during a cache miss, the grounded child suppresses the parent write. An ordinary successful Split pipeline remains cacheable.
- Grounding is recorded on the stage that returned it. The synthetic Split parent remains ungrounded so it does not duplicate child evidence. The paginated and export usage queries project the same columns, including capture ID at index 24, saved cost at 25, and grounding at 26. The parent link is decoded from the child request ID, so it adds no column or index shift.
- The combined mock test covers inherited Google Search on a Split worker, a planner override, parent lookup bypass, write suppression for unexpected grounding, repeated upstream calls, and grounded child rows reached through the parent filter. Separate tests cover Live Transcribe streaming, TTS request formats and failover, native grounding over SSE, and ordered Split streaming.

## Verification

Each of the four merge checkpoints passed `cargo build --offline` with dev and test debug info disabled.

- `cargo fmt -- --check` and `cargo clippy --offline -- -D warnings` passed.
- `cargo test --offline --no-fail-fast` passed all 257 Rust tests.
- All 62 web tests and the TypeScript check passed. The Node Vite production build passed with a bundle-size warning.
