//! Cross-format request and response translation between OpenAI, Anthropic, and Gemini

use crate::config::ProviderFormat;
use crate::llm::types::{IngressFormat, PromptCacheUsage, UsageInfo};
use crate::storage::Storage;
use base64::Engine;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

fn audio_format_to_mime(fmt: &str) -> &'static str {
    match fmt.trim().to_ascii_lowercase().as_str() {
        "mp3" | "mpeg" => "audio/mp3",
        "ogg" | "oga" => "audio/ogg",
        "flac" => "audio/flac",
        "m4a" | "mp4" | "aac" => "audio/mp4",
        "webm" => "audio/webm",
        "opus" => "audio/opus",
        _ => "audio/wav",
    }
}

fn guess_media_mime_from_url(url: &str) -> &'static str {
    let lower = url.to_ascii_lowercase();
    if lower.contains(".png") {
        "image/png"
    } else if lower.contains(".webp") {
        "image/webp"
    } else if lower.contains(".gif") {
        "image/gif"
    } else if lower.contains(".mp3") {
        "audio/mp3"
    } else if lower.contains(".wav") {
        "audio/wav"
    } else {
        "image/jpeg"
    }
}

/// Convert OpenAI `content` into Google Gemini `parts` supporting text, images, and audio
fn openai_content_to_gemini_parts(val: Option<&Value>) -> Vec<Value> {
    match val {
        Some(Value::String(s)) => vec![json!({"text": s})],
        Some(Value::Array(items)) => {
            let mut parts = Vec::new();
            for item in items {
                match item.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                            parts.push(json!({"text": t}));
                        }
                    }
                    Some("image_url") => {
                        if let Some(url) = item
                            .get("image_url")
                            .and_then(|u| u.get("url"))
                            .and_then(Value::as_str)
                        {
                            if let Some(rest) = url.strip_prefix("data:") {
                                if let Some((meta, data)) = rest.split_once(";base64,") {
                                    parts.push(json!({
                                        "inlineData": {
                                            "mimeType": meta,
                                            "data": data
                                        }
                                    }));
                                    continue;
                                }
                            }
                            parts.push(json!({
                                "fileData": {
                                    "mimeType": guess_media_mime_from_url(url),
                                    "fileUri": url
                                }
                            }));
                        }
                    }
                    Some("file") => {
                        let file = &item["file"];
                        if let Some((mime, data)) = document_data(file) {
                            parts.push(json!({"inlineData":{"mimeType":mime,"data":data}}));
                        } else if let Some(uri) = file["file_url"].as_str().or_else(|| {
                            file["file_id"]
                                .as_str()
                                .filter(|id| id.starts_with("https://"))
                        }) {
                            parts.push(
                                json!({"fileData":{"mimeType":"application/pdf","fileUri":uri}}),
                            );
                        }
                    }
                    Some("input_audio") => {
                        if let Some(ia) = item.get("input_audio") {
                            let data = ia.get("data").and_then(Value::as_str).unwrap_or("");
                            let fmt = ia.get("format").and_then(Value::as_str).unwrap_or("wav");
                            if !data.is_empty() {
                                parts.push(json!({
                                    "inlineData": {
                                        "mimeType": audio_format_to_mime(fmt),
                                        "data": data
                                    }
                                }));
                            }
                        }
                    }
                    Some("audio") => {
                        if let Some(src) = item.get("source") {
                            let mime = src
                                .get("media_type")
                                .and_then(Value::as_str)
                                .unwrap_or("audio/wav");
                            let data = src.get("data").and_then(Value::as_str).unwrap_or("");
                            if !data.is_empty() {
                                parts.push(json!({
                                    "inlineData": {
                                        "mimeType": mime,
                                        "data": data
                                    }
                                }));
                            }
                        }
                    }
                    _ => {
                        if let Some(s) = item.as_str() {
                            parts.push(json!({"text": s}));
                        }
                    }
                }
            }
            if parts.is_empty() {
                parts.push(json!({"text": ""}));
            }
            parts
        }
        _ => vec![json!({"text": ""})],
    }
}

/// Extract plain text from an OpenAI `content` value (string or array of content parts)
fn extract_text_from_content(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                if item.get("type").and_then(Value::as_str) == Some("text") {
                    item.get("text").and_then(Value::as_str).map(str::to_string)
                } else {
                    item.as_str().map(str::to_string)
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Convert an OpenAI Chat Completions request JSON into an Anthropic `/v1/messages` request JSON
/// Anthropic requires `max_tokens`. When the client sends none ("no limit"), use the
/// model's maximum output instead of a small cap. Older Claude 3 models have lower limits.
pub fn anthropic_default_max_tokens(upstream_model: &str) -> u64 {
    let m = upstream_model.to_ascii_lowercase();
    if m.contains("claude-3-5") {
        8192
    } else if m.contains("claude-3-") && !m.contains("claude-3-7") {
        4096
    } else {
        32_000
    }
}

pub fn openai_req_to_anthropic(req: &Value, upstream_model: &str) -> anyhow::Result<Value> {
    let messages = req
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("Missing 'messages' array in OpenAI request"))?;

    let mut system_parts: Vec<String> = Vec::new();
    let mut out_messages: Vec<Value> = Vec::new();

    for msg in messages {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
        match role {
            "system" | "developer" => {
                let text = extract_text_from_content(msg.get("content").unwrap_or(&Value::Null));
                if !text.is_empty() {
                    system_parts.push(text);
                }
            }
            "user" => {
                let blocks = openai_content_to_anthropic_blocks(msg.get("content"));
                push_or_merge_anthropic_message(&mut out_messages, "user", blocks);
            }
            "assistant" => {
                let mut blocks = openai_content_to_anthropic_blocks(msg.get("content"));
                if let Some(tool_calls) = msg.get("tool_calls").and_then(Value::as_array) {
                    for tc in tool_calls {
                        let id = tc
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("call_0")
                            .to_string();
                        let func = tc.get("function").unwrap_or(&Value::Null);
                        let name = func
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string();
                        let args_val = match func.get("arguments") {
                            Some(Value::String(s)) => {
                                serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                            }
                            Some(other) if other.is_object() => other.clone(),
                            _ => json!({}),
                        };
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": id,
                            "name": name,
                            "input": args_val
                        }));
                    }
                }
                if blocks.is_empty() {
                    blocks.push(json!({"type": "text", "text": ""}));
                }
                push_or_merge_anthropic_message(&mut out_messages, "assistant", blocks);
            }
            "tool" => {
                let tool_use_id = msg
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("call_0");
                let text = extract_text_from_content(msg.get("content").unwrap_or(&Value::Null));
                let blocks = vec![json!({
                    "type": "tool_result",
                    "tool_use_id": tool_use_id,
                    "content": text
                })];
                push_or_merge_anthropic_message(&mut out_messages, "user", blocks);
            }
            _ => {
                let blocks = openai_content_to_anthropic_blocks(msg.get("content"));
                push_or_merge_anthropic_message(&mut out_messages, "user", blocks);
            }
        }
    }

    let max_tokens = req
        .get("max_tokens")
        .or_else(|| req.get("max_completion_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or_else(|| anthropic_default_max_tokens(upstream_model));

    let mut body = Map::new();
    body.insert("model".to_string(), json!(upstream_model));
    body.insert("max_tokens".to_string(), json!(max_tokens));
    body.insert("messages".to_string(), Value::Array(out_messages));

    if !system_parts.is_empty() {
        body.insert("system".to_string(), json!(system_parts.join("\n\n")));
    }
    if let Some(temp) = req.get("temperature") {
        body.insert("temperature".to_string(), temp.clone());
    }
    if let Some(top_p) = req.get("top_p") {
        body.insert("top_p".to_string(), top_p.clone());
    }
    if let Some(stream) = req.get("stream").and_then(Value::as_bool) {
        body.insert("stream".to_string(), json!(stream));
    }
    if let Some(stop) = req.get("stop") {
        let sequences = match stop {
            Value::String(s) => vec![Value::String(s.clone())],
            Value::Array(arr) => arr.clone(),
            _ => vec![],
        };
        if !sequences.is_empty() {
            body.insert("stop_sequences".to_string(), Value::Array(sequences));
        }
    }
    if let Some(tools) = req.get("tools").and_then(Value::as_array) {
        let converted: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let func = t.get("function")?;
                let name = func.get("name")?.as_str()?;
                let mut tool_obj = json!({
                    "name": name,
                    "input_schema": func.get("parameters").cloned().unwrap_or_else(|| json!({"type": "object", "properties": {}}))
                });
                if let Some(desc) = func.get("description") {
                    tool_obj["description"] = desc.clone();
                }
                Some(tool_obj)
            })
            .collect();
        if !converted.is_empty() {
            body.insert("tools".to_string(), Value::Array(converted));
        }
    }
    if let Some(tc) = req.get("tool_choice") {
        let mapped = match tc {
            Value::String(s) if s == "auto" => Some(json!({"type": "auto"})),
            Value::String(s) if s == "required" => Some(json!({"type": "any"})),
            Value::String(s) if s == "none" && body.contains_key("tools") => {
                Some(json!({"type": "none"}))
            }
            Value::Object(obj) => obj
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .map(|name| json!({"type": "tool", "name": name})),
            _ => None,
        };
        if let Some(m) = mapped {
            body.insert("tool_choice".to_string(), m);
        }
    }

    let mut output_config = Map::new();
    if let Some(schema) = req
        .pointer("/response_format/json_schema/schema")
        .filter(|schema| schema.is_object())
    {
        output_config.insert(
            "format".into(),
            json!({"type":"json_schema","schema":schema}),
        );
    }
    if let Some(effort) = req["reasoning_effort"]
        .as_str()
        .filter(|effort| *effort != "none")
    {
        output_config.insert(
            "effort".into(),
            json!(if effort == "minimal" { "low" } else { effort }),
        );
    }
    if !output_config.is_empty() {
        body.insert("output_config".into(), Value::Object(output_config));
    }

    Ok(Value::Object(body))
}

