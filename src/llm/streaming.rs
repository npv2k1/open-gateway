//! SSE streaming transformers and post-stream telemetry recording

use crate::capture::{CaptureCollector, CaptureService};
use crate::config::{PromptCachePricing, ProviderFormat};
use crate::live_logs::{now_iso, LiveLogEvent, LiveLogHub};
use crate::llm::response_cache::{CacheRequest, CompletionAssembler};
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
    pub(super) response_cache: Option<CacheRequest>,
    pub(super) persist_provider_state: bool,
    pub(super) expected_choices: u64,
    pub capture: Option<(Arc<CaptureService>, CaptureCollector, u32)>,
}

/// Build an Axum streaming `Body` from an upstream `reqwest::Response`
pub(super) fn spawn_sse_stream(
    upstream_resp: reqwest::Response,
    provider_fmt: ProviderFormat,
    mut attempt: super::ProviderAttempt,
    reservation: Option<super::BudgetReservation>,
    hold: Option<super::shop::Hold>,
    trace_secret: Option<String>,
    mut ctx: StreamLogContext,
) -> Body {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);

    let capture_slot = ctx.capture.take();
    let cache_write = ctx.response_cache.take();
    let capture_config = capture_slot.as_ref().and_then(|(service, collector, _)| {
        collector.is_active().then(|| {
            (
                service.config().max_body_kb.max(1).saturating_mul(1024),
                collector.include_stream_chunks(),
            )
        })
    });
    let tee = if capture_config.is_some() || cache_write.is_some() {
        let (max_bytes, include_chunks) = capture_config.unwrap_or_default();
        Some(Arc::new(std::sync::Mutex::new(StreamCaptureTee {
            max_bytes,
            include_chunks,
            assembled_text: String::new(),
            raw_chunks: Vec::new(),
            completion: cache_write.as_ref().map(|_| CompletionAssembler::default()),
        })))
    } else {
        None
    };

    let tx = StreamOutput {
        sender: tx,
        drain_for_usage: hold.is_some(),
        tee: tee.clone(),
    };
    tokio::spawn(async move {
        let mut state = StreamState::new(ctx.requested_model.clone());
        state.trace_secret = trace_secret;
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

        if ctx.ingress_format == IngressFormat::Responses
            && state.provider_reported_error
            && stream_err.is_none()
        {
            stream_err = Some("Upstream returned a streaming error".into());
        }
        if ctx.ingress_format == IngressFormat::Responses && stream_err.is_some() {
            let _ = tx
                .sender
                .send(Err(std::io::Error::other(
                    "Responses upstream stream interrupted",
                )))
                .await;
        }

        if stream_err.is_none() {
            stream_err = finalize_stream(provider_fmt, &ctx, &mut state, &tx)
                .await
                .err();
        }

        if let Some(span) = &mut attempt.trace {
            if state.provider_reported_error
                || stream_err
                    .as_deref()
                    .is_some_and(|error| error != "Client disconnected")
            {
                span.stream_failed();
                if let Some(message) = state.trace_error.take() {
                    span.set_error_preview(message);
                } else if let Some(error) = &stream_err {
                    span.error_detail(error, state.trace_secret.as_deref());
                }
            } else if tx.sender.is_closed() {
                attempt.finish_trace(Some("client_disconnected"));
            }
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
            .or_else(|| {
                (tx.drain_for_usage && tx.sender.is_closed()).then(|| "Client disconnected".into())
            })
            .or_else(|| {
                state
                    .provider_reported_error
                    .then(|| "Provider stream error".into())
            });
        let failed = stream_err.is_some();
        if !failed && !state.grounded && state.openai_sent_done {
            if let (Some(cache), Some(tee)) = (cache_write, tee.as_ref()) {
                let assembler = tee.lock().ok().and_then(|mut tee| tee.completion.take());
                if let Some(completion) = assembler.and_then(|assembler| {
                    assembler.finish(&ctx.requested_model, ctx.expected_choices, usage)
                }) {
                    let saved_cost = usage
                        .cache_accounting(ctx.prompt_cache_pricing)
                        .and_then(|usage| usage.upstream_cost_estimate_usd)
                        .unwrap_or(cost_usd);
                    cache.store(&ctx.storage, &completion, usage, saved_cost);
                }
            }
        }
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
            saved_cost_usd: None,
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
            grounded: state.grounded,
            prompt_cache: usage.cache_accounting(ctx.prompt_cache_pricing.filter(|_| !failed)),
            latency_ms,
            ttft_ms: state.ttft_ms,
            error_message: stream_err,
        });
        if let Some(h) = hold {
            h.finish(usage, failed).await;
        }
    });

    Body::from_stream(ReceiverStream::new(rx))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AnthropicBlockKind {
    Text,
    ToolUse { openai_index: usize, id: String },
}

