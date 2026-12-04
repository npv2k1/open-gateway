//! SSE streaming transformers and post-stream telemetry recording

use crate::capture::{CaptureCollector, CaptureService};
use crate::config::{PromptCachePricing, ProviderFormat};
use crate::live_logs::{now_iso, LiveLogEvent, LiveLogHub};
use crate::llm::translate::{anthropic_usage, gemini_usage, openai_usage};
use crate::llm::types::{estimate_cost_usd, IngressFormat, RateLimiterMap, UsageInfo};
use crate::metrics::GatewayMetrics;
use crate::storage::{NewUsageLog, Storage};
use axum::body::Body;
use axum::http::HeaderMap;
use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

/// Context passed into the streaming task to persist metrics & usage logs on completion
pub struct StreamLogContext {
    pub request_id: String,
    pub gateway: String,
    pub combo: String,
    pub virtual_key_id: Option<String>,
    pub virtual_key_name: Option<String>,
    pub ingress_format: IngressFormat,
    pub requested_model: String,
    pub resolved_provider: String,
    pub resolved_model: String,
    pub upstream_key_label: Option<String>,
    pub fallback_count: u32,
    pub status_code: u16,
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
    pub prompt_cache_pricing: Option<PromptCachePricing>,
    pub(super) upstream_quota: Option<super::UpstreamQuotaCharge>,
    pub started_at: Instant,
    pub storage: Arc<Storage>,
    pub metrics: Arc<GatewayMetrics>,
    pub live_logs: Arc<LiveLogHub>,
    pub rate_limiter: RateLimiterMap,
    pub capture: Option<(Arc<CaptureService>, CaptureCollector, u32)>,
}

