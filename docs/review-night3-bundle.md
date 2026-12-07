# Night 3 Bundle Review & Integration Report (`feat/night-3-bundle`)

**Worktree:** `/work/workspace/apps/og-night3-bundle`  
**Base commit:** `05ec588` (`origin/main`)  
**Branch HEAD:** `88c028d` (6 `--no-ff` merge commits in exact order; cross-feature integration changes and this review doc remain uncommitted on top of `88c028d` per task rules)

---

## 1. Merge Log (Exact Order)

All 6 reviewed branches were merged in exact order using `git merge --no-ff` without squashing:

| # | Merge Commit | Branch Merged | Result |
|---:|---|---|---|
| 1 | `a272296` | `origin/fix/config-weak-etag` | Clean merge |
| 2 | `f923958` | `origin/feat/capture-global` | Clean merge |
| 3 | `2d006f5` | `origin/feat/live-realtime-protocol` | Conflict in 1 file (`tests/phase_g_capture.rs`) |
| 4 | `18c6752` | `origin/feat/responses-stateful` | Conflict in 1 file (`web/src/pages/PlaygroundPage.tsx`) |
| 5 | `8d3dc6f` | `origin/feat/mcp-tool-loop` | Conflicts in 7 files |
| 6 | `88c028d` | `origin/feat/provider-presets` | Conflict in 1 file (`web/src/lib/api.ts`) |

---

## 2. Merge Conflicts & Resolutions

Every conflict was resolved keeping **both sides** intact:

1. **Merge 3 (`origin/feat/live-realtime-protocol`, `2d006f5`):**
   - `tests/phase_g_capture.rs`: Kept the clippy-clean `CaptureConfig { ..Default::default() }` struct initializers from `feat/capture-global`.
2. **Merge 4 (`origin/feat/responses-stateful`, `18c6752`):**
   - `web/src/pages/PlaygroundPage.tsx`: Preserved both `if (format === 'responses') return buildResponsesTurn(...)` and `const limit = maxT ? { max_tokens: maxT } : {};` (optional `max_tokens` from `fix/config-weak-etag`).
3. **Merge 5 (`origin/feat/mcp-tool-loop`, `8d3dc6f`):**
   - `src/server.rs`: Kept both `.with_capture(self.capture.clone())` on `McpGateway` and `.with_mcp(mcp.clone(), None)` on `LlmRouter`.
   - `src/storage/mod.rs`: Preserved both `UsageLogFilter.ingress` and `tool_loop_parent_id`; preserved column migrations and queries for both `audio_input_seconds`/`audio_output_seconds` (`?24`, `?25`, indexes 27–28) and `tool_loop_json` (`?26`, index 29); preserved `ingress` filtering alongside the `(parent, prefix, label)` parent-ID filter loop in `build_usage_where`.
   - `src/mcp/mod.rs`: Unified `call_upstream_rpc_with_options(..., collector: Option<&mut CaptureCollector>, retry_ambiguous: bool)` behind thin `call_upstream_rpc_with_capture` and `call_upstream_rpc_with_policy` helpers.
   - `src/llm/mod.rs` & `src/llm/mcp_tool_loop.rs`: Kept `responses::request_id(ingress).or_else(split::child_request_id).or_else(mcp_tool_loop::child_request_id)`, `mcp_override` extraction, Responses `Split` combo rejection prior to `mcp_loop_config`, `responses::capture_request(ingress)` with `mcp_override` body reconstruction, and unified `record_completion(..., saved_cost_usd, audio_seconds, tool_loop)` across all 4 call sites.
   - `tests/decision_rerank_integration.rs` & `tests/live_gateway_integration.rs`: Preserved both `ingress: None` and `tool_loop_parent_id: None` in `UsageLogFilter`.
   - `web/src/pages/PlaygroundPage.tsx`: Preserved `maxTokens: number | null = null`, `mcp*` state, `buildChatPayload(..., true)` + `mcpRequestOverride`, both `readResponsesResult` and `og_trace`, and clearing both `responsesChain` and `mcpSteps`/`mcpTrace`.
4. **Merge 6 (`origin/feat/provider-presets`, `88c028d`):**
   - `web/src/lib/api.ts`: Preserved both `CaptureStats` and `CatalogEnvDetection` type imports.

---

## 3. Cross-Feature Integration Changes (Uncommitted on Top of `88c028d`)

