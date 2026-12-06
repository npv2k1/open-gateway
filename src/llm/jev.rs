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
                            if let Some(k) = pair
                                .get("id")
                                .or_else(|| pair.get("label"))
                                .and_then(Value::as_str)
                            {
                                let desc =
                                    pair.get("description").and_then(Value::as_str).unwrap_or(k);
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
                        "instructions": "Choose the option that best matches the input.",
                        "criteria": criteria,
                    }
                }),
            );
        }
    }

    if let Some(questions) = obj.get_mut("questions").and_then(Value::as_object_mut) {
        for q_spec in questions.values_mut() {
            let Some(q_obj) = q_spec.as_object_mut() else {
                continue;
            };
            if let Some(criteria_str) = q_obj
                .get("criteria")
                .and_then(Value::as_str)
                .map(str::to_string)
            {
                q_obj.remove("criteria");
                let has_instructions = q_obj
                    .get("instructions")
                    .and_then(Value::as_str)
                    .is_some_and(|v| !v.trim().is_empty());
                if !has_instructions && !criteria_str.trim().is_empty() {
                    q_obj.insert("instructions".to_string(), Value::String(criteria_str));
                }
            }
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

    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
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
        let q_obj = q_spec
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("Question '{}' must be a JSON object", q_name))?;
        let q_type = q_obj.get("type").and_then(Value::as_str).unwrap_or("");
        if !matches!(q_type, "choice" | "score" | "noul") {
            anyhow::bail!(
                "Question '{}' has invalid type '{}' (expected 'choice', 'score', or 'noul')",
                q_name,
                q_type
            );
        }
        let has_instructions = q_obj
            .get("instructions")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !has_instructions {
            anyhow::bail!(
                "Question '{}' is missing required non-empty 'instructions'",
                q_name
            );
        }
        if q_type == "choice" {
            let criteria_len = q_obj
                .get("criteria")
                .or_else(|| q_obj.get("options"))
                .and_then(Value::as_object)
                .map(|m| m.len())
                .unwrap_or(0);
            if !(2..=255).contains(&criteria_len) {
                anyhow::bail!(
                    "Question '{}' has type 'choice' and requires 'criteria' object with 2 to 255 options",
                    q_name
                );
            }
        } else if q_type == "score" {
            let levels_len = q_obj
                .get("criteria")
                .or_else(|| q_obj.get("levels"))
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            if !(2..=255).contains(&levels_len) {
                anyhow::bail!(
                    "Question '{}' has type 'score' and requires 'criteria' array with 2 to 255 levels",
                    q_name
                );
            }
        }
    }

    if let Some(images_val) = obj.get("images") {
        if !images_val.is_null() {
            let images = images_val.as_array().ok_or_else(|| {
                anyhow::anyhow!("Field 'images' must be an array of at most 4 image entries")
            })?;
            if images.len() > 4 {
                anyhow::bail!(
                    "Field 'images' supports at most 4 images, got {}",
                    images.len()
                );
            }
            for (idx, item) in images.iter().enumerate() {
                validate_decision_image(idx, item)?;
            }
        }
    }

    Ok(normalized)
}

fn validate_decision_image(idx: usize, item: &Value) -> anyhow::Result<()> {
    const ALLOWED_MIME: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];
    match item {
        Value::String(s) => {
            let trimmed = s.trim();
            let Some(rest) = trimmed.strip_prefix("data:") else {
                anyhow::bail!(
                    "images[{}] must be a data:image/(png|jpeg|webp);base64,... URL or {{content_type, base64}} object (remote URLs are not allowed)",
                    idx
                );
            };
            let Some((mime, b64)) = rest.split_once(";base64,") else {
                anyhow::bail!("images[{}] data URL must include ';base64,'", idx);
            };
            if !ALLOWED_MIME.contains(&mime) || b64.trim().is_empty() {
                anyhow::bail!(
                    "images[{}] must use image/png, image/jpeg, or image/webp with non-empty base64",
                    idx
                );
            }
            Ok(())
        }
        Value::Object(map) => {
            let ct = map
                .get("content_type")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let b64 = map
                .get("base64")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !ALLOWED_MIME.contains(&ct) || b64.is_empty() {
                anyhow::bail!(
                    "images[{}] object requires content_type (image/png|image/jpeg|image/webp) and non-empty base64",
                    idx
                );
            }
            Ok(())
        }
        _ => anyhow::bail!(
            "images[{}] must be a base64 data URL string or {{content_type, base64}} object",
            idx
        ),
    }
}