/// Build an Axum streaming `Body` from an upstream `reqwest::Response`
pub(super) fn spawn_sse_stream(
    upstream_resp: reqwest::Response,
    provider_fmt: ProviderFormat,
    attempt: super::ProviderAttempt,
    reservation: Option<super::BudgetReservation>,
    hold: Option<super::shop::Hold>,
    mut ctx: StreamLogContext,
) -> Body {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);

    let capture_slot = ctx.capture.take();
    let tee = capture_slot.as_ref().and_then(|(svc, coll, _)| {
        if !coll.is_active() {
            return None;
        }
        let max_bytes = svc.config().max_body_kb.max(1).saturating_mul(1024);
        Some(Arc::new(std::sync::Mutex::new(StreamCaptureTee {
            max_bytes,
            include_chunks: coll.include_stream_chunks(),
            assembled_text: String::new(),
            raw_chunks: Vec::new(),
        })))
    });

    let tx = StreamOutput {
        sender: tx,
        drain_for_usage: hold.is_some(),
        tee: tee.clone(),
    };
    tokio::spawn(async move {
        let mut state = StreamState::new(ctx.requested_model.clone());
        let mut buffer = BytesMut::new();
        let mut byte_stream = upstream_resp.bytes_stream();
        let mut stream_err: Option<String> = None;

        while let Some(chunk_res) = byte_stream.next().await {
            match chunk_res {
                Ok(chunk) => {
                    buffer.extend_from_slice(&chunk);
                    while let Some(pos) = buffer.iter().position(|&b| b == b'\n') {
                        let bytes = buffer.split_to(pos + 1);
                        let line = String::from_utf8_lossy(&bytes[..pos]);
                        let line = line.trim_end_matches('\r');
                        if let Err(e) =
                            process_sse_line(line, provider_fmt, &ctx, &mut state, &tx).await
                        {
                            stream_err = Some(e);
                            break;
                        }
                    }
                    if stream_err.is_some() {
                        break;
                    }
                }
                Err(e) => {
                    stream_err = Some(format!("Upstream stream error: {}", e.without_url()));
                    if ctx.ingress_format == IngressFormat::Gemini {
                        let _ = tx
                            .sender
                            .send(Err(std::io::Error::other(
                                "Gemini upstream stream interrupted",
                            )))
                            .await;
                    }
                    break;
                }
            }
        }

        if stream_err.is_none() && !buffer.is_empty() {
            let line = String::from_utf8_lossy(&buffer);
            stream_err = process_sse_line(
                line.trim_end_matches('\r'),
                provider_fmt,
                &ctx,
                &mut state,
                &tx,
            )
            .await
            .err();
        }

        if stream_err.is_none() {
            stream_err = finalize_stream(provider_fmt, &ctx, &mut state, &tx).await.err();
        }

        attempt.finish(match stream_err.as_deref() {
            _ if state.provider_reported_error => "stream_error",
            None => "success",
            Some("Client disconnected") => "client_disconnected",
            Some(_) => "stream_error",
        });

        // Persist telemetry & spend
        let usage = state.usage.normalize();
        if let Some(quota) = ctx.upstream_quota {
            quota.finish(&ctx.storage, usage);
        }
        let latency_ms = ctx.started_at.elapsed().as_secs_f64() * 1000.0;
        let cost_usd = estimate_cost_usd(
            usage,
            ctx.input_cost_per_million,
            ctx.output_cost_per_million,
        );

        ctx.metrics.record_llm_usage(
            &ctx.requested_model,
            &ctx.resolved_provider,
            ctx.status_code,
            usage.prompt_tokens,
            usage.completion_tokens,
            ctx.fallback_count > 0,
        );

        if let Some(ref vk_id) = ctx.virtual_key_id {
            super::record_spend(&ctx.storage, vk_id, cost_usd, reservation);
            if usage.total_tokens > 0 {
                if let Ok(mut rl) = ctx.rate_limiter.lock() {
                    if let Some(q) = rl.get_mut(vk_id) {
                        q.push_back((Instant::now(), usage.total_tokens));
                    }
                }
            }
        }

        let stream_err = stream_err
            .or_else(|| (tx.drain_for_usage && tx.sender.is_closed()).then(|| "Client disconnected".into()))
            .or_else(|| state.provider_reported_error.then(|| "Provider stream error".into()));
        let failed = stream_err.is_some();
        let final_status = if failed && ctx.status_code < 400 {
            502
        } else {
            ctx.status_code
        };
        let capture_id = if let Some((service, mut collector, att_no)) = capture_slot {
            if collector.is_active() {
                let (assembled, chunks) = tee
                    .as_ref()
                    .and_then(|t| t.lock().ok())
                    .map(|g| (g.assembled_text.clone(), g.raw_chunks.clone()))
                    .unwrap_or_default();
                collector.record_attempt_response(
                    att_no,
                    &ctx.resolved_provider,
                    &ctx.resolved_model,
                    Some(final_status),
                    "{}".to_string(),
                    assembled.as_bytes(),
                    "text/plain",
                );
                if collector.include_stream_chunks() && !chunks.is_empty() {
                    collector.record_stream_chunks(
                        att_no,
                        &ctx.resolved_provider,
                        &ctx.resolved_model,
                        &chunks,
                    );
                }
                collector.record_ingress_response(
                    final_status,
                    &HeaderMap::new(),
                    assembled.as_bytes(),
                    "text/plain",
                );
                collector.finish(&service, final_status, latency_ms, ctx.fallback_count)
            } else {
                None
            }
        } else {
            None
        };
        ctx.live_logs.emit(LiveLogEvent::RequestFinished {
            request_id: ctx.request_id.clone(),
            timestamp: now_iso(),
            gateway: ctx.gateway.clone(),
            combo: ctx.combo.clone(),
            provider: ctx.resolved_provider.clone(),
            model: ctx.resolved_model.clone(),
            status: final_status,
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            total_tokens: usage.total_tokens,
            cost_usd,
            latency_ms,
            error: stream_err.clone(),
            captured: capture_id.is_some(),
            capture_id,
        });
        let _ = ctx.storage.insert_usage_log(&NewUsageLog {
            request_id: ctx.request_id,
            gateway: ctx.gateway,
            virtual_key_id: ctx.virtual_key_id,
            virtual_key_name: ctx.virtual_key_name,
            ingress_format: ctx.ingress_format.as_str().to_string(),
            requested_model: ctx.requested_model,
            resolved_provider: ctx.resolved_provider,
            resolved_model: ctx.resolved_model,
            upstream_key_label: ctx.upstream_key_label,
            fallback_count: ctx.fallback_count,
            stream: true,
            status_code: ctx.status_code,
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            total_tokens: usage.total_tokens,
            cost_usd,
            prompt_cache: usage.cache_accounting(ctx.prompt_cache_pricing.filter(|_| !failed)),
            latency_ms,
            ttft_ms: state.ttft_ms,
            error_message: stream_err,
        });
        if let Some(h) = hold { h.finish(usage,failed).await; }
    });

    Body::from_stream(ReceiverStream::new(rx))
}