### A. Capture × Live Realtime (`src/live/routes.rs`, `src/live/realtime/mod.rs`)
- **`src/live/routes.rs`**: Set `ingress_path` accurately for OpenAI Realtime WebSocket connections (`/g/{id}/realtime` or `/v1/realtime`).
- **`src/live/realtime/mod.rs`**:
  - Added `RealtimeCapture` mirroring `src/live/session.rs` (`LIVE_MAX_CAPTURED_FRAMES = 64`, `4 * max_body_bytes` frame buffer cap).
  - Unifies `session_request_id` (`live_<uuid>`) between `CaptureCollector` and `NewUsageLog`.
  - Sets `traffic_type = "live"`, records `ingress_request`, records `attempt_request` (automatically redacting query-string credentials such as `?api_key=...` via `redact_url` and secret headers via `redact_headers`), and records `attempt_response` (status `101` or setup error code).
  - Separates text Realtime events from base64 audio-delta payloads (`input_audio_buffer.append.audio`, `response.output_audio.delta.delta`, `response.audio.delta.delta`): omits audio chunks when `include_binary = false` while always counting `client_binary_frames`, `client_binary_bytes`, `server_binary_frames`, and `server_binary_bytes` in the `ingress_response` close summary.
  - Finalizes captures on both normal teardown and all-targets-failed rejection.

### B. Capture × Responses & MCP Tool Loop (`src/capture/mod.rs`, `src/llm/responses/mod.rs`, `src/llm/mod.rs`, `src/llm/mcp_tool_loop.rs`, `web/src/pages/CapturesPage.tsx`)
- **`src/capture/mod.rs`**: Extended `begin_request` `split_parent_id` linking to recognize `mcp_tool_loop::parent_id(request_id)` (`req_mcp_child_<parent>_<uuid>`) in addition to Split child IDs.
- **`src/llm/responses/mod.rs`**: Updated `allow_persistence(ingress)` to read `CAPTURE_INPUT.try_with(|input| input.store).unwrap_or(ingress != IngressFormat::Responses)` so `store: false` on `/v1/responses` suppresses capture persistence for **both** the Responses parent request and child MCP tool-loop model steps.
- **`src/llm/mod.rs`**: Set `collector.set_traffic_type("responses")` for `IngressFormat::Responses`.
- **`src/llm/mcp_tool_loop.rs`**: Added `ToolCaptureEvent` collection inside `call_tool`/`mcp_rounds` and recorded `mcp_tool_call` (per invocation) and `mcp_tool_loop_trace` custom capture parts onto `input.collector` before finishing.
- **`web/src/pages/CapturesPage.tsx`**: Added `'responses'` to `TRAFFIC_TYPES`.

### C. Responses × MCP Tool Loop & Web/Storage Cross-Branch Fixes (`src/llm/responses/mapping.rs`, `src/storage/mod.rs`, `web/src/lib/responses.ts`, `tests/capture_global_integration.rs`)
- **`src/llm/responses/mapping.rs`**: Added `#[serde(default)] pub mcp: Option<Value>` on `Create` and forwarded `chat["mcp"]` inside `Create::chat` so inline `"mcp"` overrides work via `POST /v1/responses` (both buffered and SSE streaming, since `Job::consume` ignores `: x-og-tool-step` / `: x-og-tool-trace` SSE comment lines).
- **`src/storage/mod.rs`**: Updated `build_usage_where` parent-ID validation to accept `resp_*` prefixes alongside `req_*` so querying `UsageLogFilter { tool_loop_parent_id: Some("resp_...") }` works for Responses MCP loops instead of returning `InvalidFilter`.
- **`web/src/lib/responses.ts`**: Updated `buildResponsesTurn` to accept `maxTokens?: number | null` and omit `max_output_tokens` when `null`/unset, matching `fix/config-weak-etag`'s nullable `maxTokens` in `PlaygroundPage.tsx` and `ModelComparePanel.tsx`.
- **`tests/capture_global_integration.rs`**: Updated the Gemini-native live WebSocket test path from `/live/v1/realtime` (reassigned by `feat/live-realtime-protocol` to require `?model=` and speak OpenAI Realtime) to `/v1/live`.
- **`tests/live_gateway_integration.rs` & `tests/responses_integration.rs`**: Added `allowed_mcp_servers: Vec::new()` to `CreateVirtualKeyRequest` test literals.

