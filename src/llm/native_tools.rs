//! Upstream-native tool capabilities and Gemini grounding translation.

use crate::config::ProviderFormat;
use axum::http::{HeaderMap, HeaderValue};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

const GEMINI_TOOLS: &[&str] = &["google_search", "url_context", "code_execution"];
const SEARCH: &[&str] = &["web_search"];
const OPENAI_SEARCH_MODELS: &[&str] = &["gpt-5-search-api"];

pub(crate) fn capabilities() -> Value {
    json!({
        "formats": {
            "gemini": GEMINI_TOOLS,
            "gemini_cli": GEMINI_TOOLS,
            "anthropic": SEARCH,
            "openai": SEARCH,
        },
        "openai_search_models": OPENAI_SEARCH_MODELS,
    })
}

pub(super) fn always_searches(format: ProviderFormat, model: &str) -> bool {
    format == ProviderFormat::Openai && OPENAI_SEARCH_MODELS.contains(&model)
}

pub(super) fn defaults<'a>(provider: &'a [String], target: Option<&'a [String]>) -> &'a [String] {
    target.unwrap_or(provider)
}

fn client_tool(tool: &Value) -> bool {
    matches!(
        tool.get("type").and_then(Value::as_str),
        None | Some("function")
    )
}

pub(super) fn has_request_tools(request: &Value) -> bool {
    request
        .get("web_search_options")
        .is_some_and(|v| !v.is_null())
        || request
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|tools| tools.iter().any(|tool| !client_tool(tool)))
}

pub(super) fn uses_client_tools(request: &Value) -> bool {
    request
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| tools.iter().any(client_tool))
        || request.get("functions").is_some_and(|value| match value {
            Value::Array(items) => !items.is_empty(),
            value => !value.is_null(),
        })
}

pub(super) struct NativeTools<'a> {
    names: BTreeSet<&'a str>,
    search_options: Option<&'a Value>,
    disabled: bool,
}

impl<'a> NativeTools<'a> {
    pub(super) fn extract(request: &'a Value, defaults: &'a [String]) -> (Value, Self) {
        let mut cleaned = request.clone();
        let options = request.get("web_search_options").filter(|v| !v.is_null());
        let mut names = BTreeSet::new();
        if options.is_some() {
            names.insert("web_search");
        }
        let has_client_tools = uses_client_tools(request);
        if let Some(obj) = cleaned.as_object_mut() {
            obj.remove("web_search_options");
            if let Some(tools) = request.get("tools").and_then(Value::as_array) {
                let mut functions = Vec::new();
                for tool in tools {
                    if client_tool(tool) {
                        functions.push(tool.clone());
                    } else if let Some(name) = tool.get("type").and_then(Value::as_str) {
                        names.insert(name);
                    }
                }
                if functions.is_empty() {
                    if !tools.is_empty() {
                        obj.remove("tools");
                    }
                } else {
                    obj.insert("tools".into(), Value::Array(functions));
                }
            }
            if !has_client_tools && (!names.is_empty() || !defaults.is_empty()) {
                obj.remove("tool_choice");
            }
        }
        if names.is_empty() {
            names.extend(defaults.iter().map(String::as_str));
        }
        let disabled = request.get("tool_choice").and_then(Value::as_str) == Some("none");
        (
            cleaned,
            Self {
                names,
                search_options: options,
                disabled,
            },
        )
    }

    pub(super) fn inject(
        self,
        payload: &mut Value,
        format: ProviderFormat,
        model: &str,
        supports_tools: bool,
        has_client_tools: bool,
    ) -> Vec<String> {
        let mut sent = BTreeSet::new();
        let mut skipped = BTreeSet::new();
        for name in self.names {
            let wire = if supports_tools && !self.disabled {
                match (format, name) {
                    (ProviderFormat::Gemini, "web_search" | "google_search")
                        if !has_client_tools =>
                    {
                        Some("googleSearch")
                    }
                    (ProviderFormat::Gemini, "url_context") if !has_client_tools => {
                        Some("urlContext")
                    }
                    (ProviderFormat::Gemini, "code_execution") if !has_client_tools => {
                        Some("codeExecution")
                    }
                    (ProviderFormat::Anthropic, "web_search") => Some("web_search_20250305"),
                    (ProviderFormat::Openai, "web_search")
                        if !has_client_tools && always_searches(format, model) =>
                    {
                        Some("web_search_options")
                    }
                    _ => None,
                }
            } else {
                None
            };
            let Some(wire) = wire else {
                tracing::debug!(?format, %model, tool = %name, "Skipping unsupported native tool");
                let header_name = if !name.is_empty()
                    && name.len() <= 64
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    name
                } else {
                    "unknown"
                };
                skipped.insert(header_name.to_string());
                continue;
            };
            if !sent.insert(wire) {
                continue;
            }
            if format == ProviderFormat::Openai {
                payload[wire] = self
                    .search_options
                    .filter(|opt| opt.is_object())
                    .cloned()
                    .unwrap_or_else(|| json!({}));
            } else if let Some(fields) = payload.as_object_mut() {
                let tools = fields.entry("tools").or_insert_with(|| json!([]));
                if let Some(tools) = tools.as_array_mut() {
                    tools.push(if format == ProviderFormat::Anthropic {
                        json!({"type": wire, "name": "web_search"})
                    } else {
                        json!({wire: {}})
                    });
                }
            }
        }
        skipped.into_iter().collect()
    }
}

