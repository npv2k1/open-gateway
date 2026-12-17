# Review: Built-in Common Provider Configs (`feat/provider-presets`)

Worktree: `/work/workspace/apps/og-provider-presets`  
Spec: `docs/task-provider-presets.md`

---

## 1. What Changed

### Backend: Auth Header / URL Query Support, Catalog Expansion & Env Auto-Detect
- **`src/config/mod.rs` & `src/config/gateways.rs`**:
  - Added optional `auth_header: Option<String>` and `auth_prefix: Option<String>` on `LlmProviderConfig` (bridged symmetrically to/from `GatewayProviderConfig`) so OpenAI-compatible providers like Azure OpenAI can use custom API key headers (`api-key` without `Bearer `) natively.
  - Updated `LlmProviderConfig` struct literals in `src/doctor/mod.rs`, `src/llm/selector.rs`, `src/llm/key_balancer.rs`, `tests/ai_gateway_features_integration.rs`, and `tests/llm_router_integration.rs`.
- **`src/llm/mod.rs`**:
  - Updated `build_upstream_request` to preserve query parameters in `base_url` (e.g., Azure OpenAI `?api-version=2025-04-01-preview` on `/openai/deployments/{deployment}`) when appending endpoint paths, and to honor `provider.auth_header` / `provider.auth_prefix` (falling back to format defaults).
  - Added `LlmRouter::test_provider_config_with_model` which runs `test_provider_config` (`GET /models` or Cloudflare Clef check) and falls back to a minimal 1-token `POST /chat/completions` probe when an OpenAI-compatible provider returns HTTP `404`/`405` on `/models` and a `test_model` is provided (e.g., Perplexity or Azure deployment URLs).
- **`src/llm/catalog.rs`**:
  - Refreshed stale models, context windows, and pricing across existing presets (`openai` GPT-6.2/6.1/6 + GPT-4.1/4o-mini, `anthropic` Claude Fable 5.2 / Opus 5.5 / Sonnet 5.5 / Haiku 5.5, `gemini` Gemini 4 / 3.8 / 3.5 + live/audio/decision/embedding, `xai` Grok 4.7/4.3, `deepseek` `deepseek-v4-pro`/`deepseek-flash`, `qwen` `qwen4-max`, `zhipu` `glm-5.3`/`glm-5.3-flash`, `moonshot` `kimi-k3.1-pro`, `mistral` Large 4 / Medium 3.5, `openrouter`, `github_models` noted retired July 30, 2026 -> Azure OpenAI / Azure AI Foundry). Verified dates noted in comments (`2026-12-07`).
  - Added 19 new verified OpenAI-compatible presets (48 total presets): `azure-openai`, `vertex-ai`, `aws-bedrock`, `perplexity`, `huggingface`, `nvidia-nim`, `sambanova`, `cloudflare-workers-ai`, `deepinfra`, `novita`, `hyperbolic`, `nebius`, `minimax`, `zai`, `baseten`, `featherless`, `chutes`, `kilo`, and `opencode-zen`.
  - Added `CatalogUrlField` (`url_fields`), `extract_url_placeholders()`, and `DetectedCatalogEnv` (`detect_configured_env_vars` / `detect_configured_env_vars_with`) returning sorted env var **names only** and matching provider IDs (never secret values).
  - Expanded catalog unit tests (`test_catalog_integrity` checks unique IDs, HTTP(S) URLs, models, categories, `docs_url`, and bidirectional placeholder <-> `url_fields` consistency; `test_detect_configured_env_vars_returns_names_only` verifies secret values are never serialized).
- **`src/ui/mod.rs`**:
  - Exposed `GET /_gateway/api/llm/catalog/env` (`llm_catalog_env_handler`).
  - Added optional `test_model` to `ProviderTestPayload` for `POST /_gateway/api/gateways/:gw/providers/test`.

### CLI
- **`src/cli.rs` & `src/main.rs`**:
  - Added `--providers openai,anthropic,...` (`value_delimiter = ','`) to `open-gateway init`, backed by `render_sample_config()` and `generate_sample_config_with_providers()` (keeping `generate_sample_config()` backward compatible for existing tests).
  - Emits `[api_key_pools.<pool>]` referencing `$<ENV_VAR>`, `[gateways.<group>.providers.<id>]` with `auth_header`/`auth_prefix`/headers/comments for any non-defaulted templated URL fields, and default `smart` / `fast` / `free` (LLM) or `default` (specialty gateways) combos.
  - Added 3 unit tests covering CLI flag parsing, generated TOML parsing via `GatewayConfig::parse`, and unknown-provider rejection.