struct StreamState {
    provider_reported_error: bool,
    stream_id: String,
    requested_model: String,
    usage: UsageInfo,
    ttft_ms: Option<f64>,
    sent_anthropic_start: bool,
    anthropic_block_open: bool,
    anthropic_block_index: usize,
    anthropic_finished: bool,
    openai_sent_done: bool,
    current_event: Option<String>,
    gemini_data: String,
    tool_call_index: usize,
}

impl StreamState {
    fn new(requested_model: String) -> Self {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        Self {
            provider_reported_error: false,
            stream_id: format!("og-{}-{}", now_ms, &uuid::Uuid::new_v4().simple().to_string()[..8]),
            requested_model,
            usage: UsageInfo::default(),
            ttft_ms: None,
            sent_anthropic_start: false,
            anthropic_block_open: false,
            anthropic_block_index: 0,
            anthropic_finished: false,
            openai_sent_done: false,
            current_event: None,
            gemini_data: String::new(),
            tool_call_index: 0,
        }
    }

    fn mark_ttft(&mut self, started_at: Instant) {
        if self.ttft_ms.is_none() {
            self.ttft_ms = Some(started_at.elapsed().as_secs_f64() * 1000.0);
        }
    }
}

struct StreamCaptureTee {
    max_bytes: usize,
    include_chunks: bool,
    assembled_text: String,
    raw_chunks: Vec<u8>,
}

impl StreamCaptureTee {
    fn push_sse_payload(&mut self, payload: &str) {
        if self.include_chunks && self.raw_chunks.len() < self.max_bytes {
            let rem = self.max_bytes - self.raw_chunks.len();
            let b = payload.as_bytes();
            let take = rem.min(b.len());
            self.raw_chunks.extend_from_slice(&b[..take]);
        }
        if self.assembled_text.len() >= self.max_bytes {
            return;
        }
        for line in payload.lines() {
            let Some(raw) = line.strip_prefix("data:") else {
                continue;
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed == "[DONE]" {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                if let Some(delta) = v
                    .get("choices")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("delta"))
                    .and_then(|d| d.get("content"))
                    .and_then(Value::as_str)
                {
                    self.append_text(delta);
                } else if let Some(delta) = v
                    .get("delta")
                    .and_then(|d| d.get("text"))
                    .and_then(Value::as_str)
                {
                    self.append_text(delta);
                } else if let Some(parts) = v
                    .get("candidates")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("content"))
                    .and_then(|c| c.get("parts"))
                    .and_then(Value::as_array)
                {
                    for part in parts {
                        if let Some(t) = part.get("text").and_then(Value::as_str) {
                            self.append_text(t);
                        }
                    }
                }
            }
        }
    }

    fn append_text(&mut self, delta: &str) {
        if delta.is_empty() || self.assembled_text.len() >= self.max_bytes {
            return;
        }
        let rem = self.max_bytes - self.assembled_text.len();
        if delta.len() <= rem {
            self.assembled_text.push_str(delta);
        } else {
            let mut idx = rem;
            while idx > 0 && !delta.is_char_boundary(idx) {
                idx -= 1;
            }
            self.assembled_text.push_str(&delta[..idx]);
        }
    }
}

