//! Decision-backed Rerank adapter: scores documents via a `decision` gateway combo.

use super::AdapterFailureKind;
use crate::config::{
    DecisionRerankConfig, DecisionRerankIsolation, DecisionRerankMode, GatewayKind,
};
use crate::llm::types::AuthenticatedClient;
use crate::llm::LlmRouter;
use crate::AppState;
use futures::{stream, StreamExt};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::warn;

#[derive(Debug, Clone)]
pub(crate) struct DecisionRerankOutput {
    pub body: Value,
    pub cost_usd: f64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub decision_calls: u32,
    pub mode: DecisionRerankMode,
}

/// Truncate UTF-8 text to at most `max_chars` characters, preferring the last whitespace
/// boundary in the second half of the prefix. Returns `(truncated_text, was_truncated)`.
pub fn truncate_at_word_boundary(text: &str, max_chars: usize) -> (String, bool) {
    if max_chars == 0 {
        return (String::new(), !text.is_empty());
    }
    let total_chars = text.chars().count();
    if total_chars <= max_chars {
        return (text.to_string(), false);
    }
    let end_byte = text
        .char_indices()
        .nth(max_chars)
        .map(|(idx, _)| idx)
        .unwrap_or(text.len());
    let prefix = &text[..end_byte];
    let min_split_chars = max_chars / 2;
    if let Some((ws_byte, _)) = prefix
        .char_indices()
        .rev()
        .find(|(b, ch)| ch.is_whitespace() && prefix[..*b].chars().count() >= min_split_chars)
    {
        return (prefix[..ws_byte].trim_end().to_string(), true);
    }
    (prefix.to_string(), true)
}

/// Extract text from a Cohere/Jina document item in priority order:
/// 1) `text` field, 2) `rank_fields` fields, 3) string representation, then truncate if needed.
pub fn normalize_document_text(
    doc: &Value,
    rank_fields: &[String],
    max_doc_chars: usize,
) -> (String, bool) {
    let raw = match doc {
        Value::String(s) => s.trim().to_string(),
        Value::Object(map) => {
            if let Some(t) = map.get("text").and_then(Value::as_str).map(str::trim) {
                t.to_string()
            } else if !rank_fields.is_empty() {
                let mut parts = Vec::new();
                for field in rank_fields {
                    if let Some(val) = map.get(field) {
                        let part = match val {
                            Value::String(s) => s.trim().to_string(),
                            Value::Null => String::new(),
                            other => other.to_string(),
                        };
                        if !part.is_empty() {
                            parts.push(part);
                        }
                    }
                }
                if !parts.is_empty() {
                    parts.join("\n")
                } else if !map.is_empty() {
                    doc.to_string()
                } else {
                    String::new()
                }
            } else if !map.is_empty() {
                doc.to_string()
            } else {
                String::new()
            }
        }
        Value::Null => String::new(),
        other => other.to_string(),
    };

    if raw.is_empty() {
        return (String::new(), false);
    }
    truncate_at_word_boundary(&raw, max_doc_chars)
}

/// Greedy packing of `(doc_index, text)` items into batches constrained by `max_questions`
/// and `max_chars`. A single oversized item still forms a singleton batch.
pub fn build_batches(
    docs: &[(usize, String)],
    max_questions: usize,
    max_chars: usize,
) -> Vec<Vec<(usize, String)>> {
    let max_q = max_questions.max(1);
    let max_c = max_chars.max(1);
    let mut batches: Vec<Vec<(usize, String)>> = Vec::new();
    let mut cur: Vec<(usize, String)> = Vec::new();
    let mut cur_chars = 0usize;

    for (idx, text) in docs {
        let len = text.chars().count();
        let would_exceed = !cur.is_empty() && (cur.len() >= max_q || cur_chars + len > max_c);
        if would_exceed {
            batches.push(std::mem::take(&mut cur));
            cur_chars = 0;
        }
        cur.push((*idx, text.clone()));
        cur_chars += len;
    }
    if !cur.is_empty() {
        batches.push(cur);
    }
    batches
}

