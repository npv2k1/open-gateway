//! TypeSafe AI Jev ("System One") Structured Decision Model Support
//!
//! Supports both native `ProviderFormat::Jev` upstream endpoints (`/v1/systemone`)
//! and transparent fallback/emulation onto generative LLM providers (`openai`,
//! `anthropic`, `gemini`) when Jev targets fail over or an LLM is used as a fallback.

use crate::llm::types::UsageInfo;
use serde_json::{json, Map, Value};

/// Normalize legacy decision request shapes (`state` -> `input`, `options` -> `questions.decision`).
pub fn normalize_decision_input(req: &Value) -> Value {
    let mut normalized = req.clone();
    let Some(obj) = normalized.as_object_mut() else {
        return normalized;
    };

    if !obj.contains_key("input") {
        if let Some(state) = obj.get("state").cloned() {
            obj.insert("input".to_string(), state);
        }
    }

    if !obj.contains_key("questions") {
        if let Some(options) = obj.get("options").cloned() {
            let criteria = match options {
                Value::Array(items) => {
                    let mut map = Map::new();
                    for item in items {
                        if let Some(s) = item.as_str() {
                            let trimmed = s.trim();
                            if !trimmed.is_empty() {
                                map.insert(trimmed.to_string(), Value::String(trimmed.to_string()));
                            }
                        } else if let Some(pair) = item.as_object() {
                            if let Some(k) = pair.get("id").or_else(|| pair.get("label")).and_then(Value::as_str) {
                                let desc = pair
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .unwrap_or(k);
                                map.insert(k.to_string(), Value::String(desc.to_string()));
                            }
                        }
                    }
                    Value::Object(map)
                }
                Value::Object(map) => Value::Object(map),
                other => other,
            };
            obj.insert(
                "questions".to_string(),
                json!({
                    "decision": {
                        "type": "choice",
                        "criteria": criteria,
                    }
                }),
            );
        }
    }

    normalized
}

/// Unified validation for `POST /decisions` and legacy decision aliases.
/// Accepts `input` or `state`, `questions` (1..=1000) or legacy `options`, with types `choice | score | noul`.
pub fn validate_decision_request(req: &Value) -> anyhow::Result<Value> {
    let normalized = normalize_decision_input(req);
    let obj = normalized
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("Expected a JSON object decision request"))?;

    let model = obj.get("model").and_then(Value::as_str).unwrap_or("").trim();
    if model.is_empty() {
        anyhow::bail!("Missing required field 'model'");
    }

    let valid_input = obj
        .get("input")
        .is_some_and(|v| v.is_string() || v.is_object() || v.is_array());
    if !valid_input {
        anyhow::bail!("Missing or invalid required field 'input' (or 'state')");
    }

    let questions = obj
        .get("questions")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow::anyhow!("Missing required object 'questions'"))?;
    if !(1..=1000).contains(&questions.len()) {
        anyhow::bail!("Expected a map of 1 to 1,000 questions");
    }

    for (q_name, q_spec) in questions {
        let q_type = q_spec.get("type").and_then(Value::as_str).unwrap_or("");
        if !matches!(q_type, "choice" | "score" | "noul") {
            anyhow::bail!(
                "Question '{}' has invalid type '{}' (expected 'choice', 'score', or 'noul')",
                q_name,
                q_type
            );
        }
        if q_type == "choice" {
            let has_criteria = q_spec.get("criteria").or_else(|| q_spec.get("options")).is_some_and(
                |c| match c {
                    Value::Object(m) => !m.is_empty(),
                    Value::Array(a) => !a.is_empty(),
                    _ => false,
                },
            );
            if !has_criteria {
                anyhow::bail!(
                    "Question '{}' has type 'choice' and requires non-empty 'criteria' or 'options'",
                    q_name
                );
            }
        }
    }

    Ok(normalized)
}

/// Build canonical `/decisions` response payload.
pub fn build_canonical_decision_response(
    id: &str,
    model: &str,
    provider: &str,
    provider_model: &str,
    answers: Value,
    usage: UsageInfo,
    emulated: bool,
) -> Value {
    let mut out = json!({
        "id": id,
        "model": model,
        "provider": provider,
        "provider_model": provider_model,
        "answers": answers,
        "usage": {
            "input_tokens": usage.prompt_tokens,
            "output_tokens": usage.completion_tokens,
            "total_tokens": usage.total_tokens,
        }
    });
    if emulated {
        if let Some(obj) = out.as_object_mut() {
            obj.insert("emulated".to_string(), Value::Bool(true));
        }
    }
    out
}