### Web UI & Frontend Tests
- **`web/src/types.ts` & `web/src/lib/api.ts`**: Added `CatalogUrlField`, `CatalogEnvDetection`, `auth_header`/`auth_prefix`/`url_fields` on `CatalogProvider`, `api.getCatalogEnv()`, and optional `testModel` on `api.testGatewayProvider()`.
- **`web/src/lib/providerWizard.ts`**: Implemented templated URL helpers (`extractUrlPlaceholders`, `resolveTemplatedBaseUrl`, `effectiveUrlFields`, `getMissingUrlFields`), unsaved-provider test builder (`buildProviderDraftForTest`), and draft generator (`applyWizardSelectionToDraft`) creating providers + `api_key_pools` + `smart`/`fast`/`free` or `default` combos without storing unentered keys.
- **`web/src/components/ProviderSetupWizardModal.tsx`**: Added category-grouped multi-select wizard modal with search, auto-ticked env-detected providers (names only), templated URL inputs with live preview, `"Use env var $NAME"` vs `"Enter API key"` toggle, and per-provider `"Test"` button.
- **`web/src/App.tsx`, `web/src/pages/OverviewPage.tsx`, `web/src/pages/GatewayGroupPage.tsx`**:
  - Added `"Add common providers"` trigger in Overview `"Get started"` card (and above Gateway Groups when configured) plus in Gateway Group Providers tab (header and empty state).
  - Added templated URL field prompts (`{resource}`, `{deployment}`, `{api_version}`, `{project_id}`, `{location}`, `{region}`, `{account_id}`) + `auth_header` / `auth_prefix` inputs + unresolved-placeholder validation inside the single-provider Drawer, passing primary test model on Test.
- **`web/tests/providerWizard.test.ts`**: Added 4 unit tests covering templated URLs, env-vs-literal test drafts, Azure `api-key` pool headers, `smart`/`fast`/`free` combo generation, unentered-key omission, and non-LLM `default` combo generation.

### Backend Integration Test
- **`tests/provider_presets_integration.rs`**: Added mock-upstream test verifying `/api/llm/catalog` (`azure-openai` `url_fields` & `auth_header`), `/api/llm/catalog/env` (returns env var names only, never values), Azure OpenAI runtime routing (`api-key` header + preserved `?api-version=`), and tiny-chat test fallback when `/models` returns 404.

---

## 2. Config Examples

### Pre-configured Azure OpenAI + OpenAI + Anthropic + Local Ollama (`open-gateway init`)
```bash
open-gateway init -o config.toml --providers openai,anthropic,azure-openai,ollama
```

Generated provider & pool snippets:
```toml
[api_key_pools.azure_openai]
strategy = "round_robin"
header_name = "api-key"
keys = [
    { key = "$AZURE_OPENAI_API_KEY", weight = 1, enabled = true },
]

[gateways.llm.providers.azure-openai]
# Fill templated URL placeholder(s): resource, deployment
format = "openai"
base_url = "https://{resource}.openai.azure.com/openai/deployments/{deployment}?api-version=2025-04-01-preview"
api_key_pool = "azure_openai"
auth_header = "api-key"
auth_prefix = ""
enabled = true
```

### Google Vertex AI & AWS Bedrock (OpenAI-compatible)
```toml
[gateways.llm.providers.vertex-ai]
format = "openai"
base_url = "https://aiplatform.googleapis.com/v1/projects/my-gcp-project/locations/global/endpoints/openapi"
api_key = "$VERTEX_AI_ACCESS_TOKEN"
enabled = true

[gateways.llm.providers.aws-bedrock]
format = "openai"
base_url = "https://bedrock-runtime.us-east-1.amazonaws.com/openai/v1"
api_key = "$AWS_BEARER_TOKEN_BEDROCK"
enabled = true
```

---

## 3. API Examples (`curl`)

Assuming local gateway on `http://127.0.0.1:18800` and master token `Bearer <token>`:

### Fetch built-in provider catalog
```bash
curl -s http://127.0.0.1:18800/_gateway/api/llm/catalog \
  -H "Authorization: Bearer <token>"
```

### Auto-detect configured environment variables (names only, never values)
```bash
curl -s http://127.0.0.1:18800/_gateway/api/llm/catalog/env \
  -H "Authorization: Bearer <token>"
# {"present_env_vars":["OPENAI_API_KEY","PERPLEXITY_API_KEY"],"providers":["openai","perplexity"]}
```