fn document_data(file: &Value) -> Option<(&str, &str)> {
    let encoded = file["file_data"].as_str()?;
    if let Some(rest) = encoded.strip_prefix("data:") {
        return rest.split_once(";base64,");
    }
    Some(("application/pdf", encoded))
}

fn anthropic_document(file: &Value) -> Option<Value> {
    let source = if let Some((mime, data)) = document_data(file) {
        json!({"type":"base64","media_type":mime,"data":data})
    } else if let Some(url) = file["file_url"].as_str() {
        json!({"type":"url","url":url})
    } else {
        json!({"type":"file","file_id":file["file_id"].as_str()?})
    };
    let mut document = json!({"type":"document","source":source});
    if let Some(name) = file["filename"].as_str() {
        document["title"] = json!(name);
    }
    Some(document)
}

fn openai_content_to_anthropic_blocks(content: Option<&Value>) -> Vec<Value> {
    match content {
        Some(Value::String(s)) => {
            if s.is_empty() {
                vec![]
            } else {
                vec![json!({"type": "text", "text": s})]
            }
        }
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| match p.get("type").and_then(Value::as_str) {
                Some("text") => Some(json!({
                    "type": "text",
                    "text": p.get("text").and_then(Value::as_str).unwrap_or("")
                })),
                Some("image_url") => {
                    let url = p
                        .get("image_url")
                        .and_then(|u| u.get("url"))
                        .and_then(Value::as_str)?;
                    if let Some(rest) = url.strip_prefix("data:") {
                        let (meta, data) = rest.split_once(";base64,")?;
                        Some(json!({
                            "type": "image",
                            "source": { "type": "base64", "media_type": meta, "data": data }
                        }))
                    } else {
                        Some(json!({
                            "type": "image",
                            "source": { "type": "url", "url": url }
                        }))
                    }
                }
                Some("file") => anthropic_document(&p["file"]),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

fn push_or_merge_anthropic_message(messages: &mut Vec<Value>, role: &str, mut blocks: Vec<Value>) {
    if blocks.is_empty() {
        blocks.push(json!({"type": "text", "text": ""}));
    }
    if let Some(last) = messages.last_mut() {
        if last.get("role").and_then(Value::as_str) == Some(role) {
            if let Some(existing) = last.get_mut("content").and_then(Value::as_array_mut) {
                existing.extend(blocks);
                return;
            }
        }
    }
    messages.push(json!({ "role": role, "content": blocks }));
}

/// Convert an Anthropic `/v1/messages` response JSON into an OpenAI Chat Completions response
pub fn anthropic_resp_to_openai(resp: &Value, requested_model: &str) -> (Value, UsageInfo) {
    let mut text_parts: Vec<String> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();

    if let Some(blocks) = resp.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        text_parts.push(t.to_string());
                    }
                }
                Some("tool_use") => {
                    let id = block.get("id").and_then(Value::as_str).unwrap_or("call_0");
                    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                    let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                    let args_str = serde_json::to_string(&input).unwrap_or_else(|_| "{}".into());
                    tool_calls.push(json!({
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": args_str
                        }
                    }));
                }
                _ => {}
            }
        }
    }

    let finish_reason = match resp.get("stop_reason").and_then(Value::as_str) {
        Some("max_tokens") => "length",
        Some("tool_use") => "tool_calls",
        _ => "stop",
    };

    let usage = anthropic_usage(&resp["usage"], UsageInfo::default());

    let mut message = Map::new();
    message.insert("role".to_string(), json!("assistant"));
    if text_parts.is_empty() && !tool_calls.is_empty() {
        message.insert("content".to_string(), Value::Null);
    } else {
        message.insert("content".to_string(), json!(text_parts.join("")));
    }
    if !tool_calls.is_empty() {
        message.insert("tool_calls".to_string(), Value::Array(tool_calls));
    }

    let id = resp
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()));

    let out = json!({
        "id": id,
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": requested_model,
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": finish_reason
        }],
        "usage": {
            "prompt_tokens": usage.prompt_tokens,
            "completion_tokens": usage.completion_tokens,
            "total_tokens": usage.total_tokens
        }
    });

    (out, usage)
}