struct StreamState {
    provider_reported_error: bool,
    trace_error: Option<String>,
    trace_secret: Option<String>,
    grounded: bool,
    stream_id: String,
    requested_model: String,
    usage: UsageInfo,
    ttft_ms: Option<f64>,
    sent_anthropic_start: bool,
    anthropic_block_kind: Option<AnthropicBlockKind>,
    anthropic_active_block_index: usize,
    anthropic_next_block_index: usize,
    anthropic_stop_reason: Option<String>,
    anthropic_finished: bool,
    openai_sent_done: bool,
    openai_sent_role: bool,
    saw_tool_calls: bool,
    current_event: Option<String>,
    gemini_data: String,
    gemini_grounding: super::native_tools::GeminiGrounding,
    pending_gemini_finish: Option<Value>,
    tool_call_index: usize,
}

impl StreamState {
    fn note_provider_error(&mut self, event: &Value) {
        self.provider_reported_error = true;
        if self.trace_error.is_none() {
            self.trace_error =
                crate::capture::redact::upstream_error_detail(event).and_then(|message| {
                    crate::capture::redact::redact_error_detail(
                        message,
                        self.trace_secret.as_deref(),
                    )
                });
        }
    }

    fn new(requested_model: String) -> Self {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        Self {
            provider_reported_error: false,
            trace_error: None,
            trace_secret: None,
            grounded: false,
            stream_id: format!(
                "og-{}-{}",
                now_ms,
                &uuid::Uuid::new_v4().simple().to_string()[..8]
            ),
            requested_model,
            usage: UsageInfo::default(),
            ttft_ms: None,
            sent_anthropic_start: false,
            anthropic_block_kind: None,
            anthropic_active_block_index: 0,
            anthropic_next_block_index: 0,
            anthropic_stop_reason: None,
            anthropic_finished: false,
            openai_sent_done: false,
            openai_sent_role: false,
            saw_tool_calls: false,
            current_event: None,
            gemini_data: String::new(),
            gemini_grounding: Default::default(),
            pending_gemini_finish: None,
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
    completion: Option<CompletionAssembler>,
}

impl StreamCaptureTee {
    fn push_sse_payload(&mut self, payload: &str) {
        // Retain 1 sentinel byte beyond `max_bytes` so `redact_and_bound_body` sets `truncated = true`.
        let capture_cap = self.max_bytes.saturating_add(1);
        if self.include_chunks && self.raw_chunks.len() < capture_cap {
            let rem = capture_cap - self.raw_chunks.len();
            let b = payload.as_bytes();
            let take = rem.min(b.len());
            self.raw_chunks.extend_from_slice(&b[..take]);
        }
        if self.completion.is_none() && self.assembled_text.len() >= capture_cap {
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
                if let Some(completion) = &mut self.completion {
                    completion.push(&v, trimmed.len());
                }
                if self.assembled_text.len() >= capture_cap {
                    continue;
                }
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
            } else {
                self.completion = None;
            }
        }
    }

    fn append_text(&mut self, delta: &str) {
        let capture_cap = self.max_bytes.saturating_add(1);
        if delta.is_empty() || self.assembled_text.len() >= capture_cap {
            return;
        }
        let rem = capture_cap - self.assembled_text.len();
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

async fn send_sse(tx: &StreamOutput, payload: String) -> Result<(), String> {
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
            (ctx.ingress_format.wire(), provider_fmt),
            (IngressFormat::Anthropic, ProviderFormat::Anthropic)
                | (IngressFormat::OpenAi, ProviderFormat::Openai)
        ) {
            // Passthrough blank separator for same-format streams
            return send_sse(tx, "\n".to_string()).await;
        }
        if provider_fmt == ProviderFormat::Gemini && !state.gemini_data.trim().is_empty() {
            let buffered = std::mem::take(&mut state.gemini_data);
            if let Ok(v) = serde_json::from_str::<Value>(buffered.trim()) {
                return handle_gemini_translated_event(&v, ctx, state, tx).await;
            }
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
        if event.get("error").is_some_and(|error| !error.is_null())
            || event.get("type").and_then(Value::as_str) == Some("error")
        {
            state.note_provider_error(event);
        }
    }

    match (ctx.ingress_format.wire(), provider_fmt) {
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
        // 6. Anthropic ingress <- Gemini upstream (via OpenAI chunk IR)
        (IngressFormat::OpenAi | IngressFormat::Anthropic, ProviderFormat::Gemini) => {
            if state.gemini_data.is_empty() {
                if let Ok(v) = parsed {
                    return handle_gemini_translated_event(&v, ctx, state, tx).await;
                }
            }
            state.gemini_data.push_str(data);
            state.gemini_data.push('\n');
            if let Ok(v) = serde_json::from_str::<Value>(state.gemini_data.trim()) {
                state.gemini_data.clear();
                return handle_gemini_translated_event(&v, ctx, state, tx).await;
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

        (IngressFormat::Gemini | IngressFormat::GeminiDecision | IngressFormat::Responses, _)
        | (
            _,
            ProviderFormat::Jev
            | ProviderFormat::GeminiDecision
            | ProviderFormat::CloudflareClef
            | ProviderFormat::GeminiInteractions,
        ) => Ok(()),
    }
}

async fn handle_gemini_translated_event(
    v: &Value,
    ctx: &StreamLogContext,
    state: &mut StreamState,
    tx: &StreamOutput,
) -> Result<(), String> {
    if v.get("error").is_some_and(|e| !e.is_null()) {
        state.note_provider_error(v);
    }
    state.grounded |= super::native_tools::response_grounded(v);
    let chunks = gemini_event_to_openai_chunks(
        v,
        ctx.started_at,
        state,
        ctx.persist_provider_state.then_some(ctx.storage.as_ref()),
        ctx.ingress_format == IngressFormat::Responses,
    );
    match ctx.ingress_format.wire() {
        IngressFormat::OpenAi => {
            for chunk_json in chunks {
                if chunk_json["choices"][0]["finish_reason"].is_string() {
                    state.pending_gemini_finish = Some(chunk_json);
                } else {
                    send_sse(tx, format!("data: {}\n\n", chunk_json)).await?;
                }
            }
        }
        IngressFormat::Anthropic => {
            for oa_chunk in chunks {
                emit_openai_chunk_as_anthropic(&oa_chunk, state, tx).await?;
            }
        }
        _ => {}
    }
    Ok(())
}

async fn finalize_stream(
    provider_fmt: ProviderFormat,
    ctx: &StreamLogContext,
    state: &mut StreamState,
    tx: &StreamOutput,
) -> Result<(), String> {
    if provider_fmt == ProviderFormat::Gemini
        && matches!(
            ctx.ingress_format.wire(),
            IngressFormat::OpenAi | IngressFormat::Anthropic
        )
        && !state.gemini_data.trim().is_empty()
    {
        let buffered = std::mem::take(&mut state.gemini_data);
        if let Ok(v) = serde_json::from_str::<Value>(buffered.trim()) {
            handle_gemini_translated_event(&v, ctx, state, tx).await?;
        }
    }

    match (ctx.ingress_format.wire(), provider_fmt) {
        (IngressFormat::Gemini, ProviderFormat::Gemini) => {
            emit_gemini_event(ctx, state, tx).await?;
        }
        (IngressFormat::OpenAi, ProviderFormat::Anthropic | ProviderFormat::Gemini) => {
            if !state.openai_sent_done {
                if provider_fmt == ProviderFormat::Gemini {
                    let fields = state.gemini_grounding.fields();
                    let finish = state.pending_gemini_finish.take().or_else(|| {
                        (state.saw_tool_calls || !fields.is_empty()).then(|| json!({
                            "id": state.stream_id,
                            "object": "chat.completion.chunk",
                            "created": chrono::Utc::now().timestamp(),
                            "model": state.requested_model,
                            "choices": [{
                                "index": 0,
                                "delta": {},
                                "finish_reason": if state.saw_tool_calls { "tool_calls" } else { "stop" }
                            }]
                        }))
                    });
                    if let Some(mut finish) = finish {
                        if let Some(delta) = finish["choices"][0]["delta"].as_object_mut() {
                            delta.extend(fields);
                        }
                        send_sse(tx, format!("data: {}\n\n", finish)).await?;
                    }
                }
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
        invalid => {
            state.provider_reported_error = true;
            if let Ok(event) = invalid {
                state.note_provider_error(&event);
            }
            json!({"error": {"code": 502, "status": "UNAVAILABLE", "message": "Gemini upstream stream error"}})
        }
    };
    send_sse(tx, format!("data: {}\n\n", event)).await
}

fn sniff_openai_chunk(v: &Value, started_at: Instant, state: &mut StreamState) {
    state.grounded |= super::native_tools::response_grounded(v);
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
    state.grounded |= super::native_tools::response_grounded(v);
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

fn gemini_event_to_openai_chunks(
    v: &Value,
    started_at: Instant,
    state: &mut StreamState,
    storage: Option<&Storage>,
    separate_summary: bool,
) -> Vec<Value> {
    state.usage = gemini_usage(v, state.usage);

    let Some(cand) = v
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
    else {
        return Vec::new();
    };

    state.gemini_grounding.observe(cand);
    let mut delta = serde_json::Map::new();
    let mut tool_calls_out: Vec<Value> = Vec::new();
    let mut text = String::new();
    let mut summary = String::new();
    let mut text_sig: Option<String> = None;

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
                if !t.is_empty() {
                    text.push_str(t);
                }
                if let Some(sig) = part
                    .get("thoughtSignature")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    text_sig = Some(sig.to_string());
                }
            }
            super::native_tools::gemini_code_text(part, &mut text);
            if let Some(fc) = part.get("functionCall") {
                let name = fc.get("name").and_then(Value::as_str).unwrap_or("");
                let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                let call_id = format!("call_{}", uuid::Uuid::new_v4().simple());
                let idx = state.tool_call_index;
                state.tool_call_index += 1;
                state.saw_tool_calls = true;
                state.mark_ttft(started_at);

                let mut tc = json!({
                    "index": idx,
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
                tool_calls_out.push(tc);
            }
        }
    }

    if !text.is_empty() {
        state.mark_ttft(started_at);
        delta.insert("content".to_string(), json!(text));
    }
    if !summary.is_empty() {
        delta.insert("reasoning_summary".into(), json!(summary));
    }
    if let Some(sig) = text_sig {
        delta.insert(
            "extra_content".to_string(),
            json!({ "google": { "thought_signature": sig } }),
        );
    }
    if !tool_calls_out.is_empty() {
        delta.insert("tool_calls".to_string(), Value::Array(tool_calls_out));
    }

    if !delta.is_empty() && !state.openai_sent_role {
        state.openai_sent_role = true;
        delta.insert("role".to_string(), json!("assistant"));
    }

    let finish_reason = match cand.get("finishReason").and_then(Value::as_str) {
        None | Some("") | Some("FINISH_REASON_UNSPECIFIED") => Value::Null,
        Some("MAX_TOKENS") => json!("length"),
        Some("SAFETY") | Some("RECITATION") => json!("content_filter"),
        Some(_) if state.saw_tool_calls => json!("tool_calls"),
        Some(_) => json!("stop"),
    };

    if delta.is_empty() && finish_reason.is_null() {
        return Vec::new();
    }

    let created = chrono::Utc::now().timestamp();
    let mut out = Vec::new();

    if !delta.is_empty() && !finish_reason.is_null() {
        out.push(json!({
            "id": state.stream_id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": state.requested_model,
            "choices": [{
                "index": 0,
                "delta": Value::Object(delta),
                "finish_reason": Value::Null
            }]
        }));
        out.push(json!({
            "id": state.stream_id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": state.requested_model,
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": finish_reason
            }]
        }));
    } else {
        out.push(json!({
            "id": state.stream_id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": state.requested_model,
            "choices": [{
                "index": 0,
                "delta": Value::Object(delta),
                "finish_reason": finish_reason
            }]
        }));
    }

    out
}

async fn ensure_anthropic_message_start(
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
    Ok(())
}

async fn close_anthropic_block_if_open(
    state: &mut StreamState,
    tx: &StreamOutput,
) -> Result<(), String> {
    if state.anthropic_block_kind.take().is_some() {
        let stop = json!({
            "type": "content_block_stop",
            "index": state.anthropic_active_block_index
        });
        send_sse(tx, format!("event: content_block_stop\ndata: {}\n\n", stop)).await?;
        state.anthropic_next_block_index += 1;
    }
    Ok(())
}

async fn emit_openai_chunk_as_anthropic(
    v: &Value,
    state: &mut StreamState,
    tx: &StreamOutput,
) -> Result<(), String> {
    ensure_anthropic_message_start(state, tx).await?;

    let Some(choice) = v
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
    else {
        return Ok(());
    };

    if let Some(delta) = choice.get("delta") {
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                if !matches!(state.anthropic_block_kind, Some(AnthropicBlockKind::Text)) {
                    close_anthropic_block_if_open(state, tx).await?;
                    let block_idx = state.anthropic_next_block_index;
                    state.anthropic_active_block_index = block_idx;
                    state.anthropic_block_kind = Some(AnthropicBlockKind::Text);
                    let bs = json!({
                        "type": "content_block_start",
                        "index": block_idx,
                        "content_block": { "type": "text", "text": "" }
                    });
                    send_sse(tx, format!("event: content_block_start\ndata: {}\n\n", bs)).await?;
                }
                let bd = json!({
                    "type": "content_block_delta",
                    "index": state.anthropic_active_block_index,
                    "delta": { "type": "text_delta", "text": text }
                });
                send_sse(tx, format!("event: content_block_delta\ndata: {}\n\n", bd)).await?;
            }
        }

        if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for tc in tool_calls {
                state.saw_tool_calls = true;
                let tc_idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let tc_id = tc
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let tc_name = tc
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());

                let same_active_tool = matches!(
                    &state.anthropic_block_kind,
                    Some(AnthropicBlockKind::ToolUse { openai_index, id })
                        if *openai_index == tc_idx && tc_id.is_none_or(|incoming| incoming == id)
                );

                if !same_active_tool {
                    close_anthropic_block_if_open(state, tx).await?;
                    let block_idx = state.anthropic_next_block_index;
                    let resolved_id = tc_id
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("toolu_{}", uuid::Uuid::new_v4().simple()));
                    let resolved_name = tc_name.unwrap_or("");
                    state.anthropic_active_block_index = block_idx;
                    state.anthropic_block_kind = Some(AnthropicBlockKind::ToolUse {
                        openai_index: tc_idx,
                        id: resolved_id.clone(),
                    });
                    let bs = json!({
                        "type": "content_block_start",
                        "index": block_idx,
                        "content_block": {
                            "type": "tool_use",
                            "id": resolved_id,
                            "name": resolved_name,
                            "input": {}
                        }
                    });
                    send_sse(tx, format!("event: content_block_start\ndata: {}\n\n", bs)).await?;
                }

                if let Some(args) = tc
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                {
                    if !args.is_empty() {
                        let bd = json!({
                            "type": "content_block_delta",
                            "index": state.anthropic_active_block_index,
                            "delta": { "type": "input_json_delta", "partial_json": args }
                        });
                        send_sse(tx, format!("event: content_block_delta\ndata: {}\n\n", bd))
                            .await?;
                    }
                }
            }
        }
    }

    if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
        let mapped = match fr {
            "tool_calls" => "tool_use",
            "length" => "max_tokens",
            _ => "end_turn",
        };
        state.anthropic_stop_reason = Some(mapped.to_string());
    }

    Ok(())
}

