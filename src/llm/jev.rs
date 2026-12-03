//! TypeSafe AI Jev ("System One") Structured Decision Model Support
//!
//! Supports both native `ProviderFormat::Jev` upstream endpoints (`/v1/systemone`)
//! and transparent fallback/emulation onto generative LLM providers (`openai`,
//! `anthropic`, `gemini`) when Jev targets fail over or an LLM is used as a fallback.

use crate::llm::types::UsageInfo;
use serde_json::{json, Map, Value};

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

/// Convert a Jev structured decision request into an OpenAI-format JSON-mode chat request
/// so generative LLMs can emulate/fallback for Jev decisions cleanly.
pub fn jev_request_to_llm_chat(req: &Value, target_model: &str) -> Value {
    let state_json = serde_json::to_string_pretty(req.get("state").unwrap_or(&Value::Null))
        .unwrap_or_else(|_| "null".into());
    let questions_json =
        serde_json::to_string_pretty(req.get("questions").unwrap_or(&Value::Null))
            .unwrap_or_else(|_| "{}".into());

    let sys = concat!(
        "You are emulating a TypeSafe AI Jev System One structured decision model. ",
        "Given STATE and QUESTIONS, output ONLY a single valid JSON object (no prose, no markdown fences) ",
        "mapping each question key to its typed answer:\n",
        "- For type=\"choice\": {\"type\":\"choice\",\"choice\":\"<label>\",\"probabilities\":{<label>:<0..1>},\"confidence\":<0..1>}\n",
        "- For type=\"score\": {\"type\":\"score\",\"score\":\"<selected_criteria_level>\",\"legend\":<criteria_array>,\"confidence\":<0..1>}\n",
        "- For type=\"noul\": {\"type\":\"noul\",\"noul\":<0..1 probability of true>}\n",
        "All probabilities for choice must sum to 1.0."
    );

    let user = format!("STATE:\n{}\n\nQUESTIONS:\n{}", state_json, questions_json);

    json!({
        "model": target_model,
        "temperature": 0.0,
        "stream": false,
        "messages": [
            { "role": "system", "content": sys },
            { "role": "user", "content": user }
        ]
    })
}

/// Parse an emulated LLM JSON text reply back into a structured Jev response
pub fn llm_chat_text_to_jev_response(
    text: &str,
    req: &Value,
    requested_model: &str,
    usage: UsageInfo,
) -> anyhow::Result<Value> {
    let trimmed = text.trim();
    let stripped = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(|s| s.trim_end_matches("```").trim())
        .unwrap_or(trimmed);

    let parsed: Value = serde_json::from_str(stripped)
        .or_else(|_| {
            // Fallback: extract outermost JSON object braces if wrapped in commentary
            if let (Some(start), Some(end)) = (stripped.find('{'), stripped.rfind('}')) {
                serde_json::from_str(&stripped[start..=end])
            } else {
                Err(serde_json::from_str::<Value>("").unwrap_err())
            }
        })
        .map_err(|e| anyhow::anyhow!("Failed to parse emulated Jev JSON decision: {}", e))?;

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

    Ok(json!({
        "model": requested_model,
        "emulated": true,
        "answers": Value::Object(normalized_answers),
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
}