/// Convert an Anthropic `/v1/messages` request JSON into an OpenAI Chat Completions request JSON
pub fn anthropic_req_to_openai(req: &Value, upstream_model: &str) -> anyhow::Result<Value> {
    let mut out_messages: Vec<Value> = Vec::new();

    if let Some(sys) = req.get("system") {
        let sys_text = match sys {
            Value::String(s) => s.clone(),
            Value::Array(blocks) => blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        };
        if !sys_text.is_empty() {
            out_messages.push(json!({"role": "system", "content": sys_text}));
        }
    }

    let messages = req
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("Missing 'messages' array in Anthropic request"))?;

    for msg in messages {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
        match msg.get("content") {
            Some(Value::String(s)) => {
                out_messages.push(json!({"role": role, "content": s}));
            }
            Some(Value::Array(blocks)) => {
                let mut text_parts: Vec<Value> = Vec::new();
                let mut tool_calls: Vec<Value> = Vec::new();
                let mut tool_results: Vec<Value> = Vec::new();

                for block in blocks {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            text_parts.push(json!({
                                "type": "text",
                                "text": block.get("text").and_then(Value::as_str).unwrap_or("")
                            }));
                        }
                        Some("image") => {
                            if let Some(src) = block.get("source") {
                                if src.get("type").and_then(Value::as_str) == Some("base64") {
                                    let mime = src
                                        .get("media_type")
                                        .and_then(Value::as_str)
                                        .unwrap_or("image/png");
                                    let data =
                                        src.get("data").and_then(Value::as_str).unwrap_or("");
                                    text_parts.push(json!({
                                        "type": "image_url",
                                        "image_url": {"url": format!("data:{};base64,{}", mime, data)}
                                    }));
                                } else if let Some(url) = src.get("url").and_then(Value::as_str) {
                                    text_parts.push(json!({
                                        "type": "image_url",
                                        "image_url": {"url": url}
                                    }));
                                }
                            }
                        }
                        Some("audio") => {
                            if let Some(src) = block.get("source") {
                                let mime = src
                                    .get("media_type")
                                    .and_then(Value::as_str)
                                    .unwrap_or("audio/wav");
                                let fmt = mime.split('/').nth(1).unwrap_or("wav");
                                let data = src.get("data").and_then(Value::as_str).unwrap_or("");
                                if !data.is_empty() {
                                    text_parts.push(json!({
                                        "type": "input_audio",
                                        "input_audio": { "data": data, "format": fmt }
                                    }));
                                }
                            }
                        }
                        Some("tool_use") => {
                            let id = block.get("id").and_then(Value::as_str).unwrap_or("call_0");
                            let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                            let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                            tool_calls.push(json!({
                                "id": id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": serde_json::to_string(&input).unwrap_or_else(|_| "{}".into())
                                }
                            }));
                        }
                        Some("tool_result") => {
                            let tool_use_id = block
                                .get("tool_use_id")
                                .and_then(Value::as_str)
                                .unwrap_or("call_0");
                            let content_str = extract_text_from_content(
                                block.get("content").unwrap_or(&Value::Null),
                            );
                            tool_results.push(json!({
                                "role": "tool",
                                "tool_call_id": tool_use_id,
                                "content": content_str
                            }));
                        }
                        _ => {}
                    }
                }

                if !tool_results.is_empty() {
                    out_messages.extend(tool_results);
                }
                if !text_parts.is_empty() || !tool_calls.is_empty() {
                    let mut m = Map::new();
                    m.insert("role".to_string(), json!(role));
                    if text_parts.len() == 1
                        && text_parts[0].get("type").and_then(Value::as_str) == Some("text")
                    {
                        m.insert(
                            "content".to_string(),
                            text_parts[0].get("text").cloned().unwrap_or(json!("")),
                        );
                    } else if !text_parts.is_empty() {
                        m.insert("content".to_string(), Value::Array(text_parts));
                    } else {
                        m.insert("content".to_string(), Value::Null);
                    }
                    if !tool_calls.is_empty() {
                        m.insert("tool_calls".to_string(), Value::Array(tool_calls));
                    }
                    out_messages.push(Value::Object(m));
                }
            }
            _ => {}
        }
    }

    let mut body = Map::new();
    body.insert("model".to_string(), json!(upstream_model));
    body.insert("messages".to_string(), Value::Array(out_messages));

    if let Some(max_tokens) = req.get("max_tokens") {
        body.insert("max_tokens".to_string(), max_tokens.clone());
    }
    if let Some(temp) = req.get("temperature") {
        body.insert("temperature".to_string(), temp.clone());
    }
    if let Some(top_p) = req.get("top_p") {
        body.insert("top_p".to_string(), top_p.clone());
    }
    let stream = req.get("stream").and_then(Value::as_bool).unwrap_or(false);
    if stream {
        body.insert("stream".to_string(), json!(true));
        body.insert("stream_options".to_string(), json!({"include_usage": true}));
    }
    if let Some(stop) = req.get("stop_sequences") {
        body.insert("stop".to_string(), stop.clone());
    }
    if let Some(tools) = req.get("tools").and_then(Value::as_array) {
        let converted: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let name = t.get("name")?.as_str()?;
                let mut fn_obj = json!({
                    "name": name,
                    "parameters": t.get("input_schema").cloned().unwrap_or_else(|| json!({"type": "object", "properties": {}}))
                });
                if let Some(desc) = t.get("description") {
                    fn_obj["description"] = desc.clone();
                }
                Some(json!({"type": "function", "function": fn_obj}))
            })
            .collect();
        if !converted.is_empty() {
            body.insert("tools".to_string(), Value::Array(converted));
        }
    }
    if let Some(tc) = req.get("tool_choice") {
        let mapped = match tc.get("type").and_then(Value::as_str) {
            Some("auto") => Some(json!("auto")),
            Some("none") => Some(json!("none")),
            Some("any") => Some(json!("required")),
            Some("tool") => tc
                .get("name")
                .and_then(Value::as_str)
                .map(|name| json!({"type": "function", "function": {"name": name}})),
            _ => None,
        };
        if let Some(m) = mapped {
            body.insert("tool_choice".to_string(), m);
        }
    }

    Ok(Value::Object(body))
}

/// Convert an OpenAI Chat Completions response JSON into an Anthropic `/v1/messages` response
pub fn openai_resp_to_anthropic(resp: &Value, requested_model: &str) -> (Value, UsageInfo) {
    let choice = resp
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .unwrap_or(&Value::Null);

    let msg = choice.get("message").unwrap_or(&Value::Null);
    let mut blocks: Vec<Value> = Vec::new();

    if let Some(text) = msg.get("content").and_then(Value::as_str) {
        if !text.is_empty() {
            blocks.push(json!({"type": "text", "text": text}));
        }
    }

    if let Some(tool_calls) = msg.get("tool_calls").and_then(Value::as_array) {
        for tc in tool_calls {
            let id = tc.get("id").and_then(Value::as_str).unwrap_or("toolu_0");
            let func = tc.get("function").unwrap_or(&Value::Null);
            let name = func.get("name").and_then(Value::as_str).unwrap_or("");
            let input = match func.get("arguments") {
                Some(Value::String(s)) => {
                    serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                }
                Some(v) if v.is_object() => v.clone(),
                _ => json!({}),
            };
            blocks.push(json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": input
            }));
        }
    }

    if blocks.is_empty() {
        blocks.push(json!({"type": "text", "text": ""}));
    }

    let stop_reason = match choice.get("finish_reason").and_then(Value::as_str) {
        Some("length") => "max_tokens",
        Some("tool_calls") => "tool_use",
        _ => "end_turn",
    };

    let usage = extract_openai_usage(resp);
    let id = resp
        .get("id")
        .and_then(Value::as_str)
        .map(|s| format!("msg_{}", s))
        .unwrap_or_else(|| format!("msg_{}", uuid::Uuid::new_v4().simple()));

    let out = json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": requested_model,
        "content": blocks,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": {
            "input_tokens": usage.prompt_tokens,
            "output_tokens": usage.completion_tokens
        }
    });

    (out, usage)
}

pub const GEMINI_SKIP_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";

/// Gemini 3 and newer reject function-call history without a `thoughtSignature`.
pub fn is_gemini_3_model(model: &str) -> bool {
    let bare = model.trim().strip_prefix("models/").unwrap_or(model.trim());
    bare.to_ascii_lowercase()
        .strip_prefix("gemini-")
        .and_then(|rest| rest.split(['.', '-']).next())
        .and_then(|major| major.parse::<u32>().ok())
        .is_some_and(|major| major >= 3)
}

fn extract_inline_thought_signature(obj: &Value) -> Option<String> {
    obj.get("extra_content")
        .and_then(|ec| ec.get("google"))
        .and_then(|g| g.get("thought_signature"))
        .and_then(Value::as_str)
        .or_else(|| obj.get("thought_signature").and_then(Value::as_str))
        .or_else(|| obj.get("thoughtSignature").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn decode_json_pointer_segment(seg: &str) -> String {
    seg.replace("~1", "/").replace("~0", "~")
}

fn resolve_local_ref<'a>(
    reference: &str,
    defs: &'a Map<String, Value>,
    definitions: &'a Map<String, Value>,
) -> Option<&'a Value> {
    if let Some(name) = reference.strip_prefix("#/$defs/") {
        let decoded = decode_json_pointer_segment(name);
        return defs.get(&decoded);
    }
    if let Some(name) = reference.strip_prefix("#/definitions/") {
        let decoded = decode_json_pointer_segment(name);
        return definitions.get(&decoded);
    }
    None
}

