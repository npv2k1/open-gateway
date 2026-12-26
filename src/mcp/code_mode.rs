//! Code mode: the client sees `codemode__search` and `codemode__execute` instead of every
//! upstream tool, and the agent writes JavaScript that calls the tools.
//!
//! The code runs in [`super::sandbox_js`]. Every tool call it makes comes back here and goes
//! through the same combo, key and server policy checks as a direct `tools/call`.

use super::combo::{glob_matches, McpCallContext};
use super::sandbox_js::{self, Limits, ToolRequest};
use super::{codemode, ts_types, AggregatedToolInfo, McpGateway};
use futures::future::join_all;
use futures::stream::{FuturesUnordered, StreamExt};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

pub const SEARCH_TOOL: &str = "codemode__search";
pub const EXECUTE_TOOL: &str = "codemode__execute";

/// Executions running at once in one gateway
pub(super) const MAX_EXECUTIONS: usize = 8;

const SEARCH_LIMIT: usize = 10;
const SEARCH_LIMIT_MAX: usize = 50;

/// What the caller may use, for one search
struct Catalog {
    tools: Vec<AggregatedToolInfo>,
    unavailable: Vec<String>,
}

/// State of one tool call made by the code, reported when an execution fails
struct CallRecord {
    tool: String,
    status: &'static str,
}

pub fn is_code_mode_tool(name: &str) -> bool {
    name == SEARCH_TOOL || name == EXECUTE_TOOL
}

/// Value a tool call has inside the code: `structuredContent`, text parsed as JSON, plain text,
/// or the whole result when it holds images or other content
fn unwrap_result(result: &Value) -> Value {
    if let Some(structured) = result.get("structuredContent") {
        return structured.clone();
    }
    let only_text = result["content"]
        .as_array()
        .is_some_and(|items| items.iter().all(|c| c["type"] == "text"));
    if !only_text {
        return result.clone();
    }
    let text = codemode::extract_text(result);
    serde_json::from_str(text.trim()).unwrap_or(Value::String(text))
}

/// Relevance of a tool for lowercase query words; 0 means no match
fn score(tool: &AggregatedToolInfo, words: &[String]) -> usize {
    let name = tool.name.to_lowercase();
    let parts: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).collect();
    let description = tool.description.as_deref().unwrap_or("").to_lowercase();
    words
        .iter()
        .map(|w| {
            let in_name = if parts.contains(&w.as_str()) {
                6
            } else if name.contains(w.as_str()) {
                3
            } else {
                0
            };
            in_name + usize::from(description.contains(w.as_str()))
        })
        .sum()
}

fn truncate(text: String, max: usize) -> String {
    let total = text.chars().count();
    if total <= max {
        return text;
    }
    let kept: String = text.chars().take(max).collect();
    format!(
        "{kept}\n--- TRUNCATED: {max} of {total} characters. Return less data from the code ---"
    )
}

impl McpGateway {
    pub(super) fn is_direct_tool(&self, name: &str) -> bool {
        self.config
            .codemode
            .direct_tools
            .iter()
            .any(|p| glob_matches(p, name))
    }

    /// The two tools listed in code mode
    pub(super) fn code_mode_tools(&self, ctx: &McpCallContext) -> Vec<Value> {
        let mut servers: Vec<String> = self
            .config
            .servers
            .iter()
            .filter(|(name, s)| s.enabled && ctx.allows_server(name))
            .map(|(name, s)| match s.description.as_deref().map(str::trim) {
                Some(d) if !d.is_empty() => format!("{name} ({d})"),
                _ => name.clone(),
            })
            .collect();
        servers.sort();
        let cm = &self.config.codemode;
        vec![
            json!({
                "name": SEARCH_TOOL,
                "description": format!(
                    "Find tools to use in {EXECUTE_TOOL}. Returns TypeScript signatures. Call this before calling a tool you have not seen. Servers: {}.",
                    servers.join(", ")
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Words to look for in tool names and descriptions, or an exact tool name. Empty lists everything." },
                        "server": { "type": "string", "description": "Only tools of this server" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": SEARCH_LIMIT_MAX, "default": SEARCH_LIMIT }
                    }
                },
                "annotations": { "readOnlyHint": true }
            }),
            json!({
                "name": EXECUTE_TOOL,
                "description": format!(
                    "Run JavaScript that calls tools. Pass an async arrow function; its return value is the result.\n\
                     - Call tools with `await codemode.<tool>(args)`, using signatures from {SEARCH_TOOL}. Use Promise.all for independent calls. Await every call, or it may not run.\n\
                     - A failed tool throws an Error. A tool that returns JSON gives you the parsed value.\n\
                     - Filter and join data in the code and return only what you need. console.log output is returned too.\n\
                     - Plain JavaScript, not TypeScript. No fetch, timers, imports or files.\n\
                     - Limits: {} tool calls, {} seconds. Finished calls are not undone when the code fails.\n\
                     Example: async () => {{ const {{ items }} = await codemode.gh__search({{ q: \"bug\" }}); return items.map(i => i.title); }}",
                    cm.max_calls.max(1),
                    cm.timeout_seconds
                ),
                "inputSchema": {
                    "type": "object",
                    "required": ["code"],
                    "properties": { "code": { "type": "string", "description": "JavaScript async arrow function" } }
                }
            }),
        ]
    }

