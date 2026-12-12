# Gemini Antigravity Agent (`/v1beta/interactions`) — Review & Verification Summary

Implemented Gemini Antigravity Agent support in worktree `/work/workspace/apps/og-antigravity` (`feat/antigravity-agent`).

## 1. Architecture & Changed Files

### Configuration, Catalog, Migration & Doctor
- [src/config/mod.rs](file:///work/workspace/apps/og-antigravity/src/config/mod.rs):
  - Added `ProviderFormat::GeminiInteractions` (`#[serde(rename = "gemini_interactions")]`).
  - Added `api_revision: Option<String>`, `poll_interval_ms: Option<u64>`, and `max_poll_timeout_seconds: Option<u64>` to `LlmProviderConfig`.
  - Excluded `gemini_interactions` providers/targets from `is_auto_chat_target` and allowed empty `base_url` in `GatewayConfig::validate`.
- [src/config/gateways.rs](file:///work/workspace/apps/og-antigravity/src/config/gateways.rs):
  - Added `GatewayProviderFormat::GeminiInteractions` under `GatewayKind::Llm`, format conversions, default `base_url` (`https://generativelanguage.googleapis.com/v1beta`), and `api_revision`, `poll_interval_ms`, `max_poll_timeout_seconds` on `GatewayProviderConfig`.
- [src/config/migration.rs](file:///work/workspace/apps/og-antigravity/src/config/migration.rs), [src/doctor/mod.rs](file:///work/workspace/apps/og-antigravity/src/doctor/mod.rs): updated `LlmProviderConfig` struct initializers.
- [src/llm/catalog.rs](file:///work/workspace/apps/og-antigravity/src/llm/catalog.rs): added the `"gemini-antigravity"` preset (`"Gemini Antigravity Agent"`), models `antigravity-preview-09-2026` and `antigravity-agent`, and updated `test_catalog_integrity` (`26` providers).
- [src/llm/translate.rs](file:///work/workspace/apps/og-antigravity/src/llm/translate.rs), [src/llm/streaming.rs](file:///work/workspace/apps/og-antigravity/src/llm/streaming.rs), [src/llm/selector.rs](file:///work/workspace/apps/og-antigravity/src/llm/selector.rs), [src/llm/key_balancer.rs](file:///work/workspace/apps/og-antigravity/src/llm/key_balancer.rs): handled `ProviderFormat::GeminiInteractions` exhaustively.

### SQLite Interaction Tracking & Interactions Engine
- [src/storage/interactions.rs](file:///work/workspace/apps/og-antigravity/src/storage/interactions.rs) & [src/storage/mod.rs](file:///work/workspace/apps/og-antigravity/src/storage/mod.rs):
  - Created `agent_interactions` SQLite table persisting `id`, `gateway`, `combo`, `provider`, `model`, `key_id`, `key_index`, `key_pool`, `status`, `environment_id`, `previous_interaction_id`, `caller`, timestamps, `duration_ms`, token counts, `cost_usd`, atomic `usage_logged` flag (`mark_agent_interaction_usage_logged`), `output_text`, `error_message`, `usage_json`, and `last_response_json`.
- [src/llm/interactions.rs](file:///work/workspace/apps/og-antigravity/src/llm/interactions.rs) & [src/llm/mod.rs](file:///work/workspace/apps/og-antigravity/src/llm/mod.rs):
  - **Key affinity & failover**: `create_interaction_with_failover` tries keys/targets on pre-execution failures (`401`, `403`, `429`, `5xx`, transport/connect errors without an upstream interaction ID), never retrying once an interaction `id` exists. Subsequent `GET` and `:cancel` calls resolve the exact stored `key_id`/`key_index`/`key_pool` via `resolve_pinned_key`.
  - **Headers**: forwards/injects `Api-Revision` (defaulting from `provider.api_revision` or gateway header, preserving `x-goog-api-key` or custom auth header/query param).
  - **OpenAI `/chat/completions` wrapper** (`execute_chat_wrapper`):
    - Translates OpenAI `messages`, `data:...;base64,...` / `image_url`, function `tools`, `tool` role outputs, and top-level `antigravity` overrides (`previous_interaction_id`, `environment`, `tools`, `agent_config`, etc.) while forcing `background: true`.
    - Strips unsupported sampling and `thinking_*` parameters (`temperature`, `top_p`, `top_k`, `stop_sequences`, `max_output_tokens`, `thinking_budget`, `thinking_level`).
    - Polls until terminal status (`completed`, `failed`, `cancelled`, `requires_action`), converts `requires_action` function calls to OpenAI `tool_calls`, attaches `antigravity` response extensions and `x-og-interaction-id` / `x-og-interaction-status` / `x-og-environment-id` headers, and logs usage (`insert_usage_log` + `record_virtual_key_spend`) once upon terminal state.
    - Streams SSE progress (`reasoning_content` deltas per step + keepalive comments + final chunk + `[DONE]`) when `stream: true`.
    - Cancels upstream interaction automatically via `InteractionCancelGuard` on client disconnect or poll timeout.

### Gateway Routes, UI Backend & Web Frontend
- [src/gateways/mod.rs](file:///work/workspace/apps/og-antigravity/src/gateways/mod.rs):
  - Mounted `POST /v1beta/interactions` and unified `GET`/`POST /v1beta/interactions/:id` (`POST` handles `:cancel` suffix cleanly without Axum `matchit` param conflicts) on every `GatewayKind::Llm` prefix, `{v1}/v1beta/interactions*`, and root `/v1beta/interactions*` aliases; updated `is_gateway_path`.
- [src/ui/mod.rs](file:///work/workspace/apps/og-antigravity/src/ui/mod.rs):
  - Added `/_gateway/api/agents/interactions`, `/_gateway/api/agents/interactions/:id`, `/_gateway/api/agents/interactions/:id/poll`, and `/_gateway/api/agents/interactions/:id/cancel`.
- Web UI ([web/src/pages/AgentsPage.tsx](file:///work/workspace/apps/og-antigravity/web/src/pages/AgentsPage.tsx), [web/src/lib/gatewayMeta.ts](file:///work/workspace/apps/og-antigravity/web/src/lib/gatewayMeta.ts), [web/src/lib/router.ts](file:///work/workspace/apps/og-antigravity/web/src/lib/router.ts), [web/src/components/Layout.tsx](file:///work/workspace/apps/og-antigravity/web/src/components/Layout.tsx), [web/src/pages/GatewayGroupPage.tsx](file:///work/workspace/apps/og-antigravity/web/src/pages/GatewayGroupPage.tsx), [web/src/lib/api.ts](file:///work/workspace/apps/og-antigravity/web/src/lib/api.ts), [web/src/types.ts](file:///work/workspace/apps/og-antigravity/web/src/types.ts), [web/src/App.tsx](file:///work/workspace/apps/og-antigravity/web/src/App.tsx)):
  - Added Observe -> **Agents** (`/observe/agents`) view with interaction listing, gateway filter, detail inspector (`steps`, `usage`, `output`, `error`), manual Poll and Cancel actions, plus the `"Gemini Antigravity Agent"` (`gemini-antigravity`) provider preset and `gemini_interactions` adapter fields in Gateway settings.

## 2. TOML Configuration Example

```toml
[[gateways]]
id = "llm"
kind = "llm"
path_prefix = "/v1"

[gateways.providers.antigravity]
format = "gemini_interactions"
base_url = "https://generativelanguage.googleapis.com/v1beta"
api_keys = [
  { key = "env:GEMINI_API_KEY_1", label = "ag-1" },
  { key = "env:GEMINI_API_KEY_2", label = "ag-2" },
]
key_strategy = "round_robin"
api_revision = "2026-09-01"
poll_interval_ms = 1000
max_poll_timeout_seconds = 300

[[gateways.providers.antigravity.models]]
id = "antigravity-preview-09-2026"
input_cost_per_million = 2.0
output_cost_per_million = 12.0
supports_vision = true
supports_tools = true

[[gateways.combos]]
id = "agent"
strategy = "priority"
targets = [
  { provider = "antigravity", model = "antigravity-preview-09-2026", priority = 1 }
]
```

## 3. API `curl` Examples

### Native Passthrough
```bash
# Create interaction
curl -sS http://127.0.0.1:8080/v1/v1beta/interactions \
  -H "Authorization: Bearer $GATEWAY_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "agent": "antigravity-preview-09-2026",
    "background": true,
    "input": [{ "type": "text", "text": "Inspect repository status." }]
  }'

# Poll using pinned key affinity
curl -sS http://127.0.0.1:8080/v1/v1beta/interactions/int_123 \
  -H "Authorization: Bearer $GATEWAY_TOKEN"

# Cancel using pinned key affinity
curl -sS -X POST http://127.0.0.1:8080/v1/v1beta/interactions/int_123:cancel \
  -H "Authorization: Bearer $GATEWAY_TOKEN"
```

### OpenAI `/chat/completions` Wrapper (Extension + SSE)
```bash
curl -N http://127.0.0.1:8080/v1/chat/completions \
  -H "Authorization: Bearer $GATEWAY_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "agent",
    "stream": true,
    "messages": [{ "role": "user", "content": "Analyze failing tests and summarize." }],
    "antigravity": {
      "environment": { "type": "remote", "network": { "allowlist": [{ "domain": "github.com" }] } },
      "tools": [{ "type": "google_search" }],
      "agent_config": { "type": "antigravity", "model": "gemini-4-hydrogen", "max_total_tokens": 200000 }
    }
  }'
```

### UI Observe Agents API
```bash
curl -sS http://127.0.0.1:8080/_gateway/api/agents/interactions
curl -sS -X POST http://127.0.0.1:8080/_gateway/api/agents/interactions/int_123/poll
curl -sS -X POST http://127.0.0.1:8080/_gateway/api/agents/interactions/int_123/cancel
```

## 4. Verification Results

- `cargo fmt --check`: passed (exit 0).
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo clippy --lib --bins --test antigravity_agent_integration -- -D warnings`: passed (0 warnings).
  - *Note*: `cargo clippy --all-targets -- -D warnings` still hits 8 pre-existing lints in untouched [tests/phase_g_capture.rs](file:///work/workspace/apps/og-antigravity/tests/phase_g_capture.rs).
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo test` (full workspace Rust suite, exit 0):
  - `src/lib.rs` unit tests: **159 passed; 0 failed** (includes 4 `llm::interactions::tests::*` unit tests, adding `ownership_check_uses_immutable_key_id_and_allows_master`).
  - `tests/antigravity_agent_integration.rs`: **3 passed; 0 failed** (`native_passthrough_key_affinity_preexec_failover_and_ui_api`, `virtual_key_ownership_enforced_on_native_get_and_cancel`, `openai_wrapper_nonstream_stream_tools_failed_and_timeout_cancel`).
  - Remaining 20 integration suites: `ai_gateway_features_integration` (14), `alerts_integration` (2), `cloudflare_clef_integration` (3), `combo_slo_integration` (1), `config_preview` (2), `cost_forecast_integration` (1), `decision_rerank_integration` (2), `doctor_integration` (4), `gateway_groups_integration` (4), `gateway_migration` (8), `gemini_tools_integration` (5), `live_gateway_integration` (4), `llm_router_integration` (8), `phase_d_cache_and_logs` (4), `phase_e_auto_combo` (2), `phase_f_decision_unified` (3), `phase_g_capture` (4), `phase_i_oauth_core` (6), `phase_j_oauth_mcp` (2), `route_preview` (1) — all passed (**0 failed**).
- Web checks in `/work/workspace/apps/og-antigravity/web`:
  - `bun test`: **60 pass, 0 fail** (236 `expect()` calls across 7 files).
  - `bun ./node_modules/typescript/bin/tsc --noEmit`: passed (exit 0).
  - `bun ./node_modules/vite/bin/vite.js build`: passed (`dist/index.html`, 1,665 modules transformed; built in 3.62s).

## 5. Review Fix — Ownership Enforcement

- **Immutable owner persistence ([src/storage/interactions.rs](file:///work/workspace/apps/og-antigravity/src/storage/interactions.rs))**: Added `caller_key_id TEXT` to `agent_interactions` (with an idempotent `PRAGMA table_info` + `ALTER TABLE` schema upgrade) and `AgentInteractionRecord`, keeping `caller` / `caller_key_id` immutable across upserts.
- **Native `GET`/`POST :cancel` access control ([src/llm/interactions.rs](file:///work/workspace/apps/og-antigravity/src/llm/interactions.rs))**: `handle_native_create` and `execute_chat_wrapper` store `(caller, caller_key_id)` via `caller_identity(&client)`. In `handle_native_get_or_cancel`, `can_access_interaction(&client, &rec)` enforces:
  - `AuthenticatedClient::Master`: may access any interaction.
  - `AuthenticatedClient::VirtualKey(vk)`: requires `rec.caller_key_id.as_deref() == Some(vk.id.as_str())`.
  - On mismatch, returns `404` (`not_found`, `"Unknown interaction '<id>'"`) before contacting upstream, matching missing-ID responses so existence is not leaked.
- **Admin UI API**: Confirmed `/_gateway/api/agents/interactions*` is already protected by `master_access_token_guard` (`is_ui_asset` excludes `/api/*`), returning `401` for non-master/virtual-key callers.
- **Integration coverage**: Added `virtual_key_ownership_enforced_on_native_get_and_cancel` in [antigravity_agent_integration.rs](file:///work/workspace/apps/og-antigravity/tests/antigravity_agent_integration.rs) verifying Key A (`200`) vs Key B (`404`, even with matching display name) for `GET` and `:cancel`, Master access to both, VK rejection on Master-owned interactions (`404`), and `401` on `/_gateway/api/agents/interactions/:id`.

## 6. Known Limitations & Edge Cases

- **Triggers API (`/triggers`) is explicitly out of scope** in this task and is not implemented.
- **Preview API unknown-field passthrough**: top-level `antigravity` overrides and preview Interactions fields are forwarded verbatim rather than strictly schema-validated against every upstream revision.
- **Pre-execution-only create failover**: `POST /v1beta/interactions` (and wrapper creates) retry across keys/targets only on `401`/`403`/`429`/`5xx` or transport errors where no interaction `id` was returned. Once an interaction ID is created, retries are never performed to avoid duplicating stateful background runs.
- **DB-backed key affinity**: subsequent `GET`, `:cancel`, and UI Poll/Cancel requests look up the interaction record in SQLite (`agent_interactions`) and pin to the original `key_index` / `key_id` / `key_pool`. Unknown interaction IDs return `404`.