struct StreamOutput {
    sender: mpsc::Sender<Result<Bytes, std::io::Error>>,
    drain_for_usage: bool,
    tee: Option<Arc<std::sync::Mutex<StreamCaptureTee>>>,
}

async fn send_sse(
    tx: &StreamOutput,
    payload: String,
) -> Result<(), String> {
    if let Some(ref tee) = tx.tee {
        if let Ok(mut g) = tee.lock() {
            g.push_sse_payload(&payload);
        }
    }
    if tx.sender.send(Ok(Bytes::from(payload))).await.is_err() && !tx.drain_for_usage {
        return Err("Client disconnected".into());
    }
    Ok(())
}

async fn process_sse_line(
    line: &str,
    provider_fmt: ProviderFormat,
    ctx: &StreamLogContext,
    state: &mut StreamState,
    tx: &StreamOutput,
) -> Result<(), String> {
    if ctx.ingress_format == IngressFormat::Gemini {
        if line.is_empty() {
            return emit_gemini_event(ctx, state, tx).await;
        }
        if let Some(data) = line.strip_prefix("data:") {
            state
                .gemini_data
                .push_str(data.strip_prefix(' ').unwrap_or(data));
            state.gemini_data.push('\n');
        }
        return Ok(());
    }

    if line.is_empty() {
        if matches!(
            (ctx.ingress_format, provider_fmt),
            (IngressFormat::Anthropic, ProviderFormat::Anthropic)
                | (IngressFormat::OpenAi, ProviderFormat::Openai)
        ) {
            // Passthrough blank separator for same-format streams
            return send_sse(tx, "\n".to_string()).await;
        }
        return Ok(());
    }

    if let Some(ev) = line.strip_prefix("event:") {
        let ev_name = ev.trim().to_string();
        state.current_event = Some(ev_name.clone());
        if ctx.ingress_format == IngressFormat::Anthropic
            && provider_fmt == ProviderFormat::Anthropic
        {
            return send_sse(tx, format!("event: {}\n", ev_name)).await;
        }
        return Ok(());
    }

    let Some(raw_data) = line.strip_prefix("data:") else {
        return Ok(());
    };
    let data = raw_data.trim();
    if data.is_empty() {
        return Ok(());
    }

    let parsed = serde_json::from_str::<Value>(data);
    if let Ok(event) = &parsed {
        state.provider_reported_error |= event.get("error").is_some_and(|error| !error.is_null())
            || event.get("type").and_then(Value::as_str) == Some("error");
    }

    match (ctx.ingress_format, provider_fmt) {
        // 1. OpenAI -> OpenAI passthrough
        (IngressFormat::OpenAi, ProviderFormat::Openai) => {
            if data == "[DONE]" {
                state.openai_sent_done = true;
                return send_sse(tx, "data: [DONE]\n\n".to_string()).await;
            }
            if let Ok(mut v) = parsed {
                sniff_openai_chunk(&v, ctx.started_at, state);
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("model".to_string(), json!(state.requested_model));
                }
                return send_sse(tx, format!("data: {}\n", v)).await;
            }
            send_sse(tx, format!("data: {}\n", data)).await
        }

        // 2. Anthropic -> Anthropic passthrough
        (IngressFormat::Anthropic, ProviderFormat::Anthropic) => {
            if let Ok(mut v) = parsed {
                sniff_anthropic_event(&v, ctx.started_at, state);
                if v.get("type").and_then(Value::as_str) == Some("message_start") {
                    if let Some(msg) = v.get_mut("message").and_then(Value::as_object_mut) {
                        msg.insert("model".to_string(), json!(state.requested_model));
                    }
                }
                return send_sse(tx, format!("data: {}\n", v)).await;
            }
            send_sse(tx, format!("data: {}\n", data)).await
        }

        // 3. OpenAI ingress <- Anthropic upstream
        (IngressFormat::OpenAi, ProviderFormat::Anthropic) => {
            let Ok(v) = parsed else {
                return Ok(());
            };
            sniff_anthropic_event(&v, ctx.started_at, state);
            if let Some(chunk_json) = anthropic_event_to_openai_chunk(&v, state) {
                return send_sse(tx, format!("data: {}\n\n", chunk_json)).await;
            }
            Ok(())
        }

        // 4. OpenAI ingress <- Gemini upstream
        (IngressFormat::OpenAi, ProviderFormat::Gemini) => {
            let Ok(v) = parsed else {
                return Ok(());
            };
            if let Some(chunk_json) = gemini_event_to_openai_chunk(&v, ctx.started_at, state) {
                return send_sse(tx, format!("data: {}\n\n", chunk_json)).await;
            }
            Ok(())
        }

        // 5. Anthropic ingress <- OpenAI upstream
        (IngressFormat::Anthropic, ProviderFormat::Openai) => {
            if data == "[DONE]" {
                return emit_anthropic_end(state, tx).await;
            }
            let Ok(v) = parsed else {
                return Ok(());
            };
            sniff_openai_chunk(&v, ctx.started_at, state);
            emit_openai_chunk_as_anthropic(&v, state, tx).await
        }

        // 6. Anthropic ingress <- Gemini upstream (via OpenAI chunk IR)
        (IngressFormat::Anthropic, ProviderFormat::Gemini) => {
            let Ok(v) = parsed else {
                return Ok(());
            };
            if let Some(oa_chunk) = gemini_event_to_openai_chunk(&v, ctx.started_at, state) {
                emit_openai_chunk_as_anthropic(&oa_chunk, state, tx).await?;
            }
            Ok(())
        }

        (IngressFormat::Gemini | IngressFormat::GeminiDecision, _)
        | (_, ProviderFormat::Jev | ProviderFormat::GeminiDecision) => Ok(()),
    }
}

