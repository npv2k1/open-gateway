# JSON Guard review

JSON Guard runs on OpenAI Chat Completions for `response_format.type = "json_schema"` and `"json_object"`. It checks every returned choice, removes surrounding Markdown fences or leading prose when it can extract a complete JSON value, and validates schemas locally with Draft 2020-12. JSON object mode only checks JSON syntax. OpenAI-compatible adapters retain the original response format, and Gemini GenerateContent receives its native `responseMimeType` and `responseJsonSchema` fields. [Gemini GenerateContent reference](https://ai.google.dev/api/generate-content)

The first repair submits the original conversation, the invalid assistant output, and validation feedback to the same resolved target at temperature zero. Subsequent repairs use the remaining targets in the original resolved order. A format-specific upstream HTTP 400 or 422 before the first completion can use one repair slot for a prompt-only retry on the rejecting target. The guard still validates that response locally.

Responses expose `x-og-json-guard: valid`, `repaired`, or `failed`. On exhaustion, the latest model completion and its finish reason are returned as received, with validation errors in `og_json_guard.errors`. An invalid input schema returns HTTP 400. If the upstream produces no readable completion, callers receive the corresponding upstream or stream assembly error.

The Combo editor exposes enablement and the repair count. The Playground accepts JSON object or JSON Schema response formats and displays the status and any errors. Usage logs expose the parent request ID as `repair_of` on model calls, including the initial call. Each call carries its own billable cost and capture. The parent has zero billed tokens and cost so aggregate queries count spend once. The response report sums upstream cost and tokens. Search Usage Logs for the returned `x-open-gateway-request-id` to find those calls and their captures.

## Configuration

Add this setting to an existing LLM combo. Defaults are enabled with two repairs, and values above eight are capped at eight. Zero enables validation without retries.

```toml
[[gateways.llm.combos]]
id = "structured"
json_guard = { enabled = true, max_repairs = 2, repair_strategy = "same_then_next" }
targets = [
  { provider = "primary", model = "model-a", priority = 1 },
  { provider = "fallback", model = "model-b", priority = 2 }
]
```

Set `json_guard = { enabled = false }` on a combo or add `"og_json_guard": false` to an individual request to bypass the guard. The gateway removes that request option before forwarding.

## API examples

```sh
curl -i http://127.0.0.1:18820/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -H "Authorization: Bearer ${OG_TOKEN}" \
  -d '{
    "model": "structured",
    "messages": [{"role": "user", "content": "Count the letters in cat."}],
    "response_format": {
      "type": "json_schema",
      "json_schema": {
        "name": "letter_count", "strict": true,
        "schema": {
          "type": "object",
          "properties": {"count": {"type": "integer"}},
          "required": ["count"], "additionalProperties": false
        }
      }
    }
  }'
```

```sh
curl -i -N http://127.0.0.1:18820/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -H "Authorization: Bearer ${OG_TOKEN}" \
  -d '{
    "model": "structured", "stream": true,
    "stream_options": {"include_usage": true},
    "messages": [{"role": "user", "content": "Give me a one-key JSON object."}],
    "response_format": {"type": "json_object"}
  }'
```

## Behavior and limits

- Guarded streams are buffered before the gateway sends its first SSE chunk. A repair adds the latency of a non-stream generation. The final SSE stream includes the guard report immediately before `[DONE]`. The standard usage chunk follows `stream_options.include_usage`.
- Active guard requests bypass the response cache. The schema has a 64 KiB limit, local schema references are supported, and validation runs offline. Stream collection is bounded at 16 MiB with a 2 MiB completion-assembly limit.
- When the repair chain runs out of targets, it stops even if repair slots remain. A Split result is validated after merge. Split combos without direct targets have no eligible repair route. Retail calls validate the initial result within the existing single-call credit hold. Arena runs keep their existing judge and replay behavior.
- This branch has no Responses ingress. When integrating the Responses branch, its `text.format` should map to the normalized Chat Completions `response_format` before execution and preserve the status, errors, and aggregated usage when serializing Responses output.

## Verification

The mock-upstream cases cover fenced and prefixed JSON, a same-target repair, the next-target fallback, preserved output and finish reason after exhaustion, JSON object parse-only behavior, native format rejection, both opt-outs, stream replay, aggregated usage, and capture of all attempts. Unit tests cover Draft 2020-12 tuple validation, local references, and Gemini request translation.

- `cargo fmt --check` and `cargo clippy --offline -- -D warnings` passed.
- `cargo test --offline --no-fail-fast` passed 268 tests with the loopback runner restricting listeners to `127.0.0.1:18800–18899`.
- `bun test` passed 63 tests. TypeScript checking and the Vite production build passed. Vite reported its bundle-size warning.