fn schema_contains_ref(val: &Value) -> bool {
    match val {
        Value::Object(map) => map.contains_key("$ref") || map.values().any(schema_contains_ref),
        Value::Array(arr) => arr.iter().any(schema_contains_ref),
        _ => false,
    }
}

/// Cycle guard and total budget for `$ref` inlining; refs left over keep their `$defs`.
struct RefExpansion {
    active: HashSet<String>,
    budget: usize,
}

const MAX_REF_EXPANSIONS: usize = 256;

fn normalize_schema_node(
    node: &Value,
    defs: &Map<String, Value>,
    definitions: &Map<String, Value>,
    refs: &mut RefExpansion,
) -> Value {
    match node {
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|item| normalize_schema_node(item, defs, definitions, refs))
                .collect(),
        ),
        Value::Object(map) => {
            if let Some(ref_str) = map.get("$ref").and_then(Value::as_str) {
                if refs.budget > 0 && !refs.active.contains(ref_str) {
                    if let Some(target) = resolve_local_ref(ref_str, defs, definitions) {
                        refs.budget -= 1;
                        refs.active.insert(ref_str.to_string());
                        let mut merged = match target {
                            Value::Object(m) => m.clone(),
                            _ => Map::new(),
                        };
                        for (k, v) in map {
                            if k != "$ref" {
                                merged.insert(k.clone(), v.clone());
                            }
                        }
                        let resolved =
                            normalize_schema_node(&Value::Object(merged), defs, definitions, refs);
                        refs.active.remove(ref_str);
                        return resolved;
                    }
                }
            }

            let mut out = Map::new();
            for (k, v) in map {
                match k.as_str() {
                    "$schema" | "$id" | "$comment" | "$anchor" | "$vocabulary" => continue,
                    "const" => {
                        out.insert("enum".to_string(), Value::Array(vec![v.clone()]));
                    }
                    "properties" | "patternProperties" => {
                        if let Some(props) = v.as_object() {
                            let mut new_props = Map::new();
                            for (pk, pv) in props {
                                new_props.insert(
                                    pk.clone(),
                                    normalize_schema_node(pv, defs, definitions, refs),
                                );
                            }
                            out.insert(k.clone(), Value::Object(new_props));
                        } else {
                            out.insert(k.clone(), v.clone());
                        }
                    }
                    "items" | "not" => {
                        out.insert(k.clone(), normalize_schema_node(v, defs, definitions, refs));
                    }
                    "additionalProperties" => {
                        if v.is_object() {
                            out.insert(
                                k.clone(),
                                normalize_schema_node(v, defs, definitions, refs),
                            );
                        } else {
                            out.insert(k.clone(), v.clone());
                        }
                    }
                    "anyOf" | "oneOf" | "allOf" | "prefixItems" => {
                        if let Some(arr) = v.as_array() {
                            out.insert(
                                k.clone(),
                                Value::Array(
                                    arr.iter()
                                        .map(|item| {
                                            normalize_schema_node(item, defs, definitions, refs)
                                        })
                                        .collect(),
                                ),
                            );
                        } else {
                            out.insert(k.clone(), v.clone());
                        }
                    }
                    "$defs" | "definitions" => {
                        if let Some(sub) = v.as_object() {
                            let mut new_sub = Map::new();
                            for (dk, dv) in sub {
                                new_sub.insert(
                                    dk.clone(),
                                    normalize_schema_node(dv, defs, definitions, refs),
                                );
                            }
                            out.insert(k.clone(), Value::Object(new_sub));
                        }
                    }
                    _ => {
                        out.insert(k.clone(), v.clone());
                    }
                }
            }
            Value::Object(out)
        }
        _ => node.clone(),
    }
}

/// Normalize a JSON Schema from OpenAI/Anthropic tools into a clean JSON Schema suitable for Gemini `parametersJsonSchema`.
pub fn normalize_gemini_tool_schema(schema: &Value) -> Value {
    let Some(root_obj) = schema.as_object() else {
        return json!({"type": "object", "properties": {}});
    };

    let defs = root_obj
        .get("$defs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let definitions = root_obj
        .get("definitions")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let mut refs = RefExpansion {
        active: HashSet::new(),
        budget: MAX_REF_EXPANSIONS,
    };
    let mut normalized = normalize_schema_node(schema, &defs, &definitions, &mut refs);

    if let Some(obj) = normalized.as_object_mut() {
        let defs_val = obj.get("$defs").cloned();
        let definitions_val = obj.get("definitions").cloned();
        obj.remove("$defs");
        obj.remove("definitions");
        // Only keep $defs / definitions if an unresolved/cyclic $ref still references them
        let remaining_has_ref = obj.contains_key("$ref") || obj.values().any(schema_contains_ref);
        if remaining_has_ref {
            if let Some(d) = defs_val {
                obj.insert("$defs".to_string(), d);
            }
            if let Some(d) = definitions_val {
                obj.insert("definitions".to_string(), d);
            }
        }
        if !obj.contains_key("type") {
            obj.insert("type".to_string(), json!("object"));
        }
    } else {
        return json!({"type": "object", "properties": {}});
    }

    normalized
}

fn openai_tool_choice_to_gemini(choice: &Value) -> Option<Value> {
    match choice {
        Value::String(s) => match s.as_str() {
            "auto" => Some(json!({ "functionCallingConfig": { "mode": "AUTO" } })),
            "none" => Some(json!({ "functionCallingConfig": { "mode": "NONE" } })),
            "required" | "any" => Some(json!({ "functionCallingConfig": { "mode": "ANY" } })),
            _ => None,
        },
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("function") {
                if let Some(name) = map
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .filter(|n| !n.is_empty())
                {
                    return Some(json!({
                        "functionCallingConfig": {
                            "mode": "ANY",
                            "allowedFunctionNames": [name]
                        }
                    }));
                }
            }
            None
        }
        _ => None,
    }
}

/// Convert an OpenAI Chat Completions request JSON into a Google Gemini `generateContent` payload
pub fn openai_req_to_gemini(req: &Value) -> anyhow::Result<Value> {
    openai_req_to_gemini_with_context(req, None, None)
}