async fn finalize_stream(
    provider_fmt: ProviderFormat,
    ctx: &StreamLogContext,
    state: &mut StreamState,
    tx: &StreamOutput,
) -> Result<(), String> {
    match (ctx.ingress_format, provider_fmt) {
        (IngressFormat::Gemini, ProviderFormat::Gemini) => {
            emit_gemini_event(ctx, state, tx).await?;
        }
        (IngressFormat::OpenAi, ProviderFormat::Anthropic | ProviderFormat::Gemini) => {
            if !state.openai_sent_done {
                let usage = state.usage.normalize();
                if usage.total_tokens > 0 {
                    let usage_chunk = json!({
                        "id": state.stream_id,
                        "object": "chat.completion.chunk",
                        "created": chrono::Utc::now().timestamp(),
                        "model": state.requested_model,
                        "choices": [],
                        "usage": {
                            "prompt_tokens": usage.prompt_tokens,
                            "completion_tokens": usage.completion_tokens,
                            "total_tokens": usage.total_tokens
                        }
                    });
                    send_sse(tx, format!("data: {}\n\n", usage_chunk)).await?;
                }
                state.openai_sent_done = true;
                send_sse(tx, "data: [DONE]\n\n".to_string()).await?;
            }
        }
        (IngressFormat::Anthropic, ProviderFormat::Openai | ProviderFormat::Gemini)
            if !state.anthropic_finished =>
        {
            emit_anthropic_end(state, tx).await?;
        }
        _ => {}
    }
    Ok(())
}

