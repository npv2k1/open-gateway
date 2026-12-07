# MCP tool loop review

The LLM gateway can run tools from registered MCP servers for OpenAI Chat Completions and Anthropic Messages. Each model call goes through the existing chat router, provider translators, failover, usage accounting, and capture policy. The gateway discovers only the requested servers. It caches tool schemas for 60 seconds and builds function definitions from the advertised names and input schemas.

The combo editor sets servers, optional tool names, timeouts, parallelism, and client trace exposure. The Virtual Keys editor grants access to specific servers. The Playground can inherit a combo's policy, choose servers for a request, and disable gateway tools for a turn. Its trace panel renders tool metadata when client trace exposure is enabled. Usage log details show the stored trace for the parent and its linked model steps.

## Configuration

```toml
[mcp]
enabled = true

[mcp.servers.inventory]
url = "http://127.0.0.1:18801/mcp"
allowed_tools = ["lookup"]

[gateways.chat]
kind = "llm"
path = "/chat/v1"
default = true
ingress = ["openai", "anthropic"]

[gateways.chat.providers.openai]
format = "openai"
base_url = "https://api.openai.com/v1"
api_key = "$OPENAI_API_KEY"

[[gateways.chat.combos]]
id = "assistant"
targets = [{ provider = "openai", model = "gpt-4.1-mini", supports_tools = true }]
mcp_tools = { servers = ["inventory"], tools = ["inventory__lookup"], max_steps = 8, step_timeout_seconds = 60, parallel_tool_calls = true, expose_trace = false }
```

Set the Virtual Key's `allowed_mcp_servers` to `["inventory"]` in the UI or through the existing create and update key APIs. The migration gives existing keys an empty list, which denies gateway-side MCP execution until an operator grants access. A master token can select any enabled registered server. Registered server allow and deny rules always apply, including for a master token. Combo tool names refer to the names shown on the MCP Gateway page.

## API examples

Use a combo's configured tools by sending a normal chat request.

```sh
curl -fsS http://127.0.0.1:18800/chat/v1/chat/completions \
  -H "Authorization: Bearer $OG_VIRTUAL_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"model":"assistant","messages":[{"role":"user","content":"Look up the stock level for SKU-123."}]}'
```

Select a permitted server and limit model calls for an Anthropic-format request. Use `"mcp":{"servers":[]}` to disable the combo's gateway tools for one turn.

```sh
curl -NsS http://127.0.0.1:18800/chat/v1/messages \
  -H "Authorization: Bearer $OG_VIRTUAL_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"model":"assistant","max_tokens":256,"stream":true,"messages":[{"role":"user","content":"Check SKU-123."}],"mcp":{"servers":["inventory"],"max_steps":3}}'
```

## Execution and limits

- A tool becomes callable only after matching the key, combo, server and discovered catalog policies. Colliding advertised names are removed. Caller-defined function names take precedence. If a model asks for both caller and gateway tools in one reply, the gateway returns the caller's tool calls from that reply and stops the loop before executing the gateway calls.
- A model step may execute up to 16 tools with up to four in flight when parallelism is enabled. The gateway attaches error results for invalid input, transport failures, tool errors, and timeouts. Arguments and model-visible results are limited to 32 KiB each. MCP transport bodies are bounded, and tool responses omit the MCP `_meta` field.
- MCP requests use registered server credentials and headers. Cross-origin redirects stop at the configured server boundary. Key failover for loop tool calls is limited to explicit auth or rate-limit rejections. An ambiguous transport failure can mean the remote tool is still running.
- `max_steps` counts model calls, from 1 to 32. Reaching the limit returns the last assistant text with `finish_reason: "tool_limit"` in Chat Completions or `stop_reason: "tool_limit"` in Anthropic Messages. The total deadline is the smaller of `max_steps × step_timeout_seconds` and 300 seconds.
- The gateway buffers each model step to distinguish an intermediate tool request from the final answer. Streaming callers receive the final reply in SSE format after the loop finishes. Optional `: x-og-tool-step` and `: x-og-tool-trace` comments carry step metadata. Non-streaming responses carry the report in `og_trace` when enabled.
- The parent row stores aggregate cost and tokens in its `tool_loop` report. The child rows carry the billable values so totals and virtual-key spend count each step once. Provider fallbacks remain available in attempt logs. Tool traces record names, argument sizes, timings, and result status. Opt-in Capture can record request and response payloads for each model step.
- Active loops bypass the response cache. Split combos and Antigravity targets use their own execution paths. Capture replay runs without gateway-side MCP execution. The shared chat hook provides the entry point for the Responses adapter. During bundle integration, forward the Responses request's `mcp` object into the normalized chat request and verify the tool loop through Responses.

## Verification

- `cargo fmt`, `cargo fmt -- --check`, and `cargo clippy --offline -- -D warnings` passed.
- `cargo test --offline --no-fail-fast` passed all 267 tests with debug info disabled. The integration suite used mock HTTP and SSE servers with listeners restricted to `127.0.0.1` ports 18800–18899.
- The MCP tests cover schema caching, a single tool, parallel calls, tool errors and output limits, mixed caller and gateway tools, step exhaustion, virtual-key policy changes, final-only SSE for both formats, linked usage, capture, and single-count billing.
- All 65 web tests and TypeScript passed. Vite built successfully with a bundle-size warning.