/// Convert an OpenAI Chat Completions request JSON into a Google Gemini `generateContent` payload,
/// resolving cached `thoughtSignature` tokens and applying Gemini 3.x fallback rules when available.
pub fn openai_req_to_gemini_with_context(
    req: &Value,
    upstream_model: Option<&str>,
    storage: Option<&Storage>,
) -> anyhow::Result<Value> {
    let messages = req
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("Missing 'messages' array in OpenAI request"))?;

    let mut system_parts: Vec<Value> = Vec::new();
    let mut contents: Vec<Value> = Vec::new();
    let mut call_id_to_name: HashMap<String, String> = HashMap::new();
    let mut last_was_tool_turn = false;
    let mut call_order: Vec<String> = Vec::new();
    let mut tool_turn_positions: Vec<usize> = Vec::new();
    let is_gem3 = upstream_model.is_some_and(is_gemini_3_model);

    for msg in messages {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
        match role {
            "system" | "developer" => {
                let text = extract_text_from_content(msg.get("content").unwrap_or(&Value::Null));
                if !text.is_empty() {
                    system_parts.push(json!({"text": text}));
                }
            }
            "user" => {
                last_was_tool_turn = false;
                let parts = openai_content_to_gemini_parts(msg.get("content"));
                contents.push(json!({
                    "role": "user",
                    "parts": parts
                }));
            }
            "assistant" => {
                last_was_tool_turn = false;
                let mut parts: Vec<Value> = if msg.get("content").is_some() {
                    let raw = openai_content_to_gemini_parts(msg.get("content"));
                    raw.into_iter()
                        .filter(|p| p.get("text").and_then(Value::as_str) != Some(""))
                        .collect()
                } else {
                    vec![]
                };

                // Echo a client-preserved text signature on the last assistant text part.
                if let Some(sig) = extract_inline_thought_signature(msg) {
                    if let Some(last_text_obj) = parts
                        .iter_mut()
                        .rev()
                        .find(|p| p.get("text").is_some())
                        .and_then(Value::as_object_mut)
                    {
                        last_text_obj.insert("thoughtSignature".to_string(), json!(sig));
                    }
                }

                if let Some(tool_calls) = msg.get("tool_calls").and_then(Value::as_array) {
                    for (tc_idx, tc) in tool_calls.iter().enumerate() {
                        let func = tc.get("function").unwrap_or(&Value::Null);
                        let name = func
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string();
                        let call_id = tc.get("id").and_then(Value::as_str);
                        if let Some(id) = call_id {
                            call_id_to_name.insert(id.to_string(), name.clone());
                            call_order.push(id.to_string());
                        }
                        let args = match func.get("arguments") {
                            Some(Value::String(s)) => {
                                serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                            }
                            Some(v) if v.is_object() => v.clone(),
                            _ => json!({}),
                        };
                        let sig = extract_inline_thought_signature(tc)
                            .or_else(|| {
                                storage.and_then(|st| {
                                    call_id
                                        .and_then(|id| st.get_thought_signature(id).ok().flatten())
                                })
                            })
                            .or_else(|| {
                                if tc_idx == 0 && is_gem3 {
                                    Some(GEMINI_SKIP_THOUGHT_SIGNATURE.to_string())
                                } else {
                                    None
                                }
                            });
                        let mut part = json!({
                            "functionCall": { "name": name, "args": args }
                        });
                        if let Some(s) = sig {
                            part.as_object_mut()
                                .unwrap()
                                .insert("thoughtSignature".to_string(), json!(s));
                        }
                        parts.push(part);
                    }
                }
                if !parts.is_empty() {
                    contents.push(json!({"role": "model", "parts": parts}));
                }
            }
            "tool" => {
                let call_id = msg
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let name = call_id_to_name
                    .get(call_id)
                    .cloned()
                    .or_else(|| msg.get("name").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_else(|| "tool".to_string());
                let text = extract_text_from_content(msg.get("content").unwrap_or(&Value::Null));
                let response_obj = serde_json::from_str::<Value>(&text)
                    .ok()
                    .filter(|v| v.is_object())
                    .unwrap_or_else(|| json!({"result": text}));
                let fn_resp_part = json!({
                    "functionResponse": {
                        "name": name,
                        "response": response_obj
                    }
                });
                let position = call_order
                    .iter()
                    .rposition(|id| id == call_id)
                    .unwrap_or(usize::MAX);
                if !last_was_tool_turn {
                    contents.push(json!({ "role": "user", "parts": [] }));
                    tool_turn_positions.clear();
                    last_was_tool_turn = true;
                }
                let at = tool_turn_positions.partition_point(|p| *p <= position);
                tool_turn_positions.insert(at, position);
                if let Some(parts_arr) = contents
                    .last_mut()
                    .and_then(|c| c.get_mut("parts"))
                    .and_then(Value::as_array_mut)
                {
                    parts_arr.insert(at, fn_resp_part);
                }
            }
            _ => {}
        }
    }

    let mut body = Map::new();
    body.insert("contents".to_string(), Value::Array(contents));
    if !system_parts.is_empty() {
        body.insert(
            "systemInstruction".to_string(),
            json!({"parts": system_parts}),
        );
    }

    let mut gen_cfg = Map::new();
    if let Some(temp) = req.get("temperature") {
        gen_cfg.insert("temperature".to_string(), temp.clone());
    }
    if let Some(top_p) = req.get("top_p") {
        gen_cfg.insert("topP".to_string(), top_p.clone());
    }
    if let Some(max_t) = req
        .get("max_tokens")
        .or_else(|| req.get("max_completion_tokens"))
    {
        gen_cfg.insert("maxOutputTokens".to_string(), max_t.clone());
    }
    if let Some(stop) = req.get("stop") {
        let seqs = match stop {
            Value::String(s) => vec![Value::String(s.clone())],
            Value::Array(arr) => arr.clone(),
            _ => vec![],
        };
        if !seqs.is_empty() {
            gen_cfg.insert("stopSequences".to_string(), Value::Array(seqs));
        }
    }
    let format = &req["response_format"];
    match format["type"].as_str() {
        Some("json_schema") => {
            if let Some(schema) = format["json_schema"].get("schema") {
                gen_cfg.insert("responseMimeType".to_string(), json!("application/json"));
                gen_cfg.insert("responseJsonSchema".to_string(), schema.clone());
            }
        }
        Some("json_object") => {
            gen_cfg.insert("responseMimeType".to_string(), json!("application/json"));
        }
        _ => {}
    }
    if let Some(effort) = req["reasoning_effort"].as_str() {
        let model = upstream_model
            .unwrap_or_default()
            .trim_start_matches("models/");
        if model.starts_with("gemini-3") {
            let level = match effort {
                "none" | "minimal" => "MINIMAL",
                "low" => "LOW",
                "medium" => "MEDIUM",
                _ => "HIGH",
            };
            gen_cfg.insert("thinkingConfig".into(), json!({"thinkingLevel":level}));
        } else if model.starts_with("gemini-2.5") {
            let budget = match effort {
                "none" => 0,
                "minimal" | "low" => 1024,
                "medium" => 4096,
                _ => 8192,
            };
            gen_cfg.insert("thinkingConfig".into(), json!({"thinkingBudget":budget}));
        }
    }
    if !gen_cfg.is_empty() {
        body.insert("generationConfig".to_string(), Value::Object(gen_cfg));
    }

    if let Some(tools) = req.get("tools").and_then(Value::as_array) {
        let decls: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let func = t.get("function")?;
                let name = func.get("name")?.as_str()?;
                let raw_params = func
                    .get("parameters")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                let mut d = json!({
                    "name": name,
                    "parametersJsonSchema": normalize_gemini_tool_schema(&raw_params)
                });
                if let Some(desc) = func.get("description") {
                    d["description"] = desc.clone();
                }
                Some(d)
            })
            .collect();
        if !decls.is_empty() {
            body.insert(
                "tools".to_string(),
                json!([{ "functionDeclarations": decls }]),
            );
            if let Some(tool_cfg) = req
                .get("tool_choice")
                .and_then(openai_tool_choice_to_gemini)
            {
                body.insert("toolConfig".to_string(), tool_cfg);
            }
        }
    }

    Ok(Value::Object(body))
}

/// Convert a Gemini `generateContent` JSON response into an OpenAI Chat Completions response
pub fn gemini_resp_to_openai(resp: &Value, requested_model: &str) -> (Value, UsageInfo) {
    gemini_resp_to_openai_with_store(resp, requested_model, None)
}

/// Convert a Gemini `generateContent` JSON response into an OpenAI Chat Completions response,
/// generating unique `call_<uuid>` tool call IDs and persisting any `thoughtSignature` tokens.
pub fn gemini_resp_to_openai_with_store(
    resp: &Value,
    requested_model: &str,
    storage: Option<&Storage>,
) -> (Value, UsageInfo) {
    gemini_chat_response(resp, requested_model, storage, false)
}

