//! Codemode: run a fixed sequence of MCP tool calls as one tool.
//!
//! A workflow is a list of steps. Each step calls one aggregated tool with an arguments
//! template. Templates read from a context object:
//!
//! - `input.*`: the workflow tool's arguments
//! - `steps.<id>.result | .json | .text | .ok | .error`: earlier steps
//! - `prev.*`: the step just before
//! - `item`, `index`: the current element inside a `foreach` step
//!
//! A string that is exactly `{{path}}` becomes the raw JSON value at `path`; `{{path}}` inside a
//! longer string is replaced by its text. See `docs/mcp-codemode.md`.

use super::combo::McpCallContext;
use super::McpGateway;
use crate::config::{McpWorkflowConfig, McpWorkflowStep};
use crate::storage::McpToolCallLog;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// Look up a dotted path (`steps.a.json.items.0.id`) in `ctx`. Missing paths give `Null`.
pub fn lookup_path(ctx: &Value, path: &str) -> Value {
    let mut cur = ctx;
    for seg in path.trim().split('.').filter(|s| !s.is_empty()) {
        let next = match cur {
            Value::Object(m) => m.get(seg),
            Value::Array(a) => seg.parse::<usize>().ok().and_then(|i| a.get(i)),
            _ => None,
        };
        match next {
            Some(v) => cur = v,
            None => return Value::Null,
        }
    }
    cur.clone()
}