pub(super) fn attach_skipped(headers: &mut HeaderMap, skipped: &[String]) {
    if !skipped.is_empty() {
        if let Ok(value) = HeaderValue::from_str(&skipped.join(",")) {
            headers.insert("x-og-native-tools-skipped", value);
        }
    }
}

pub(super) fn gemini_code_text(part: &Value, text: &mut String) {
    if let Some(code) = part.pointer("/executableCode/code").and_then(Value::as_str) {
        let language = match part
            .pointer("/executableCode/language")
            .and_then(Value::as_str)
        {
            Some("PYTHON") => "python",
            _ => "",
        };
        text.push_str(&format!("\n\n```{language}\n{code}\n```\n"));
    }
    if let Some(result) = part.get("codeExecutionResult") {
        let outcome = result
            .get("outcome")
            .and_then(Value::as_str)
            .unwrap_or("Result");
        let output = result.get("output").and_then(Value::as_str).unwrap_or("");
        text.push_str(&format!("\n\nExecution result ({outcome}):\n{output}\n"));
    }
}

#[derive(Default)]
pub(super) struct GeminiGrounding {
    grounding: Map<String, Value>,
    url_context: Map<String, Value>,
    parts: Vec<(usize, String)>,
    text_len: usize,
}

fn merge_metadata(target: &mut Map<String, Value>, source: &Value) {
    if let Some(fields) = source.as_object() {
        for (key, value) in fields {
            match (target.get_mut(key), value) {
                (Some(Value::Array(previous)), Value::Array(values)) => {
                    previous.extend(values.iter().cloned())
                }
                _ => {
                    target.insert(key.clone(), value.clone());
                }
            }
        }
    }
}

impl GeminiGrounding {
    pub(super) fn observe(&mut self, candidate: &Value) {
        if let Some(parts) = candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
        {
            for part in parts {
                let text = part["text"].as_str().unwrap_or_default();
                self.parts.push((self.text_len, text.to_string()));
                let mut code = String::new();
                gemini_code_text(part, &mut code);
                self.text_len += text.chars().count() + code.chars().count();
            }
        }
        // Grounding support indices refer to the accumulated list of chunks.
        merge_metadata(&mut self.grounding, &candidate["groundingMetadata"]);
        merge_metadata(&mut self.url_context, &candidate["urlContextMetadata"]);
    }

    fn citation_range(&self, segment: &Value) -> Option<(usize, usize)> {
        let part = usize::try_from(segment["partIndex"].as_u64().unwrap_or(0)).ok()?;
        let start = usize::try_from(segment["startIndex"].as_u64().unwrap_or(0)).ok()?;
        let end = usize::try_from(segment["endIndex"].as_u64()?).ok()?;
        let (offset, text) = self.parts.get(part)?;
        let cited_text = text.get(start..end)?;
        if segment["text"]
            .as_str()
            .is_some_and(|expected| expected != cited_text)
        {
            return None;
        }
        let start = offset + text.get(..start)?.chars().count();
        Some((start, start + cited_text.chars().count()))
    }

