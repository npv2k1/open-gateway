# Open Gateway

A simple and fast API gateway service with API key management and TUI monitoring.

## Features

- 🚀 **High Performance**: Built with Rust and Axum for optimal performance
- 🔧 **TOML Configuration**: Easy-to-read configuration files
- 🔑 **API Key Pool Management**: Support for multiple API key selection strategies
  - Round Robin
  - Random
  - Weighted
- 📊 **Prometheus Metrics**: Built-in metrics endpoint for monitoring
- ❤️ **Health Checks**: Liveness and readiness endpoints
- 🖥️ **TUI Monitor**: Terminal-based dashboard for monitoring
- 🛣️ **Flexible Routing**: Path-based routing with prefix stripping
- 🌐 **Multiple Servers**: Run multiple gateway servers on different ports, each with its own routes
- 🔒 **HTTP/HTTPS Support**: Proxy to both HTTP and HTTPS backend targets
- 🔄 **Hot Reload**: Automatically reload configuration on file changes
- 🌍 **Kong-Style Web Dashboard**: Embedded React + Vite + Tailwind control plane (via `rust-embed`) with Providers, Models & Fallback Chains, Virtual Keys, Playground, SQLite Usage Analytics, Gateway Routes, and Declarative Config
- 🤖 **LLM Model Router (9Router / LiteLLM style)**:
  - Unified OpenAI-compatible (`/v1/chat/completions`, `/v1/embeddings`, `/v1/models`) and Anthropic-compatible (`/v1/messages`) endpoints with SSE streaming
  - Cross-format translation between OpenAI, Anthropic, and Google Gemini
  - Multi-tier fallback chains (`priority`, `round_robin`, `weighted`, `random`) with automatic circuit-breaker cooldowns
  - SQLite persistence for Virtual API Keys (`sk-og-...` with USD budgets, model ACLs, RPM/TPM caps) and request/token/cost audit logs

### Reverse proxy plugins

Open **API Gateway → Plugins**, select a route, and add, edit, reorder, or remove plugins. Use **Review changes** to validate and apply the draft. In TOML, add `[[routes.plugins]]` entries beneath an HTTP or MCP reverse proxy route. The gateway runs these Rust modules in declaration order after matching the route and before selecting upstream credentials. The first rejection ends the request.

| Plugin | Configuration | Behavior |
| --- | --- | --- |
| `key-auth` | `key_hashes` array of SHA-256 hex digests | Requires one matching `X-API-Key` header, removes it before forwarding, and returns 401 on failure. Generate the digest of a high-entropy client key with `printf %s "$CLIENT_KEY" \| sha256sum`. |
| `rate-limiting` | Positive integers `requests` and `window_seconds` | Returns 429 when the route’s fixed-window quota is exhausted. All clients share one counter per route per gateway process. Reloading the router resets the counter. |
| `request-termination` | `message` string | Returns 503 with the configured plain-text body. |

See [config.example.toml](config.example.toml) for a complete route example. To add a built-in plugin, implement `AccessPlugin` in `src/plugins/`, register its typed configuration in `PluginConfig`, and rebuild the gateway.

### Reviewing dashboard changes

Open the configuration review to validate a draft and see affected routes and models. Save & Reload applies the reviewed revision. If another editor saves first, the dashboard keeps your draft so you can review it against the latest configuration. API clients can read the ETag from the configuration endpoint, POST a candidate to its `/preview` subpath, and send the ETag in `If-Match` when saving. A stale revision returns HTTP 409.

### Virtual key budgets for chat

For priced chat requests with an explicit `max_tokens` or `max_completion_tokens`, the gateway reserves estimated USD before calling each target. The estimate uses serialized input size and the requested output limit. A competing request receives HTTP 429 if the available budget cannot cover its estimate. When usage arrives, the gateway charges the reported cost and releases the reservation. This includes streaming responses. Actual cost can exceed the estimate. Requests without an explicit output cap keep the existing spend check.

## Installation

### From Source

