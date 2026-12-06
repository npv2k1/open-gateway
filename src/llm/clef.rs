//! Cloudflare Workers AI Clef ("Jev-compatible") Decision Model Support
//!
//! Endpoint:
//! `POST {base_url}/accounts/{account_id}/ai/run/@cf/cloudflare/{clef|clef-flash}`
//! Supports multi-account routing where each key (inline or in `api_key_pools`)
//! may specify its own `account_id`, falling back to `provider.account_id`.

use crate::llm::jev::normalize_jev_response;
use crate::llm::types::UsageInfo;
use serde_json::{json, Map, Value};

pub const CLOUDFLARE_AI_DEFAULT_BASE_URL: &str = "https://api.cloudflare.com/client/v4";
pub const CLEF_STATIC_MODELS: [&str; 2] = ["clef", "clef-flash"];

/// Mask an account ID for logs/UI, keeping at most the last 4 characters visible.
pub fn mask_account_id(account_id: &str) -> String {
    let trimmed = account_id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 4 {
        return "****".to_string();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("****{}", tail)
}

/// Mask the `/accounts/<id>/` segment in a Cloudflare URL so logs/captures keep only the last 4 chars.
pub fn mask_cloudflare_url_account_id(url: &str) -> String {
    if let Some(idx) = url.find("/accounts/") {
        let prefix_end = idx + "/accounts/".len();
        let rest = &url[prefix_end..];
        let seg_end = rest.find('/').unwrap_or(rest.len());
        let acct = &rest[..seg_end];
        if !acct.is_empty() {
            return format!(
                "{}{}{}",
                &url[..prefix_end],
                mask_account_id(acct),
                &rest[seg_end..]
            );
        }
    }
    url.to_string()
}

/// Normalize a Clef model identifier into `(url_model, body_model)`.
/// Accepts `"clef"`, `"clef-flash"`, or `"@cf/cloudflare/clef"`.
pub fn normalize_clef_model(model: &str) -> (String, String) {
    let trimmed = model.trim();
    let short = trimmed
        .strip_prefix("@cf/cloudflare/")
        .unwrap_or(trimmed)
        .trim();
    let short = if short.is_empty() { "clef" } else { short };
    (format!("@cf/cloudflare/{}", short), short.to_string())
}

/// Build the Cloudflare Workers AI Clef endpoint URL for a chosen `account_id` and `model`.
pub fn build_clef_upstream_url(
    base_url: &str,
    account_id: Option<&str>,
    model: &str,
) -> anyhow::Result<String> {
    let (url_model, _) = normalize_clef_model(model);
    let raw_base = base_url.trim().trim_end_matches('/');
    let base = if raw_base.is_empty() {
        CLOUDFLARE_AI_DEFAULT_BASE_URL
    } else {
        raw_base
    };

    if base.contains("/accounts/") {
        if base.ends_with("/ai/run") || base.ends_with("/run") {
            return Ok(format!("{}/{}", base, url_model));
        }
        if base.ends_with("/ai") {
            return Ok(format!("{}/run/{}", base, url_model));
        }
        return Ok(format!("{}/ai/run/{}", base, url_model));
    }

    let acct = account_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Cloudflare Clef key is missing 'account_id'"))?;

    if base.ends_with("/ai") {
        // Handle edge case where caller wrote ".../v4" vs ".../accounts/{id}/ai"
        let prefix = base
            .strip_suffix("/ai")
            .unwrap_or(base)
            .trim_end_matches('/');
        Ok(format!("{}/accounts/{}/ai/run/{}", prefix, acct, url_model))
    } else {
        Ok(format!("{}/accounts/{}/ai/run/{}", base, acct, url_model))
    }
}

fn valid_clef_question_key(key: &str) -> bool {
    (1..=100).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Normalize and enforce Cloudflare Clef limits on a canonical decision request.
/// - `1..=64` questions, keys matching `[A-Za-z0-9_.-]{1,100}`
/// - `score` supports `2..=10` levels
/// - `noul` `criteria` keeps only `{true, false}` keys (drops others)
/// - Strips `metadata` (not part of Clef schema); includes `images` if present and non-empty
pub fn prepare_clef_payload(canonical: &Value, model: &str) -> anyhow::Result<Value> {
    let (_, short_model) = normalize_clef_model(model);
    let questions = canonical
        .get("questions")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow::anyhow!("Missing required object 'questions'"))?;

    if !(1..=64).contains(&questions.len()) {
        anyhow::bail!(
            "Clef supports 1..64 questions per request (got {})",
            questions.len()
        );
    }

    let mut cleaned_questions = Map::new();
    for (q_key, q_spec) in questions {
        if !valid_clef_question_key(q_key) {
            anyhow::bail!(
                "Clef question key '{}' must be 1..100 chars of [A-Za-z0-9_.-]",
                q_key
            );
        }
        let mut q_obj = q_spec
            .as_object()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Question '{}' must be an object", q_key))?;
        let q_type = q_obj.get("type").and_then(Value::as_str).unwrap_or("");
        match q_type {
            "score" => {
                if !q_obj.contains_key("criteria") {
                    if let Some(levels) = q_obj.remove("levels") {
                        q_obj.insert("criteria".to_string(), levels);
                    }
                } else {
                    q_obj.remove("levels");
                }
                let levels_len = q_obj
                    .get("criteria")
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0);
                if !(2..=10).contains(&levels_len) {
                    anyhow::bail!(
                        "Clef supports 2..10 score levels (question '{}' has {})",
                        q_key,
                        levels_len
                    );
                }
            }
            "noul" => {
                if let Some(crit) = q_obj.get("criteria").cloned() {
                    let keep = crit.as_object().is_some_and(|m| {
                        !m.is_empty() && m.keys().all(|k| k == "true" || k == "false")
                    });
                    if !keep {
                        q_obj.remove("criteria");
                    }
                }
            }
            _ => {}
        }
        cleaned_questions.insert(q_key.clone(), Value::Object(q_obj));
    }

    let mut body = Map::new();
    body.insert("model".to_string(), json!(short_model));
    body.insert(
        "state".to_string(),
        canonical.get("input").cloned().unwrap_or(Value::Null),
    );
    body.insert("questions".to_string(), Value::Object(cleaned_questions));

    if let Some(images) = canonical.get("images").and_then(Value::as_array) {
        if !images.is_empty() {
            body.insert("images".to_string(), Value::Array(images.clone()));
        }
    }

    Ok(Value::Object(body))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClefResponseError {
    pub code: Option<i64>,
    pub message: String,
    pub retryable: bool,
}

impl std::fmt::Display for ClefResponseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.code {
            Some(c) => write!(f, "Cloudflare Clef error {}: {}", c, self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for ClefResponseError {}

fn is_retryable_clef_error(code: Option<i64>, msg: &str) -> bool {
    if matches!(code, Some(429 | 500..=599 | 3036 | 3040 | 4006 | 5007)) {
        return true;
    }
    let lower = msg.to_ascii_lowercase();
    [
        "rate limit",
        "too many requests",
        "temporarily unavailable",
        "timed out",
        "timeout",
        "overloaded",
        "internal server error",
        "capacity",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

/// Unwrap Cloudflare REST envelope `{ result, success, errors, messages }` into `(answers, usage)`.
pub fn parse_clef_response(
    raw: &Value,
    requested_model: &str,
) -> Result<(Value, UsageInfo), ClefResponseError> {
    let success = raw.get("success").and_then(Value::as_bool);
    let errors = raw.get("errors").and_then(Value::as_array);
    let has_errors = errors.is_some_and(|arr| !arr.is_empty());

    if success == Some(false) || has_errors {
        let first_err = errors.and_then(|arr| arr.first());
        let code = first_err.and_then(|e| e.get("code").and_then(Value::as_i64));
        let msg = first_err
            .and_then(|e| {
                e.get("message")
                    .and_then(Value::as_str)
                    .or_else(|| e.as_str())
            })
            .unwrap_or("Cloudflare Workers AI returned an error");
        return Err(ClefResponseError {
            code,
            message: msg.to_string(),
            retryable: is_retryable_clef_error(code, msg),
        });
    }

    let inner = raw.get("result").unwrap_or(raw);
    let (norm, usage) = normalize_jev_response(inner, requested_model);
    let answers = norm.get("answers").cloned().unwrap_or_else(|| json!({}));
    Ok((answers, usage))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::jev::validate_decision_request;

    #[test]
    fn builds_url_and_body_for_all_three_model_name_forms() {
        for input_model in ["clef", "clef-flash", "@cf/cloudflare/clef"] {
            let url = build_clef_upstream_url("", Some("acct-123456"), input_model).unwrap();
            let expected_short = input_model
                .strip_prefix("@cf/cloudflare/")
                .unwrap_or(input_model);
            assert_eq!(
                url,
                format!(
                    "https://api.cloudflare.com/client/v4/accounts/acct-123456/ai/run/@cf/cloudflare/{}",
                    expected_short
                )
            );

            let canonical = json!({
                "model": "clf",
                "input": "hello",
                "metadata": { "trace": "1" },
                "questions": {
                    "urgent": { "type": "noul", "instructions": "Is this urgent?" }
                }
            });
            let payload = prepare_clef_payload(&canonical, input_model).unwrap();
            assert_eq!(payload["model"], expected_short);
            assert_eq!(payload["state"], "hello");
            assert!(payload.get("metadata").is_none());
        }
    }

    #[test]
    fn unwraps_cloudflare_envelope_and_maps_errors() {
        let ok_raw = json!({
            "result": {
                "model": "clef-flash",
                "answers": {
                    "route": {
                        "type": "choice",
                        "choice": "billing",
                        "probabilities": { "billing": 0.9, "tech": 0.1 },
                        "confidence": 0.9
                    }
                },
                "usage": { "input_tokens": 42, "output_tokens": 0 }
            },
            "success": true,
            "errors": [],
            "messages": []
        });
        let (answers, usage) = parse_clef_response(&ok_raw, "clef-fast").unwrap();
        assert_eq!(answers["route"]["choice"], "billing");
        assert_eq!(usage.prompt_tokens, 42);
        assert_eq!(usage.completion_tokens, 0);

        let err_raw = json!({
            "result": null,
            "success": false,
            "errors": [{ "code": 5006, "message": "Invalid input schema" }],
            "messages": []
        });
        let err = parse_clef_response(&err_raw, "clef-fast").unwrap_err();
        assert_eq!(err.code, Some(5006));
        assert!(!err.retryable);
        assert!(err.message.contains("Invalid input schema"));

        let retryable_raw = json!({
            "result": null,
            "success": false,
            "errors": [{ "code": 429, "message": "Rate limit exceeded" }],
            "messages": []
        });
        let retry_err = parse_clef_response(&retryable_raw, "clef-fast").unwrap_err();
        assert!(retry_err.retryable);
    }

    #[test]
    fn rejects_over_10_score_levels_and_over_64_questions() {
        let too_many_levels: Vec<String> = (0..11).map(|i| format!("lvl_{i}")).collect();
        let req = json!({
            "input": "test",
            "questions": {
                "risk": {
                    "type": "score",
                    "instructions": "Rate risk",
                    "criteria": too_many_levels
                }
            }
        });
        let err = prepare_clef_payload(&req, "clef").unwrap_err().to_string();
        assert!(err.contains("2..10 score levels"));

        let mut many_q = Map::new();
        for i in 0..65 {
            many_q.insert(
                format!("q_{i}"),
                json!({ "type": "noul", "instructions": "Check?" }),
            );
        }
        let err = prepare_clef_payload(&json!({ "input": "test", "questions": many_q }), "clef")
            .unwrap_err()
            .to_string();
        assert!(err.contains("1..64 questions"));
    }

    #[test]
    fn filters_noul_criteria_to_true_false_only() {
        let req = json!({
            "input": "test",
            "questions": {
                "q_valid": {
                    "type": "noul",
                    "instructions": "Urgent?",
                    "criteria": { "true": "yes", "false": "no" }
                },
                "q_invalid": {
                    "type": "noul",
                    "instructions": "Urgent?",
                    "criteria": { "true": "yes", "maybe": "unsure" }
                }
            }
        });
        let payload = prepare_clef_payload(&req, "clef").unwrap();
        assert_eq!(
            payload["questions"]["q_valid"]["criteria"],
            json!({ "true": "yes", "false": "no" })
        );
        assert!(payload["questions"]["q_invalid"].get("criteria").is_none());
    }

    #[test]
    fn validates_decision_images() {
        let valid = json!({
            "model": "clef",
            "input": "Check damage",
            "images": [
                "data:image/png;base64,iVBORw0KGgo=",
                { "content_type": "image/jpeg", "base64": "/9j/4AAQ" }
            ],
            "questions": {
                "damaged": { "type": "noul", "instructions": "Is item damaged?" }
            }
        });
        assert!(validate_decision_request(&valid).is_ok());

        let remote_url = json!({
            "model": "clef",
            "input": "Check damage",
            "images": ["https://example.com/mug.png"],
            "questions": {
                "damaged": { "type": "noul", "instructions": "Is item damaged?" }
            }
        });
        assert!(validate_decision_request(&remote_url).is_err());

        let too_many = json!({
            "model": "clef",
            "input": "Check damage",
            "images": [
                "data:image/png;base64,AA==",
                "data:image/png;base64,AA==",
                "data:image/png;base64,AA==",
                "data:image/png;base64,AA==",
                "data:image/png;base64,AA=="
            ],
            "questions": {
                "damaged": { "type": "noul", "instructions": "Is item damaged?" }
            }
        });
        assert!(validate_decision_request(&too_many).is_err());
    }

    #[test]
    fn masks_account_id_in_url() {
        assert_eq!(
            mask_cloudflare_url_account_id(
                "https://api.cloudflare.com/client/v4/accounts/acct_12345678abcd/ai/run/@cf/cloudflare/clef"
            ),
            "https://api.cloudflare.com/client/v4/accounts/****abcd/ai/run/@cf/cloudflare/clef"
        );
        assert_eq!(
            mask_cloudflare_url_account_id("https://api.openai.com/v1/chat/completions"),
            "https://api.openai.com/v1/chat/completions"
        );
    }
}
