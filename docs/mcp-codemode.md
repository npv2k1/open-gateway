# MCP gateway: tool call log, combos and codemode workflows

This page covers three features of the unified MCP gateway (`[mcp]`):

1. **Tool call log**: every `tools/call` is stored and shown in the web UI.
2. **Combos**: a named slice of the gateway that a client selects with a request header.
3. **Codemode workflows**: a repeated sequence of tool calls packed into one MCP tool.

All three are edited in the web UI under **MCP Gateway** (tabs *Combos*, *Workflows*,
*Tool call log*) or in `config.toml`.

## 1. Tool call log

Every tool call that goes through the gateway gets one row in the SQLite table
`mcp_tool_calls`:

| Field | Meaning |
|---|---|
| `call_id` | Id of this call |
| `parent_id` | `call_id` of the workflow run, for calls made by a workflow step |
| `tool` / `server` / `original_tool` | Namespaced tool, upstream server, upstream tool name (`server` is empty for a workflow) |
| `combo` | Combo the client selected, if any |
| `source` | `rpc` (MCP endpoint), `dashboard` (web tester) or `workflow` (a step) |
| `ok`, `error`, `latency_ms` | Outcome. A result with `isError: true` counts as an error |
| `arguments`, `result_preview` | JSON, cut to 4000 and 2000 characters |

```toml
[mcp]
log_tool_calls = true   # default
log_retention = 5000    # newest rows kept (minimum 100)
```

API (under the dashboard base path, default `/_gateway`):

- `GET /api/mcp/logs?tool=&server=&combo=&status=ok|error&parent_id=&limit=&before_id=`
- `GET /api/mcp/logs/stats`: calls, errors and average latency per tool
- `DELETE /api/mcp/logs`

## 2. Combos

A combo limits what one client sees: upstream servers, single tools and workflows. The client
selects it with a header, by default `x-mcp-combo`. Without the header the client sees
everything, as before.

```toml
[mcp]
combo_header = "x-mcp-combo"

[mcp.combos.coding]
description = "GitHub and Postgres, read only"
servers = ["github", "pg"]          # empty = all servers
allowed_tools = []                  # namespaced names, trailing * ok, empty = all
disabled_tools = ["gh_delete_*"]    # turned off in this combo
workflows = ["triage"]              # empty = all workflows
```

Rules:

- `tools/list`, `resources/list` and `prompts/list` only return what the combo allows.
- `tools/call` on a tool outside the combo returns an error: `Tool '<name>' is not available in combo '<combo>'`.
- An unknown or disabled combo returns HTTP 400 with JSON-RPC error `-32602`.
- The response carries `x-open-gateway-mcp-combo: <combo>`.
- Steps inside a workflow obey the combo of the client that called the workflow.

Client config example (`.mcp.json`):

```json
{
  "mcpServers": {
    "open-gateway-coding": {
      "type": "http",
      "url": "http://localhost:8080/mcp",
      "headers": { "x-mcp-combo": "coding" }
    }
  }
}
```

## 3. Codemode workflows

### Why

Agents often run the same chain of calls again and again: search, then fetch each result, then
summarize. Each call is a model round trip with its own tokens. A workflow lets the agent make
**one** call; the gateway runs the steps and passes results between them.

### Config

```toml
[mcp.codemode]
enabled = true                 # expose workflows as tools
workflow_prefix = "wf"         # tool name = "wf__<workflow>"
expose_runner = false          # also expose an ad-hoc runner tool
runner_tool = "codemode__run"
max_calls = 50                 # upstream calls per run

[mcp.workflows.triage]
description = "Search issues and fetch each one"
input_schema = { type = "object", properties = { query = { type = "string" } }, required = ["query"] }

[[mcp.workflows.triage.steps]]
id = "search"
tool = "gh_search"
arguments = { q = "{{input.query}}" }

[[mcp.workflows.triage.steps]]
id = "issues"
tool = "gh_get_issue"
foreach = "{{steps.search.json.items}}"
arguments = { number = "{{item.number}}" }
```

The client then sees a tool `wf__triage` with the input schema above.

### Steps

| Field | Meaning |
|---|---|
| `id` | Name for later references. Default `step<N>` |
| `tool` | Namespaced tool name, the same as in `tools/list` |
| `arguments` | JSON template |
| `when` | Template. The step is skipped when it resolves to a falsy value (`null`, `false`, `0`, `""`, `"false"`, `"0"`, empty array or object) |
| `foreach` | Template that resolves to an array. The step runs once per item |
| `continue_on_error` | Keep going when this step fails. Default: stop and return an `isError` result |

### Templates

A string that is exactly `{{path}}` becomes the raw value (number, object, array). A placeholder
inside a longer string is replaced by its text.

| Path | Value |
|---|---|
| `input.x` | Workflow argument |
| `steps.<id>.json` | Parsed result: `structuredContent`, or the text parsed as JSON |
| `steps.<id>.text` | Joined text content |
| `steps.<id>.result` | Raw MCP result |
| `steps.<id>.ok` / `.error` | Outcome |
| `prev` | Record of the step before |
| `item`, `index` | Current item inside `foreach` |

A `foreach` step's record holds arrays: `json[]`, `text[]`, `result[]`, plus `items`.

`output` is an optional template for the final result. Without it the workflow returns the last
step's result (for a `foreach` step, the array of its JSON values).

### Ad-hoc runner

With `expose_runner = true`, the tool `codemode__run` takes `{ steps, output?, input? }` and
runs them once, without saving. It is useful for an agent that wants to batch calls it plans on
the fly.

### Limits

- A workflow cannot call another workflow or the runner.
- A run stops after `max_calls` upstream calls.
- Each step is logged with `source = workflow` and `parent_id` set to the run's `call_id`. The
  *Tool call log* tab can show all steps of one run.

### Suggestions from the log

`GET /api/mcp/workflows/suggestions?max_gap_secs=120&min_count=2&scan=2000` scans recent client
calls. Calls with the same combo less than `max_gap_secs` apart form a session. Tool sequences of
2 to 4 calls that repeat at least `min_count` times come back as draft workflows. The
*Workflows* tab lists them with a **Create workflow** button. The draft only chains the tools;
wiring the arguments between steps is up to you.

`POST /api/mcp/workflows/test` with `{ name, workflow, arguments, combo? }` runs a workflow from
the editor without saving it. It calls the real upstream tools.

## Phase 2 ideas (not built)

- **Real code mode**: let the agent send a short JavaScript or TypeScript snippet that runs in
  the existing sandbox module, with each upstream tool bound as an async function. This covers
  loops and branches the declarative DSL cannot express.
- Record a session from the log and turn it into a workflow with arguments already wired.
- Per-combo budgets and rate limits.
- Log retention by age as well as row count.
