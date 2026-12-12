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

## Antigravity merge

The reviewed Antigravity commit `4db4d16` follows the first four feature merges on `feat/night-2-bundle`.

- Provider configuration and the editor retain Edge and Google TTS defaults, native tool settings, and the Interactions endpoint, revision, and polling fields. Live Transcribe and Antigravity remain separate catalog presets. The catalog integrity test now expects 29 providers.
- Both TTS voice discovery and Agents list, detail, poll, and cancel APIs remain registered. The Agents sidebar entry opens `/observe/agents`, and `/agents` resolves to the same page.
- Storage initializes the separate `agent_interactions` table and upgrades its `caller_key_id` field independently. The Interactions adapter inserts terminal usage into the existing usage table. Capture ID, saved cost, and grounding still use result indexes 24, 25, and 26 in the shared usage decoder. Split parent links remain derived from request IDs. Agent usage uses interaction IDs and keeps grounding details in the raw agent output.
- Split rejects a referenced stage with any enabled Antigravity target, including a regular Gemini provider serving an `antigravity-*` model and a combo that mixes ordinary and agent targets. The editor filters those combos. Internal Split routing also skips Antigravity on the execution path, including when a helper route is chosen during a stage. Antigravity background interactions need their own polling, cancellation, and usage lifecycle.
- OpenAI-format Antigravity requests retain Interactions tool passthrough and function-tool translation. The generic `web_search` tool and `web_search_options` request search through a single `google_search` declaration, alongside tools in `antigravity.tools`. Provider and target native-tool defaults continue to drive ordinary chat requests. Agent tools are selected by the request. Stateful Antigravity routes bypass the response cache.

### Antigravity verification

The mock coverage checks the Agents routes, ownership and key affinity, cancellation and polling, native tool translation, terminal usage, and the Split restriction for both Interactions providers and prefixed Gemini models. Existing Split and ordinary native-tool tests continue to exercise their shared cache and grounding behavior.

- `cargo build --offline`, `cargo fmt -- --check`, and `cargo clippy --offline -- -D warnings` passed.
- `cargo test --offline --no-fail-fast` passed all 265 Rust tests.
- All 63 web tests and the TypeScript check passed. The Node Vite production build passed with a bundle-size warning.
