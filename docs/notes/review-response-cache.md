# Response Cache review

Implemented opt-in exact and semantic caching for OpenAI-compatible chat completions on LLM combos. The setting uses the existing gateway config reload path. Disabled combos perform no cache database operations.

## What changed

- `src/config/` and `src/gateways/mod.rs` load and validate the cache policy for each LLM combo. A semantic policy must reference an enabled embedding gateway and combo.
- `src/llm/response_cache.rs`, `src/llm/mod.rs`, and `src/llm/streaming.rs` look up completions after authentication and ACL checks. Exact keys use SHA-256 over canonical chat fields and the gateway, combo, and caller scope. Semantic lookup embeds only the last user message, compares vectors from the same conversation context, and skips image and audio requests. Cache hits generate fresh completion IDs and timestamps. Streaming hits use SSE, and completed streaming misses reuse the existing stream capture parser to assemble a cache entry.
- `src/storage/response_cache.rs` adds the SQLite entries, lifetime counters, and rolling 24-hour statistics. Entry writes enforce TTL and per-combo eviction. Usage and live logs record cache hits with provider `cache`, zero billed chat tokens and cost, and the estimated `saved_cost_usd`.
- `src/ui/response_cache.rs` adds authenticated stats, search, deletion, and purge endpoints under the existing UI base path. **Observe → Response Cache** shows the statistics and searchable prompt previews. The LLM combo editor includes the cache policy controls.

## How to test

Enable caching on an existing LLM combo with mock providers.

```toml
[[gateways.llm.combos]]
id = "cached-chat"
targets = [{ provider = "mock", model = "mock-chat" }]
cache = { enabled = true, ttl_secs = 3600, max_entries = 5000 }
```

For semantic matching, set `semantic = true`, `embedding_gateway`, and `embedding_combo` in the cache table. The default cosine threshold is `0.95`. Send the same `temperature: 0` request twice to the LLM gateway's `/chat/completions` endpoint. The second request returns `x-og-cache: hit`. A matching text variant can return `semantic-hit` and `x-og-cache-similarity`. Use `x-og-cache: bypass` to skip reads and writes or `x-og-cache: refresh` to skip reads and store a new successful completion.

The integration test `response_cache_exact_semantic_bypass_ttl_streaming_and_admin` uses an in-memory database and mock chat and embedding upstreams. It covers cache headers, exact and semantic lookup, isolation by system prompt, refresh, TTL, streaming replay and assembly, partial stream rejection, usage savings, and authenticated admin operations. Unit tests cover canonicalization, cosine, and SSE with tool-call fragments.

## Known limits

- The cache applies to the OpenAI-compatible chat ingress. Each virtual key has its own cache scope. Anonymous traffic shares an anonymous scope when authentication is disabled.
- Explicit positive temperatures bypass caching unless `allow_nonzero_temperature` is true. Requests that omit temperature keep their upstream default and are eligible. Use `temperature: 0` for deterministic requests.
- Savings are based on the original chat completion's reported usage and configured pricing. Streaming providers may omit usage. Semantic embedding calls have their own usage records and are excluded from the gross chat savings estimate.
- Completions larger than 2 MiB, incomplete streams, and responses with audio output bypass storage. Purge removes active entries and retains historical counters. Concurrent requests already in progress can populate the cache after a purge.

## Verification

- `cargo fmt` and `cargo fmt -- --check` passed.
- `cargo clippy --offline -- -D warnings` passed.
- `cargo test --offline --no-fail-fast` passed all 210 tests. The mock upstreams used ephemeral localhost ports above 18300.
- `bun test` passed all 59 web tests. `bun ./node_modules/typescript/bin/tsc --noEmit` passed.
- Bun 1.4.5 stopped the esbuild service while loading the Vite config. Running the same Vite build with Node 24 passed and reported a chunk size warning.