fn gemini_chat_response(
    resp: &Value,
    requested_model: &str,
    storage: Option<&Storage>,
    separate_summary: bool,
) -> (Value, UsageInfo) {
    let cand = resp
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .unwrap_or(&Value::Null);

    let mut text = String::new();
    let mut text_thought_sig: Option<String> = None;
    let mut summary = String::new();
    let mut tool_calls: Vec<Value> = Vec::new();

    if let Some(parts) = cand
        .get("content")
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    {
        for part in parts {
            if let Some(t) = part.get("text").and_then(Value::as_str) {
                if separate_summary && part["thought"] == true {
                    summary.push_str(t);
                    continue;
                }
                text.push_str(t);
                if let Some(sig) = part
                    .get("thoughtSignature")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    text_thought_sig = Some(sig.to_string());
                }
            }
            super::native_tools::gemini_code_text(part, &mut text);
            if let Some(fc) = part.get("functionCall") {
                let name = fc.get("name").and_then(Value::as_str).unwrap_or("");
                let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                let call_id = format!("call_{}", uuid::Uuid::new_v4().simple());
                let mut tc = json!({
                    "id": call_id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": serde_json::to_string(&args).unwrap_or_else(|_| "{}".into())
                    }
                });
                if let Some(sig) = part
                    .get("thoughtSignature")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if let Some(st) = storage {
                        let _ = st.put_thought_signature(&call_id, sig);
                    }
                    tc.as_object_mut().unwrap().insert(
                        "extra_content".to_string(),
                        json!({ "google": { "thought_signature": sig } }),
                    );
                }
                tool_calls.push(tc);
            }
        }
    }

    let finish_reason = if !tool_calls.is_empty() {
        "tool_calls"
    } else {
        match cand.get("finishReason").and_then(Value::as_str) {
            Some("MAX_TOKENS") => "length",
            Some("SAFETY") | Some("RECITATION") => "content_filter",
            _ => "stop",
        }
    };

    let usage = gemini_usage(resp, UsageInfo::default()).normalize();

    let mut message = Map::new();
    message.insert("role".to_string(), json!("assistant"));
    if text.is_empty() && !tool_calls.is_empty() {
        message.insert("content".to_string(), Value::Null);
    } else {
        message.insert("content".to_string(), json!(text));
    }
    if !summary.is_empty() {
        message.insert("reasoning_summary".into(), json!(summary));
    }
    if let Some(sig) = text_thought_sig {
        message.insert(
            "extra_content".to_string(),
            json!({ "google": { "thought_signature": sig } }),
        );
    }
    if !tool_calls.is_empty() {
        message.insert("tool_calls".to_string(), Value::Array(tool_calls));
    }

    let mut grounding = super::native_tools::GeminiGrounding::default();
    grounding.observe(cand);
    message.extend(grounding.fields());

    let out = json!({
        "id": format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()),
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": requested_model,
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": finish_reason
        }],
        "usage": {
            "prompt_tokens": usage.prompt_tokens,
            "completion_tokens": usage.completion_tokens,
            "total_tokens": usage.total_tokens
        }
    });

    (out, usage)
}

/// Gemini may send cumulative usage counts across multiple SSE events.
pub(super) fn gemini_usage(resp: &Value, previous: UsageInfo) -> UsageInfo {
    let meta = &resp["usageMetadata"];
    let reported_prompt = meta["promptTokenCount"].as_u64();
    let prompt_tokens = reported_prompt.unwrap_or(previous.prompt_tokens);
    let reported_completion = meta["candidatesTokenCount"].as_u64();
    let completion_tokens = reported_completion.unwrap_or(previous.completion_tokens);
    let previous_read = previous
        .prompt_cache
        .map(|cache| cache.cache_read_input_tokens);
    let read = meta["cachedContentTokenCount"]
        .as_u64()
        .or(previous_read)
        .or_else(|| reported_prompt.map(|_| 0));
    let thoughts = meta["thoughtsTokenCount"].as_u64().or_else(|| {
        previous
            .upstream_output_tokens
            .map(|count| count.saturating_sub(previous.completion_tokens))
    });
    UsageInfo {
        prompt_tokens,
        completion_tokens,
        total_tokens: meta["totalTokenCount"]
            .as_u64()
            .unwrap_or(previous.total_tokens),
        prompt_cache: read
            .and_then(|read| PromptCacheUsage::from_total(prompt_tokens, read, 0, None)),
        upstream_output_tokens: if reported_completion.is_some() || thoughts.is_some() {
            Some(completion_tokens.saturating_add(thoughts.unwrap_or(0)))
        } else {
            previous.upstream_output_tokens
        },
    }
}

/// Extract token usage from OpenAI-compatible providers, including DeepSeek and OpenRouter.
pub fn extract_openai_usage(resp: &Value) -> UsageInfo {
    openai_usage(&resp["usage"], UsageInfo::default()).normalize()
}

pub(super) fn openai_usage(value: &Value, previous: UsageInfo) -> UsageInfo {
    let details = value
        .get("prompt_tokens_details")
        .or_else(|| value.get("input_tokens_details"))
        .unwrap_or(&Value::Null);
    let read = details["cached_tokens"]
        .as_u64()
        .or_else(|| value["prompt_cache_hit_tokens"].as_u64());
    let write = details["cache_write_tokens"].as_u64();
    let miss = value["prompt_cache_miss_tokens"].as_u64();
    let reported_prompt = value["prompt_tokens"]
        .as_u64()
        .or_else(|| value["input_tokens"].as_u64());
    let prompt_tokens = reported_prompt.unwrap_or(previous.prompt_tokens);
    let cache = previous.prompt_cache;
    let prompt_cache = if cache.is_some() || read.is_some() || write.is_some() || miss.is_some() {
        let read = read
            .or(cache.map(|usage| usage.cache_read_input_tokens))
            .unwrap_or(0);
        let write = write
            .or(cache.map(|usage| usage.cache_write_input_tokens))
            .unwrap_or(0);
        let long_write = details["cache_write_tokens_details"]["ttl_12h_tokens"]
            .as_u64()
            .or_else(|| cache.and_then(|usage| usage.cache_write_long_input_tokens));
        let total = reported_prompt
            .or_else(|| miss?.checked_add(read)?.checked_add(write))
            .or_else(|| {
                cache.and_then(|usage| {
                    usage
                        .uncached_input_tokens
                        .checked_add(usage.cache_read_input_tokens)?
                        .checked_add(usage.cache_write_input_tokens)
                })
            })
            .unwrap_or(prompt_tokens);
        PromptCacheUsage::from_total(total, read, write, long_write)
    } else {
        None
    };
    let output = value["completion_tokens"]
        .as_u64()
        .or_else(|| value["output_tokens"].as_u64());
    UsageInfo {
        prompt_tokens,
        completion_tokens: output.unwrap_or(previous.completion_tokens),
        total_tokens: value["total_tokens"]
            .as_u64()
            .unwrap_or(previous.total_tokens),
        prompt_cache,
        upstream_output_tokens: output.or(previous.upstream_output_tokens),
    }
}

/// Anthropic reports cache tokens separately from ordinary input.
pub(super) fn anthropic_usage(value: &Value, previous: UsageInfo) -> UsageInfo {
    let cache = previous.prompt_cache;
    let read = value["cache_read_input_tokens"]
        .as_u64()
        .or(cache.map(|usage| usage.cache_read_input_tokens));
    let write = value["cache_creation_input_tokens"]
        .as_u64()
        .or(cache.map(|usage| usage.cache_write_input_tokens));
    let prompt_tokens = value["input_tokens"]
        .as_u64()
        .unwrap_or(previous.prompt_tokens);
    let output = value["output_tokens"].as_u64();
    let completion_tokens = output.unwrap_or(previous.completion_tokens);
    let prompt_cache = (read.is_some() || write.is_some()).then(|| {
        let write = write.unwrap_or(0);
        let long_write = value["cache_creation"]["ephemeral_1h_input_tokens"]
            .as_u64()
            .or_else(|| cache.and_then(|usage| usage.cache_write_long_input_tokens));
        PromptCacheUsage {
            uncached_input_tokens: prompt_tokens,
            cache_read_input_tokens: read.unwrap_or(0),
            cache_write_input_tokens: write,
            cache_write_long_input_tokens: long_write.filter(|&count| count <= write),
        }
    });
    UsageInfo {
        prompt_tokens,
        completion_tokens,
        total_tokens: prompt_tokens.saturating_add(completion_tokens),
        prompt_cache,
        upstream_output_tokens: output.or(previous.upstream_output_tokens),
    }
}