```bash
git clone https://github.com/npv2k1/open-gateway.git
cd open-gateway
# Build the embedded dashboard before compiling the binary (Bun 1.4.4+).
(cd web && bun install --frozen-lockfile && bun run build)
cargo build --release
```

To check the dashboard independently, run `cd web && bun run test && bun run typecheck`.
The test script isolates each test file so Happy DOM/React portals cannot leak between suites.

### From Releases

Download the latest binary from the [Releases](https://github.com/npv2k1/open-gateway/releases) page.

## Quick Start

1. Generate a sample configuration file:

```bash
./open-gateway init -o config.toml
```

2. Edit the configuration file to match your needs.

3. Validate the configuration:

```bash
./open-gateway validate -c config.toml
```

4. Start the gateway:

```bash
./open-gateway start -c config.toml
```

5. Or start the gateway with hot reload (auto-reload on config changes):

```bash
./open-gateway start -c config.toml --watch
```

6. Or start the TUI monitor:

```bash
./open-gateway monitor -c config.toml
```

## CLI Commands

```bash
# Show help
./open-gateway --help

# Start the gateway server
./open-gateway start -c config.toml

# Start the gateway server with hot reload
./open-gateway start -c config.toml --watch

# Start the TUI monitor
./open-gateway monitor -c config.toml

# Validate configuration
./open-gateway validate -c config.toml

# Generate sample configuration
./open-gateway init -o config.toml
```

## Google AI Studio

Save this example as `gemini.toml` and supply `GEMINI_API_KEY` in the gateway process environment. The model target is a Gemini Developer API model ID. Replace it with a model available to your AI Studio project when needed. See the [Google AI Studio API key guide](https://aistudio.google.com/docs/api-key).

```toml
[server]
host = "127.0.0.1"
port = 8080

[master_access_token]
enabled = true
tokens = ["Bearer local-gateway-token"]

[llm]
enabled = true
path_prefix = "/v1"
db_path = "./gemini-gateway.db"

[llm.providers.studio]
format = "gemini"
base_url = "https://generativelanguage.googleapis.com/v1beta"
api_key = "$GEMINI_API_KEY"

[[llm.models]]
id = "studio-flash"

[[llm.models.targets]]
provider = "studio"
model = "gemini-3.8-flash"
```

```bash
cargo run -- start -c gemini.toml
```

In another shell, set the base URL to the configured `llm.path_prefix`. The examples use the local gateway token from `gemini.toml`. For native calls, `x-goog-api-key` accepts a gateway master token or virtual API key. The gateway injects the AI Studio credential from its provider configuration.

```bash
GATEWAY_URL=http://127.0.0.1:8080/v1
GATEWAY_KEY=local-gateway-token

curl --fail-with-body -sS "$GATEWAY_URL/chat/completions" \
  -H "Authorization: Bearer $GATEWAY_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"model":"studio-flash","messages":[{"role":"user","content":"Say hello in Vietnamese."}]}'
```

The native generation routes take a configured model ID or alias in the URL. The JSON response carries Gemini fields such as `candidates` and `usageMetadata`. The streaming action emits Gemini SSE events until the connection closes. See the [Gemini generation API reference](https://aistudio.google.com/api-reference/generate-content).

```bash
PAYLOAD='{
  "contents": [
    {"role":"user","parts":[{"text":"My name is An."}]},
    {"role":"model","parts":[{"text":"Nice to meet you, An."}]},
    {"role":"user","parts":[{"text":"What is my name?"}]}
  ],
  "generationConfig":{"temperature":0.4,"maxOutputTokens":256}
}'

curl --fail-with-body -sS "$GATEWAY_URL/models/studio-flash:generateContent" \
  -H "x-goog-api-key: $GATEWAY_KEY" \
  -H 'Content-Type: application/json' \
  -d "$PAYLOAD"

curl --fail-with-body -NsS "$GATEWAY_URL/models/studio-flash:streamGenerateContent?alt=sse" \
  -H "x-goog-api-key: $GATEWAY_KEY" \
  -H 'Content-Type: application/json' \
  -d "$PAYLOAD"
```

Run the mock-upstream integration test with `cargo test --test llm_router_integration gemini_ai_studio_chat_native_and_sse`.

### Text embeddings

Use the configured provider ID followed by `/gemini-embedding-2` with Chat Completions-compatible gateway authentication. With the AI Studio example above, the model ID is `studio/gemini-embedding-2`.

```bash
curl --fail-with-body -sS "$GATEWAY_URL/embeddings" \
  -H "Authorization: Bearer $GATEWAY_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"model":"studio/gemini-embedding-2","input":["First document","Second document"],"dimensions":768}'
```

Google retired `text-embedding-004`. When migrating an existing vector index, regenerate document and query embeddings with the same new model and dimensions. [Gemini embedding migration](https://aistudio.google.com/docs/embeddings#migration)

### Gemini Decision 1

Use `POST /decisions` under the gateway's configured LLM prefix. With the AI Studio provider example above, `studio/gemini-decision-1` selects the model directly. You can also add a configured model ID with a Gemini target of `gemini-decision-1`.

```bash
curl --fail-with-body -sS "$GATEWAY_URL/decisions" \
  -H "x-goog-api-key: $GATEWAY_KEY" \
  -H 'Content-Type: application/json' \
  -d '{
    "model":"studio/gemini-decision-1",
    "input":"A customer received a cracked mug.",
    "questions":{
      "damaged":{"type":"noul","instructions":"Is the item damaged?"},
      "queue":{"type":"choice","instructions":"Choose the support queue",
               "criteria":{"replacement":"Damaged item","general":"Other requests"}}
    }
  }'
```

Responses retain Google's typed `answers` and `usage` fields. The gateway sends requests to Google's beta Decisions endpoint using the configured provider credential. [Gemini Decisions REST reference](https://aistudio.google.com/api-reference/decisions/create-decision)

### Automatic chat model selection with Gemini

In the admin dashboard, open **AI Gateway → Auto Routing**, select **Shadow** or **Active**, and use **Review changes** to apply the policy. Open **Playground** from that page to test the alias and see the routing outcome. **Recent auto requests** shows which model answered and the recorded classifier and request timings.

Use **Difficulty** for Fast and Strong tiers. Choose a saved chat combo or direct targets for each tier. Use **Custom rules** to match requests against your own conditions and send each match to a saved combo. For example, a translation condition can select a multilingual combo. **Default** handles low-confidence matches, classifier errors and unavailable rule destinations. Shadow reports the classification while serving the default route. A selected combo uses its own routing strategy and fallback chain.

You can also configure the same policy in TOML. Replace `gemini` with the name of your existing Gemini provider if it differs. The same Gemini API key is used for both the decision and the selected chat model.

```toml
[llm.auto_routing]
decision_provider = "gemini"
fast_threshold = 0.85
timeout_ms = 750
shadow = false

[[llm.models]]
id = "auto"

[[llm.models.targets]]
provider = "gemini"
model = "gemini-3.8-flash"
priority = 1 # Strong
supports_audio = true

[[llm.models.targets]]
provider = "gemini"
model = "gemini-3.5-flash-lite"
priority = 2 # Fast
supports_audio = true
```

Both generation IDs are configurable. Set `input_cost_per_million` and `output_cost_per_million` on the targets if your virtual key or upstream key uses a USD budget. [Gemini 3.8 Flash](https://aistudio.google.com/docs/models/gemini-3.8-flash) and [Gemini 3.5 Flash-Lite](https://aistudio.google.com/docs/models/gemini-3.5-flash-lite) are the example pair.

To use saved combos, set `fast_combo` and/or `strong_combo` to their model IDs under `[llm.auto_routing]`. For custom rules set `strategy = "custom_rules"`, use `strong_combo` or inline tier 1 as the default, and add `[[llm.auto_routing.rules]]` entries with `condition` and `combo`. A virtual key allowed to call `auto` can use the destinations selected by that policy.

Start the updated gateway and select `auto` with OpenAI format in Playground, or call Chat Completions with a gateway master token or a virtual key whose model allowlist includes `auto`.

```bash
curl -i "$GATEWAY_URL/chat/completions" \
  -H "Authorization: Bearer $GATEWAY_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"model":"auto","messages":[{"role":"user","content":"Translate to English: Cảm ơn bạn."}]}'
```

Set `GATEWAY_URL` to the gateway URL including its LLM prefix, for example `http://localhost:8080/v1`. Check `x-open-gateway-auto-routing` for the classifier outcome and `x-open-gateway-model` for the model that actually replied. The chat call supports streaming. Setting `shadow = true` serves the strong tier while reporting which tier the classifier would choose. The initial threshold is a pilot setting.

The classifier receives text and roles from the conversation. Requests with media, tools, structured outputs, or over 12 KB of serialized classifier context go directly to Strong in Difficulty mode and Default in Custom rules mode. Uncertain decisions and classifier failures use the same route. Selected combos handle retryable generation errors through their configured fallback chains.

Classifier usage is recorded as `auto/decision` with a request ID ending in `_decision`. Both calls count toward upstream key quotas. Virtual-key spend tracks the generation call. The `auto` pilot accepts gateway master and virtual keys.

## Upstream key quotas

In **Providers**, expand **Quotas** under a single key or an inline key. For shared credentials, open **API Key Pools** and expand **Quotas** on the key row. Blank limits are unlimited. **Reset** clears only the selected counter. Counters persist in SQLite across reloads and restarts.

```toml
[llm.providers.studio]
format = "gemini"
base_url = "https://generativelanguage.googleapis.com/v1beta"
api_key = "$GEMINI_API_KEY"
api_key_limits = { rpm = 15, rpd = 1000, tpm = 250000, max_tokens = 1000000, max_budget_usd = 10.0 }
```

For inline `api_keys` and shared pool `keys`, put the same fields in each entry's `limits` table. These limits apply to the LLM router's chat, embeddings, and Jev requests. The gateway skips exhausted keys before sending and tries other eligible keys or targets. It returns HTTP 429 when no key can accept the request due to quota.

RPM and TPM use UTC minute windows. RPD resets at midnight UTC. Total tokens and budget accumulate until reset. Token and estimated cost counters settle when upstream usage arrives, so requests already in flight may take usage over a threshold. Budget-limited keys need configured model prices. Calls without provider usage still consume request counters.

## Provider key diagnostics

In **LLM Providers**, choose **Test keys** for a provider. Use **Test** on an individual key or **Test all keys** to check the active configuration in batches of up to four concurrent requests. Disabled keys can also be tested manually. Results show the outcome, HTTP status when available, and latency. Keys are masked in the results.

Diagnostics call the provider's models endpoint to check access. Model inference can require additional permissions or quota. These probes do not update gateway usage, key quotas, or cooldowns.

## Provider prompt caching

The Usage & Logs dashboard shows cache-read and cache-write token counts across the selected window, grouped by model or provider, and per request. Reported input and total tokens include cached input once. The API preserves the original counters alongside `reported_prompt_tokens`, `reported_total_tokens`, and `prompt_cache`. The usage logs CSV appends those counts, upstream cost and savings estimates, and TTFT in milliseconds. Blank fields indicate data unavailable. An observed miss has zero cache-read tokens.

The gateway reads Gemini `cachedContentTokenCount`, Anthropic cache reads and writes, OpenAI-compatible `prompt_tokens_details`, and DeepSeek's cache hit and miss fields. JSON responses and SSE streams are both measured. The cached breakdown is internal to usage logs and works across gateway ingress formats.

Add optional upstream prices per million tokens for the exact resolved provider and model. This example uses illustrative prices. Use the rates for your model and API tier.

```toml
[llm.prompt_cache_pricing."studio/gemini-3.8-flash"]
input_per_million = 1.0
cache_read_per_million = 0.1
output_per_million = 4.0
```

For providers that charge for writes, set `cache_write_per_million` to the full short or uniform write rate. Set `cache_write_long_per_million` when the long TTL has a distinct rate. The estimate is blank when required prices, output usage, or the long/short split are unavailable. Savings can be negative on a cache write. External storage charges and tools are billed separately. Existing usage prices, virtual key spending, and retail credits keep their existing accounting.

For a benchmark, pin the provider and model, send the same long prefix with several different suffixes, and compare cache-read token share and median/p95 TTFT for misses and hits. Use a different prefix to start another cold group. Keep tool schemas and generation settings stable. Keep a stable `session_id` per tenant and conversation for OpenRouter Chat Completions. The same-format adapter passes the field through to [OpenRouter sticky routing](https://openrouter.ai/docs/guides/best-practices/prompt-caching#provider-sticky-routing). With Gemini native requests, a client-managed `cachedContent` reference is passed to Gemini for supported models.

## Configuration

Open Gateway uses TOML configuration files. Here's an example:

```toml
# Option 1: Single server (backward compatible)
[server]
host = "0.0.0.0"
port = 8080
timeout = 30
max_body_mb = 32  # Largest request body in MB (1-1024); larger requests get HTTP 413

# Option 2: Multiple servers (each with optional route references)
[[servers]]
name = "api-server"
host = "0.0.0.0"
port = 8080
timeout = 30
routes = ["api-v1"]  # Reference routes by name

[[servers]]
name = "admin-server"
host = "0.0.0.0"
port = 9090
# No routes = uses all routes

# Metrics configuration
[metrics]
enabled = true
path = "/metrics"

# Health check configuration
[health]
enabled = true
path = "/health"

# Route configurations
[[routes]]
name = "api-v1"  # Optional name for server references
path = "/api/v1/*"
target = "http://localhost:3001"
strip_prefix = true
methods = ["GET", "POST", "PUT", "DELETE"]
api_key_pool = "default"
description = "API v1 routes"
enabled = true

# API Key Pools
[api_key_pools.default]
strategy = "round_robin"  # Options: round_robin, random, weight
header_name = "X-API-Key"
keys = [
    { key = "api-key-1", weight = 1, enabled = true },
    { key = "api-key-2", weight = 2, enabled = true },
]
```

### Configuration Options

#### Server (Single)

| Option | Description | Default |
|--------|-------------|---------|
| `host` | Host to bind to | `0.0.0.0` |
| `port` | Port to bind to | `8080` |
| `timeout` | Request timeout in seconds | `30` |

#### Servers (Multiple)

Use `[[servers]]` to configure multiple servers. Each server can have its own set of routes.

| Option | Description | Default |
|--------|-------------|---------|
| `name` | Server name (for display) | `host:port` |
| `host` | Host to bind to | `0.0.0.0` |
| `port` | Port to bind to | `8080` |
| `timeout` | Request timeout in seconds | `30` |
| `routes` | List of route names/paths to use | All routes |

**Note:** If `routes` is not specified or empty, the server will use all enabled routes.

#### Web UI

A dashboard and configuration editor is built into the binary (no extra files to deploy).

```toml
[ui]
enabled = true
path = "/_gateway"      # open http://localhost:8080/_gateway/

[admin]                 # needed to edit config from the UI (read-only without it)
enabled = true
path = "/admin/config"

[master_access_token]   # strongly recommended when admin is enabled
enabled = true
tokens = ["Bearer change-me"]
# Optional: sign in to the web UI with a PIN or password (min 6 characters) instead
# of pasting a token. Generate the hash with `echo 246810 | open-gateway hash-password`
# or Settings → Master Access Token Guard. A correct PIN gives a 30-day session;
# 10 failed attempts in 10 minutes lock sign-in for everyone (master tokens still work).
# password_hash = "$argon2id$v=19$m=19456,t=2,p=1$..."
```

| Option | Description | Default |
|--------|-------------|---------|
| `enabled` | Serve the web UI | `false` |
| `path` | Mount path (cannot be `/`) | `/_gateway` |

The UI shows live request counts, error rate, requests/second, traffic per path and recent requests
(`GET {path}/api/status`, no secrets in the response). With the Admin API enabled you can add, edit,
enable/disable and delete routes, manage API key pools and keys, change server/endpoint/token
settings, or edit the raw JSON config. **Save** writes the TOML config file and reloads the gateway.

When the master access token guard is on, the page itself loads without a token; click
**Access token** and enter the full header value (for example `Bearer change-me`). It is kept in the
browser's localStorage and sent on every API call. Metrics shown are in-memory and reset on reload.

#### Routes

| Option | Description | Required |
|--------|-------------|----------|
| `name` | Route name (for server references) | No |
| `path` | Path pattern (supports `*` wildcard) | Yes |
| `target` | Target URL (HTTP or HTTPS) | Yes |
| `strip_prefix` | Strip matched prefix from path | No (default: false) |
| `methods` | HTTP methods to match (empty = all) | No |
| `api_key_pool` | API key pool name to use | No |
| `headers` | Additional headers to add | No |
| `auth` | `none` forwards every request, `virtual_key` requires a virtual API key or the master access token | No (default: `none`) |
| `description` | Route description | No |
| `enabled` | Whether route is enabled | No (default: true) |

**Note:** The `target` field supports both `http://` and `https://` URLs for proxying to HTTP or HTTPS backends.

**Authentication:** routes are public by default and pass the client's `Authorization` header on, so the upstream authenticates its own clients. The master access token guard covers only the gateway's own endpoints (admin, dashboard API, metrics). To authenticate at the gateway, set `auth = "virtual_key"` or add the `key-auth` plugin. With `virtual_key`, any active key works, its RPM limit and budget apply, and the key is removed before forwarding. Protect routes that use `api_key_pool` or `oauth_pool`: without authentication, anyone who can reach the gateway can use those credentials.

#### API Key Pools

| Option | Description | Default |
|--------|-------------|---------|
| `strategy` | Selection strategy | `round_robin` |
| `header_name` | Header name for API key (used when injecting as header) | `Authorization` |
| `query_param_name` | Query parameter name for API key (used when injecting as query param) | None |
| `keys` | List of API keys | Required |

**Note:** If `query_param_name` is set, the API key will be injected into the target URL's query parameters instead of as a header.

##### API Key Configuration

| Option | Description | Default |
|--------|-------------|---------|
| `key` | The API key value | Required |
| `weight` | Weight for weighted selection | `1` |
| `enabled` | Whether key is enabled | `true` |

## Metrics

The gateway exposes Prometheus metrics at the `/metrics` endpoint (configurable):

- `gateway_requests_total`: Total number of requests (labels: method, path, status)
- `gateway_request_latency_seconds`: Request latency histogram (labels: method, path)
- `gateway_active_connections`: Number of active connections (labels: route)
- `gateway_api_key_usage_total`: Total number of requests per API key (labels: api_key (hashed), route)

**Note**: API keys are hashed before being used as metric labels to protect sensitive credentials while maintaining observability.

## Health Checks

The gateway provides health check endpoints:

- `GET /health`: Returns health status in JSON format

```json
{
  "status": "healthy",
  "version": "0.1.0",
  "uptime_seconds": 3600
}
```

## TUI Monitor

The TUI monitor provides a terminal-based dashboard with:

- **Overview Tab**: Metrics summary and health status
- **Routes Tab**: List of configured routes with details
- **Config Tab**: Current configuration overview
- **Help Tab**: Keyboard shortcuts and documentation

### Keyboard Shortcuts

| Key | Action |
|-----|--------|
| `Tab` / `→` | Next tab |
| `Shift+Tab` / `←` | Previous tab |
| `1-4` | Jump to tab |
| `h` | Help tab |
| `↑` / `k` | Previous route (in Routes tab) |
| `↓` / `j` | Next route (in Routes tab) |
| `q` / `Esc` | Quit |

## Development

### Prerequisites

- Rust 1.70 or later

### Building

```bash
cargo build
```

### Running Tests

```bash
cargo test
```

### Running Clippy (Linter)

```bash
cargo clippy -- -D warnings
```

### Formatting Code

```bash
cargo fmt
```

## License

This project is licensed under either of

- Apache License, Version 2.0, ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

The [admin sandbox API and Playground](docs/SANDBOX.md) support isolated E2B shell sessions.