/// Validate that a Jev decision request has `model`, `state`, and valid `questions`
pub fn validate_jev_request(req: &Value) -> anyhow::Result<()> {
    let model = req.get("model").and_then(Value::as_str).unwrap_or("").trim();
    if model.is_empty() {
        anyhow::bail!("Missing required field 'model'");
    }
    if req.get("state").is_none() {
        anyhow::bail!("Missing required field 'state'");
    }
    let questions = req
        .get("questions")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow::anyhow!("Missing required object 'questions'"))?;
    if questions.is_empty() {
        anyhow::bail!("'questions' map cannot be empty");
    }
    for (q_name, q_spec) in questions {
        let q_type = q_spec.get("type").and_then(Value::as_str).unwrap_or("");
        if !matches!(q_type, "choice" | "score" | "noul") {
            anyhow::bail!(
                "Question '{}' has invalid type '{}' (expected 'choice', 'score', or 'noul')",
                q_name,
                q_type
            );
        }
    }
    Ok(())
}

/// Build the upstream Jev System One endpoint URL from provider base_url
pub fn build_jev_upstream_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/systemone") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") {
        format!("{}/systemone", trimmed)
    } else {
        format!("{}/v1/systemone", trimmed)
    }
}

/// Normalize a native Jev API response into `{ model, answers, usage }`
pub fn normalize_jev_response(raw: &Value, requested_model: &str) -> (Value, UsageInfo) {
    let input_t = raw
        .get("usage")
        .and_then(|u| u.get("input_tokens").or_else(|| u.get("prompt_tokens")))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_t = raw
        .get("usage")
        .and_then(|u| u.get("output_tokens").or_else(|| u.get("completion_tokens")))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_t = raw
        .get("usage")
        .and_then(|u| u.get("total_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(input_t + output_t);

    let usage = UsageInfo {
        prompt_tokens: input_t,
        completion_tokens: output_t,
        total_tokens: total_t,
        ..UsageInfo::default()
    };

    let answers = if let Some(ans) = raw.get("answers").and_then(Value::as_object) {
        Value::Object(ans.clone())
    } else if let Some(obj) = raw.as_object() {
        let mut collected = Map::new();
        for (k, v) in obj {
            if !matches!(k.as_str(), "model" | "usage" | "id" | "created" | "metadata") {
                collected.insert(k.clone(), v.clone());
            }
        }
        Value::Object(collected)
    } else {
        json!({})
    };

    let out = json!({
        "model": requested_model,
        "answers": answers,
        "usage": {
            "input_tokens": usage.prompt_tokens,
            "output_tokens": usage.completion_tokens,
            "total_tokens": usage.total_tokens
        }
    });
    (out, usage)
}

/// Convert a canonical decision request (`input` or `state`) into an OpenAI-format JSON-mode chat request
/// so generative LLMs can act as decision providers cleanly.
pub fn decision_request_to_llm_chat(req: &Value, target_model: &str) -> Value {
    let input_val = req
        .get("input")
        .or_else(|| req.get("state"))
        .unwrap_or(&Value::Null);
    let state_json = serde_json::to_string_pretty(input_val).unwrap_or_else(|_| "null".into());
    let questions_json =
        serde_json::to_string_pretty(req.get("questions").unwrap_or(&Value::Null))
            .unwrap_or_else(|_| "{}".into());

    let sys = concat!(
        "You are a structured decision & classifier engine. ",
        "Given INPUT and QUESTIONS, output ONLY a single valid JSON object (no prose, no markdown fences) ",
        "mapping each question key to its typed answer:\n",
        "- For type=\"choice\": {\"type\":\"choice\",\"choice\":\"<label>\",\"probabilities\":{<label>:<0..1>},\"confidence\":<0..1>}\n",
        "- For type=\"score\": {\"type\":\"score\",\"score\":<number or level>,\"legend\":<optional criteria>,\"confidence\":<0..1>}\n",
        "- For type=\"noul\": {\"type\":\"noul\",\"noul\":<0..1 probability of true>}\n",
        "All probabilities for choice must sum to 1.0."
    );

    let user = format!("INPUT:\n{}\n\nQUESTIONS:\n{}", state_json, questions_json);

    json!({
        "model": target_model,
        "temperature": 0.0,
        "stream": false,
        "response_format": { "type": "json_object" },
        "messages": [
            { "role": "system", "content": sys },
            { "role": "user", "content": user }
        ]
    })
}

/// Convert a Jev structured decision request into an OpenAI-format JSON-mode chat request
pub fn jev_request_to_llm_chat(req: &Value, target_model: &str) -> Value {
    decision_request_to_llm_chat(req, target_model)
}

/// Parse an emulated LLM JSON text reply back into normalized decision `answers` map.
pub fn llm_chat_text_to_decision_answers(text: &str, req: &Value) -> anyhow::Result<Value> {
    let trimmed = text.trim();
    let stripped = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(|s| s.trim_end_matches("```").trim())
        .unwrap_or(trimmed);

    let parsed: Value = serde_json::from_str(stripped)
        .or_else(|_| {
            if let (Some(start), Some(end)) = (stripped.find('{'), stripped.rfind('}')) {
                serde_json::from_str(&stripped[start..=end])
            } else {
                Err(serde_json::from_str::<Value>("").unwrap_err())
            }
        })
        .map_err(|_| {
            let preview = crate::capture::redact::redact_text_preview(text, 100);
            anyhow::anyhow!("Model did not return valid JSON (preview: {:?})", preview)
        })?;

    let raw_answers = parsed
        .get("answers")
        .and_then(Value::as_object)
        .or_else(|| parsed.as_object())
        .cloned()
        .unwrap_or_default();

    let mut normalized_answers = Map::new();
    if let Some(questions) = req.get("questions").and_then(Value::as_object) {
        for (q_key, q_spec) in questions {
            let expected_type = q_spec.get("type").and_then(Value::as_str).unwrap_or("");
            if let Some(ans) = raw_answers.get(q_key) {
                let mut item = ans.as_object().cloned().unwrap_or_default();
                item.entry("type".to_string())
                    .or_insert_with(|| Value::String(expected_type.to_string()));
                normalized_answers.insert(q_key.clone(), Value::Object(item));
            }
        }
    }

    Ok(Value::Object(normalized_answers))
}

/// Parse an emulated LLM JSON text reply back into a structured Jev response
pub fn llm_chat_text_to_jev_response(
    text: &str,
    req: &Value,
    requested_model: &str,
    usage: UsageInfo,
) -> anyhow::Result<Value> {
    let answers = llm_chat_text_to_decision_answers(text, req)?;

    Ok(json!({
        "model": requested_model,
        "emulated": true,
        "answers": answers,
        "usage": {
            "input_tokens": usage.prompt_tokens,
            "output_tokens": usage.completion_tokens,
            "total_tokens": usage.total_tokens
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_jev_validation_and_normalization() {
        let req = json!({
            "model": "jev-latest",
            "state": { "text": "Refund needed" },
            "questions": {
                "topic": {
                    "type": "choice",
                    "criteria": { "billing": "Money", "tech": "Bug" }
                },
                "urgent": { "type": "noul" }
            }
        });
        assert!(validate_jev_request(&req).is_ok());

        let raw = json!({
            "answers": {
                "topic": { "type": "choice", "choice": "billing", "probabilities": { "billing": 0.9, "tech": 0.1 } },
                "urgent": { "type": "noul", "noul": 0.82 }
            },
            "usage": { "input_tokens": 50, "output_tokens": 12 }
        });
        let (norm, usage) = normalize_jev_response(&raw, "jev-latest");
        assert_eq!(norm["model"], "jev-latest");
        assert_eq!(norm["answers"]["topic"]["choice"], "billing");
        assert_eq!(usage.total_tokens, 62);
    }

    #[test]
    fn test_jev_llm_emulation_roundtrip() {
        let req = json!({
            "model": "jev-triage",
            "state": "Cannot login since deploy",
            "questions": {
                "severity": { "type": "score", "criteria": ["low", "medium", "high"] },
                "outage": { "type": "noul" }
            }
        });
        let chat_req = jev_request_to_llm_chat(&req, "gpt-4o-mini");
        assert_eq!(chat_req["model"], "gpt-4o-mini");

        let reply_text = r#"```json
        {
          "severity": {"type": "score", "score": "high", "legend": ["low", "medium", "high"], "confidence": 0.91},
          "outage": {"noul": 0.87}
        }
        ```"#;
        let out = llm_chat_text_to_jev_response(
            reply_text,
            &req,
            "jev-triage",
            UsageInfo {
                prompt_tokens: 100,
                completion_tokens: 30,
                total_tokens: 130,
                ..UsageInfo::default()
            },
        )
        .unwrap();
        assert_eq!(out["emulated"], true);
        assert_eq!(out["answers"]["severity"]["score"], "high");
        assert_eq!(out["answers"]["outage"]["type"], "noul");
        assert_eq!(out["usage"]["total_tokens"], 130);
    }

    #[test]
    fn test_unified_decision_validator_and_legacy_conversions() {
        // state -> input
        let state_req = json!({
            "model": "clf",
            "state": { "text": "Refund please" },
            "questions": {
                "route": { "type": "choice", "criteria": { "billing": "Billing", "tech": "Tech" } },
                "risk": { "type": "score", "criteria": "0..1" },
                "urgent": { "type": "noul" }
            }
        });
        let norm = validate_decision_request(&state_req).unwrap();
        assert_eq!(norm["input"]["text"], "Refund please");

        // legacy options -> questions.decision
        let options_req = json!({
            "model": "clf",
            "input": "Hello",
            "options": ["fast", "strong"]
        });
        let norm_opt = validate_decision_request(&options_req).unwrap();
        assert_eq!(norm_opt["questions"]["decision"]["type"], "choice");
        assert_eq!(norm_opt["questions"]["decision"]["criteria"]["fast"], "fast");

        // choice without criteria/options must fail
        let bad_choice = json!({
            "model": "clf",
            "input": "Hi",
            "questions": { "q1": { "type": "choice" } }
        });
        assert!(validate_decision_request(&bad_choice).is_err());

        // invalid question type must fail
        let bad_type = json!({
            "model": "clf",
            "input": "Hi",
            "questions": { "q1": { "type": "boolean" } }
        });
        assert!(validate_decision_request(&bad_type).is_err());
    }
}
