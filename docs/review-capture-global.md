# Review: System-wide Request/Response Capture (`feat/capture-global`)

Worktree: `/work/workspace/apps/og-capture-global`  
Spec: `docs/task-capture-global.md`

---

## 1. What Changed

### Configuration & Storage
- **`src/config/mod.rs`**: Added `include_stream_chunks`, `include_binary`, and `only_errors` (`#[serde(default)]`) to `CaptureConfig` alongside existing `enabled`, `retention_days`, `max_storage_mb`, `max_body_kb`, `queue_size`, `redact_headers`, `redact_json_paths`, and `redact_patterns`.
- **`src/storage/mod.rs`**: Added `traffic_type TEXT NOT NULL DEFAULT ''` and `split_parent_id TEXT` columns to `captures`, idempotent `ALTER TABLE` column migrations for existing databases, and `idx_captures_traffic_type` / `idx_captures_split_parent` indexes.
- **`src/storage/captures.rs`**: Added `traffic_type` and `split_parent_id` to `CaptureSummary` and `CaptureFilter` (`#[serde(default, alias = "type")]`), `storage_bytes` + `total_count` to `CaptureListPage`, `capture_storage_stats()`, and base64 presentation in `CapturePartRecord::body_text()` for stored binary parts (`audio/*`, `image/*`, `video/*`, `application/octet-stream`).

### Capture Engine & Redaction
- **`src/capture/redact.rs`**: Added `scrub_json_binary_fields(&mut Value)` invoked inside `redact_and_bound_body` whenever `include_binary == false` (scrubbing `audio_base64`, `image_base64`, `video_base64`, `b64_json`, Gemini/Antigravity inline media `data`, and `data:audio|image|video/...;base64,...` data URLs while preserving byte count metadata). Binary MIME payloads exceeding `max_body_kb` are always summarized as JSON metadata (`binary`, `mime`, `size_bytes`, `sha256`, `truncated: true`).
- **`src/capture/mod.rs`**: Propagated `[capture].enabled` global options (`include_stream_chunks`, `include_binary`, `only_errors`) into global `CaptureDecision` and `should_commit`. Added `traffic_type`, `split_parent_id` (populated from `crate::llm::split` scope), `with_traffic_type()`, `set_traffic_type()`, `include_binary()`, `max_body_bytes()`, `is_force_header()`, and `record_custom_part()`. Kept non-blocking bounded `mpsc` enqueueing with drop counter/metric.

### Full Traffic Coverage & UI API
- **`src/llm/mod.rs`, `src/llm/split.rs`**: Wired `traffic_type` for `chat` (chat completions, `/v1/messages`, Gemini generateContent), `embedding` (including error paths), `decision`, and `split`. Replaced `arena::internal_headers()` in `Pipeline::call` with `x-og-cache: bypass` (plus `x-og-capture: 1` propagation when forced) so split child requests are captured and linked to parent via `split_parent_id`.
- **`src/llm/streaming.rs`, `src/llm/interactions.rs`**: Buffered `StreamCaptureTee` and interaction SSE chunk capture up to `max_body_bytes + 1` sentinel bytes so streams exceeding `max_body_kb` are bounded cleanly and marked `truncated = true`. Wired `CaptureCollector` through `handle_native_create`, `handle_native_get_or_cancel`, `create_interaction_with_failover`, `send_poll_or_cancel`, and `execute_chat_wrapper` with `traffic_type = "agent"`.
- **`src/tasks/mod.rs`**: Mapped `pipeline.task_type` to `traffic_type` (`tts`, `stt`, `image`, `image_to_text`, `embedding`, `rerank`, `decision`, `task`) and recorded `DecisionRerank` upstream attempt and failure bodies.
- **`src/mcp/mod.rs`, `src/server.rs`**: Wired `McpGateway::with_capture` in `src/server.rs` and recorded `tools/call` and JSON-RPC ingress/upstream attempts with `traffic_type = "mcp"`.
- **`src/live/routes.rs`, `src/live/session.rs`**: Recorded one `traffic_type = "live"` capture per WebSocket session capturing redacted handshake metadata, setup attempts, JSON/text frames (up to 64 frame parts and `4 * max_body_kb`), binary audio/video frames only when `include_binary = true` (recording frame & byte counts otherwise), and close summary metadata.
- **`src/ui/mod.rs`**: Exposed `GET /_gateway/api/captures/stats` (`capture_stats_handler`) and `type` filter passthrough in `GET /_gateway/api/captures`.
- **`src/arena.rs`**: Boxed `ArenaSource::Captures { filter }` to keep enum size balanced (`clippy::large_enum_variant`).