async fn emit_gemini_event(
    ctx: &StreamLogContext,
    state: &mut StreamState,
    tx: &StreamOutput,
) -> Result<(), String> {
    let data = std::mem::take(&mut state.gemini_data);
    if data.trim().is_empty() {
        return Ok(());
    }
    let event = match serde_json::from_str::<Value>(&data) {
        Ok(event) if event.is_object() && event.get("error").is_none() => {
            state.usage = gemini_usage(&event, state.usage);
            if event["candidates"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
            {
                state.mark_ttft(ctx.started_at);
            }
            event
        }
        _ => {
            state.provider_reported_error = true;
            json!({"error": {"code": 502, "status": "UNAVAILABLE", "message": "Gemini upstream stream error"}})
        }
    };
    send_sse(tx, format!("data: {}\n\n", event)).await
}

fn sniff_openai_chunk(v: &Value, started_at: Instant, state: &mut StreamState) {
    if let Some(choices) = v.get("choices").and_then(Value::as_array) {
        if let Some(first) = choices.first() {
            if let Some(delta) = first.get("delta") {
                if delta.get("content").and_then(Value::as_str).is_some()
                    || delta.get("tool_calls").is_some()
                {
                    state.mark_ttft(started_at);
                }
            }
        }
    }
    state.usage = openai_usage(&v["usage"], state.usage);
}

fn sniff_anthropic_event(v: &Value, started_at: Instant, state: &mut StreamState) {
    match v.get("type").and_then(Value::as_str) {
        Some("message_start") => {
            state.usage = anthropic_usage(&v["message"]["usage"], state.usage);
        }
        Some("content_block_delta") => state.mark_ttft(started_at),
        Some("message_delta") => {
            state.usage = anthropic_usage(&v["usage"], state.usage);
        }
        _ => {}
    }
}

fn anthropic_event_to_openai_chunk(v: &Value, state: &mut StreamState) -> Option<Value> {
    let created = chrono::Utc::now().timestamp();
    match v.get("type").and_then(Value::as_str) {
        Some("message_start") => Some(json!({
            "id": state.stream_id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": state.requested_model,
            "choices": [{
                "index": 0,
                "delta": { "role": "assistant", "content": "" },
                "finish_reason": Value::Null
            }]
        })),
        Some("content_block_start") => {
            let block = v.get("content_block")?;
            if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                let idx = state.tool_call_index;
                state.tool_call_index += 1;
                let id = block.get("id").and_then(Value::as_str).unwrap_or("call_0");
                let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                return Some(json!({
                    "id": state.stream_id,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": state.requested_model,
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "tool_calls": [{
                                "index": idx,
                                "id": id,
                                "type": "function",
                                "function": { "name": name, "arguments": "" }
                            }]
                        },
                        "finish_reason": Value::Null
                    }]
                }));
            }
            None
        }
        Some("content_block_delta") => {
            let delta = v.get("delta")?;
            match delta.get("type").and_then(Value::as_str) {
                Some("text_delta") => {
                    let text = delta.get("text").and_then(Value::as_str).unwrap_or("");
                    Some(json!({
                        "id": state.stream_id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": state.requested_model,
                        "choices": [{
                            "index": 0,
                            "delta": { "content": text },
                            "finish_reason": Value::Null
                        }]
                    }))
                }
                Some("input_json_delta") => {
                    let partial = delta
                        .get("partial_json")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let idx = state.tool_call_index.saturating_sub(1);
                    Some(json!({
                        "id": state.stream_id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": state.requested_model,
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [{
                                    "index": idx,
                                    "function": { "arguments": partial }
                                }]
                            },
                            "finish_reason": Value::Null
                        }]
                    }))
                }
                _ => None,
            }
        }
        Some("message_delta") => {
            let stop_reason = v
                .get("delta")
                .and_then(|d| d.get("stop_reason"))
                .and_then(Value::as_str);
            let finish = match stop_reason {
                Some("max_tokens") => "length",
                Some("tool_use") => "tool_calls",
                _ => "stop",
            };
            Some(json!({
                "id": state.stream_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": state.requested_model,
                "choices": [{
                    "index": 0,
                    "delta": {},
                    "finish_reason": finish
                }]
            }))
        }
        _ => None,
    }
}

