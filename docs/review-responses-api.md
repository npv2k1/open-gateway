# Responses API review

The LLM gateway now serves OpenAI Responses at `{llm-prefix}/responses` and at the default-group alias `/v1/responses`. The adapter turns Responses input into the shared Chat Completions representation, then calls the normal provider routing and translation pipeline. OpenAI and compatible local services receive Chat Completions, Anthropic receives Messages, and Gemini receives GenerateContent. The gateway issues and owns response IDs across provider changes.

| Method and path relative to the LLM prefix | Behavior |
| --- | --- |
| `POST /responses` | Create a response, optionally using SSE, background execution, or a prior response. |
| `GET /responses/{id}` | Retrieve the current state, output items, and usage. |
| `GET /responses/{id}/input_items` | List the input items submitted for this turn. Supports `limit`, `order`, `after`, and `before`. |
| `POST /responses/{id}/cancel` | Cancel an active background response. Repeated cancellation returns its terminal state. |
| `DELETE /responses/{id}` | Delete the response and prevent any active worker from restoring it. |

The Playground has an **OpenAI Responses (stateful)** option. Each chat submission sends the newest turn and the last successful response ID. The response ID list is scoped to the endpoint and credential, and **Clear** starts a new chain. Connection checks and compare runs use independent stateless requests. The usage log's ingress selector filters both the table and CSV export.

## Configuration

Use an existing LLM group and combo. A minimal OpenAI-compatible example is below.

```toml
[responses]
retention_days = 30

[gateways.chat]
kind = "llm"
path = "/chat/v1"
default = true

[gateways.chat.providers.openai]
format = "openai"
base_url = "https://api.openai.com/v1"
api_key = "$OPENAI_API_KEY"

[[gateways.chat.combos]]
id = "assistant"
targets = [{ provider = "openai", model = "gpt-4.1-mini" }]
```

A master token or Virtual Key is required for stored requests. Virtual keys can retrieve, continue, cancel, and delete only their own responses. The master can access all responses under their LLM gateway prefix. A missing, expired, or foreign response ID returns HTTP 404. Generation uses the normal gateway and model ACLs and rate and budget limits. Polling, cancellation, and deletion check key identity and gateway permission without consuming generation quota.

## Curl examples

Create a stored response, then pass its ID to a second turn. Use a different allowed combo in the same LLM group to change provider during the conversation.

```sh
base=http://127.0.0.1:18800/v1/responses
first=$(curl -fsS "$base" \
  -H "Authorization: Bearer $OG_VIRTUAL_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"model":"assistant","input":"My preferred language is Vietnamese."}')
id=$(jq -r .id <<< "$first")

curl -fsS "$base" \
  -H "Authorization: Bearer $OG_VIRTUAL_KEY" \
  -H 'Content-Type: application/json' \
  -d "$(jq -nc --arg id "$id" '{model:"assistant",input:"Which language should you use?",previous_response_id:$id}')"

curl -fsS "$base/$id/input_items?order=asc" \
  -H "Authorization: Bearer $OG_VIRTUAL_KEY"
curl -fsS -X DELETE "$base/$id" \
  -H "Authorization: Bearer $OG_VIRTUAL_KEY"
```

Stream SSE with `curl -N`. For background polling, set `background: true` in the create request and use the returned ID.

```sh
curl -NsS "$base" \
  -H "Authorization: Bearer $OG_VIRTUAL_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"model":"assistant","input":"Give me a short example.","stream":true,"store":false}'

curl -fsS -X POST "$base/$background_id/cancel" \
  -H "Authorization: Bearer $OG_VIRTUAL_KEY"
```

## Translation and limits

- Input supports strings, message items, text, URL or inline images, file parts, and function call results. Function tools, named tool choices, JSON schemas, maximum output tokens, temperature, and supported reasoning-effort levels map to provider fields. File IDs are provider-specific. File URLs and inline media use the upstream's document capabilities. The gateway passes media references to upstreams.
- Output includes message text and refusals, function calls and their arguments, usage, URL annotations, and reasoning summaries when the provider supplies them. Built-in web search uses the existing native-tool capability checks. Gemini supplies URL annotations where available. The transport emits numbered SSE lifecycle and delta events through `response.completed`, `response.incomplete`, or `response.failed`. [Responses SSE schema](https://developers.openai.com/api/reference/resources/responses/streaming-events) · [Claude structured outputs](https://platform.claude.com/docs/en/build-with-claude/structured-outputs)
- SQLite stores the current turn plus normalized assistant history. Top-level instructions apply to the current request. Deleting or aging out an ancestor leaves existing descendant IDs readable and makes their chains unusable for new continuations. Retention runs at startup and hourly, and API reads enforce it immediately. Chains support up to 256 prior turns and an expanded request of up to 16 MiB. [Responses conversation semantics](https://developers.openai.com/api/docs/guides/conversation-state)
- Responses requests use the normal cache policy against expanded history. Responses and Chat Completions use separate cache keys to preserve their different output handling. Cache hits still receive fresh response IDs. The existing opt-in capture policy records the original Responses request, upstream attempts, and normalized Chat output. Capture replay can use a stored predecessor while it remains available. `store:false` bypasses state, response cache, and capture persistence. Usage accounting still records the request with `ingress=responses`.
- The background worker runs in the gateway process. Polling persists through client disconnects. Cancellation fences the stored row and stops local processing, subject to upstream cancellation behavior. In-flight jobs from an earlier process are marked failed on startup. Background mode requires `store:true`. Background streams support the original SSE connection and terminal polling.
- Split combos return HTTP 400 on this ingress. Standard Chat Completions continues to support Split.

## Verification

- `cargo fmt`, `cargo fmt -- --check`, and `cargo clippy --offline -- -D warnings` passed.
- `cargo test --offline --no-fail-fast` passed all 268 tests with debug info disabled. The tests used mock upstreams, and the local runner restricted listener ports to 18800–18899 on `127.0.0.1`.
- The integration tests check a three-turn OpenAI/Anthropic/Gemini chain, function call continuation, JSON Schema and native search translation, SDK aliasing, ownership and model ACLs, deletion and broken lineage, SSE ordering and arguments, cache isolation, stateless capture behavior, and background polling and cancellation. The storage test checks retention and guards against a worker restoring a deleted row.
- All 65 web tests and the TypeScript check passed. Vite built successfully with a bundle-size warning.
