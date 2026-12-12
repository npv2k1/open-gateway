# Provider-native tools review

OpenAI-compatible chat now accepts native tool declarations alongside client functions. The gateway chooses an upstream payload for each attempted target and reports skipped names in `x-og-native-tools-skipped`. The response header describes the target that produced the response. The provider and combo editors use the backend capability table, and the OpenAI Playground can request the tools and display returned citations.

| Upstream | Native tool | Wire format |
| --- | --- | --- |
| Gemini `generateContent` and Gemini CLI / Code Assist | `google_search` or `web_search`, `url_context`, `code_execution` | `googleSearch`, `urlContext`, `codeExecution` entries in `tools` |
| Anthropic Messages | `web_search` | `web_search_20250305` server tool |
| OpenAI-compatible Chat Completions, `gpt-5-search-api` | `web_search` | `web_search_options` |
| Other formats and unknown tool names | — | Skipped and logged at debug level |

Gemini citations appear as OpenAI `url_citation` annotations. The message includes the original `grounding_metadata` and `url_context_metadata` when available. Streaming sends these fields on the finish chunk. The gateway accumulates Gemini grounding chunks in order and converts attributable UTF-8 byte offsets to character offsets. Citation ranges need a matching text part and valid bounds. Unattributed sources still appear as citations. Gemini code and execution results are rendered in the assistant text.

## Configure

```toml
[gateways.llm]
kind = "llm"
path = "/llm/v1"

[gateways.llm.providers.gemini]
format = "gemini"
base_url = "https://generativelanguage.googleapis.com"
api_key = "$GEMINI_API_KEY"
native_tools = ["google_search"]

[[gateways.llm.combos]]
id = "search"
targets = [{ provider = "gemini", model = "gemini-2.5-flash" }]

[[gateways.llm.combos]]
id = "read-urls"
targets = [{ provider = "gemini", model = "gemini-2.5-flash", native_tools = ["url_context"] }]

[[gateways.llm.combos]]
id = "plain"
targets = [{ provider = "gemini", model = "gemini-2.5-flash", native_tools = [] }]
```

Explicit request-level native declarations replace the configured list. Otherwise the target list takes precedence over the provider list. An empty target list disables inherited defaults. The ordinary `tools` function declarations are independent. An explicit `tool_choice: "none"` suppresses native injection. Use an OpenAI search model only if you want its intrinsic search behavior.

## Call

```sh
curl -i 'http://127.0.0.1:18800/llm/v1/chat/completions' \
  -H "Authorization: Bearer ${OG_TOKEN}" \
  -H 'Content-Type: application/json' \
  -d '{"model":"plain","messages":[{"role":"user","content":"Summarize https://example.org"}],"tools":[{"type":"url_context"}]}'

curl -i -N 'http://127.0.0.1:18800/llm/v1/chat/completions' \
  -H "Authorization: Bearer ${OG_TOKEN}" \
  -H 'Content-Type: application/json' \
  -d '{"model":"search","stream":true,"messages":[{"role":"user","content":"Find recent sources on solar energy"}],"web_search_options":{}}'
```

The usage JSON records `grounded: true` when the upstream reports search activity, citations, or successful URL retrieval. Existing rows default to false. This counts requests with reported evidence. Provider-specific tool-call metering and pricing remain separate. Native-tool requests and routes that can inject native defaults bypass the response cache.

## Limits

Gemini `generateContent` and OpenAI search requests preserve client functions and skip native injection when both are requested. Anthropic accepts its search tool alongside client functions. Google's documented mixed built-in and client-function workflow uses the Interactions API. Gemini models and Code Assist can have different tool availability, and the upstream still decides whether to execute an offered tool. OpenAI search options pass through to the supported OpenAI Chat Completions model. For Gemini and Anthropic they act as a search request, with provider defaults for search settings. The OpenAI search model searches intrinsically. [Gemini tool combinations](https://aistudio.google.com/docs/tool-combination), [OpenAI Chat Completions search](https://developers.openai.com/api/docs/guides/tools-web-search), [Anthropic web search](https://platform.claude.com/docs/en/agents-and-tools/tool-use/web-search-tool).

## Verification

Translation tests cover each tool encoding, mixed function/native requests, unsupported tool skipping, precedence, citation offsets, raw response metadata, and code text. The mock Gemini test exercises the chat API, skipped header, cache bypass, late streaming metadata and usage persistence.

- `cargo fmt -- --check` and all 240 Rust tests passed.
- Strict Clippy passed for the library, binaries, and gateway integration test. The all-target run reported eight existing lints in `tests/phase_g_capture.rs` for default-field reassignment and redundant borrows.
- All 59 web tests, TypeScript, and the Node Vite build passed. Vite emitted its bundle-size warning.