fn gemini_event_to_openai_chunk(
    v: &Value,
    started_at: Instant,
    state: &mut StreamState,
) -> Option<Value> {
    state.usage = gemini_usage(v, state.usage);

    let cand = v
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|c| c.first())?;

    let mut delta = serde_json::Map::new();
    if let Some(parts) = cand
        .get("content")
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    {
        let mut text = String::new();
        for part in parts {
            if let Some(t) = part.get("text").and_then(Value::as_str) {
                text.push_str(t);
            }
        }
        if !text.is_empty() {
            state.mark_ttft(started_at);
            delta.insert("content".to_string(), json!(text));
        }
    }

    let finish_reason = match cand.get("finishReason").and_then(Value::as_str) {
        Some("STOP") => json!("stop"),
        Some("MAX_TOKENS") => json!("length"),
        Some("SAFETY") => json!("content_filter"),
        _ => Value::Null,
    };

    if delta.is_empty() && finish_reason.is_null() {
        return None;
    }

    Some(json!({
        "id": state.stream_id,
        "object": "chat.completion.chunk",
        "created": chrono::Utc::now().timestamp(),
        "model": state.requested_model,
        "choices": [{
            "index": 0,
            "delta": Value::Object(delta),
            "finish_reason": finish_reason
        }]
    }))
}

async fn emit_openai_chunk_as_anthropic(
    v: &Value,
    state: &mut StreamState,
    tx: &StreamOutput,
) -> Result<(), String> {
    if !state.sent_anthropic_start {
        state.sent_anthropic_start = true;
        let start = json!({
            "type": "message_start",
            "message": {
                "id": format!("msg_{}", state.stream_id),
                "type": "message",
                "role": "assistant",
                "model": state.requested_model,
                "content": [],
                "stop_reason": Value::Null,
                "stop_sequence": Value::Null,
                "usage": { "input_tokens": state.usage.prompt_tokens, "output_tokens": 0 }
            }
        });
        send_sse(tx, format!("event: message_start\ndata: {}\n\n", start)).await?;
    }

    if let Some(choice) = v
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
    {
        if let Some(text) = choice
            .get("delta")
            .and_then(|d| d.get("content"))
            .and_then(Value::as_str)
        {
            if !text.is_empty() {
                if !state.anthropic_block_open {
                    state.anthropic_block_open = true;
                    let bs = json!({
                        "type": "content_block_start",
                        "index": state.anthropic_block_index,
                        "content_block": { "type": "text", "text": "" }
                    });
                    send_sse(tx, format!("event: content_block_start\ndata: {}\n\n", bs)).await?;
                }
                let bd = json!({
                    "type": "content_block_delta",
                    "index": state.anthropic_block_index,
                    "delta": { "type": "text_delta", "text": text }
                });
                send_sse(tx, format!("event: content_block_delta\ndata: {}\n\n", bd)).await?;
            }
        }
    }

    Ok(())
}

async fn emit_anthropic_end(
    state: &mut StreamState,
    tx: &StreamOutput,
) -> Result<(), String> {
    if state.anthropic_finished {
        return Ok(());
    }
    state.anthropic_finished = true;

    if !state.sent_anthropic_start {
        state.sent_anthropic_start = true;
        let start = json!({
            "type": "message_start",
            "message": {
                "id": format!("msg_{}", state.stream_id),
                "type": "message",
                "role": "assistant",
                "model": state.requested_model,
                "content": [],
                "stop_reason": Value::Null,
                "stop_sequence": Value::Null,
                "usage": { "input_tokens": state.usage.prompt_tokens, "output_tokens": 0 }
            }
        });
        send_sse(tx, format!("event: message_start\ndata: {}\n\n", start)).await?;
    }

    if state.anthropic_block_open {
        state.anthropic_block_open = false;
        let stop = json!({
            "type": "content_block_stop",
            "index": state.anthropic_block_index
        });
        send_sse(tx, format!("event: content_block_stop\ndata: {}\n\n", stop)).await?;
    }

    let md = json!({
        "type": "message_delta",
        "delta": { "stop_reason": "end_turn", "stop_sequence": Value::Null },
        "usage": { "output_tokens": state.usage.completion_tokens }
    });
    send_sse(tx, format!("event: message_delta\ndata: {}\n\n", md)).await?;
    send_sse(
        tx,
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_string(),
    )
    .await?;
    Ok(())
}