fn question_spec(instructions: &str, cfg: &DecisionRerankConfig) -> Value {
    match cfg.mode {
        DecisionRerankMode::Binary => json!({
            "type": "noul",
            "instructions": instructions
        }),
        DecisionRerankMode::Graded => json!({
            "type": "score",
            "instructions": instructions,
            "criteria": cfg.levels
        }),
    }
}

pub fn build_per_document_payload(
    decision_combo: &str,
    query: &str,
    doc_text: &str,
    cfg: &DecisionRerankConfig,
) -> Value {
    json!({
        "model": decision_combo,
        // Plain text input: every decision provider accepts a string, while
        // gemini-decision rejects untyped JSON objects as `input`.
        "input": format!("Query:\n{}\n\nDocument:\n{}", query, doc_text),
        "questions": {
            "relevant": question_spec(&cfg.instructions, cfg)
        }
    })
}

pub fn build_batch_payload(
    decision_combo: &str,
    query: &str,
    batch: &[(usize, String)],
    cfg: &DecisionRerankConfig,
) -> Value {
    let mut docs_text = String::new();
    let mut questions_map = Map::new();
    for (pos, (_, text)) in batch.iter().enumerate() {
        let q_key = format!("d{}", pos);
        docs_text.push_str(&format!("\n[{}]\n{}\n", q_key, text));
        let batch_instr = format!("For document '{}': {}", q_key, cfg.instructions.trim());
        questions_map.insert(q_key, question_spec(&batch_instr, cfg));
    }
    json!({
        "model": decision_combo,
        "input": format!("Query:\n{}\n\nDocuments:{}", query, docs_text),
        "questions": questions_map
    })
}

pub fn score_from_answer(answer: &Value, cfg: &DecisionRerankConfig) -> anyhow::Result<f64> {
    match cfg.mode {
        DecisionRerankMode::Binary => {
            let val = answer
                .get("noul")
                .and_then(Value::as_f64)
                .ok_or_else(|| anyhow::anyhow!("Decision answer missing numeric 'noul' score"))?;
            if !val.is_finite() {
                anyhow::bail!("Non-finite 'noul' score");
            }
            Ok(val.clamp(0.0, 1.0))
        }
        DecisionRerankMode::Graded => {
            let n = cfg.levels.len();
            if n < 2 {
                anyhow::bail!("Graded mode requires at least 2 levels");
            }
            let denom = (n - 1) as f64;
            if let Some(probs) = answer.get("probabilities") {
                if let Some(obj) = probs.as_object() {
                    let expected: f64 = cfg
                        .levels
                        .iter()
                        .enumerate()
                        .map(|(i, lvl)| {
                            // Upstreams key probabilities by level index ("0", "1", ...)
                            // with a `legend`; accept the label as a fallback.
                            let p = obj
                                .get(&i.to_string())
                                .or_else(|| obj.get(lvl))
                                .and_then(Value::as_f64)
                                .filter(|v| v.is_finite())
                                .unwrap_or(0.0);
                            p * (i as f64) / denom
                        })
                        .sum();
                    return Ok(expected.clamp(0.0, 1.0));
                }
                if let Some(arr) = probs.as_array() {
                    let expected: f64 = arr
                        .iter()
                        .take(n)
                        .enumerate()
                        .map(|(i, val)| {
                            let p = val.as_f64().filter(|v| v.is_finite()).unwrap_or(0.0);
                            p * (i as f64) / denom
                        })
                        .sum();
                    return Ok(expected.clamp(0.0, 1.0));
                }
            }
            if let Some(label) = answer.get("score").and_then(Value::as_str) {
                if let Some(idx) = cfg.levels.iter().position(|l| l == label) {
                    return Ok(((idx as f64) / denom).clamp(0.0, 1.0));
                }
            }
            if let Some(num) = answer.get("score").and_then(Value::as_f64) {
                if num.is_finite() {
                    return Ok((num / denom).clamp(0.0, 1.0));
                }
            }
            anyhow::bail!("Graded decision answer missing 'probabilities' and valid 'score'")
        }
    }
}