/// Translate an incoming chat request payload into the upstream provider's wire format
pub fn translate_chat_request(
    ingress: IngressFormat,
    provider_fmt: ProviderFormat,
    req: &Value,
    upstream_model: &str,
) -> anyhow::Result<Value> {
    translate_chat_request_with_storage(ingress, provider_fmt, req, upstream_model, None)
}

/// Translate an incoming chat request payload into the upstream provider's wire format,
/// optionally reading cached Gemini `thoughtSignature` tokens from `storage`.
pub fn translate_chat_request_with_storage(
    ingress: IngressFormat,
    provider_fmt: ProviderFormat,
    req: &Value,
    upstream_model: &str,
    storage: Option<&Storage>,
) -> anyhow::Result<Value> {
    if ingress.wire() == IngressFormat::OpenAi {
        return translate_openai_with_native_tools(
            req,
            provider_fmt,
            upstream_model,
            &[],
            true,
            storage,
        )
        .map(|(payload, _)| payload);
    }
    translate_chat_request_wire(ingress, provider_fmt, req, upstream_model, storage)
}

pub(super) fn translate_openai_with_native_tools(
    req: &Value,
    format: ProviderFormat,
    model: &str,
    defaults: &[String],
    supports_tools: bool,
    storage: Option<&Storage>,
) -> anyhow::Result<(Value, Vec<String>)> {
    let (cleaned, native) = super::native_tools::NativeTools::extract(req, defaults);
    let mut payload =
        translate_chat_request_wire(IngressFormat::OpenAi, format, &cleaned, model, storage)?;
    let skipped = native.inject(
        &mut payload,
        format,
        model,
        supports_tools,
        super::native_tools::uses_client_tools(&cleaned),
    );
    Ok((payload, skipped))
}

fn translate_chat_request_wire(
    ingress: IngressFormat,
    provider_fmt: ProviderFormat,
    req: &Value,
    upstream_model: &str,
    storage: Option<&Storage>,
) -> anyhow::Result<Value> {
    match (ingress.wire(), provider_fmt) {
        (
            IngressFormat::GeminiDecision,
            ProviderFormat::Gemini | ProviderFormat::GeminiDecision,
        ) => {
            let mut payload = req["native_payload"].clone();
            payload["model"] = json!(upstream_model
                .strip_prefix("models/")
                .unwrap_or(upstream_model));
            Ok(payload)
        }
        (IngressFormat::Responses, _) => unreachable!("Responses uses the OpenAI chat wire"),
        (IngressFormat::GeminiDecision, _) => {
            anyhow::bail!("Gemini Decisions requires a Gemini provider")
        }
        (IngressFormat::Gemini, ProviderFormat::Gemini) => Ok(req["native_payload"].clone()),
        (IngressFormat::Gemini, _) => {
            anyhow::bail!("Gemini native requests require a Gemini provider")
        }
        (IngressFormat::OpenAi, ProviderFormat::Openai) => {
            let mut body = req.clone();
            if let Some(obj) = body.as_object_mut() {
                obj.insert("model".to_string(), json!(upstream_model));
                if obj.get("stream").and_then(Value::as_bool) == Some(true)
                    && !obj.contains_key("stream_options")
                {
                    obj.insert("stream_options".to_string(), json!({"include_usage": true}));
                }
            }
            Ok(body)
        }
        (IngressFormat::OpenAi, ProviderFormat::Anthropic) => {
            openai_req_to_anthropic(req, upstream_model)
        }
        (IngressFormat::OpenAi, ProviderFormat::Gemini) => {
            openai_req_to_gemini_with_context(req, Some(upstream_model), storage)
        }
        (IngressFormat::OpenAi, ProviderFormat::GeminiDecision) => {
            anyhow::bail!(
                "Provider uses Gemini Decision format; send structured decisions to /decisions"
            )
        }
        (IngressFormat::OpenAi, ProviderFormat::Jev) => {
            anyhow::bail!(
                "Provider uses Jev System One format; send structured decisions to /decisions"
            )
        }
        (IngressFormat::OpenAi, ProviderFormat::CloudflareClef) => {
            anyhow::bail!(
                "Provider uses Cloudflare Clef format; send structured decisions to /decisions"
            )
        }
        (IngressFormat::OpenAi, ProviderFormat::GeminiInteractions) => {
            crate::llm::interactions::openai_chat_to_interaction_create(req, upstream_model)
        }
        (IngressFormat::Anthropic, ProviderFormat::Anthropic) => {
            let mut body = req.clone();
            if let Some(obj) = body.as_object_mut() {
                obj.insert("model".to_string(), json!(upstream_model));
                obj.entry("max_tokens")
                    .or_insert_with(|| json!(anthropic_default_max_tokens(upstream_model)));
            }
            Ok(body)
        }
        (IngressFormat::Anthropic, ProviderFormat::Openai) => {
            anthropic_req_to_openai(req, upstream_model)
        }
        (IngressFormat::Anthropic, ProviderFormat::Gemini) => {
            let openai_ir = anthropic_req_to_openai(req, upstream_model)?;
            openai_req_to_gemini_with_context(&openai_ir, Some(upstream_model), storage)
        }
        (IngressFormat::Anthropic, ProviderFormat::GeminiDecision) => {
            anyhow::bail!(
                "Provider uses Gemini Decision format; send structured decisions to /decisions"
            )
        }
        (IngressFormat::Anthropic, ProviderFormat::Jev) => {
            anyhow::bail!(
                "Provider uses Jev System One format; send structured decisions to /decisions"
            )
        }
        (IngressFormat::Anthropic, ProviderFormat::CloudflareClef) => {
            anyhow::bail!(
                "Provider uses Cloudflare Clef format; send structured decisions to /decisions"
            )
        }
        (IngressFormat::Anthropic, ProviderFormat::GeminiInteractions) => {
            anyhow::bail!(
                "Provider uses Gemini Interactions format; use /v1beta/interactions or /chat/completions"
            )
        }
    }
}

pub(super) fn gemini_decision_usage(resp: &Value) -> UsageInfo {
    let reported = &resp["usage"];
    let completion = reported["total_output_tokens"].as_u64();
    UsageInfo {
        prompt_tokens: reported["total_input_tokens"].as_u64().unwrap_or_default(),
        completion_tokens: completion.unwrap_or_default(),
        total_tokens: reported["total_tokens"].as_u64().unwrap_or_default(),
        upstream_output_tokens: completion,
        ..UsageInfo::default()
    }
    .normalize()
}

/// Translate a non-streaming upstream chat response back into the caller's ingress format
pub fn translate_chat_response(
    ingress: IngressFormat,
    provider_fmt: ProviderFormat,
    resp: &Value,
    requested_model: &str,
) -> (Value, UsageInfo) {
    translate_chat_response_with_storage(ingress, provider_fmt, resp, requested_model, None)
}