### Web UI
- **`web/src/types.ts`, `web/src/lib/api.ts`, `web/src/App.tsx`**: Added global capture fields to `GatewayConfig['capture']`, `CaptureSummary` (`traffic_type`, `split_parent_id`), `CaptureStats`, `api.getCaptureStats()`, `type` query filter on `api.listCaptures()`, and global capture props on `SettingsPage`.
- **`web/src/pages/CapturesPage.tsx`**: Added header toggle `"Log all requests & responses"` bound to `[capture].enabled` via hot config save, inline storage counter + `"Purge all"` confirmation dialog, active global-capture banner (while keeping capture sessions working), `Type` dropdown filter, `Type` table column, and `child` badge when `split_parent_id` is present.
- **`web/src/pages/SettingsPage.tsx`**: Added Global Request/Response Capture section with `[capture].enabled`, `include_stream_chunks`, `include_binary`, `only_errors`, `retention_days`, `max_storage_mb`, `max_body_kb`, storage usage counter, and `"Purge all"` button, applied hot without restart.
- **`web/src/pages/CaptureDetailPage.tsx`**: Displayed `traffic_type`, `split_parent_id`, and WebSocket frame part labels.

### Tests
- **`tests/capture_global_integration.rs`**: End-to-end mock-upstream integration test verifying global toggle `off -> on -> off` via `/control` (`mode: "hot_swapped"`), all 11 traffic types (`chat` non-stream + stream, `embedding`, `tts`, `stt`, `image`, `rerank`, `decision`, `agent` native create/get/cancel + OpenAI chat wrapper, `split` parent + child `split_parent_id`, `mcp`, `live` WebSocket), mandatory/pattern/JSONPath redaction, stream chunk capture & `max_body_kb` truncation, binary exclusion when `include_binary = false` vs inclusion when `include_binary = true`, `?type=` filtering, `/api/captures/stats`, and `"Purge all"`.
- **`tests/gateway_groups_integration.rs`**: Updated `CaptureSummary` struct literals for `traffic_type` and `split_parent_id`.
- **`tests/phase_g_capture.rs`**: Updated `CaptureSummary` struct literals and cleaned up 8 pre-existing clippy warnings so `cargo clippy --all-targets -- -D warnings` passes cleanly.

---

## 2. Config Examples

```toml
[capture]
enabled = true
include_stream_chunks = true
include_binary = false
only_errors = false
retention_days = 7
max_storage_mb = 256
max_body_kb = 256
queue_size = 512
redact_headers = ["authorization", "x-api-key", "x-goog-api-key"]
redact_json_paths = ["$.metadata.secret"]
redact_patterns = ["email", "phone", "card"]
```

---

## 3. API Examples (`curl`)

Assuming local gateway on `http://127.0.0.1:18800` and master token `Bearer <token>`:

### Hot-toggle global capture without restart
```bash
# Read current config JSON (returns GatewayConfig directly + ETag)
curl -s http://127.0.0.1:18800/control \
  -H "Authorization: Bearer <token>" -o /tmp/gw-cfg.json

# After toggling capture.enabled = true (or include_binary / only_errors / etc.):
curl -s -X POST http://127.0.0.1:18800/control \
  -H "Authorization: Bearer <token>" \
  -H "Content-Type: application/json" \
  -d @/tmp/gw-cfg.json
# Response: {"ok":true,"mode":"hot_swapped",...}
```

