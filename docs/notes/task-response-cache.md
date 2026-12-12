# Task: Response Cache (exact + semantic) for LLM combos

Worktree: `/work/workspace/apps/open-gateway-response-cache` (branch `feat/response-cache`). Work ONLY here.

## Goal
Identical (or near-identical) chat requests to the same combo are answered from a cache instead of calling the
upstream again. Saves money and latency; the UI shows how much was saved.

## Scope
1. **Config** (per LLM combo, opt-in, hot-reloadable): on `[[gateways.<id>.combos]]` add
   ```toml
   [gateways.llm.combos.cache]          # (inline table on the combo)
   enabled = true
   ttl_secs = 3600                      # default 3600
   semantic = false                     # default false
   embedding_gateway = "embedding"      # required when semantic = true
   embedding_combo = "..."              # combo in that gateway
   similarity_threshold = 0.95          # cosine, default 0.95
   max_entries = 5000                   # per combo, LRU/oldest eviction
   ```
   Validate (semantic requires the embedding gateway/combo to exist). Serde defaults; skip_serializing when absent.
2. **Cache key** (exact): SHA-256 of a canonical JSON of the request after the gateway normalizes it:
   combo id + messages + tools + response_format + temperature/top_p/max_tokens/seed/stop. Ignore `stream`,
   `user`, request ids. Never cache when `temperature > 0` unless `cache.allow_nonzero_temperature = true`
   (default false) — document this. Never cache error responses, tool-call-pending responses are fine.
   Requests may opt out with header `x-og-cache: bypass` (and `x-og-cache: refresh` = skip read, still write).
3. **Semantic**: when exact misses and `semantic = true`, embed the last user message (text only; skip when the
   request has images/audio) through the existing embedding gateway execution path (in-process, no HTTP hop),
   compare cosine against stored vectors for that combo whose *non-last-message context hash* matches
   (so different system prompts never collide). Hit if >= threshold. Brute-force scan is fine (bounded by
   max_entries); store vectors as f32 BLOB.
4. **Storage**: new SQLite table(s) in `src/storage/` (follow existing migration style in `storage/mod.rs`):
   key, combo, created_at, expires_at, hits, last_hit_at, response JSON (OpenAI chat completion shape),
   usage tokens, cost_usd (from existing pricing if available), embedding BLOB nullable, context_hash.
5. **Serving**: on hit, return the cached completion with a fresh `id`/`created`; header `x-og-cache: hit` or
   `semantic-hit` (+ `x-og-cache-similarity`). For `stream: true`, synthesize SSE chunks from the cached
   completion (role chunk, content chunk(s), finish chunk, usage chunk if requested, `[DONE]`). On miss, header
   `x-og-cache: miss`; streaming misses must be assembled and written after the stream completes successfully
   (look at how capture/usage accumulates streamed output — reuse, don't duplicate).
   Usage logs / live logs must record the hit (e.g. provider `cache`, latency, tokens 0 cost 0, `saved_cost_usd`).
6. **Admin API** (under the existing UI/admin router, same auth): `GET /api/cache/stats` (per combo: entries,
   hits, misses, hit rate, tokens saved, $ saved, last 24h), `GET /api/cache/entries?combo=&q=&limit=`,
   `DELETE /api/cache/entries/:key`, `POST /api/cache/purge {combo?}`.
7. **UI**: new page "Response Cache" (nav next to Usage Logs): stat tiles (hit rate, $ saved, tokens saved,
   entries), per-combo table, entries list with prompt preview, purge buttons; and a "Cache" section in the combo
   editor in `GatewayGroupPage.tsx` to toggle/configure. Follow existing component/style conventions.

## Rules
- Do NOT commit, push, deploy, touch `/work/workspace/prod`, or use port 18089. Use any free port >= 18300 for
  local runs. No real upstream calls with real keys; use mock upstreams in tests (see existing integration tests).
- No secrets in code/tests/logs.
- Keep the request hot path cheap when cache is disabled (zero DB work).
- Tests: unit tests for key canonicalization, cosine, SSE synthesis; integration test with mock upstream proving
  exact hit (upstream called once for two identical requests), semantic hit, bypass header, TTL expiry, streaming.
- Before finishing run: `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`, `cd web && bun test`,
  `bun ./node_modules/typescript/bin/tsc --noEmit`, `bun ./node_modules/vite/bin/vite.js build`.
- When done, write `docs/notes/review-response-cache.md` (what changed, files, how to test, known limits) and reply
  "DONE response-cache" in your pane summary.