    /// Tools callable from code under `ctx`. Reads the 60 second tool cache of each server.
    async fn code_mode_catalog(&self, ctx: &McpCallContext, server: Option<&str>) -> Catalog {
        let mut names: Vec<&String> = self
            .config
            .servers
            .iter()
            .filter(|(n, s)| {
                s.enabled && ctx.allows_server(n) && server.is_none_or(|want| want == n.as_str())
            })
            .map(|(n, _)| n)
            .collect();
        names.sort();
        let found = join_all(names.iter().map(|n| self.chat_tools(n))).await;
        let mut catalog = Catalog {
            tools: Vec::new(),
            unavailable: Vec::new(),
        };
        for (name, tools) in names.into_iter().zip(found) {
            match tools {
                Ok(tools) => catalog.tools.extend(tools.into_iter().filter(|t| {
                    ctx.allows_tool(&t.server, &t.name) && !self.is_direct_tool(&t.name)
                })),
                Err(_) => catalog.unavailable.push(name.clone()),
            }
        }
        catalog
    }

    pub(super) async fn code_mode_search(&self, arguments: &Value, ctx: &McpCallContext) -> Value {
        let query = arguments["query"].as_str().unwrap_or("").to_lowercase();
        let server = arguments["server"].as_str().filter(|s| !s.is_empty());
        let limit = arguments["limit"]
            .as_u64()
            .map_or(SEARCH_LIMIT, |n| (n as usize).clamp(1, SEARCH_LIMIT_MAX));
        let words: Vec<String> = query
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect();
        let catalog = self.code_mode_catalog(ctx, server).await;
        let mut hits: Vec<(usize, AggregatedToolInfo)> = catalog
            .tools
            .into_iter()
            .map(|t| {
                let exact = usize::from(t.name.to_lowercase() == query.trim()) * 1000;
                (exact + score(&t, &words), t)
            })
            .filter(|(points, _)| words.is_empty() || *points > 0)
            .collect();
        hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));

        let total = hits.len();
        let mut text = match total {
            0 => "No tools match. Try other words, or an empty query to list everything.".into(),
            n if n > limit => {
                format!("{n} tools match, showing {limit}. Narrow the query or raise `limit`.")
            }
            n => format!("{n} tools match."),
        };
        for (_, t) in hits.iter().take(limit) {
            text.push_str("\n\n");
            text.push_str(&ts_types::tool_signature(
                &t.name,
                t.description.as_deref(),
                &t.input_schema,
                t.output_schema.as_ref(),
            ));
        }
        if !catalog.unavailable.is_empty() {
            text.push_str(&format!(
                "\n\nServers that did not answer: {}",
                catalog.unavailable.join(", ")
            ));
        }
        codemode::to_tool_result(&Value::String(text))
    }

    /// Run one tool call for the code and return the JSON text the code receives
    async fn code_mode_call(
        &self,
        name: &str,
        arguments: &str,
        ctx: &McpCallContext,
    ) -> Result<String, String> {
        if self.is_codemode_tool(name) {
            return Err(format!("'{name}' cannot be called from code"));
        }
        if self.is_direct_tool(name) {
            return Err(format!(
                "'{name}' cannot be called from code. Call it as a separate tool"
            ));
        }
        let arguments: Value =
            serde_json::from_str(arguments).map_err(|e| format!("Invalid arguments: {e}"))?;
        if !arguments.is_object() {
            return Err(format!("'{name}' takes one object with named arguments"));
        }
        let call = self
            .call_upstream_tool_logged(name, arguments, ctx, None)
            .await?;
        match call.result {
            Some(result) if call.ok && !codemode::result_is_error(&result) => {
                Ok(unwrap_result(&result).to_string())
            }
            Some(result) if call.ok => Err(codemode::extract_text(&result)),
            _ => Err(call.error.unwrap_or_else(|| "The tool call failed".into())),
        }
    }

    pub(super) async fn code_mode_execute(
        &self,
        code: &str,
        ctx: &McpCallContext,
        call_id: &str,
    ) -> Value {
        let cm = &self.config.codemode;
        let limits = Limits {
            timeout: Duration::from_secs(cm.timeout_seconds.max(1)),
            cpu: Duration::from_millis(cm.cpu_ms.max(1)),
            memory_bytes: cm.memory_mb.max(1) << 20,
        };
        let Ok(_permit) = self.code_mode_runs.try_acquire() else {
            return codemode::error_tool_result(
                "Too many code executions are running. Try again in a few seconds",
            );
        };
        let step_ctx = ctx.code_step(call_id);
        let max_calls = cm.max_calls.max(1) as usize;
        let max_in_flight = cm.max_concurrent_calls.max(1);
        let deadline = Instant::now() + limits.timeout;

        let (tx, mut rx) = mpsc::channel::<ToolRequest>(max_in_flight);
        let run = sandbox_js::execute(&self.sandbox_program, code, limits, tx);
        tokio::pin!(run);
        let mut calls: Vec<CallRecord> = Vec::new();
        let mut in_flight = FuturesUnordered::new();
        let mut outcome = None;

        // Serve tool calls until the code ends, then let calls it did not await finish.
        loop {
            if outcome.is_some() && in_flight.is_empty() {
                break;
            }
            tokio::select! {
                biased;
                Some((index, status)) = in_flight.next(), if !in_flight.is_empty() => {
                    let record: &mut CallRecord = &mut calls[index];
                    record.status = status;
                }
                done = &mut run, if outcome.is_none() => outcome = Some(done),
                Some(req) = rx.recv(), if outcome.is_none() && in_flight.len() < max_in_flight => {
                    if calls.len() >= max_calls {
                        let _ = req.reply.send(Err(format!(
                            "This execution already made {max_calls} tool calls, the maximum"
                        )));
                        continue;
                    }
                    let index = calls.len();
                    calls.push(CallRecord { tool: req.name.clone(), status: "unfinished" });
                    let step_ctx = &step_ctx;
                    in_flight.push(async move {
                        let answer = self.code_mode_call(&req.name, &req.arguments, step_ctx).await;
                        let status = if answer.is_ok() { "ok" } else { "failed" };
                        let _ = req.reply.send(answer);
                        (index, status)
                    });
                }
                () = tokio::time::sleep_until(deadline.into()), if outcome.is_some() => break,
            }
        }
        drop(in_flight);

        let outcome = outcome.expect("the loop ends only after the code does");
        let logs = if outcome.logs.is_empty() {
            String::new()
        } else {
            format!("\n\nconsole output:\n{}", outcome.logs.join("\n"))
        };
        match outcome.result {
            Ok(value) => {
                let value: Value = serde_json::from_str(&value).unwrap_or(Value::Null);
                let text = match value {
                    Value::String(s) => s,
                    other => other.to_string(),
                };
                codemode::to_tool_result(&Value::String(
                    truncate(text, cm.max_output_chars) + &logs,
                ))
            }
            Err(message) => {
                let made = if calls.is_empty() {
                    "No tool was called.".to_string()
                } else {
                    let list: Vec<String> = calls
                        .iter()
                        .map(|c| format!("- {}: {}", c.tool, c.status))
                        .collect();
                    format!("Tool calls already made (not undone):\n{}", list.join("\n"))
                };
                let message = truncate(message, cm.max_output_chars);
                codemode::error_tool_result(&format!("{message}\n\n{made}{logs}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, description: &str) -> AggregatedToolInfo {
        AggregatedToolInfo {
            name: name.into(),
            original_name: name.into(),
            server: "s".into(),
            enabled: true,
            description: Some(description.into()),
            input_schema: json!({"type": "object"}),
            output_schema: None,
        }
    }

    #[test]
    fn name_matches_outrank_descriptions() {
        let words = vec!["issue".to_string()];
        let by_word = score(&tool("gh__get_issue", ""), &words);
        let by_part = score(&tool("gh__issues", ""), &words);
        let by_text = score(&tool("gh__search", "Find an issue"), &words);
        assert!(by_word > by_part && by_part > by_text && by_text > 0);
        assert_eq!(score(&tool("pg__query", "Run SQL"), &words), 0);
    }

    #[test]
    fn results_unwrap_to_plain_values() {
        let text = |t: &str| json!({"content": [{"type": "text", "text": t}]});
        assert_eq!(unwrap_result(&text("{\"a\":1}")), json!({"a": 1}));
        assert_eq!(unwrap_result(&text("hello")), json!("hello"));
        assert_eq!(
            unwrap_result(&json!({"content": [], "structuredContent": [1]})),
            json!([1])
        );
        let image = json!({"content": [{"type": "image", "data": "x"}]});
        assert_eq!(unwrap_result(&image), image);
    }

    #[test]
    fn truncation_says_what_was_cut() {
        assert_eq!(truncate("abc".into(), 3), "abc");
        let cut = truncate("é".repeat(10), 4);
        assert!(cut.starts_with("éééé\n--- TRUNCATED: 4 of 10"));
    }
}