    pub(super) fn fields(&self) -> Map<String, Value> {
        let mut fields = Map::new();
        let mut annotations = Vec::new();
        if !self.grounding.is_empty() {
            fields.insert("grounding_metadata".into(), json!(self.grounding));
            let chunks = self
                .grounding
                .get("groundingChunks")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let mut indexed = BTreeSet::new();
            if let Some(supports) = self
                .grounding
                .get("groundingSupports")
                .and_then(Value::as_array)
            {
                for support in supports {
                    let Some(indices) = support
                        .get("groundingChunkIndices")
                        .and_then(Value::as_array)
                    else {
                        continue;
                    };
                    for index in indices
                        .iter()
                        .filter_map(Value::as_u64)
                        .filter_map(|i| usize::try_from(i).ok())
                    {
                        if let Some(citation) = chunks.get(index).and_then(|chunk| {
                            url_citation(
                                chunk.get("web")?,
                                "uri",
                                self.citation_range(&support["segment"]),
                            )
                        }) {
                            indexed.insert(index);
                            if !annotations.contains(&citation) {
                                annotations.push(citation);
                            }
                        }
                    }
                }
            }
            for (index, chunk) in chunks.iter().enumerate() {
                if indexed.contains(&index) {
                    continue;
                }
                if let Some(citation) = chunk
                    .get("web")
                    .and_then(|web| url_citation(web, "uri", None))
                {
                    annotations.push(citation);
                }
            }
        }
        if !self.url_context.is_empty() {
            fields.insert("url_context_metadata".into(), json!(self.url_context));
            if let Some(urls) = self
                .url_context
                .get("urlMetadata")
                .and_then(Value::as_array)
            {
                for url in urls
                    .iter()
                    .filter(|url| url["urlRetrievalStatus"] == "URL_RETRIEVAL_STATUS_SUCCESS")
                {
                    if let Some(citation) = url_citation(url, "retrievedUrl", None) {
                        if !annotations.iter().any(|existing| {
                            existing["url_citation"]["url"] == citation["url_citation"]["url"]
                        }) {
                            annotations.push(citation);
                        }
                    }
                }
            }
        }
        if !annotations.is_empty() {
            fields.insert("annotations".into(), Value::Array(annotations));
        }
        fields
    }
}

fn url_citation(source: &Value, url_field: &str, range: Option<(usize, usize)>) -> Option<Value> {
    let url = source.get(url_field)?.as_str()?.trim();
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return None;
    }
    let title = source.get("title").and_then(Value::as_str).unwrap_or(url);
    let mut citation = json!({"url": url, "title": title});
    if let Some((start, end)) = range {
        citation["start_index"] = json!(start);
        citation["end_index"] = json!(end);
    }
    Some(json!({"type": "url_citation", "url_citation": citation}))
}

