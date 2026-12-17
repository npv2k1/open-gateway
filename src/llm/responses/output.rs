//! Accumulates one chat choice and emits the matching Responses SSE lifecycle.

use super::mapping::{id, usage};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) struct Output {
    pub items: Vec<Value>,
    pub usage: Value,
    pub finish: Option<String>,
    pub guard: Option<Value>,
    message: Option<usize>,
    text: Option<usize>,
    refusal: Option<usize>,
    reasoning: Option<usize>,
    tools: BTreeMap<u64, usize>,
}

impl Default for Output {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            usage: Value::Null,
            finish: None,
            guard: None,
            message: None,
            text: None,
            refusal: None,
            reasoning: None,
            tools: BTreeMap::new(),
        }
    }
}

pub(super) fn event(kind: &str, mut fields: Value) -> Value {
    fields["type"] = json!(kind);
    fields
}

fn append(field: &mut Value, delta: &str) {
    if let Value::String(text) = field {
        text.push_str(delta);
    } else {
        *field = json!(delta);
    }
}

impl Output {
    fn item(&mut self, item: Value, events: &mut Vec<Value>) -> usize {
        let index = self.items.len();
        events.push(event(
            "response.output_item.added",
            json!({"output_index":index,"item":item}),
        ));
        self.items.push(item);
        index
    }

    fn message(&mut self, events: &mut Vec<Value>) -> usize {
        if let Some(index) = self.message {
            return index;
        }
        let index = self.item(json!({"type":"message","id":id("msg"),"role":"assistant","status":"in_progress","content":[]}),events);
        self.message = Some(index);
        index
    }

    fn message_part(&mut self, refusal: bool, events: &mut Vec<Value>) -> (usize, usize) {
        let index = self.message(events);
        let part_index = if refusal {
            &mut self.refusal
        } else {
            &mut self.text
        };
        if let Some(part) = *part_index {
            return (index, part);
        }
        let item = &mut self.items[index];
        let part = if refusal {
            json!({"type":"refusal","refusal":""})
        } else {
            json!({"type":"output_text","text":"","annotations":[],"logprobs":[]})
        };
        let content = item["content"].as_array_mut().expect("message has content");
        let next = content.len();
        content.push(part.clone());
        *part_index = Some(next);
        events.push(event(
            "response.content_part.added",
            json!({
                "item_id":item["id"],"output_index":index,"content_index":next,"part":part
            }),
        ));
        (index, next)
    }

    fn text_delta(&mut self, delta: &str, refusal: bool, events: &mut Vec<Value>) {
        if delta.is_empty() {
            return;
        }
        let (index, part) = self.message_part(refusal, events);
        let item = &mut self.items[index];
        let (kind, field) = if refusal {
            ("response.refusal.delta", "refusal")
        } else {
            ("response.output_text.delta", "text")
        };
        append(&mut item["content"][part][field], delta);
        events.push(event(kind,json!({"item_id":item["id"],"output_index":index,"content_index":part,"delta":delta,"logprobs":[]})));
    }

    fn annotate(&mut self, annotations: &[Value], events: &mut Vec<Value>) {
        for raw in annotations {
            if raw["type"] != "url_citation" {
                continue;
            }
            let mut citation = raw.get("url_citation").unwrap_or(raw).clone();
            citation["type"] = json!("url_citation");
            let (index, part) = self.message_part(false, events);
            let item = &mut self.items[index];
            let list = item["content"][part]["annotations"]
                .as_array_mut()
                .expect("annotations array");
            if list.contains(&citation) {
                continue;
            }
            let position = list.len();
            list.push(citation.clone());
            events.push(event(
                "response.output_text.annotation.added",
                json!({
                    "item_id":item["id"],"output_index":index,"content_index":part,
                    "annotation_index":position,"annotation":citation
                }),
            ));
        }
    }

    fn summary(&mut self, text: &str, events: &mut Vec<Value>) {
        if text.is_empty() {
            return;
        }
        let index = if let Some(index) = self.reasoning {
            index
        } else {
            let index = self.item(json!({"type":"reasoning","id":id("rs"),"summary":[{"type":"summary_text","text":""}]}),events);
            self.reasoning = Some(index);
            index
        };
        let item = &mut self.items[index];
        append(&mut item["summary"][0]["text"], text);
        events.push(event(
            "response.reasoning_summary_text.delta",
            json!({
                "item_id":item["id"],"output_index":index,"summary_index":0,"delta":text
            }),
        ));
    }