fn value_to_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn resolve_string(s: &str, ctx: &Value) -> Value {
    let trimmed = s.trim();
    if let Some(inner) = trimmed
        .strip_prefix("{{")
        .and_then(|r| r.strip_suffix("}}"))
    {
        if !inner.contains("{{") && !inner.contains("}}") {
            return lookup_path(ctx, inner);
        }
    }
    if !s.contains("{{") {
        return Value::String(s.to_string());
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find("}}") {
            Some(end) => {
                out.push_str(&value_to_text(&lookup_path(ctx, &after[..end])));
                rest = &after[end + 2..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    Value::String(out)
}

/// Resolve every `{{path}}` in a JSON template against `ctx`
pub fn resolve_template(tpl: &Value, ctx: &Value) -> Value {
    match tpl {
        Value::String(s) => resolve_string(s, ctx),
        Value::Array(a) => Value::Array(a.iter().map(|v| resolve_template(v, ctx)).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), resolve_template(v, ctx)))
                .collect(),
        ),
        other => other.clone(),
    }
}

pub fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty() && s != "false" && s != "0",
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

/// Joined text of an MCP `CallToolResult`'s text content
pub fn extract_text(result: &Value) -> String {
    result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|c| c.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// `structuredContent`, or the text content parsed as JSON, or `Null`
pub fn extract_json(result: &Value) -> Value {
    if let Some(sc) = result.get("structuredContent") {
        return sc.clone();
    }
    serde_json::from_str(extract_text(result).trim()).unwrap_or(Value::Null)
}

/// Whether an MCP tool result reports a tool-level error
pub fn result_is_error(result: &Value) -> bool {
    result.get("isError").and_then(Value::as_bool) == Some(true)
}

/// Wrap any JSON value as an MCP `CallToolResult`
pub fn to_tool_result(value: &Value) -> Value {
    let text = match value {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    };
    let mut out = json!({ "content": [{ "type": "text", "text": text }] });
    if value.is_object() {
        out["structuredContent"] = value.clone();
    }
    out
}

pub(super) fn error_tool_result(msg: &str) -> Value {
    json!({ "isError": true, "content": [{ "type": "text", "text": msg }] })
}

fn step_id(idx: usize, step: &McpWorkflowStep) -> String {
    step.id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("step{}", idx + 1))
}

fn step_record(ok: bool, result: Value, error: Option<String>) -> Value {
    json!({
        "ok": ok,
        "text": extract_text(&result),
        "json": extract_json(&result),
        "result": result,
        "error": error,
    })
}

/// Input schema for the ad-hoc runner tool
pub fn runner_input_schema() -> Value {
    json!({
        "type": "object",
        "required": ["steps"],
        "properties": {
            "steps": {
                "type": "array",
                "description": "Ordered tool calls. Each step: {id?, tool, arguments?, when?, foreach?, continue_on_error?}. Strings in arguments may use {{input.x}}, {{steps.<id>.json.field}}, {{steps.<id>.text}}, {{prev.json}}, and {{item}}/{{index}} inside foreach.",
                "items": {
                    "type": "object",
                    "required": ["tool"],
                    "properties": {
                        "id": { "type": "string" },
                        "tool": { "type": "string", "description": "Aggregated tool name from tools/list" },
                        "arguments": { "type": "object" },
                        "when": { "type": "string", "description": "Template; the step runs only if truthy" },
                        "foreach": { "type": "string", "description": "Template resolving to an array; the tool runs once per item" },
                        "continue_on_error": { "type": "boolean" }
                    }
                }
            },
            "input": { "type": "object", "description": "Values available as {{input.*}}" },
            "output": { "description": "Optional output template; default is the last step's result" }
        }
    })
}

pub const RUNNER_DESCRIPTION: &str = "Run several MCP tool calls in one request (codemode). Pass ordered steps; later steps can use earlier results through {{steps.<id>.json...}} templates. Returns the output template or the last step's result.";

/// Outcome of one workflow run, returned to the dashboard tester
#[derive(Debug, Clone, Serialize)]
pub struct WorkflowRunResult {
    pub ok: bool,
    pub call_id: String,
    pub result: Value,
    pub steps: Value,
    pub calls: u32,
    pub error: Option<String>,
}

impl McpGateway {
    /// Run a workflow. Step failures (without `continue_on_error`) end the run with an
    /// `isError` result; the call itself only fails for invalid workflows.
    pub async fn run_workflow(
        &self,
        wf: &McpWorkflowConfig,
        input: Value,
        ctx: &McpCallContext,
        call_id: &str,
    ) -> WorkflowRunResult {
        let step_ctx = ctx.workflow_step(call_id);
        let max_calls = self.config.codemode.max_calls.max(1);
        let mut calls: u32 = 0;
        let mut steps_map = Map::new();
        let mut prev = Value::Null;
        let mut last_output: Option<Value> = None;

        let fail = |msg: String, steps: Map<String, Value>, calls: u32| WorkflowRunResult {
            ok: false,
            call_id: call_id.to_string(),
            result: error_tool_result(&msg),
            steps: Value::Object(steps),
            calls,
            error: Some(msg),
        };

        if wf.steps.is_empty() {
            return fail("Workflow has no steps".into(), steps_map, 0);
        }

        for (idx, step) in wf.steps.iter().enumerate() {
            let id = step_id(idx, step);
            let tool = step.tool.trim();
            if self.is_codemode_tool(tool) {
                return fail(
                    format!("Step '{}': workflows cannot call workflow tools", id),
                    steps_map,
                    calls,
                );
            }
            let mut tctx = json!({
                "input": input,
                "steps": Value::Object(steps_map.clone()),
                "prev": prev,
            });

            if let Some(cond) = step.when.as_deref().filter(|c| !c.trim().is_empty()) {
                if !is_truthy(&resolve_string(cond, &tctx)) {
                    let rec = json!({ "ok": true, "skipped": true, "result": null, "json": null, "text": "" });
                    steps_map.insert(id, rec.clone());
                    prev = rec;
                    continue;
                }
            }

            let args_tpl = step.arguments.clone().unwrap_or_else(|| json!({}));
            let (record, ok, err_msg) = if let Some(each) =
                step.foreach.as_deref().filter(|f| !f.trim().is_empty())
            {
                let items = match resolve_string(each, &tctx) {
                    Value::Array(a) => a,
                    Value::Null => Vec::new(),
                    other => vec![other],
                };
                let mut item_records = Vec::with_capacity(items.len());
                let mut all_ok = true;
                let mut first_err = None;
                for (i, item) in items.into_iter().enumerate() {
                    if calls >= max_calls {
                        return fail(
                            format!("Workflow exceeded max_calls ({})", max_calls),
                            steps_map,
                            calls,
                        );
                    }
                    tctx["item"] = item;
                    tctx["index"] = json!(i);
                    let args = resolve_template(&args_tpl, &tctx);
                    calls += 1;
                    let rec = self.run_step_call(tool, args, &step_ctx).await;
                    if rec["ok"] != json!(true) {
                        all_ok = false;
                        if first_err.is_none() {
                            first_err = rec["error"].as_str().map(str::to_string);
                        }
                        if !step.continue_on_error {
                            item_records.push(rec);
                            break;
                        }
                    }
                    item_records.push(rec);
                }
                let rec = json!({
                    "ok": all_ok,
                    "items": item_records,
                    "result": item_records.iter().map(|r| r["result"].clone()).collect::<Vec<_>>(),
                    "json": item_records.iter().map(|r| r["json"].clone()).collect::<Vec<_>>(),
                    "text": item_records.iter().map(|r| r["text"].clone()).collect::<Vec<_>>(),
                    "error": first_err,
                });
                let out = rec["json"].clone();
                last_output = Some(to_tool_result(&out));
                (rec, all_ok, first_err)
            } else {
                if calls >= max_calls {
                    return fail(
                        format!("Workflow exceeded max_calls ({})", max_calls),
                        steps_map,
                        calls,
                    );
                }
                let args = resolve_template(&args_tpl, &tctx);
                calls += 1;
                let rec = self.run_step_call(tool, args, &step_ctx).await;
                let ok = rec["ok"] == json!(true);
                let err = rec["error"].as_str().map(str::to_string);
                last_output = Some(rec["result"].clone());
                (rec, ok, err)
            };

            steps_map.insert(id.clone(), record.clone());
            prev = record;
            if !ok && !step.continue_on_error {
                return fail(
                    format!(
                        "Step '{}' ({}) failed: {}",
                        id,
                        tool,
                        err_msg.unwrap_or_else(|| "unknown error".into())
                    ),
                    steps_map,
                    calls,
                );
            }
        }

        let result = match &wf.output {
            Some(tpl) => {
                let tctx = json!({
                    "input": input,
                    "steps": Value::Object(steps_map.clone()),
                    "prev": prev,
                });
                to_tool_result(&resolve_template(tpl, &tctx))
            }
            None => last_output.unwrap_or_else(|| to_tool_result(&json!({}))),
        };
        WorkflowRunResult {
            ok: true,
            call_id: call_id.to_string(),
            result,
            steps: Value::Object(steps_map),
            calls,
            error: None,
        }
    }

    async fn run_step_call(&self, tool: &str, args: Value, ctx: &McpCallContext) -> Value {
        match self.call_upstream_tool_logged(tool, args, ctx, None).await {
            Ok(res) if res.ok => {
                let result = res.result.unwrap_or_else(|| json!({}));
                if result_is_error(&result) {
                    let msg = extract_text(&result);
                    step_record(false, result, Some(msg))
                } else {
                    step_record(true, result, None)
                }
            }
            Ok(res) => step_record(false, Value::Null, res.error),
            Err(e) => step_record(false, Value::Null, Some(e)),
        }
    }
}

/// A repeated tool sequence found in the call log, with a draft workflow
#[derive(Debug, Clone, Serialize)]
pub struct WorkflowSuggestion {
    pub name: String,
    pub tools: Vec<String>,
    pub count: usize,
    pub combo: Option<String>,
    pub workflow: McpWorkflowConfig,
}

fn parse_ts(ts: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(ts).ok()
}

/// Find tool sequences (2 to 4 calls) that MCP clients repeat, from oldest-first log rows.
/// Calls belong to one session while they share a combo and come less than `max_gap_secs` apart.
pub fn suggest_sequences(
    rows: &[McpToolCallLog],
    max_gap_secs: i64,
    min_count: usize,
) -> Vec<WorkflowSuggestion> {
    // Split into sessions of successful client calls to upstream tools
    let mut sessions: Vec<Vec<&McpToolCallLog>> = Vec::new();
    let mut last: Option<&McpToolCallLog> = None;
    for r in rows
        .iter()
        .filter(|r| r.source == "rpc" && r.ok && !r.server.is_empty() && r.parent_id.is_none())
    {
        let new_session = match last {
            None => true,
            Some(l) => {
                let gap = match (parse_ts(&l.timestamp), parse_ts(&r.timestamp)) {
                    (Some(a), Some(b)) => (b - a).num_seconds(),
                    _ => i64::MAX,
                };
                l.combo != r.combo || gap > max_gap_secs || gap < 0
            }
        };
        if new_session {
            sessions.push(Vec::new());
        }
        if let Some(s) = sessions.last_mut() {
            s.push(r);
        }
        last = Some(r);
    }

    // Count n-grams, remembering the latest occurrence for draft arguments
    let mut counts: HashMap<Vec<String>, (usize, Vec<&McpToolCallLog>)> = HashMap::new();
    for s in &sessions {
        for n in 2..=4usize {
            if s.len() < n {
                break;
            }
            for w in s.windows(n) {
                let key: Vec<String> = w.iter().map(|r| r.tool.clone()).collect();
                if key.windows(2).all(|p| p[0] == p[1]) {
                    continue; // the same tool repeated is a foreach, not a sequence
                }
                let e = counts.entry(key).or_insert((0, Vec::new()));
                e.0 += 1;
                e.1 = w.to_vec();
            }
        }
    }

    let mut found: Vec<(Vec<String>, usize, Vec<&McpToolCallLog>)> = counts
        .into_iter()
        .filter(|(_, (c, _))| *c >= min_count.max(2))
        .map(|(k, (c, occ))| (k, c, occ))
        .collect();
    // Drop sequences fully covered by a longer one seen as often
    let snapshot = found.clone();
    found.retain(|(k, c, _)| {
        !snapshot.iter().any(|(k2, c2, _)| {
            k2.len() > k.len() && c2 >= c && k2.windows(k.len()).any(|w| w == k.as_slice())
        })
    });
    found.sort_by(|a, b| {
        (b.1 * b.0.len())
            .cmp(&(a.1 * a.0.len()))
            .then(b.0.len().cmp(&a.0.len()))
            .then(a.0.cmp(&b.0))
    });

    found
        .into_iter()
        .take(10)
        .map(|(tools, count, occ)| {
            let steps = occ
                .iter()
                .enumerate()
                .map(|(i, r)| McpWorkflowStep {
                    id: Some(format!("step{}", i + 1)),
                    tool: r.tool.clone(),
                    arguments: Some(
                        r.arguments
                            .as_deref()
                            .and_then(|a| serde_json::from_str::<Value>(a).ok())
                            .filter(Value::is_object)
                            .unwrap_or_else(|| json!({})),
                    ),
                    ..Default::default()
                })
                .collect();
            let name = tools
                .iter()
                .map(|t| t.rsplit("__").next().unwrap_or(t))
                .collect::<Vec<_>>()
                .join("_then_");
            let name: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .take(60)
                .collect();
            WorkflowSuggestion {
                name,
                combo: occ.first().and_then(|r| r.combo.clone()),
                workflow: McpWorkflowConfig {
                    description: Some(format!("Runs {} in one call", tools.join(" → "))),
                    steps,
                    ..Default::default()
                },
                tools,
                count,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_resolve_raw_values_and_interpolate() {
        let ctx = json!({
            "input": { "repo": "a/b", "n": 3 },
            "steps": { "s1": { "json": { "items": [{ "id": 7 }] }, "text": "hello" } },
            "item": "x"
        });
        let tpl = json!({
            "repo": "{{input.repo}}",
            "count": "{{ input.n }}",
            "first": "{{steps.s1.json.items.0.id}}",
            "msg": "Issue #{{steps.s1.json.items.0.id}} in {{input.repo}}: {{steps.s1.text}}",
            "missing": "{{steps.nope.json}}",
            "list": ["{{item}}", 1]
        });
        let out = resolve_template(&tpl, &ctx);
        assert_eq!(out["repo"], "a/b");
        assert_eq!(out["count"], 3);
        assert_eq!(out["first"], 7);
        assert_eq!(out["msg"], "Issue #7 in a/b: hello");
        assert_eq!(out["missing"], Value::Null);
        assert_eq!(out["list"], json!(["x", 1]));
    }

    #[test]
    fn extracts_text_and_json_from_tool_results() {
        let r = json!({ "content": [{ "type": "text", "text": "{\"a\":1}" }] });
        assert_eq!(extract_text(&r), "{\"a\":1}");
        assert_eq!(extract_json(&r), json!({ "a": 1 }));
        let sc = json!({ "content": [], "structuredContent": { "b": 2 } });
        assert_eq!(extract_json(&sc), json!({ "b": 2 }));
        assert!(result_is_error(&json!({ "isError": true })));
        assert!(!is_truthy(&json!([])));
        assert!(is_truthy(&json!("yes")));
        assert_eq!(
            to_tool_result(&json!({ "x": 1 }))["structuredContent"]["x"],
            1
        );
    }

    fn row(tool: &str, secs: i64, combo: Option<&str>) -> McpToolCallLog {
        let ts = chrono::DateTime::parse_from_rfc3339("2026-12-12T00:00:00+00:00").unwrap()
            + chrono::Duration::seconds(secs);
        McpToolCallLog {
            id: 0,
            call_id: secs.to_string(),
            parent_id: None,
            timestamp: ts.to_rfc3339(),
            tool: tool.into(),
            server: "gh".into(),
            original_tool: tool.into(),
            combo: combo.map(str::to_string),
            source: "rpc".into(),
            key_label: None,
            ok: true,
            latency_ms: 1.0,
            error: None,
            arguments: Some(format!("{{\"at\":{}}}", secs)),
            result_preview: None,
        }
    }

    #[test]
    fn suggests_repeated_sequences() {
        let mut rows = Vec::new();
        // Three sessions of search -> get -> comment, far apart
        for base in [0, 1000, 2000] {
            rows.push(row("gh__search", base, None));
            rows.push(row("gh__get", base + 5, None));
            rows.push(row("gh__comment", base + 9, None));
        }
        rows.push(row("pg__query", 3000, None));
        let s = suggest_sequences(&rows, 120, 2);
        assert_eq!(s[0].tools, vec!["gh__search", "gh__get", "gh__comment"]);
        assert_eq!(s[0].count, 3);
        assert_eq!(s[0].name, "search_then_get_then_comment");
        assert_eq!(s[0].workflow.steps.len(), 3);
        assert_eq!(
            s[0].workflow.steps[0].arguments.as_ref().unwrap()["at"],
            2000
        );
        // Shorter sub-sequences with the same count are folded into the longer one
        assert!(!s.iter().any(|x| x.tools == vec!["gh__search", "gh__get"]));
    }
}