pub(super) fn response_grounded(response: &Value) -> bool {
    let nonempty = |value: Option<&Value>| {
        value
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty())
    };
    let has_citations = |value: &Value| {
        value
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["type"] == "url_citation"))
    };
    ["choices", "candidates"].into_iter().any(|key| {
        response
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|choices| {
                choices.iter().any(|choice| {
                    has_citations(&choice["message"]["annotations"])
                        || has_citations(&choice["delta"]["annotations"])
                        || nonempty(choice.pointer("/groundingMetadata/webSearchQueries"))
                        || nonempty(choice.pointer("/groundingMetadata/groundingChunks"))
                        || choice
                            .pointer("/urlContextMetadata/urlMetadata")
                            .and_then(Value::as_array)
                            .is_some_and(|urls| {
                                urls.iter().any(|url| {
                                    url["urlRetrievalStatus"] == "URL_RETRIEVAL_STATUS_SUCCESS"
                                })
                            })
                })
            })
    }) || [
        "/usage/server_tool_use/web_search_requests",
        "/message/usage/server_tool_use/web_search_requests",
    ]
    .into_iter()
    .any(|path| {
        response
            .pointer(path)
            .and_then(Value::as_u64)
            .is_some_and(|n| n > 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::translate::{gemini_resp_to_openai, translate_openai_with_native_tools};

    fn translate(
        format: ProviderFormat,
        model: &str,
        extra: Value,
        defaults: &[String],
    ) -> (Value, Vec<String>) {
        let mut request = json!({"messages": [{"role":"user", "content":"Hello"}]});
        request
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        translate_openai_with_native_tools(&request, format, model, defaults, true, None).unwrap()
    }

    #[test]
    fn gemini_encodes_every_native_tool_and_deduplicates_search_alias() {
        let (body, skipped) = translate(
            ProviderFormat::Gemini,
            "gemini-2.5-flash",
            json!({"tools": [
                {"type": "web_search"}, {"type": "google_search"},
                {"type": "url_context"}, {"type": "code_execution"}, {"type": "unknown_tool"}
            ], "web_search_options": {"search_context_size": "high"}}),
            &[],
        );
        assert_eq!(
            body["tools"],
            json!([{"codeExecution": {}}, {"googleSearch": {}}, {"urlContext": {}}])
        );
        assert_eq!(skipped, ["unknown_tool"]);
        assert!(body.get("web_search_options").is_none());
    }

    #[test]
    fn mixed_tools_keep_functions_and_observe_provider_capabilities() {
        let tools = json!({"tools": [
            {"type":"function","function":{"name":"weather","parameters":{"type":"object"}}},
            {"type":"web_search"},
            {"type":"code_execution"}
        ], "tool_choice":"auto"});
        let (gemini, skipped) = translate(
            ProviderFormat::Gemini,
            "gemini-2.5-flash",
            tools.clone(),
            &[],
        );
        assert_eq!(
            gemini["tools"][0]["functionDeclarations"][0]["name"],
            "weather"
        );
        assert_eq!(
            gemini["toolConfig"]["functionCallingConfig"]["mode"],
            "AUTO"
        );
        assert_eq!(skipped, ["code_execution", "web_search"]);

        let (anthropic, skipped) = translate(
            ProviderFormat::Anthropic,
            "claude-sonnet",
            tools.clone(),
            &[],
        );
        assert_eq!(anthropic["tools"][0]["name"], "weather");
        assert_eq!(
            anthropic["tools"][1],
            json!({"type":"web_search_20250305","name":"web_search"})
        );
        assert_eq!(skipped, ["code_execution"]);

        let (openai, skipped) = translate(ProviderFormat::Openai, "gpt-4.1", tools, &[]);
        assert_eq!(openai["tools"].as_array().unwrap().len(), 1);
        assert!(openai.get("web_search_options").is_none());
        assert_eq!(skipped, ["code_execution", "web_search"]);

        let options = json!({"web_search_options": {"search_context_size":"low"}});
        let (openai, skipped) = translate(
            ProviderFormat::Openai,
            "gpt-5-search-api",
            options.clone(),
            &[],
        );
        assert_eq!(openai["web_search_options"], options["web_search_options"]);
        assert!(skipped.is_empty());
        let (unsupported, skipped) = translate(ProviderFormat::Openai, "gpt-4.1", options, &[]);
        assert!(unsupported.get("web_search_options").is_none());
        assert_eq!(skipped, ["web_search"]);
    }

    #[test]
    fn configured_defaults_follow_request_target_provider_precedence() {
        let provider = vec!["google_search".to_string()];
        let target = vec!["url_context".to_string()];
        for (override_tools, request, expected) in [
            (None, json!({}), json!([{"googleSearch": {}}])),
            (
                Some(target.as_slice()),
                json!({}),
                json!([{"urlContext": {}}]),
            ),
            (Some(&[][..]), json!({}), Value::Null),
            (
                Some(target.as_slice()),
                json!({"tools": [{"type": "code_execution"}]}),
                json!([{"codeExecution": {}}]),
            ),
        ] {
            let (payload, skipped) = translate(
                ProviderFormat::Gemini,
                "gemini-2.5-flash",
                request,
                defaults(&provider, override_tools),
            );
            assert_eq!(payload["tools"], expected);
            assert!(skipped.is_empty());
        }
    }

    #[test]
    fn response_maps_grounding_and_execution_content() {
        let response = json!({"candidates": [{
            "content": {"parts": [
                {"text": "Café "},
                {"text": "Hà Nội"},
                {"executableCode": {"language": "PYTHON", "code": "print(2)"}},
                {"codeExecutionResult": {"outcome": "OUTCOME_OK", "output": "2"}}
            ]},
            "groundingMetadata": {
                "groundingChunks": [{"web":{"uri":"https://example.org/vn","title":"Vietnam"}}],
                "groundingSupports": [{
                    "segment": {"partIndex":1,"startIndex":0,"endIndex":9,"text":"Hà Nội"},
                    "groundingChunkIndices": [0, 2]
                }]
            },
            "urlContextMetadata": {"urlMetadata":[
                {"retrievedUrl":"https://example.org/url","urlRetrievalStatus":"URL_RETRIEVAL_STATUS_SUCCESS"},
                {"retrievedUrl":"https://example.org/failed","urlRetrievalStatus":"URL_RETRIEVAL_STATUS_ERROR"}
            ]}
        }]});
        let (result, _) = gemini_resp_to_openai(&response, "grounded");
        let message = &result["choices"][0]["message"];
        assert!(message["content"]
            .as_str()
            .unwrap()
            .contains("```python\nprint(2)"));
        assert!(message["content"]
            .as_str()
            .unwrap()
            .contains("Execution result (OUTCOME_OK):\n2"));
        assert_eq!(
            message["annotations"][0]["url_citation"],
            json!({
                "url":"https://example.org/vn","title":"Vietnam","start_index":5,"end_index":11
            })
        );
        assert_eq!(
            message["annotations"][1]["url_citation"]["url"],
            "https://example.org/url"
        );
        assert_eq!(message["annotations"].as_array().unwrap().len(), 2);
        assert_eq!(
            message["grounding_metadata"],
            response["candidates"][0]["groundingMetadata"]
        );
        assert_eq!(
            message["url_context_metadata"],
            response["candidates"][0]["urlContextMetadata"]
        );
        assert!(response_grounded(&response));
    }
}
