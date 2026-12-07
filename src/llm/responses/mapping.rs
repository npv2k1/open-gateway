//! Responses API DTOs and the translation into the shared OpenAI chat IR.

use serde::Deserialize;
use serde_json::{json, Map, Value};

pub(super) const MAX_BODY: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
pub(super) struct Create {
    pub model: String,
    #[serde(default)]
    pub input: Value,
    pub instructions: Option<String>,
    pub previous_response_id: Option<String>,
    #[serde(default = "default_store")]
    pub store: bool,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub background: bool,
    pub tools: Option<Vec<Value>>,
    pub tool_choice: Option<Value>,
    pub text: Option<Value>,
    pub og_json_guard: Option<bool>,
    pub reasoning: Option<Value>,
    pub max_output_tokens: Option<u64>,
    pub temperature: Option<f64>,
    pub metadata: Option<Map<String, Value>>,
    #[serde(default)]
    pub mcp: Option<Value>,
}

fn default_store() -> bool {
    true
}

pub(super) fn id(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

impl Create {
    pub(super) fn response(&self) -> Value {
        json!({
            "id":id("resp"),"object":"response","created_at":chrono::Utc::now().timestamp(),
            "status":if self.background { "queued" } else { "in_progress" },
            "error":null,"incomplete_details":null,"output":[],"usage":null,
            "model":self.model,"previous_response_id":self.previous_response_id,"store":self.store,
            "background":self.background,"instructions":self.instructions,
            "max_output_tokens":self.max_output_tokens,"temperature":self.temperature,
            "metadata":self.metadata.clone().unwrap_or_default(),"text":self.text,
            "reasoning":self.reasoning,"tools":self.tools.clone().unwrap_or_default(),
            "tool_choice":self.tool_choice.clone().unwrap_or_else(|| json!("auto")),
            "parallel_tool_calls":true
        })
    }

    pub(super) fn items(&self) -> Result<Vec<Value>, &'static str> {
        let items = match &self.input {
            Value::String(text) => vec![
                json!({"type":"message","role":"user","content":[{"type":"input_text","text":text}]}),
            ],
            Value::Array(items) => items.clone(),
            Value::Null if self.previous_response_id.is_some() => Vec::new(),
            _ => return Err("input must be a string or an array of input items"),
        };
        if items.is_empty() && self.previous_response_id.is_none() {
            return Err("At least one input item is required");
        }
        items
            .into_iter()
            .map(|mut item| {
                let kind = item["type"]
                    .as_str()
                    .unwrap_or(if item.get("role").is_some() {
                        "message"
                    } else {
                        ""
                    });
                let kind = match kind {
                    "input_text" | "input_image" | "input_file" => {
                        item = json!({"type":"message","role":"user","content":[item]});
                        "message"
                    }
                    "message" => "message",
                    "function_call" => "function_call",
                    "function_call_output" => "function_call_output",
                    _ => return Err("Unsupported Responses input item"),
                };
                item["type"] = json!(kind);
                if kind == "message" {
                    if item["role"].as_str().is_none_or(|role| {
                        !matches!(role, "user" | "assistant" | "system" | "developer")
                    }) {
                        return Err("Unsupported message role");
                    }
                    if let Some(text) = item["content"].as_str() {
                        let text_type = if item["role"] == "assistant" {
                            "output_text"
                        } else {
                            "input_text"
                        };
                        item["content"] = json!([{"type":text_type,"text":text}]);
                    }
                }
                item["id"] = json!(id(if kind == "message" { "msg" } else { "item" }));
                item["status"] = json!("completed");
                Ok(item)
            })
            .collect()
    }

    pub(super) fn chat(&self, messages: Vec<Value>) -> Result<Value, &'static str> {
        if self.max_output_tokens == Some(0) {
            return Err("max_output_tokens must be positive");
        }
        if self
            .temperature
            .is_some_and(|value| !(0.0..=2.0).contains(&value))
        {
            return Err("temperature must be between 0 and 2");
        }
        if self.metadata.as_ref().is_some_and(|entries| {
            entries.len() > 16
                || entries.iter().any(|(key, value)| {
                    key.chars().count() > 64
                        || value
                            .as_str()
                            .is_none_or(|value| value.chars().count() > 512)
                })
        }) {
            return Err("metadata accepts up to 16 string pairs with keys up to 64 and values up to 512 characters");
        }
        let mut chat = json!({"model":self.model,"messages":messages,"stream":self.stream});
        if self.stream {
            chat["stream_options"] = json!({"include_usage":true});
        }
        if let Some(max) = self.max_output_tokens {
            chat["max_completion_tokens"] = json!(max);
        }
        if let Some(temperature) = self.temperature {
            chat["temperature"] = json!(temperature);
        }
        if let Some(reasoning) = &self.reasoning {
            if let Some(effort) = reasoning.get("effort").filter(|effort| !effort.is_null()) {
                if !effort.as_str().is_some_and(|effort| {
                    matches!(
                        effort,
                        "none" | "minimal" | "low" | "medium" | "high" | "xhigh"
                    )
                }) {
                    return Err("Unsupported reasoning.effort");
                }
                chat["reasoning_effort"] = effort.clone();
            }
        }
        if let Some(format) = self.text.as_ref().and_then(|text| text.get("format")) {
            match format["type"].as_str() {
                Some("text") => {}
                Some("json_object") => chat["response_format"] = json!({"type":"json_object"}),
                Some("json_schema")
                    if (format["schema"].is_object() || format["schema"].is_boolean())
                        && format["name"].as_str().is_some_and(|name| !name.is_empty()) =>
                {
                    let mut schema = format.clone();
                    schema
                        .as_object_mut()
                        .expect("format object")
                        .remove("type");
                    chat["response_format"] = json!({"type":"json_schema","json_schema":schema});
                }
                _ => {
                    return Err("text.format must specify text, json_object or a named json_schema")
                }
            }
        }
        if let Some(enabled) = self.og_json_guard {
            chat["og_json_guard"] = json!(enabled);
        }
        if let Some(tools) = &self.tools {
            let mut converted = Vec::new();
            for tool in tools {
                match tool["type"].as_str() {
                    Some("function")
                        if tool["name"].as_str().is_some_and(|name| !name.is_empty()) =>
                    {
                        let mut function = tool.clone();
                        function
                            .as_object_mut()
                            .expect("function object")
                            .remove("type");
                        converted.push(json!({"type":"function","function":function}));
                    }
                    Some("web_search" | "web_search_preview") => {
                        converted.push(json!({"type":"web_search"}))
                    }
                    _ => return Err("Supported tools are function and web_search"),
                }
            }
            chat["tools"] = json!(converted);
        }
        if let Some(choice) = &self.tool_choice {
            chat["tool_choice"] = match choice.as_str() {
                Some("auto" | "none" | "required") => choice.clone(),
                _ if choice["type"] == "function" && choice["name"].as_str().is_some() => {
                    json!({"type":"function","function":{"name":choice["name"]}})
                }
                _ => return Err("Unsupported tool_choice"),
            };
            if choice == "none" && chat["tools"].is_array() {
                chat["tools"]
                    .as_array_mut()
                    .expect("tools array")
                    .retain(|tool| tool["type"] != "web_search");
            }
        }
        if let Some(mcp) = &self.mcp {
            chat["mcp"] = mcp.clone();
        }
        Ok(chat)
    }
}