pub fn rank_and_format_results(
    mut scored: Vec<(usize, f64)>,
    raw_documents: &[Value],
    top_n: Option<usize>,
    return_documents: bool,
) -> Vec<Value> {
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if let Some(n) = top_n {
        scored.truncate(n);
    }
    scored
        .into_iter()
        .map(|(index, relevance_score)| {
            let mut item = Map::new();
            item.insert("index".to_string(), json!(index));
            item.insert("relevance_score".to_string(), json!(relevance_score));
            if return_documents {
                if let Some(doc) = raw_documents.get(index) {
                    item.insert("document".to_string(), doc.clone());
                }
            }
            Value::Object(item)
        })
        .collect()
}

fn resolve_decision_llm(
    state: &AppState,
    explicit_gateway: Option<&str>,
) -> Result<(String, Arc<LlmRouter>), String> {
    if let Some(id) = explicit_gateway.map(str::trim).filter(|s| !s.is_empty()) {
        let rt = state
            .gateways
            .get(id)
            .ok_or_else(|| format!("Decision gateway '{}' not found", id))?;
        if !rt.config.enabled {
            return Err(format!("Decision gateway '{}' is disabled", id));
        }
        if rt.config.kind != GatewayKind::Decision {
            return Err(format!(
                "Gateway '{}' has kind '{}', expected 'decision'",
                id,
                rt.config.kind.as_str()
            ));
        }
        return Ok((rt.id.clone(), rt.llm.clone()));
    }

    let rt = state
        .gateways
        .default_for_kind(GatewayKind::Decision)
        .ok_or_else(|| "No enabled default 'decision' gateway configured".to_string())?;
    Ok((rt.id.clone(), rt.llm.clone()))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_decision_rerank(
    state: &AppState,
    rerank_request_id: &str,
    pipeline_id: &str,
    decision_combo: &str,
    explicit_decision_gateway: Option<&str>,
    cfg: &DecisionRerankConfig,
    input: &Value,
    timeout: Duration,
) -> Result<DecisionRerankOutput, (Option<u16>, String, AdapterFailureKind)> {
    let query = input
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            (
                Some(400),
                "Missing required non-empty 'query'".to_string(),
                AdapterFailureKind::ClientInvalid,
            )
        })?;

    let raw_documents = input
        .get("documents")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            (
                Some(400),
                "Missing required array 'documents'".to_string(),
                AdapterFailureKind::ClientInvalid,
            )
        })?;

    if raw_documents.len() > cfg.max_documents {
        return Err((
            Some(400),
            format!(
                "Too many documents ({}, max_documents = {})",
                raw_documents.len(),
                cfg.max_documents
            ),
            AdapterFailureKind::ClientInvalid,
        ));
    }

    let top_n = match input.get("top_n") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| {
                (
                    Some(400),
                    "'top_n' must be a non-negative integer".to_string(),
                    AdapterFailureKind::ClientInvalid,
                )
            })?;
            Some(n as usize)
        }
    };
    let return_documents = input
        .get("return_documents")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let rank_fields: Vec<String> = input
        .get("rank_fields")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let (dec_gw_id, dec_llm) = resolve_decision_llm(state, explicit_decision_gateway)
        .map_err(|msg| (Some(502), msg, AdapterFailureKind::FallbackNextTarget))?;

    if let Err(msg) = dec_llm.resolve_targets_or_empty_gateway_msg(decision_combo) {
        return Err((
            Some(502),
            format!(
                "Decision gateway '{}' combo '{}' unavailable: {}",
                dec_gw_id, decision_combo, msg
            ),
            AdapterFailureKind::FallbackNextTarget,
        ));
    }

    let mut scores: Vec<Option<f64>> = vec![None; raw_documents.len()];
    let mut non_empty_docs: Vec<(usize, String)> = Vec::new();
    let mut truncated_count = 0usize;

    for (idx, doc) in raw_documents.iter().enumerate() {
        let (norm_text, was_truncated) =
            normalize_document_text(doc, &rank_fields, cfg.max_doc_chars);
        if was_truncated {
            truncated_count += 1;
        }
        if norm_text.is_empty() {
            scores[idx] = Some(0.0);
        } else {
            non_empty_docs.push((idx, norm_text));
        }
    }
    if truncated_count > 0 {
        warn!(
            request_id = %rerank_request_id,
            decision_gateway = %dec_gw_id,
            truncated_documents = truncated_count,
            max_doc_chars = cfg.max_doc_chars,
            "Truncated oversized documents before decision rerank scoring"
        );
    }

    let mut prompt_tokens = 0u64;
    let mut completion_tokens = 0u64;
    let mut total_tokens = 0u64;
    let mut cost_usd = 0.0f64;
    let mut decision_calls = 0u32;

    if !non_empty_docs.is_empty() {
        enum CallUnit {
            Single {
                doc_idx: usize,
                payload: Value,
            },
            Batch {
                doc_indices: Vec<usize>,
                payload: Value,
            },
        }

        let work_units: Vec<CallUnit> = match cfg.isolation {
            DecisionRerankIsolation::PerDocument => non_empty_docs
                .into_iter()
                .map(|(doc_idx, text)| CallUnit::Single {
                    doc_idx,
                    payload: build_per_document_payload(decision_combo, query, &text, cfg),
                })
                .collect(),
            DecisionRerankIsolation::Batch => build_batches(
                &non_empty_docs,
                cfg.batch_max_questions,
                cfg.batch_max_chars,
            )
            .into_iter()
            .map(|batch| {
                let payload = build_batch_payload(decision_combo, query, &batch, cfg);
                let doc_indices = batch.into_iter().map(|(i, _)| i).collect();
                CallUnit::Batch {
                    doc_indices,
                    payload,
                }
            })
            .collect(),
        };

        decision_calls = work_units.len() as u32;
        let deadline = Instant::now() + timeout.max(Duration::from_secs(1));
        let concurrency = cfg.concurrency.max(1);

        let mut futs = stream::iter(work_units.into_iter().enumerate().map(|(call_idx, unit)| {
            let llm = dec_llm.clone();
            let sub_id = format!("{}_d{}", rerank_request_id, call_idx);
            async move {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err((
                        Some(504),
                        "Decision rerank deadline exceeded".to_string(),
                        AdapterFailureKind::FallbackNextTarget,
                    ));
                }
                let payload = match &unit {
                    CallUnit::Single { payload, .. } | CallUnit::Batch { payload, .. } => {
                        payload.clone()
                    }
                };
                let res = llm
                    .execute_decision_internal(
                        AuthenticatedClient::Master,
                        payload,
                        Some(remaining),
                        Some(sub_id),
                        None,
                    )
                    .await
                    .map_err(|(sc, _, msg, _)| {
                        (
                            Some(sc.as_u16()),
                            msg,
                            AdapterFailureKind::FallbackNextTarget,
                        )
                    })?;
                let body = &res["body"];
                let call_in = body["usage"]["input_tokens"].as_u64().unwrap_or(0);
                let call_out = body["usage"]["output_tokens"].as_u64().unwrap_or(0);
                let call_tot = body["usage"]["total_tokens"]
                    .as_u64()
                    .unwrap_or(call_in.saturating_add(call_out));
                let call_cost = res["cost_usd"].as_f64().unwrap_or(0.0);

                let answers = body.get("answers").ok_or_else(|| {
                    (
                        Some(502),
                        "Decision response missing 'answers'".to_string(),
                        AdapterFailureKind::FallbackNextTarget,
                    )
                })?;

                let mut scored_pairs = Vec::new();
                match unit {
                    CallUnit::Single { doc_idx, .. } => {
                        let ans = answers.get("relevant").ok_or_else(|| {
                            (
                                Some(502),
                                "Decision response missing 'answers.relevant'".to_string(),
                                AdapterFailureKind::FallbackNextTarget,
                            )
                        })?;
                        let sc = score_from_answer(ans, cfg).map_err(|e| {
                            (
                                Some(502),
                                e.to_string(),
                                AdapterFailureKind::FallbackNextTarget,
                            )
                        })?;
                        scored_pairs.push((doc_idx, sc));
                    }
                    CallUnit::Batch { doc_indices, .. } => {
                        for (pos, doc_idx) in doc_indices.into_iter().enumerate() {
                            let q_key = format!("d{}", pos);
                            let ans = answers.get(&q_key).ok_or_else(|| {
                                (
                                    Some(502),
                                    format!("Batch decision response missing 'answers.{}'", q_key),
                                    AdapterFailureKind::FallbackNextTarget,
                                )
                            })?;
                            let sc = score_from_answer(ans, cfg).map_err(|e| {
                                (
                                    Some(502),
                                    e.to_string(),
                                    AdapterFailureKind::FallbackNextTarget,
                                )
                            })?;
                            scored_pairs.push((doc_idx, sc));
                        }
                    }
                }

                Ok((scored_pairs, call_in, call_out, call_tot, call_cost))
            }
        }))
        .buffer_unordered(concurrency);

        let tokio_deadline = tokio::time::Instant::from_std(deadline);
        loop {
            match tokio::time::timeout_at(tokio_deadline, futs.next()).await {
                Ok(Some(Ok((pairs, cin, cout, ctot, ccost)))) => {
                    prompt_tokens = prompt_tokens.saturating_add(cin);
                    completion_tokens = completion_tokens.saturating_add(cout);
                    total_tokens = total_tokens.saturating_add(ctot);
                    cost_usd += ccost;
                    for (doc_idx, sc) in pairs {
                        if let Some(slot) = scores.get_mut(doc_idx) {
                            *slot = Some(sc);
                        }
                    }
                }
                Ok(Some(Err(err))) => {
                    // Dropping `futs` cancels any remaining in-flight sub-requests immediately.
                    return Err(err);
                }
                Ok(None) => break,
                Err(_) => {
                    return Err((
                        Some(504),
                        "Decision rerank timed out before all documents completed".to_string(),
                        AdapterFailureKind::FallbackNextTarget,
                    ));
                }
            }
        }
    }

    let final_scores: Vec<(usize, f64)> = scores
        .into_iter()
        .enumerate()
        .map(|(i, s)| (i, s.unwrap_or(0.0)))
        .collect();
    let results = rank_and_format_results(final_scores, raw_documents, top_n, return_documents);

    Ok(DecisionRerankOutput {
        body: json!({
            "model": pipeline_id,
            "results": results,
            "usage": {
                "prompt_tokens": prompt_tokens,
                "completion_tokens": completion_tokens,
                "total_tokens": total_tokens
            }
        }),
        cost_usd,
        prompt_tokens,
        completion_tokens,
        total_tokens,
        decision_calls,
        mode: cfg.mode,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_documents_and_truncates_at_word_boundary() {
        assert_eq!(
            normalize_document_text(&json!("  hello world  "), &[], 100),
            ("hello world".to_string(), false)
        );
        assert_eq!(
            normalize_document_text(
                &json!({ "text": "body text", "title": "Title" }),
                &["title".into()],
                100
            ),
            ("body text".to_string(), false)
        );
        assert_eq!(
            normalize_document_text(
                &json!({ "title": "Gateway", "summary": "Routes fast" }),
                &["title".into(), "summary".into()],
                100
            ),
            ("Gateway\nRoutes fast".to_string(), false)
        );
        assert_eq!(
            normalize_document_text(&json!("   "), &[], 100),
            (String::new(), false)
        );
        assert_eq!(
            normalize_document_text(&json!({}), &[], 100),
            (String::new(), false)
        );

        let (trunc, did) = normalize_document_text(&json!("alpha beta gamma delta"), &[], 14);
        assert!(did);
        assert_eq!(trunc, "alpha beta");
    }

    #[test]
    fn packs_batches_by_question_limit_and_char_budget() {
        let docs = vec![
            (0, "aaaa".to_string()),
            (1, "bbbb".to_string()),
            (2, "cccc".to_string()),
            (3, "dddddddddd".to_string()),
            (4, "ee".to_string()),
        ];
        // Question cap = 2, char cap = 9
        let batches = build_batches(&docs, 2, 9);
        assert_eq!(batches.len(), 4);
        assert_eq!(
            batches[0].iter().map(|d| d.0).collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert_eq!(batches[1].iter().map(|d| d.0).collect::<Vec<_>>(), vec![2]);
        assert_eq!(batches[2].iter().map(|d| d.0).collect::<Vec<_>>(), vec![3]);
        assert_eq!(batches[3].iter().map(|d| d.0).collect::<Vec<_>>(), vec![4]);
    }

    #[test]
    fn builds_per_document_and_batch_payloads() {
        let mut cfg = DecisionRerankConfig::default();
        let p_bin = build_per_document_payload("clef-fast", "rust async", "tokio guide", &cfg);
        assert_eq!(p_bin["model"], "clef-fast");
        assert_eq!(
            p_bin["input"],
            "Query:\nrust async\n\nDocument:\ntokio guide"
        );
        assert_eq!(p_bin["questions"]["relevant"]["type"], "noul");

        cfg.mode = DecisionRerankMode::Graded;
        let batch = vec![(2, "doc two".to_string()), (5, "doc five".to_string())];
        let p_batch = build_batch_payload("clef-fast", "rust async", &batch, &cfg);
        let batch_input = p_batch["input"].as_str().unwrap();
        assert!(batch_input.starts_with("Query:\nrust async\n\nDocuments:"));
        assert!(batch_input.contains("[d0]\ndoc two\n"));
        assert!(batch_input.contains("[d1]\ndoc five\n"));
        assert_eq!(p_batch["questions"]["d0"]["type"], "score");
        assert_eq!(p_batch["questions"]["d1"]["criteria"], json!(cfg.levels));
    }

    #[test]
    fn computes_binary_and_graded_scores_with_and_without_probabilities() {
        let bin_cfg = DecisionRerankConfig::default();
        assert!(
            (score_from_answer(&json!({ "noul": 0.87 }), &bin_cfg).unwrap() - 0.87).abs() < 1e-9
        );

        let graded_cfg = DecisionRerankConfig {
            mode: DecisionRerankMode::Graded,
            ..Default::default()
        };
        // Object probabilities across 4 levels -> expected value / 3
        let ans_obj = json!({
            "probabilities": {
                "Irrelevant": 0.0,
                "Related but does not answer": 0.25,
                "Partially answers": 0.50,
                "Fully answers": 0.25
            }
        });
        let expected = (0.25 * 1.0 + 0.50 * 2.0 + 0.25 * 3.0) / 3.0;
        assert!((score_from_answer(&ans_obj, &graded_cfg).unwrap() - expected).abs() < 1e-9);

        // Real upstream shape: probabilities keyed by level index, with a legend
        let ans_idx = json!({
            "probabilities": { "0": 0.0, "1": 0.25, "2": 0.50, "3": 0.25 },
            "legend": { "0": "Irrelevant", "1": "Related but does not answer", "2": "Partially answers", "3": "Fully answers" }
        });
        assert!((score_from_answer(&ans_idx, &graded_cfg).unwrap() - expected).abs() < 1e-9);

        // Missing probabilities falls back to matched level index / (n - 1)
        let ans_no_prob = json!({ "score": "Partially answers" });
        assert!((score_from_answer(&ans_no_prob, &graded_cfg).unwrap() - (2.0 / 3.0)).abs() < 1e-9);
    }

    #[test]
    fn ranks_stably_and_respects_top_n_and_return_documents() {
        let raw_docs = vec![json!("doc 0"), json!("doc 1"), json!({ "text": "doc 2" })];
        let scored = vec![(0, 0.5), (1, 0.9), (2, 0.5)];
        let res_no_docs = rank_and_format_results(scored.clone(), &raw_docs, Some(2), false);
        assert_eq!(res_no_docs.len(), 2);
        assert_eq!(res_no_docs[0]["index"], 1);
        assert_eq!(res_no_docs[1]["index"], 0);
        assert!(res_no_docs[0].get("document").is_none());

        let res_with_docs = rank_and_format_results(scored, &raw_docs, None, true);
        assert_eq!(res_with_docs.len(), 3);
        assert_eq!(res_with_docs[2]["index"], 2);
        assert_eq!(res_with_docs[2]["document"], json!({ "text": "doc 2" }));
    }
}