/// Prepare canonical `input` for Gemini Decision upstream: it accepts a string or an array of
/// typed parts (`{"type": "text", ...}`) and rejects untyped JSON objects, so those are sent as
/// pretty-printed JSON text.
pub fn prepare_gemini_decision_input(input: &Value) -> Value {
    let is_typed_parts = input.as_array().is_some_and(|parts| {
        !parts.is_empty()
            && parts
                .iter()
                .all(|p| p.get("type").and_then(Value::as_str).is_some())
    });
    match input {
        Value::String(_) | Value::Null => input.clone(),
        _ if is_typed_parts => input.clone(),
        other => Value::String(serde_json::to_string_pretty(other).unwrap_or_default()),
    }
}

/// Prepare canonical `questions` for Gemini Decision upstream (`noul` rejects `criteria` keys like `true`/`false`).
pub fn prepare_gemini_decision_questions(questions: &Value) -> Value {
    let mut out = questions.clone();
    if let Some(q_map) = out.as_object_mut() {
        for q_spec in q_map.values_mut() {
            if let Some(q_obj) = q_spec.as_object_mut() {
                if q_obj.get("type").and_then(Value::as_str) == Some("noul") {
                    q_obj.remove("criteria");
                }
            }
        }
    }
    out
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
    let model = req
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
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
        .and_then(|u| {
            u.get("output_tokens")
                .or_else(|| u.get("completion_tokens"))
        })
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
            if !matches!(
                k.as_str(),
                "model" | "usage" | "id" | "created" | "metadata"
            ) {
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
    let normalized = normalize_decision_input(req);
    let input_val = normalized
        .get("input")
        .or_else(|| normalized.get("state"))
        .unwrap_or(&Value::Null);
    let state_json = serde_json::to_string_pretty(input_val).unwrap_or_else(|_| "null".into());
    let questions_json =
        serde_json::to_string_pretty(normalized.get("questions").unwrap_or(&Value::Null))
            .unwrap_or_else(|_| "{}".into());

    let sys = concat!(
        "You are a structured decision & classifier engine. ",
        "Given INPUT and QUESTIONS, output ONLY a single valid JSON object (no prose, no markdown fences) ",
        "mapping each question key to its typed answer:\n",
        "Follow each question's \"instructions\" (and \"criteria\"/\"levels\" when provided).\n",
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
                "route": { "type": "choice", "instructions": "Which team?", "criteria": { "billing": "Billing", "tech": "Tech" } },
                "risk": { "type": "score", "instructions": "Rate risk", "criteria": ["low", "high"] },
                "urgent": { "type": "noul", "instructions": "Needs immediate attention?" }
            }
        });
        let norm = validate_decision_request(&state_req).unwrap();
        assert_eq!(norm["input"]["text"], "Refund please");
        assert_eq!(norm["questions"]["risk"]["instructions"], "Rate risk");

        // legacy options -> questions.decision (with default instructions)
        let options_req = json!({
            "model": "clf",
            "input": "Hello",
            "options": ["fast", "strong"]
        });
        let norm_opt = validate_decision_request(&options_req).unwrap();
        assert_eq!(norm_opt["questions"]["decision"]["type"], "choice");
        assert_eq!(
            norm_opt["questions"]["decision"]["instructions"],
            "Choose the option that best matches the input."
        );
        assert_eq!(
            norm_opt["questions"]["decision"]["criteria"]["fast"],
            "fast"
        );

        // choice without criteria/options must fail
        let bad_choice = json!({
            "model": "clf",
            "input": "Hi",
            "questions": { "q1": { "type": "choice", "instructions": "Pick one" } }
        });
        assert!(validate_decision_request(&bad_choice).is_err());

        // choice with fewer than 2 options must fail
        let one_choice = json!({
            "model": "clf",
            "input": "Hi",
            "questions": { "q1": { "type": "choice", "instructions": "Pick one", "criteria": { "only": "Only one" } } }
        });
        assert!(validate_decision_request(&one_choice).is_err());

        // score without criteria array >= 2 must fail
        let missing_score_criteria = json!({
            "model": "clf",
            "input": "Hi",
            "questions": { "risk": { "type": "score", "instructions": "Rate risk" } }
        });
        assert!(validate_decision_request(&missing_score_criteria).is_err());

        let one_level_score = json!({
            "model": "clf",
            "input": "Hi",
            "questions": { "risk": { "type": "score", "instructions": "Rate risk", "criteria": ["only"] } }
        });
        assert!(validate_decision_request(&one_level_score).is_err());

        // missing instructions must fail and name the question for all types
        for (q_name, q_body) in [
            (
                "route_q",
                json!({ "type": "choice", "criteria": { "a": "A", "b": "B" } }),
            ),
            (
                "risk_q",
                json!({ "type": "score", "criteria": ["low", "high"] }),
            ),
            ("urgent_q", json!({ "type": "noul" })),
        ] {
            let missing_instr = json!({
                "model": "clf",
                "input": "Hi",
                "questions": { q_name: q_body }
            });
            let err = validate_decision_request(&missing_instr)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains(q_name),
                "error '{}' should contain '{}'",
                err,
                q_name
            );
        }

        // invalid question type must fail
        let bad_type = json!({
            "model": "clf",
            "input": "Hi",
            "questions": { "q1": { "type": "boolean", "instructions": "Yes or no?" } }
        });
        assert!(validate_decision_request(&bad_type).is_err());
    }

    #[test]
    fn gemini_decision_input_stringifies_untyped_json() {
        assert_eq!(prepare_gemini_decision_input(&json!("hi")), json!("hi"));
        let typed = json!([{ "type": "text", "text": "hi" }]);
        assert_eq!(prepare_gemini_decision_input(&typed), typed);
        let obj = prepare_gemini_decision_input(&json!({ "query": "q", "document": "d" }));
        let text = obj.as_str().unwrap();
        assert!(text.contains("\"query\": \"q\""));
        let untyped_arr = prepare_gemini_decision_input(&json!(["a", "b"]));
        assert!(untyped_arr.is_string());
    }

    #[test]
    fn test_normalize_string_criteria_to_instructions_and_llm_prompt() {
        let req = json!({
            "model": "clf",
            "input": "Customer received a cracked mug and wants a rush replacement.",
            "questions": {
                "route": { "type": "choice", "instructions": "Which team?", "criteria": { "billing": "Refund", "support": "Replacement" } },
                "urgent": { "type": "noul", "criteria": "Needs immediate attention?" },
                "severity": { "type": "score", "instructions": "Rate severity", "criteria": ["low", "medium", "high"] },
                "already_instructed": {
                    "type": "noul",
                    "instructions": "Keep existing instructions",
                    "criteria": "Ignored fallback criteria"
                }
            }
        });

        let norm = validate_decision_request(&req).unwrap();
        assert_eq!(norm["questions"]["route"]["criteria"]["billing"], "Refund");
        assert_eq!(
            norm["questions"]["urgent"]["instructions"],
            "Needs immediate attention?"
        );
        assert!(norm["questions"]["urgent"].get("criteria").is_none());
        assert_eq!(
            norm["questions"]["severity"]["criteria"],
            json!(["low", "medium", "high"])
        );
        assert_eq!(
            norm["questions"]["already_instructed"]["instructions"],
            "Keep existing instructions"
        );
        assert!(norm["questions"]["already_instructed"]
            .get("criteria")
            .is_none());

        // score with only string criteria (no array levels) fails validation
        let score_str_only = json!({
            "model": "clf",
            "input": "Hi",
            "questions": { "risk": { "type": "score", "criteria": "0..1" } }
        });
        assert!(validate_decision_request(&score_str_only).is_err());

        // choice with string or array criteria must fail validation (legacy top-level `options` is separate)
        let bad_choice = json!({
            "model": "clf",
            "input": "Hi",
            "questions": { "q1": { "type": "choice", "instructions": "Pick", "criteria": "billing or tech" } }
        });
        assert!(validate_decision_request(&bad_choice).is_err());

        let array_choice = json!({
            "model": "clf",
            "input": "Hi",
            "questions": { "q1": { "type": "choice", "instructions": "Pick", "criteria": ["billing", "tech"] } }
        });
        let array_err = validate_decision_request(&array_choice)
            .unwrap_err()
            .to_string();
        assert!(array_err.contains("requires 'criteria' object"));

        // LLM emulation prompt must include normalized instructions and not string criteria
        let chat = decision_request_to_llm_chat(&req, "gpt-4o-mini");
        let user_msg = chat["messages"][1]["content"].as_str().unwrap();
        assert!(user_msg.contains("\"instructions\": \"Needs immediate attention?\""));
        assert!(!user_msg.contains("\"criteria\": \"Needs immediate attention?\""));

        // Gemini Decision strips criteria from noul while keeping choice/score
        let gem_q = prepare_gemini_decision_questions(&json!({
            "route": { "type": "choice", "instructions": "Which?", "criteria": { "a": "A", "b": "B" } },
            "risk": { "type": "score", "instructions": "Risk?", "criteria": ["low", "high"] },
            "urgent": { "type": "noul", "instructions": "Urgent?", "criteria": { "true": "yes", "false": "no" } }
        }));
        assert!(gem_q["urgent"].get("criteria").is_none());
        assert_eq!(gem_q["urgent"]["instructions"], "Urgent?");
        assert!(gem_q["route"].get("criteria").is_some());
        assert!(gem_q["risk"].get("criteria").is_some());
    }
}