fn content(part: &Value) -> Result<Value, &'static str> {
    match part["type"].as_str() {
        Some("input_text" | "output_text") if part["text"].is_string() => {
            Ok(json!({"type":"text","text":part["text"]}))
        }
        Some("input_image") if part["image_url"].is_string() => {
            let mut image = json!({"url":part["image_url"]});
            if let Some(detail) = part.get("detail") {
                image["detail"] = detail.clone();
            }
            Ok(json!({"type":"image_url","image_url":image}))
        }
        Some("input_file") => {
            let mut file = Map::new();
            for field in ["file_id", "file_data", "file_url", "filename"] {
                if let Some(value) = part
                    .get(field)
                    .filter(|value| value.as_str().is_some_and(|value| !value.is_empty()))
                {
                    file.insert(field.into(), value.clone());
                }
            }
            if ["file_id", "file_data", "file_url"]
                .into_iter()
                .filter(|field| file.contains_key(*field))
                .count()
                != 1
            {
                return Err("input_file requires one of file_data, file_url or file_id");
            }
            Ok(json!({"type":"file","file":file}))
        }
        _ => Err("Unsupported content part. Images require image_url"),
    }
}

pub(super) fn append_input(messages: &mut Vec<Value>, items: &[Value]) -> Result<(), &'static str> {
    for item in items {
        match item["type"].as_str() {
            Some("message") => {
                let parts = item["content"]
                    .as_array()
                    .ok_or("Message content must be text or an array")?;
                let parts = parts.iter().map(content).collect::<Result<Vec<_>, _>>()?;
                // A single plain text string follows the standard Chat cache key.
                let mapped = if parts.len() == 1 && parts[0]["type"] == "text" {
                    parts[0]["text"].clone()
                } else {
                    json!(parts)
                };
                let role = if item["role"] == "developer" {
                    json!("system")
                } else {
                    item["role"].clone()
                };
                messages.push(json!({"role":role,"content":mapped}));
            }
            Some("function_call") => {
                let call_id = item["call_id"].as_str().ok_or("Missing function call_id")?;
                let name = item["name"].as_str().ok_or("Missing function name")?;
                let args = item["arguments"]
                    .as_str()
                    .ok_or("Function arguments must be a JSON string")?;
                let call = json!({"id":call_id,"type":"function","function":{"name":name,"arguments":args}});
                if let Some(previous) = messages.last_mut().filter(|msg| msg["role"] == "assistant")
                {
                    if !previous["tool_calls"].is_array() {
                        previous["tool_calls"] = json!([]);
                    }
                    previous["tool_calls"]
                        .as_array_mut()
                        .expect("tool calls array")
                        .push(call);
                } else {
                    messages.push(json!({"role":"assistant","content":null,"tool_calls":[call]}));
                }
            }
            Some("function_call_output") => {
                let call_id = item["call_id"].as_str().ok_or("Missing function call_id")?;
                let output = &item["output"];
                let result = match output {
                    Value::String(text) => Value::String(text.clone()),
                    Value::Array(parts) => {
                        json!(parts.iter().map(content).collect::<Result<Vec<_>, _>>()?)
                    }
                    _ => return Err("Function output must be text or an array of content parts"),
                };
                messages.push(json!({"role":"tool","tool_call_id":call_id,"content":result}));
            }
            _ => return Err("Unsupported Responses input item"),
        }
    }
    Ok(())
}

pub(super) fn usage(value: &Value) -> Value {
    if !value.is_object() {
        return Value::Null;
    }
    let input = value["prompt_tokens"].as_u64().unwrap_or(0);
    let output = value["completion_tokens"].as_u64().unwrap_or(0);
    json!({"input_tokens":input,"output_tokens":output,
        "total_tokens":value["total_tokens"].as_u64().unwrap_or(input.saturating_add(output)),
        "input_tokens_details":{"cached_tokens":value["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0)},
        "output_tokens_details":{"reasoning_tokens":value["completion_tokens_details"]["reasoning_tokens"].as_u64().unwrap_or(0)}
    })
}