    fn tool(&mut self, call: &Value, position: u64, events: &mut Vec<Value>) {
        let fun = &call["function"];
        let index = if let Some(&index) = self.tools.get(&position) {
            let item = &mut self.items[index];
            if let Some(name) = fun["name"].as_str() {
                append(&mut item["name"], name);
            }
            if let Some(call_id) = call["id"].as_str() {
                item["call_id"] = json!(call_id);
            }
            index
        } else {
            let index = self.item(
                json!({"type":"function_call","id":id("fc"),"status":"in_progress",
                    "call_id": call["id"].as_str().map(str::to_owned).unwrap_or_else(|| id("call")),
                    "name":fun["name"].as_str().unwrap_or_default(),"arguments":""
                }),
                events,
            );
            self.tools.insert(position, index);
            index
        };
        if let Some(args) = fun["arguments"].as_str().filter(|args| !args.is_empty()) {
            let item = &mut self.items[index];
            append(&mut item["arguments"], args);
            events.push(event(
                "response.function_call_arguments.delta",
                json!({
                    "item_id":item["id"],"output_index":index,"delta":args
                }),
            ));
        }
    }

    pub(super) fn ingest(&mut self, value: &Value) -> Vec<Value> {
        let mut events = Vec::new();
        if value["usage"].is_object() {
            self.usage = usage(&value["usage"]);
        }
        if let Some(report) = value
            .get("og_json_guard")
            .filter(|report| report.is_object())
        {
            self.guard = Some(report.clone());
        }
        let choice = &value["choices"][0];
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish = Some(reason.to_owned());
        }
        let delta = choice.get("delta").unwrap_or(&choice["message"]);
        if let Some(summary) = delta["reasoning_summary"].as_str() {
            self.summary(summary, &mut events);
        }
        if let Some(text) = delta["content"].as_str() {
            self.text_delta(text, false, &mut events);
        }
        if let Some(refusal) = delta["refusal"].as_str() {
            self.text_delta(refusal, true, &mut events);
        }
        if let Some(annotations) = delta["annotations"].as_array() {
            self.annotate(annotations, &mut events);
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for (index, call) in calls.iter().enumerate() {
                self.tool(
                    call,
                    call["index"].as_u64().unwrap_or(index as u64),
                    &mut events,
                );
            }
        }
        events
    }

    pub(super) fn finish_items(&mut self, status: &str) -> Vec<Value> {
        let mut events = Vec::new();
        let status = if status == "completed" {
            "completed"
        } else {
            "incomplete"
        };
        for (index, item) in self.items.iter_mut().enumerate() {
            match item["type"].as_str() {
                Some("message") => {
                    for (part_index, part) in item["content"].as_array().into_iter().flatten().enumerate() {
                        if part["type"] == "output_text" {
                            events.push(event("response.output_text.done",json!({"item_id":item["id"],
                                "output_index":index,"content_index":part_index,"text":part["text"],"logprobs":[]
                            })));
                        } else {
                            events.push(event("response.refusal.done",json!({"item_id":item["id"],
                                "output_index":index,"content_index":part_index,"refusal":part["refusal"]
                            })));
                        }
                        events.push(event("response.content_part.done", json!({"item_id":item["id"],
                            "output_index":index,"content_index":part_index,"part":part
                        })));
                    }
                    item["status"] = json!(status);
                }
                Some("function_call") => {
                    events.push(event("response.function_call_arguments.done",json!({
                        "item_id":item["id"],"output_index":index,"arguments":item["arguments"],"name":item["name"]
                    })));
                    item["status"] = json!(status);
                }
                Some("reasoning") => events.push(event("response.reasoning_summary_text.done",json!({
                    "item_id":item["id"],"output_index":index,"summary_index":0,"text":item["summary"][0]["text"]
                }))),
                _ => {}
            }
            events.push(event(
                "response.output_item.done",
                json!({"output_index":index,"item":item}),
            ));
        }
        events
    }

    pub(super) fn assistant(&self) -> Vec<Value> {
        let mut message = json!({"role":"assistant","content":null});
        if let (Some(index), Some(part)) = (self.message, self.text) {
            message["content"] = self.items[index]["content"][part]["text"].clone();
        }
        let calls: Vec<_> = self.tools.values().map(|&index| {
            let call = &self.items[index];
            json!({"type":"function","id":call["call_id"],"function":{"name":call["name"],"arguments":call["arguments"]}})
        }).collect();
        if !calls.is_empty() {
            message["tool_calls"] = json!(calls);
        }
        if message["content"].is_null() && calls.is_empty() {
            Vec::new()
        } else {
            vec![message]
        }
    }
}