async fn emit_anthropic_end(state: &mut StreamState, tx: &StreamOutput) -> Result<(), String> {
    if state.anthropic_finished {
        return Ok(());
    }
    state.anthropic_finished = true;

    ensure_anthropic_message_start(state, tx).await?;
    close_anthropic_block_if_open(state, tx).await?;

    let stop_reason = state
        .anthropic_stop_reason
        .as_deref()
        .unwrap_or(if state.saw_tool_calls {
            "tool_use"
        } else {
            "end_turn"
        });

    let md = json!({
        "type": "message_delta",
        "delta": { "stop_reason": stop_reason, "stop_sequence": Value::Null },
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_gemini_streaming_tool_calls_openai_and_anthropic() {
        let storage = Storage::open_in_memory().unwrap();
        let mut state = StreamState::new("gemini-3-flash".to_string());
        let started = Instant::now();

        // Chunk 1: text + first functionCall with thoughtSignature
        let ev1 = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "text": "Let me check. " },
                        {
                            "functionCall": { "name": "read_file", "args": {"path": "a.rs"} },
                            "thoughtSignature": "sig_stream_1"
                        }
                    ]
                }
            }],
            "usageMetadata": {"promptTokenCount": 20, "candidatesTokenCount": 5}
        });
        let chunks1 =
            gemini_event_to_openai_chunks(&ev1, started, &mut state, Some(&storage), false);
        assert_eq!(chunks1.len(), 1);
        assert_eq!(chunks1[0]["choices"][0]["delta"]["role"], "assistant");
        assert_eq!(
            chunks1[0]["choices"][0]["delta"]["content"],
            "Let me check. "
        );
        let tc0 = &chunks1[0]["choices"][0]["delta"]["tool_calls"][0];
        let call_id_0 = tc0["id"].as_str().unwrap().to_string();
        assert!(call_id_0.starts_with("call_"));
        assert_eq!(tc0["index"], 0);
        assert_eq!(tc0["function"]["name"], "read_file");
        assert_eq!(
            tc0["extra_content"]["google"]["thought_signature"],
            "sig_stream_1"
        );
        assert_eq!(
            storage
                .get_thought_signature(&call_id_0)
                .unwrap()
                .as_deref(),
            Some("sig_stream_1")
        );

        // Chunk 2: parallel functionCall + finishReason STOP in the same chunk -> splits delta and finish_reason
        let ev2 = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "functionCall": { "name": "list_dir", "args": {"path": "src"} } }
                    ]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": {"promptTokenCount": 20, "candidatesTokenCount": 12}
        });
        let chunks2 =
            gemini_event_to_openai_chunks(&ev2, started, &mut state, Some(&storage), false);
        assert_eq!(chunks2.len(), 2);
        let tc1 = &chunks2[0]["choices"][0]["delta"]["tool_calls"][0];
        let call_id_1 = tc1["id"].as_str().unwrap();
        assert_ne!(call_id_0, call_id_1);
        assert_eq!(tc1["index"], 1);
        assert!(chunks2[0]["choices"][0]["finish_reason"].is_null());
        assert_eq!(chunks2[1]["choices"][0]["finish_reason"], "tool_calls");

        // Now convert those OpenAI chunks into Anthropic SSE events
        let (tx_raw, mut rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(32);
        let out = StreamOutput {
            sender: tx_raw,
            drain_for_usage: false,
            tee: None,
        };
        let mut ant_state = StreamState::new("claude-sonnet".to_string());
        ant_state.usage = state.usage;
        for c in chunks1.iter().chain(chunks2.iter()) {
            emit_openai_chunk_as_anthropic(c, &mut ant_state, &out)
                .await
                .unwrap();
        }
        emit_anthropic_end(&mut ant_state, &out).await.unwrap();
        drop(out);

        let mut sse = String::new();
        while let Some(item) = rx.recv().await {
            sse.push_str(&String::from_utf8_lossy(&item.unwrap()));
        }
        assert!(sse.contains("event: message_start"));
        assert!(sse.contains(r#""type":"text""#));
        assert!(sse.contains(r#""type":"tool_use""#));
        assert!(sse.contains(r#""name":"read_file""#));
        assert!(sse.contains(r#""name":"list_dir""#));
        assert!(sse.contains(r#""type":"input_json_delta""#));
        assert!(sse.contains(r#""stop_reason":"tool_use""#));
        assert!(sse.contains("event: message_stop"));
    }
}