### D. Provider Presets × Live (`src/llm/catalog.rs`, `src/live/realtime/openai.rs`, `web/tests/gatewayUsability.test.ts`)
- **`src/llm/catalog.rs`**: Added `live_model(...)` helper and registered `gpt-realtime` and `gpt-realtime-mini` (`model_type: "live"`, `supports_tools: true`, `supports_vision: true`, `supports_audio: true`) under both `openai` and `azure-openai` presets (surfaces automatically for `live` gateways in `filterCatalogForKind`).
- **`src/live/realtime/openai.rs`**: Normalized legacy/next-gen Azure preset base URLs containing `/openai/deployments/...` to `/openai/realtime` (with `deployment=` + `api-version=`) or `/openai/v1/realtime` (with `model=`) plus unit test `azure_deployment_url_normalizes_to_realtime_endpoint`.
- **`web/tests/gatewayUsability.test.ts`**: Added unit test verifying `openai` and `azure-openai` with `model_type: 'live'` models appear in `filterCatalogForKind(..., 'live')`.

---

## 4. Configuration & Usage Examples (Test Port `127.0.0.1:18800`)

### Example Configuration Snippet

```toml
[server]
host = "127.0.0.1"
port = 18800

[capture]
enabled = true
include_binary = false

[responses]
retention_days = 7

[mcp]
enabled = true

[mcp.servers.mock]
url = "http://127.0.0.1:18850/mcp/tools"

[gateways.chat]
kind = "llm"
path = "/llm/v1"
default = true

[gateways.chat.providers.openai]
format = "openai"
base_url = "https://api.openai.com/v1"
api_key = "$OPENAI_API_KEY"

[[gateways.chat.combos]]
id = "combo-resp-mcp"
[[gateways.chat.combos.targets]]
provider = "openai"
model = "gpt-4.1"
supports_tools = true

[gateways.live]
kind = "live"
path = "/live/v1"
default = true

[gateways.live.providers.openai]
format = "openai"
base_url = "https://api.openai.com/v1"
api_key = "$OPENAI_API_KEY"

[[gateways.live.combos]]
id = "rt-combo"
[[gateways.live.combos.targets]]
provider = "openai"
model = "gpt-realtime"
```

### Example Requests

```bash
# Responses + inline MCP tool loop (captured as traffic_type="responses" with linked child steps)
curl -sS http://127.0.0.1:18800/llm/v1/responses \
  -H "Authorization: Bearer $OG_MASTER_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "combo-resp-mcp",
    "input": "Look up the status using echo_tool",
    "store": true,
    "mcp": { "servers": ["mock"], "max_steps": 4 }
  }'

# Ephemeral Responses turn (store=false suppresses both parent & child MCP captures)
curl -sS http://127.0.0.1:18800/llm/v1/responses \
  -H "Authorization: Bearer $OG_MASTER_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "combo-resp-mcp",
    "input": "Ephemeral question",
    "store": false,
    "mcp": { "servers": ["mock"] }
  }'

# Inspect captured OpenAI Realtime / Responses traces
curl -sS "http://127.0.0.1:18800/_gateway/api/captures?type=live" \
  -H "Authorization: Bearer $OG_MASTER_TOKEN"
```

---

## 5. Verification Results (All Green)