### Test an unsaved wizard / draft provider config (with chat fallback `test_model`)
```bash
curl -s -X POST http://127.0.0.1:18800/_gateway/api/gateways/llm/providers/test \
  -H "Authorization: Bearer <token>" \
  -H "Content-Type: application/json" \
  -d '{
    "provider": "azure-openai",
    "test_model": "gpt-4.1",
    "provider_config": {
      "format": "openai",
      "base_url": "https://my-resource.openai.azure.com/openai/deployments/gpt-4o?api-version=2025-04-01-preview",
      "api_key": "$AZURE_OPENAI_API_KEY",
      "auth_header": "api-key",
      "auth_prefix": "",
      "enabled": true
    }
  }'
```

---

## 4. Verification Results

All checks ran cleanly in `/work/workspace/apps/og-provider-presets` after the final code edit:

- `cargo fmt && cargo fmt --check`: **pass** (exit 0)
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo clippy -- -D warnings`: **pass** (exit 0, 0 warnings)
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo test`: **pass** — **270 passed, 0 failed, 0 ignored**:
  - `open_gateway` lib unit tests: `180 passed` (including `cli::tests` 3/3 and `llm::catalog::tests` 5/5)
  - `tests/provider_presets_integration.rs`: `1 passed` (`catalog_env_endpoint_and_azure_api_key_and_test_fallback`)
  - All other 22 integration test binaries: `89 passed, 0 failed` (`ai_gateway_features_integration`: 14, `alerts_integration`: 2, `antigravity_agent_integration`: 3, `cloudflare_clef_integration`: 3, `combo_slo_integration`: 1, `config_preview`: 2, `cost_forecast_integration`: 1, `decision_rerank_integration`: 2, `doctor_integration`: 4, `gateway_groups_integration`: 8, `gateway_migration`: 8, `gemini_tools_integration`: 5, `live_gateway_integration`: 4, `llm_router_integration`: 8, `phase_d_cache_and_logs`: 4, `phase_e_auto_combo`: 2, `phase_f_decision_unified`: 3, `phase_g_capture`: 4, `phase_i_oauth_core`: 6, `phase_j_oauth_mcp`: 2, `route_preview`: 1, `tts_edge_google_integration`: 2)
- `cd web && bun test`: **pass** — **67 pass, 0 fail** (273 `expect()` calls across 9 files, including `tests/providerWizard.test.ts` 4/4)
- `cd web && bun ./node_modules/typescript/bin/tsc --noEmit`: **pass** (exit 0)
- `cd web && bun ./node_modules/vite/bin/vite.js build`: **pass** (1670 modules transformed, built in 20.57s; note `node` binary is unavailable on `PATH` in this environment so `bun` executed `vite.js`)

---

## 5. Known Limits & Edge Cases

- **GitHub Models retirement**: GitHub Models (`models.github.ai`) was retired on July 30, 2026; the `github_models` preset is updated with a deprecation note pointing users to Azure OpenAI / Azure AI Foundry instead.
- **Vertex AI short-lived credentials**: The Vertex AI OpenAI-compatible preset expects a short-lived GCP OAuth2/ADC Bearer token (`$VERTEX_AI_ACCESS_TOKEN`, e.g., via `gcloud auth application-default print-access-token`); long-lived GCP service-account signing uses OAuth pools (`oauth_pools`) rather than static API keys.
- **Azure OpenAI endpoint modes**: The `azure-openai` preset targets deployment-scoped URLs (`https://{resource}.openai.azure.com/openai/deployments/{deployment}?api-version={api_version}`) with `auth_header = "api-key"`. Users on Azure next-gen `/openai/v1` endpoints can replace `base_url` with `https://{resource}.openai.azure.com/openai/v1` and omit `deployment`/`api_version`.
- **CLI templated URL placeholders**: `open-gateway init --providers ...` fills `url_fields` that have defaults (`api_version`, `location`, `region`) and preserves missing placeholders (`{resource}`, `{deployment}`, `{account_id}`, `{project_id}`) with a TOML comment prompting the operator to fill them before sending requests.
- **UI provider test for non-`/models` upstreams**: Providers without `GET /models` fall back to a 1-token `POST /chat/completions` probe only when `format == "openai"` and `test_model` is passed (supplied automatically by the wizard and catalog-selected Drawer form).