### Query capture storage stats
```bash
curl -s http://127.0.0.1:18800/_gateway/api/captures/stats \
  -H "Authorization: Bearer <token>"
# {"total_count":14,"storage_bytes":12345}
```

### Filter captures by traffic type
```bash
curl -s "http://127.0.0.1:18800/_gateway/api/captures?type=live&limit=20" \
  -H "Authorization: Bearer <token>"
```

### Purge all captures
```bash
curl -s -X DELETE http://127.0.0.1:18800/_gateway/api/captures \
  -H "Authorization: Bearer <token>"
```

---

## 4. Verification Results

All checks ran cleanly in `/work/workspace/apps/og-capture-global` after the final code edit:

- `cargo fmt && cargo fmt --check`: **pass** (exit 0)
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo clippy --all-targets -- -D warnings`: **pass** (exit 0, 0 warnings)
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo test`: **pass** — **266 passed, 0 failed, 0 ignored**:
  - `open_gateway` lib unit tests: `176 passed`
  - `tests/capture_global_integration.rs`: `1 passed` (`global_capture_switch_covers_all_traffic_types_redaction_binary_and_hot_toggle`)
  - All other 22 integration test binaries (`ai_gateway_features_integration`: 14, `alerts_integration`: 2, `antigravity_agent_integration`: 3, `cloudflare_clef_integration`: 3, `combo_slo_integration`: 1, `config_preview`: 2, `cost_forecast_integration`: 1, `decision_rerank_integration`: 2, `doctor_integration`: 4, `gateway_groups_integration`: 8, `gateway_migration`: 8, `gemini_tools_integration`: 5, `live_gateway_integration`: 4, `llm_router_integration`: 8, `phase_d_cache_and_logs`: 4, `phase_e_auto_combo`: 2, `phase_f_decision_unified`: 3, `phase_g_capture`: 4, `phase_i_oauth_core`: 6, `phase_j_oauth_mcp`: 2, `route_preview`: 1, `tts_edge_google_integration`: 2): **90 passed, 0 failed**
- `cd web && bun test`: **pass** — **63 pass, 0 fail** (246 `expect()` calls across 8 files)
- `cd web && bun ./node_modules/typescript/bin/tsc --noEmit`: **pass** (exit 0)
- `cd web && bun ./node_modules/vite/bin/vite.js build`: **pass** (1668 modules transformed, built in 8.56s; note `node` binary is not installed on `PATH` in this environment so `bun` executed `vite.js`)

---

## 5. Known Limits & Edge Cases

- **No `/v1/responses` endpoint**: OpenAI Responses API (`/v1/responses`) is not implemented in this gateway; chat/completions, Anthropic `/v1/messages`, Gemini `generateContent`, embeddings, all task gateways (`tts`, `stt`, `image`, `rerank`, `decision`), Antigravity interactions (`create`/`get`/`cancel` + chat wrapper), split mode (`split_parent_id`), MCP tool calls, and live WebSocket sessions are covered.
- **Live WebSocket capture bounds**: Each WebSocket session capture records at most 64 frame parts and a buffered text/frame budget of `4 * max_body_kb` bytes. When `include_binary = false`, binary audio/video frames are omitted and summarized via frame/byte counters on the `ws_close` part.
- **Binary size cap**: Binary payloads (`audio/*`, `image/*`, `video/*`, `application/octet-stream`) larger than `max_body_kb` are replaced with a JSON metadata summary (`binary`, `mime`, `size_bytes`, `sha256`, `truncated: true`) even when `include_binary = true`, preventing SQLite bloat.
- **Queue overflow behavior**: Capture persistence uses a bounded non-blocking `mpsc` queue (`queue_size`). Under backpressure, new capture records are dropped and counted via `metrics` without blocking or failing client traffic.
- **Capture sessions**: Time-limited capture sessions (`<= 60 min`) continue working independently when `[capture].enabled = false`; when global capture is active, `CapturesPage` shows an active global-capture banner.