All Rust commands executed with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`. Because `node` is not installed on `PATH` in this environment, `bun` executed `tsc` and `vite.js` directly in `web/`.

| Check | Result | Details |
|---|---|---|
| `cargo fmt --check` | Pass | 0 diffs |
| `cargo clippy --all-targets -- -D warnings` | Pass | 0 warnings / 0 errors |
| `cargo test` (`src/lib.rs`) | Pass | `187 passed; 0 failed; 0 ignored` (includes `azure_deployment_url_normalizes_to_realtime_endpoint`) |
| `cargo test` (integration suites, 27 files) | Pass | `91 passed; 0 failed; 0 ignored` (total Rust tests: **278 passed, 0 failed**) |
| `night3_bundle_integration` (`tests/night3_bundle_integration.rs`) | Pass | `3 passed`: `responses_mcp_tool_loop_and_capture`, `live_realtime_capture_redaction_and_audio_policy`, `provider_presets_include_realtime_live_models` |
| `bun test` (`web/`) | Pass | `73 pass; 0 fail` across 11 files (`305 expect() calls`) |
| `bun ./node_modules/typescript/bin/tsc --noEmit` | Pass | 0 type errors |
| `bun ./node_modules/vite/bin/vite.js build` | Pass | `1674 modules transformed`, built in `4.22s` (`dist/` generated) |

<details>
<summary>Exact per-binary Rust integration test counts (91 total)</summary>

- `ai_gateway_features_integration`: 14 passed
- `alerts_integration`: 2 passed
- `antigravity_agent_integration`: 3 passed
- `capture_global_integration`: 1 passed
- `cloudflare_clef_integration`: 3 passed
- `combo_slo_integration`: 1 passed
- `config_preview`: 2 passed
- `cost_forecast_integration`: 1 passed
- `decision_rerank_integration`: 2 passed
- `doctor_integration`: 4 passed
- `gateway_groups_integration`: 8 passed
- `gateway_migration`: 8 passed
- `gemini_tools_integration`: 5 passed
- `live_gateway_integration`: 6 passed
- `llm_router_integration`: 8 passed
- `mcp_tool_loop_integration`: 2 passed
- `night3_bundle_integration`: 3 passed
- `phase_d_cache_and_logs`: 4 passed
- `phase_e_auto_combo`: 2 passed
- `phase_f_decision_unified`: 3 passed
- `phase_g_capture`: 4 passed
- `phase_i_oauth_core`: 6 passed
- `phase_j_oauth_mcp`: 2 passed
- `provider_presets_integration`: 1 passed
- `responses_integration`: 2 passed
- `route_preview`: 1 passed
- `tts_edge_google_integration`: 2 passed

</details>

---

## 6. Known Limits & Notes

- **Live Realtime endpoint path split**: `/live/v1/realtime` and `/v1/realtime` require `?model=...` and enforce the OpenAI Realtime protocol, while `/v1/live` and `/live/v1/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent` continue serving the Gemini-native Live WebSocket protocol.
- **Per-request `mcp` overrides on `/v1/responses`**: `mcp_tool_loop::Override` accepts `servers` and `max_steps` (`deny_unknown_fields`); setting `expose_trace = true` remains a combo-level `[gateways.<id>.combos.mcp_tools]` option (though `mcp_tool_loop_trace` capture parts are always recorded when capture persistence is active).
- **Web build toolchain**: `web/node_modules` was installed with `bun install` and `vite build` ran via `bun ./node_modules/vite/bin/vite.js build` because `node` was not installed on `PATH`.
- **Git cleanliness**: Only the 6 required `--no-ff` merge commits were committed (`88c028d` is `HEAD`); all cross-feature integration fixes and this review doc remain uncommitted, and nothing was pushed.

## 7. JSON Guard merge and integration

Merge `f6287a6` joins bundle commit `8fd1dcd` with the reviewed JSON Guard commit `9509366`. The conflict resolution retains JSON Guard and MCP combo policies, the existing usage and capture migrations, Gemini reasoning options, response cache bypasses, and the Playground controls from each branch. The integration below is left uncommitted.

- Responses uses its normalized `text.format` mapping for `json_schema` and `json_object`. Foreground callers receive `x-og-json-guard`. The response object carries the `og_json_guard` report in JSON, terminal SSE events, and stored results. A failed validation returns the last text with errors and preserves the standard Responses completion status derived from the model finish reason. `og_json_guard: false` opts out per request.
- MCP runs the tool loop first. Tool-call turns pass through to MCP or to the caller, then JSON Guard validates the final text. Repairs run as non-stream completions using the available tool results and no MCP tool declarations. Repairs share the MCP turn deadline. Top-level usage includes all model calls across MCP and repairs. The guard report covers the final model turn and its repairs.
- Usage and capture link a guard attempt to its immediate parent. In MCP requests, that parent links to the Responses root. The gateway bills only the provider calls. Each repair capture contains the normalized request and its upstream attempt. `store: false` suppresses capture for the entire Responses request tree.
- The Playground’s response format control works with Chat Completions and Responses. It shows the guard status and validation errors from JSON or the terminal SSE event.

The combined integration test exercises a fenced JSON response, failed validation with a preserved truncation status, MCP execution followed by a successful schema repair, summed token and cost accounting, the repair capture linkage, and both ephemeral capture suppression and per-request opt-out.

The Live capture test now waits for the expected traffic types because the Live row is written asynchronously after WebSocket teardown. The shared gateway mock listener tries available ports in the approved range, so parallel fixtures can use the same allocator.

Verification passed with debug info disabled for Rust builds. `cargo fmt --check`, `cargo clippy --offline --all-targets -- -D warnings`, and the full Rust suite passed. The suite ran 291 tests with the loopback runner restricting listeners to `127.0.0.1:18800–18899`. The web suite passed 73 tests, TypeScript reported no errors, and the Vite build passed with a chunk-size warning.
