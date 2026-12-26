# MCP gateway: tool call log, combos, codemode workflows and code mode

This page covers four features of the unified MCP gateway (`[mcp]`):

1. **Tool call log**: every `tools/call` is stored and shown in the web UI.
2. **Combos**: a named slice of the gateway that a client selects with a request header.
3. **Codemode workflows**: a repeated sequence of tool calls packed into one MCP tool.
4. **Code mode**: two tools, search and execute, in place of every upstream tool. The agent
   writes JavaScript that calls the tools.

A virtual key reaches only the servers in its *Allowed MCP servers* list. This holds for
`tools/list`, `tools/call`, resources, prompts, workflows and code mode. A key with an empty list
sees no tools. The master token sees everything.

All four are edited in the web UI under **MCP Gateway** (tabs *Combos*, *Workflows*,
*Code mode*, *Tool call log*) or in `config.toml`.

## 1. Tool call log

Every tool call that goes through the gateway gets one row in the SQLite table
`mcp_tool_calls`:

| Field | Meaning |
|---|---|
| `call_id` | Id of this call |
| `parent_id` | `call_id` of the workflow or code run that made this call |
| `tool` / `server` / `original_tool` | Namespaced tool, upstream server, upstream tool name (`server` is empty for a workflow or a code mode tool) |
| `combo` | Combo the client selected, if any |
| `source` | `rpc` (MCP endpoint), `dashboard` (web tester), `workflow` (a step) or `codemode` (called from code) |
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

## 4. Code mode

### Why

Every tool definition a client loads costs tokens on each request. With code mode the client loads
two tools, whatever the number of upstream tools. The agent also filters and joins data in code, so
large intermediate results never enter the model's context.

### Turn it on

```toml
[mcp.codemode]
mode = "opt_in"                       # off (default) | opt_in | default_on | enforced
allow_non_master = false              # true = virtual keys may run code too
direct_tools = ["*__delete_*"]        # stay normal tools, cannot be called from code
timeout_seconds = 60                  # whole run, waiting for tools included (1-300)
cpu_ms = 1000                         # JavaScript time only (10-30000)
memory_mb = 32                        # JavaScript heap (4-256)
max_calls = 50                        # tool calls per run, shared with workflows
max_concurrent_calls = 8              # tool calls in flight (1-64)
max_output_chars = 24000              # longest result (500-1000000)
```

| `mode` | Code mode is on for |
|---|---|
| `off` | Nobody |
| `opt_in` | Clients that connect to `/mcp?codemode=search_and_execute` |
| `default_on` | Everyone except clients that connect to `/mcp?codemode=off` |
| `enforced` | Everyone |

A caller that may not run code gets the normal tool list in every mode. With `allow_non_master =
false`, that is every caller without the master token, including anonymous callers of a gateway
that has the master token turned off.

```json
{
  "mcpServers": {
    "open-gateway": {
      "type": "http",
      "url": "http://localhost:8080/mcp?codemode=search_and_execute",
      "headers": { "Authorization": "Bearer <master token>" }
    }
  }
}
```

### What the client sees

- `codemode__search { query?, server?, limit? }` returns matching tools as TypeScript signatures.
- `codemode__execute { code }` runs an async arrow function and returns its value.
- Workflows (`wf__*`) and tools that match `direct_tools`.

```js
async () => {
  const { items } = await codemode.gh__search({ q: "is:open label:bug" });
  const issues = await Promise.all(items.map(i => codemode.gh__get_issue({ number: i.number })));
  return issues.filter(i => i.comments > 5).map(i => i.title);
}
```

- A call returns `structuredContent`, else the text parsed as JSON, else the text. A result with
  images or other content comes back whole.
- A failed tool throws an `Error`, which the code can catch.
- `console.log` output is added to the result.
- Await every call. A call that is not awaited may not run.
- The code is JavaScript, not TypeScript. It has no `fetch`, timers, imports or files.
- When a run fails, the result lists the tool calls it already made. They are not undone.

### Rules

- Calls from code pass the same combo, key and server checks as a direct `tools/call`.
- Code cannot call workflows, the ad-hoc runner, code mode itself or `direct_tools`.
- Hidden upstream tools still answer a direct `tools/call`. Code mode shortens the tool list; it
  is not an access control. Use combos and key grants for that.
- A client that asks before each tool call only asks once per run. List tools that should always
  ask in `direct_tools`.
- At most 8 runs at once per gateway. More get an error that asks to retry.
- The log stores the run with its code (first 4000 characters), and each call with `source =
  codemode` and `parent_id` set to the run.

### Sandbox

Each run starts the `open-gateway` program again as a child process that holds a QuickJS engine.
The child does not receive the gateway's environment variables or configuration, and the code only
has the `codemode` and `console` objects on top of the language. A child that passes its CPU or
time limit is killed.

This is not a virtual machine: the child runs as the same operating system user as the gateway, so
a bug in the engine could expose what that user can read. Keep `allow_non_master = false` when
people you do not trust hold keys.

The *Code mode* tab has a box to search tools and run code as an admin, even while `mode` is
`off`.

## Ideas (not built)

- Approve single calls in the middle of a run.
- Save code as a named tool.
- Record a session from the log and turn it into a workflow with arguments already wired.
- Per-combo budgets and rate limits.
- Log retention by age as well as row count.