/// Translate a non-streaming upstream chat response back into the caller's ingress format,
/// optionally persisting Gemini `thoughtSignature` tokens in `storage`.
pub fn translate_chat_response_with_storage(
    ingress: IngressFormat,
    provider_fmt: ProviderFormat,
    resp: &Value,
    requested_model: &str,
    storage: Option<&Storage>,
) -> (Value, UsageInfo) {
    match (ingress.wire(), provider_fmt) {
        (IngressFormat::Responses, _) => unreachable!("Responses uses the OpenAI chat wire"),
        (IngressFormat::GeminiDecision, _) => (resp.clone(), gemini_decision_usage(resp)),
        (IngressFormat::Gemini, _) => (resp.clone(), gemini_usage(resp, UsageInfo::default())),
        (
            IngressFormat::OpenAi,
            ProviderFormat::Openai | ProviderFormat::Jev | ProviderFormat::CloudflareClef,
        ) => {
            let mut out = resp.clone();
            if let Some(obj) = out.as_object_mut() {
                obj.insert("model".to_string(), json!(requested_model));
            }
            let usage = extract_openai_usage(&out);
            (out, usage)
        }
        (IngressFormat::OpenAi, ProviderFormat::Anthropic) => {
            anthropic_resp_to_openai(resp, requested_model)
        }
        (IngressFormat::OpenAi, ProviderFormat::Gemini | ProviderFormat::GeminiDecision) => {
            gemini_chat_response(
                resp,
                requested_model,
                storage,
                ingress == IngressFormat::Responses,
            )
        }
        (IngressFormat::OpenAi, ProviderFormat::GeminiInteractions) => {
            crate::llm::interactions::interaction_to_openai_chat(resp, requested_model)
        }
        (IngressFormat::Anthropic, ProviderFormat::Anthropic) => {
            let mut out = resp.clone();
            if let Some(obj) = out.as_object_mut() {
                obj.insert("model".to_string(), json!(requested_model));
            }
            let usage = anthropic_usage(&out["usage"], UsageInfo::default());
            (out, usage)
        }
        (
            IngressFormat::Anthropic,
            ProviderFormat::Openai | ProviderFormat::Jev | ProviderFormat::CloudflareClef,
        ) => openai_resp_to_anthropic(resp, requested_model),
        (
            IngressFormat::Anthropic,
            ProviderFormat::Gemini
            | ProviderFormat::GeminiDecision
            | ProviderFormat::GeminiInteractions,
        ) => {
            let (openai_ir, usage) =
                gemini_resp_to_openai_with_store(resp, requested_model, storage);
            let (translated, _) = openai_resp_to_anthropic(&openai_ir, requested_model);
            (translated, usage)
        }
    }
}

fn encode_f32_embedding_base64(values: &[Value]) -> String {
    let mut bytes = Vec::with_capacity(values.len() * 4);
    for v in values {
        let f = v.as_f64().unwrap_or(0.0) as f32;
        bytes.extend_from_slice(&f.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Convert float embedding arrays in an OpenAI response into base64 when `encoding_format == "base64"`
pub fn maybe_encode_openai_embeddings_base64(resp: &mut Value, encoding_format: Option<&str>) {
    if encoding_format != Some("base64") {
        return;
    }
    if let Some(items) = resp.get_mut("data").and_then(Value::as_array_mut) {
        for item in items {
            if let Some(arr) = item.get("embedding").and_then(Value::as_array) {
                let encoded = encode_f32_embedding_base64(arr);
                item["embedding"] = Value::String(encoded);
            }
        }
    }
}

/// Estimate token count for plain text using UTF-8 byte length (~4 bytes per token).
pub fn estimate_text_tokens(text: &str) -> u64 {
    if text.is_empty() {
        0
    } else {
        (text.len() as u64).div_ceil(4)
    }
}

fn count_embedding_input_value(val: &Value) -> u64 {
    match val {
        Value::String(s) => estimate_text_tokens(s),
        Value::Array(arr) => {
            if arr.is_empty() {
                return 0;
            }
            if arr.iter().all(|v| v.is_u64() || v.is_i64()) {
                return arr.len() as u64;
            }
            arr.iter().map(count_embedding_input_value).sum()
        }
        Value::Object(obj) => obj
            .get("text")
            .and_then(Value::as_str)
            .map(estimate_text_tokens)
            .unwrap_or(0),
        _ => 0,
    }
}

/// Count or estimate input tokens for an OpenAI-style embeddings request payload.
pub fn count_embedding_input_tokens(req: &Value) -> u64 {
    req.get("input")
        .map(count_embedding_input_value)
        .unwrap_or(0)
}

/// Translate an OpenAI Embeddings request into Gemini `embedContent` or `batchEmbedContents` payload.
/// Returns `(payload, is_batch)`.
pub fn openai_embedding_to_gemini_payload(
    req: &Value,
    upstream_model: &str,
) -> anyhow::Result<(Value, bool)> {
    let dims = req.get("dimensions").and_then(Value::as_u64);
    let model_ref = if upstream_model.starts_with("models/") {
        upstream_model.to_string()
    } else {
        format!("models/{}", upstream_model)
    };

    let build_single = |text: &str| {
        let mut obj = Map::new();
        obj.insert("model".to_string(), json!(model_ref));
        obj.insert(
            "content".to_string(),
            json!({ "parts": [{ "text": text }] }),
        );
        if let Some(d) = dims {
            obj.insert("outputDimensionality".to_string(), json!(d));
        }
        Value::Object(obj)
    };

    match req.get("input") {
        Some(Value::String(s)) => Ok((build_single(s), false)),
        Some(Value::Array(arr)) => {
            if arr.is_empty() {
                anyhow::bail!("Embedding 'input' array cannot be empty");
            }
            if arr.len() == 1 {
                let s = arr[0].as_str().unwrap_or("");
                Ok((build_single(s), false))
            } else {
                let reqs: Vec<Value> = arr
                    .iter()
                    .map(|item| build_single(item.as_str().unwrap_or("")))
                    .collect();
                Ok((json!({ "requests": reqs }), true))
            }
        }
        _ => anyhow::bail!("Missing 'input' (string or string[]) in embedding request"),
    }
}

/// Legacy single-item wrapper kept for compatibility
pub fn openai_embedding_to_gemini(req: &Value, upstream_model: &str) -> anyhow::Result<Value> {
    openai_embedding_to_gemini_payload(req, upstream_model).map(|(v, _)| v)
}

/// Translate a Gemini `embedContent` or `batchEmbedContents` response back into OpenAI Embeddings format
pub fn gemini_embedding_to_openai(
    resp: &Value,
    requested_model: &str,
    encoding_format: Option<&str>,
    fallback_prompt_tokens: u64,
) -> (Value, UsageInfo) {
    let mut data: Vec<Value> = Vec::new();
    let format_vec = |values: &[Value]| -> Value {
        if encoding_format == Some("base64") {
            Value::String(encode_f32_embedding_base64(values))
        } else {
            Value::Array(values.to_vec())
        }
    };

    if let Some(arr) = resp.get("embeddings").and_then(Value::as_array) {
        for (idx, emb) in arr.iter().enumerate() {
            let vals = emb
                .get("values")
                .and_then(Value::as_array)
                .map(|a| a.as_slice())
                .unwrap_or(&[]);
            data.push(json!({
                "object": "embedding",
                "index": idx,
                "embedding": format_vec(vals)
            }));
        }
    } else if let Some(vals) = resp
        .get("embedding")
        .and_then(|e| e.get("values"))
        .and_then(Value::as_array)
    {
        data.push(json!({
            "object": "embedding",
            "index": 0,
            "embedding": format_vec(vals)
        }));
    }

    let upstream_tokens = resp["usageMetadata"]["promptTokenCount"]
        .as_u64()
        .or_else(|| {
            resp["embedding"]["statistics"]["tokenCount"]
                .as_u64()
                .or_else(|| resp["embedding"]["statistics"]["token_count"].as_u64())
        })
        .or_else(|| {
            resp.get("embeddings")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|emb| {
                            emb["statistics"]["tokenCount"]
                                .as_u64()
                                .or_else(|| emb["statistics"]["token_count"].as_u64())
                                .unwrap_or(0)
                        })
                        .sum::<u64>()
                })
                .filter(|&sum| sum > 0)
        });
    let prompt_tokens = upstream_tokens
        .filter(|&t| t > 0)
        .unwrap_or(fallback_prompt_tokens);

    let out = json!({
        "object": "list",
        "data": data,
        "model": requested_model,
        "usage": {
            "prompt_tokens": prompt_tokens,
            "total_tokens": prompt_tokens
        }
    });
    let usage = UsageInfo {
        prompt_tokens,
        completion_tokens: 0,
        total_tokens: prompt_tokens,
        ..UsageInfo::default()
    };
    (out, usage)
}

#[cfg(test)]
mod tests;
