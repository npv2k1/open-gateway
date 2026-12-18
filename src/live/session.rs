//! Bidirectional WebSocket passthrough session state machine for `live` gateways.

use super::upstream::{build_gemini_live_ws_url, connect_and_setup, rewrite_setup_message};
use super::LiveSessionTracker;
use crate::capture::redact::redact_headers;
use crate::config::{GatewayGroupConfig, GatewayTargetConfig};
use crate::gateways::GatewayRuntime;
use crate::llm::selector::ResolvedTarget;
use crate::llm::types::{AuthenticatedClient, UsageInfo};
use crate::llm::UpstreamQuotaCharge;
use crate::storage::NewUsageLog;
use axum::extract::ws::{CloseFrame as AxumCloseFrame, Message as AxumWsMsg, WebSocket};
use axum::http::HeaderMap;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode as TungsteniteCloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame as TungsteniteCloseFrame;
use tokio_tungstenite::tungstenite::Message as UpstreamWsMsg;
use tracing::warn;

const LIVE_MAX_CAPTURED_FRAMES: usize = 64;

pub struct LiveSessionContext {
    pub gateway_id: String,
    pub runtime: Arc<GatewayRuntime>,
    pub group_config: GatewayGroupConfig,
    pub tracker: Arc<LiveSessionTracker>,
    pub client: AuthenticatedClient,
    pub transparent_resume: bool,
    pub ingress_headers: HeaderMap,
    pub ingress_path: String,
}

#[derive(Debug, Default)]
pub struct SessionTapStats {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub audio_input_tokens: u64,
    pub video_input_tokens: u64,
    pub text_input_tokens: u64,
    pub audio_output_tokens: u64,
    pub text_output_tokens: u64,
    pub latest_resume_handle: Option<String>,
    pub go_away_seen: bool,
    pub tool_calls: u64,
}

fn extract_modality_counts(details: Option<&Value>) -> (u64, u64, u64) {
    let Some(arr) = details.and_then(Value::as_array) else {
        return (0, 0, 0);
    };
    let mut audio = 0u64;
    let mut video = 0u64;
    let mut text = 0u64;
    for entry in arr {
        let count = entry.get("tokenCount").and_then(Value::as_u64).unwrap_or(0);
        match entry.get("modality").and_then(Value::as_str).unwrap_or("") {
            "AUDIO" => audio = audio.saturating_add(count),
            "VIDEO" | "IMAGE" => video = video.saturating_add(count),
            "TEXT" => text = text.saturating_add(count),
            _ => {}
        }
    }
    (audio, video, text)
}

/// Read-only inspection of upstream text frames for metadata/usage/handle tracking.
/// Never logs or retains audio, video, or transcript text.
pub fn tap_server_text(text: &str, stats: &mut SessionTapStats) {
    if !text.contains("usageMetadata")
        && !text.contains("sessionResumptionUpdate")
        && !text.contains("goAway")
        && !text.contains("toolCall")
    {
        return;
    }
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return;
    };
    if let Some(usage) = val.get("usageMetadata") {
        if let Some(in_tok) = usage.get("promptTokenCount").and_then(Value::as_u64) {
            stats.input_tokens = in_tok;
        }
        if let Some(out_tok) = usage.get("responseTokenCount").and_then(Value::as_u64) {
            stats.output_tokens = out_tok;
        }
        if let Some(total) = usage.get("totalTokenCount").and_then(Value::as_u64) {
            stats.total_tokens = total;
        }
        if usage.get("promptTokensDetails").is_some() {
            let (aud, vid, txt) = extract_modality_counts(usage.get("promptTokensDetails"));
            stats.audio_input_tokens = aud;
            stats.video_input_tokens = vid;
            stats.text_input_tokens = txt;
        }
        if usage.get("responseTokensDetails").is_some() {
            let (aud, _vid, txt) = extract_modality_counts(usage.get("responseTokensDetails"));
            stats.audio_output_tokens = aud;
            stats.text_output_tokens = txt;
        }
    }
    if let Some(resumption) = val.get("sessionResumptionUpdate") {
        if resumption.get("resumable").and_then(Value::as_bool) == Some(true) {
            if let Some(handle) = resumption.get("newHandle").and_then(Value::as_str) {
                stats.latest_resume_handle = Some(handle.to_string());
            }
        }
    }
    if val.get("goAway").is_some() {
        stats.go_away_seen = true;
    }
    if let Some(tc) = val.get("toolCall") {
        let count = tc
            .get("functionCalls")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(1) as u64;
        stats.tool_calls = stats.tool_calls.saturating_add(count);
    }
}

/// Estimate USD cost for a live session from tapped usage tokens and target/modality pricing.
pub fn estimate_live_session_cost_usd(
    stats: &SessionTapStats,
    target: &ResolvedTarget,
    target_cfg: Option<&GatewayTargetConfig>,
) -> f64 {
    let base_in = target.input_cost_per_million;
    let base_out = target.output_cost_per_million;
    let audio_in_price = target_cfg
        .and_then(|c| c.audio_input_cost_per_million)
        .unwrap_or(base_in);
    let video_in_price = target_cfg
        .and_then(|c| c.video_input_cost_per_million)
        .unwrap_or(base_in);
    let audio_out_price = target_cfg
        .and_then(|c| c.audio_output_cost_per_million)
        .unwrap_or(base_out);

    let has_in_modality =
        stats.audio_input_tokens > 0 || stats.video_input_tokens > 0 || stats.text_input_tokens > 0;
    let in_cost = if has_in_modality {
        let rem = stats.input_tokens.saturating_sub(
            stats
                .audio_input_tokens
                .saturating_add(stats.video_input_tokens)
                .saturating_add(stats.text_input_tokens),
        );
        stats.audio_input_tokens as f64 * audio_in_price
            + stats.video_input_tokens as f64 * video_in_price
            + stats.text_input_tokens.saturating_add(rem) as f64 * base_in
    } else {
        let eff_in = if base_in > 0.0 {
            base_in
        } else {
            audio_in_price
        };
        stats.input_tokens as f64 * eff_in
    };

    let has_out_modality = stats.audio_output_tokens > 0 || stats.text_output_tokens > 0;
    let out_cost = if has_out_modality {
        let rem = stats.output_tokens.saturating_sub(
            stats
                .audio_output_tokens
                .saturating_add(stats.text_output_tokens),
        );
        stats.audio_output_tokens as f64 * audio_out_price
            + stats.text_output_tokens.saturating_add(rem) as f64 * base_out
    } else {
        let eff_out = if base_out > 0.0 {
            base_out
        } else {
            audio_out_price
        };
        stats.output_tokens as f64 * eff_out
    };

    (in_cost + out_cost) / 1_000_000.0
}

fn close_msg_axum(code: u16, reason: &str) -> AxumWsMsg {
    let trimmed = if reason.len() > 120 {
        &reason[..reason
            .char_indices()
            .take_while(|(idx, _)| *idx <= 120)
            .last()
            .map(|(idx, _)| idx)
            .unwrap_or(0)]
    } else {
        reason
    };
    AxumWsMsg::Close(Some(AxumCloseFrame {
        code,
        reason: Cow::Owned(trimmed.to_string()),
    }))
}

fn axum_close_to_tungstenite(
    frame: Option<AxumCloseFrame<'_>>,
) -> Option<TungsteniteCloseFrame<'static>> {
    frame.map(|f| TungsteniteCloseFrame {
        code: TungsteniteCloseCode::from(f.code),
        reason: Cow::Owned(f.reason.into_owned()),
    })
}

fn tungstenite_close_to_axum(
    frame: Option<TungsteniteCloseFrame<'_>>,
) -> Option<AxumCloseFrame<'static>> {
    frame.map(|f| AxumCloseFrame {
        code: u16::from(f.code),
        reason: Cow::Owned(f.reason.into_owned()),
    })
}

fn upstream_to_axum_msg(msg: UpstreamWsMsg) -> Option<AxumWsMsg> {
    match msg {
        UpstreamWsMsg::Text(t) => Some(AxumWsMsg::Text(t)),
        UpstreamWsMsg::Binary(b) => Some(AxumWsMsg::Binary(b)),
        UpstreamWsMsg::Ping(p) => Some(AxumWsMsg::Ping(p)),
        UpstreamWsMsg::Pong(p) => Some(AxumWsMsg::Pong(p)),
        UpstreamWsMsg::Close(f) => Some(AxumWsMsg::Close(tungstenite_close_to_axum(f))),
        UpstreamWsMsg::Frame(_) => None,
    }
}

pub async fn run_live_session(mut client_ws: WebSocket, ctx: LiveSessionContext) {
    let live_cfg = ctx.tracker.config().clone();
    let setup_timeout = Duration::from_secs(live_cfg.setup_timeout_seconds.max(1));
    let idle_timeout = Duration::from_secs(live_cfg.idle_timeout_seconds.max(1));
    let max_frame_bytes = live_cfg.max_frame_bytes.max(1024);
    let queue_capacity = live_cfg.queue_capacity.max(8);

    // 1. Wait for client's first `setup` message within setup_timeout
    let first_msg = match tokio::time::timeout(setup_timeout, client_ws.recv()).await {
        Ok(Some(Ok(msg))) => msg,
        Ok(Some(Err(_))) | Ok(None) => return,
        Err(_) => {
            let _ = client_ws
                .send(close_msg_axum(1008, "Timed out waiting for setup message"))
                .await;
            return;
        }
    };

    let setup_raw_text = match first_msg {
        AxumWsMsg::Text(t) => {
            if t.len() > max_frame_bytes {
                let _ = client_ws
                    .send(close_msg_axum(1009, "Setup frame exceeds max_frame_bytes"))
                    .await;
                return;
            }
            t
        }
        AxumWsMsg::Binary(b) => {
            if b.len() > max_frame_bytes {
                let _ = client_ws
                    .send(close_msg_axum(1009, "Setup frame exceeds max_frame_bytes"))
                    .await;
                return;
            }
            match String::from_utf8(b) {
                Ok(s) => s,
                Err(_) => {
                    let _ = client_ws
                        .send(close_msg_axum(1008, "First message must be JSON setup"))
                        .await;
                    return;
                }
            }
        }
        AxumWsMsg::Close(f) => {
            let _ = client_ws.send(AxumWsMsg::Close(f)).await;
            let _ = client_ws.close().await;
            return;
        }
        _ => {
            let _ = client_ws
                .send(close_msg_axum(1008, "First message must be JSON setup"))
                .await;
            return;
        }
    };

    let setup_json: Value = match serde_json::from_str::<Value>(&setup_raw_text) {
        Ok(v) if v.get("setup").is_some_and(Value::is_object) => v,
        _ => {
            let _ = client_ws
                .send(close_msg_axum(
                    1008,
                    "First message must contain 'setup' object",
                ))
                .await;
            return;
        }
    };

    let raw_model = setup_json["setup"]
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let requested_combo = raw_model
        .strip_prefix("models/")
        .unwrap_or(raw_model)
        .trim();
    if requested_combo.is_empty() {
        let _ = client_ws
            .send(close_msg_axum(1008, "Missing required 'setup.model'"))
            .await;
        return;
    }

    // 2. Resolve combo/alias and check virtual key model ACL
    let route = match ctx
        .runtime
        .llm
        .resolve_targets_or_empty_gateway_msg(requested_combo)
    {
        Ok(r) => r,
        Err(msg) => {
            let _ = client_ws.send(close_msg_axum(1008, &msg)).await;
            return;
        }
    };
    if let Err((_, _, msg)) =
        ctx.runtime
            .llm
            .check_model_acl(&ctx.client, requested_combo, &route.virtual_model_id)
    {
        let _ = client_ws.send(close_msg_axum(1008, &msg)).await;
        return;
    }

    let group_combo = ctx
        .group_config
        .combos
        .iter()
        .find(|c| c.id == route.virtual_model_id);

    let session_request_id = format!("live_{}", uuid::Uuid::new_v4().simple());
    let mut collector = ctx
        .runtime
        .llm
        .capture()
        .begin_request(
            &session_request_id,
            &ctx.gateway_id,
            &route.virtual_model_id,
            ctx.client.virtual_key().map(|k| k.id.as_str()),
            ctx.client.virtual_key().map(|k| k.capture.as_str()),
            &ctx.ingress_headers,
        )
        .with_traffic_type("live");
    if collector.is_active() {
        collector.record_ingress_request(
            "WS",
            &ctx.ingress_path,
            &ctx.ingress_headers,
            setup_raw_text.as_bytes(),
            "application/json",
        );
    }

    // 3. Target & key failover ONLY at connect/setup time (before setupComplete)
    let session_start = Instant::now();
    let setup_start = Instant::now();
    let max_attempts = (1 + route.max_retries as usize).min(route.targets.len());
    let mut attempted_targets = 0usize;
    let mut attempt_ordinal = 0u32;
    let mut last_close_code = 1011u16;
    let mut last_close_reason = String::from("All live targets failed during setup");
    let mut connected: Option<(
        super::upstream::UpstreamWsStream,
        UpstreamWsMsg,
        ResolvedTarget,
        Option<GatewayTargetConfig>,
        crate::llm::key_balancer::ResolvedProviderKey,
        Option<UpstreamQuotaCharge>,
        u32,
        Option<super::LiveTargetGuard>,
    )> = None;

    'target_loop: for target in &route.targets {
        if attempted_targets >= max_attempts {
            break;
        }
        let Some(provider_cfg) = ctx.runtime.llm.config().providers.get(&target.provider) else {
            continue;
        };
        let target_cfg: Option<&GatewayTargetConfig> = group_combo.and_then(|c| {
            c.targets
                .iter()
                .find(|t| t.enabled && t.provider == target.provider && t.model == target.model)
        });
        let max_conc = target_cfg.and_then(|t| t.max_concurrent_sessions);
        let Some(target_guard) = ctx.tracker.try_acquire_target(
            &ctx.gateway_id,
            &target.provider,
            &target.model,
            max_conc,
        ) else {
            last_close_code = 1013;
            last_close_reason = format!(
                "Target '{}/{}' max_concurrent_sessions reached",
                target.provider, target.model
            );
            continue;
        };

        let effective_transparent_resume = ctx.transparent_resume
            && target_cfg
                .map(GatewayTargetConfig::effective_transparent_resume)
                .unwrap_or(true);
        let Some(rewritten_setup) = rewrite_setup_message(
            &setup_json,
            &target.model,
            target_cfg,
            effective_transparent_resume,
        ) else {
            last_close_code = 1008;
            last_close_reason = "Invalid setup payload".to_string();
            continue;
        };
        let setup_payload_str = rewritten_setup.to_string();

        let candidate_keys = match ctx
            .runtime
            .llm
            .resolve_candidate_keys(&target.provider, provider_cfg)
            .await
        {
            Ok(k) => k,
            Err(msg) => {
                last_close_code = 1011;
                last_close_reason = msg;
                continue;
            }
        };

        let mut target_attempted = false;
        let mut target_failed = false;

        for key in candidate_keys {
            let quota_charge = match ctx.runtime.llm.admit_upstream(&key, target) {
                Ok(q) => q,
                Err(msg) => {
                    last_close_code = 1013;
                    last_close_reason = msg.to_string();
                    continue;
                }
            };
            if !target_attempted {
                target_attempted = true;
                attempted_targets += 1;
            }
            attempt_ordinal += 1;

            let mut extra_headers: HashMap<String, String> = provider_cfg.headers.clone();
            for (hk, hv) in &key.oauth_extra_headers {
                extra_headers.insert(hk.clone(), hv.clone());
            }
            let ws_url = if key.oauth_connection_id.is_some() {
                if let Some(ref token) = key.secret {
                    let hname = key
                        .header_name
                        .as_deref()
                        .unwrap_or("Authorization")
                        .to_string();
                    let prefix = key.oauth_header_prefix.as_deref().unwrap_or("Bearer ");
                    extra_headers.insert(hname, format!("{}{}", prefix, token));
                }
                build_gemini_live_ws_url(&provider_cfg.base_url, "")
            } else {
                build_gemini_live_ws_url(
                    &provider_cfg.base_url,
                    key.secret.as_deref().unwrap_or(""),
                )
            };

            if collector.is_active() {
                let hdr_json = serde_json::to_string(&redact_headers(
                    extra_headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
                    collector.redact_headers_config(),
                ))
                .unwrap_or_else(|_| "{}".to_string());
                collector.record_attempt_request(
                    attempt_ordinal,
                    &target.provider,
                    &target.model,
                    &ws_url,
                    hdr_json,
                    setup_payload_str.as_bytes(),
                    "application/json",
                );
            }

            match connect_and_setup(&ws_url, &extra_headers, &setup_payload_str, setup_timeout)
                .await
            {
                Ok((up_ws, setup_complete_msg)) => {
                    if collector.is_active() {
                        let setup_bytes = match &setup_complete_msg {
                            UpstreamWsMsg::Text(t) => t.as_bytes().to_vec(),
                            UpstreamWsMsg::Binary(b) => b.clone(),
                            _ => Vec::new(),
                        };
                        collector.record_attempt_response(
                            attempt_ordinal,
                            &target.provider,
                            &target.model,
                            Some(101),
                            "{}".to_string(),
                            &setup_bytes,
                            "application/json",
                        );
                    }
                    ctx.runtime
                        .llm
                        .selector()
                        .record_success(&target.provider, &target.model);
                    ctx.runtime
                        .llm
                        .key_balancer()
                        .record_key_success(&target.provider, &key);
                    connected = Some((
                        up_ws,
                        setup_complete_msg,
                        target.clone(),
                        target_cfg.cloned(),
                        key,
                        quota_charge,
                        attempted_targets.saturating_sub(1) as u32,
                        Some(target_guard),
                    ));
                    break 'target_loop;
                }
                Err(err) => {
                    if collector.is_active() {
                        let err_body = json!({
                            "close_code": err.close_code,
                            "reason": &err.reason,
                            "status_code": err.status_code,
                        })
                        .to_string();
                        collector.record_attempt_response(
                            attempt_ordinal,
                            &target.provider,
                            &target.model,
                            err.status_code.or(Some(502)),
                            "{}".to_string(),
                            err_body.as_bytes(),
                            "application/json",
                        );
                    }
                    warn!(
                        gateway = %ctx.gateway_id,
                        provider = %target.provider,
                        model = %target.model,
                        key_label = %key.label,
                        close_code = err.close_code,
                        "Live setup failed on upstream target"
                    );
                    last_close_code = err.close_code;
                    last_close_reason = err.reason.clone();
                    ctx.runtime.llm.key_balancer().record_key_failure(
                        &target.provider,
                        &key,
                        err.status_code,
                        err.reason,
                        route.cooldown_seconds,
                    );
                    target_failed = true;
                }
            }
        }

        if target_failed {
            ctx.runtime.llm.selector().record_failure(
                &target.provider,
                &target.model,
                Some(502),
                last_close_reason.clone(),
                route.cooldown_seconds,
            );
        }
    }

    let Some((
        upstream_ws,
        setup_complete_msg,
        chosen_target,
        chosen_target_cfg,
        chosen_key,
        quota_charge,
        fallback_count,
        _target_guard,
    )) = connected
    else {
        if collector.is_active() {
            let err_summary = json!({
                "ws_close_code": last_close_code,
                "reason": &last_close_reason,
            })
            .to_string();
            collector.record_ingress_response(
                502,
                &HeaderMap::new(),
                err_summary.as_bytes(),
                "application/json",
            );
            collector.finish(
                ctx.runtime.llm.capture(),
                502,
                session_start.elapsed().as_secs_f64() * 1000.0,
                attempted_targets.saturating_sub(1) as u32,
            );
        }
        let _ = client_ws
            .send(close_msg_axum(last_close_code, &last_close_reason))
            .await;
        return;
    };
    let setup_latency_ms = setup_start.elapsed().as_secs_f64() * 1000.0;

    // 4. Forward `setupComplete` verbatim to client
    if let Some(ax_msg) = upstream_to_axum_msg(setup_complete_msg) {
        if client_ws.send(ax_msg).await.is_err() {
            let usage = UsageInfo::default();
            if collector.is_active() {
                let disc_summary = json!({
                    "ws_close_code": 499,
                    "error": "Client disconnected before setupComplete delivery",
                })
                .to_string();
                collector.record_ingress_response(
                    499,
                    &HeaderMap::new(),
                    disc_summary.as_bytes(),
                    "application/json",
                );
                collector.finish(
                    ctx.runtime.llm.capture(),
                    499,
                    session_start.elapsed().as_secs_f64() * 1000.0,
                    fallback_count,
                );
            }
            ctx.runtime.llm.record_live_session_usage(
                &ctx.client,
                quota_charge,
                NewUsageLog {
                    request_id: session_request_id.clone(),
                    gateway: ctx.gateway_id.clone(),
                    virtual_key_id: ctx.client.virtual_key().map(|k| k.id.clone()),
                    virtual_key_name: ctx.client.virtual_key().map(|k| k.name.clone()),
                    ingress_format: "live".to_string(),
                    requested_model: requested_combo.to_string(),
                    resolved_provider: chosen_target.provider.clone(),
                    resolved_model: chosen_target.model.clone(),
                    upstream_key_label: Some(chosen_key.label.clone()),
                    fallback_count,
                    stream: true,
                    status_code: 499,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    total_tokens: 0,
                    cost_usd: 0.0,
                    grounded: false,
                    prompt_cache: None,
                    latency_ms: session_start.elapsed().as_secs_f64() * 1000.0,
                    ttft_ms: Some(setup_latency_ms),
                    error_message: Some("Client disconnected before setupComplete delivery".into()),
                },
                usage,
                None,
            );
            return;
        }
    }

    // 5. Bidirectional passthrough pump with bounded backpressure channel
    let (mut cl_tx, mut cl_rx) = client_ws.split();
    let (mut up_tx, mut up_rx) = upstream_ws.split();
    let (to_client_tx, mut to_client_rx) = mpsc::channel::<AxumWsMsg>(queue_capacity);
    let (force_close_tx_raw, mut force_close_rx) = tokio::sync::oneshot::channel::<AxumWsMsg>();
    let mut force_close_tx = Some(force_close_tx_raw);

    let writer_task = tokio::spawn(async move {
        let mut watch_force_close = true;
        loop {
            tokio::select! {
                biased;
                res = &mut force_close_rx, if watch_force_close => {
                    match res {
                        Ok(close_frame) => {
                            let _ = cl_tx.send(close_frame).await;
                            let _ = cl_tx.flush().await;
                            break;
                        }
                        Err(_) => {
                            watch_force_close = false;
                        }
                    }
                }
                maybe_msg = to_client_rx.recv() => {
                    let Some(msg) = maybe_msg else {
                        break;
                    };
                    let is_close = matches!(msg, AxumWsMsg::Close(_));
                    let send_err = cl_tx.send(msg).await.is_err();
                    if is_close {
                        let _ = cl_tx.flush().await;
                        break;
                    }
                    if send_err {
                        break;
                    }
                }
            }
        }
    });

    let mut tap_stats = SessionTapStats::default();
    let mut close_status: u16 = 200;
    let mut close_error: Option<String> = None;
    let mut frame_parts_recorded: usize = 0;
    let mut frame_bytes_buffered: usize = 0;
    let max_frame_capture_budget = collector.max_body_bytes().saturating_mul(4);
    let mut client_text_frames: u64 = 0;
    let mut server_text_frames: u64 = 0;
    let mut client_binary_frames: u64 = 0;
    let mut client_binary_bytes: u64 = 0;
    let mut server_binary_frames: u64 = 0;
    let mut server_binary_bytes: u64 = 0;
    let idle_sleep = tokio::time::sleep(idle_timeout);
    tokio::pin!(idle_sleep);

    loop {
        tokio::select! {
            _ = &mut idle_sleep => {
                close_status = 408;
                close_error = Some("Idle timeout".to_string());
                let _ = up_tx.send(UpstreamWsMsg::Close(Some(TungsteniteCloseFrame {
                    code: TungsteniteCloseCode::Normal,
                    reason: Cow::Borrowed("Idle timeout"),
                }))).await;
                let _ = to_client_tx.try_send(close_msg_axum(1000, "Idle timeout"));
                break;
            }
            cl_next = cl_rx.next() => {
                match cl_next {
                    Some(Ok(msg)) => {
                        idle_sleep.as_mut().reset(tokio::time::Instant::now() + idle_timeout);
                        let frame_len = match &msg {
                            AxumWsMsg::Text(t) => t.len(),
                            AxumWsMsg::Binary(b) => b.len(),
                            _ => 0,
                        };
                        if frame_len > max_frame_bytes {
                            close_status = 413;
                            close_error = Some("Frame exceeds max_frame_bytes".to_string());
                            let _ = up_tx.send(UpstreamWsMsg::Close(Some(TungsteniteCloseFrame {
                                code: TungsteniteCloseCode::Size,
                                reason: Cow::Borrowed("Frame exceeds max_frame_bytes"),
                            }))).await;
                            let _ = to_client_tx.try_send(close_msg_axum(1009, "Frame exceeds max_frame_bytes"));
                            break;
                        }
                        match msg {
                            AxumWsMsg::Text(t) => {
                                client_text_frames += 1;
                                if collector.is_active()
                                    && frame_parts_recorded < LIVE_MAX_CAPTURED_FRAMES
                                    && frame_bytes_buffered < max_frame_capture_budget
                                {
                                    frame_parts_recorded += 1;
                                    frame_bytes_buffered = frame_bytes_buffered.saturating_add(t.len());
                                    collector.record_custom_part(
                                        "ws_client_frame",
                                        attempt_ordinal,
                                        Some(&chosen_target.provider),
                                        Some(&chosen_target.model),
                                        None,
                                        "{}".to_string(),
                                        t.as_bytes(),
                                        if t.trim_start().starts_with('{') {
                                            "application/json"
                                        } else {
                                            "text/plain"
                                        },
                                    );
                                }
                                if up_tx.send(UpstreamWsMsg::Text(t)).await.is_err() {
                                    close_status = 502;
                                    close_error = Some("Failed forwarding text frame to upstream".to_string());
                                    break;
                                }
                            }
                            AxumWsMsg::Binary(b) => {
                                if b.first() == Some(&b'{') {
                                    client_text_frames += 1;
                                    if collector.is_active()
                                        && frame_parts_recorded < LIVE_MAX_CAPTURED_FRAMES
                                        && frame_bytes_buffered < max_frame_capture_budget
                                    {
                                        frame_parts_recorded += 1;
                                        frame_bytes_buffered =
                                            frame_bytes_buffered.saturating_add(b.len());
                                        collector.record_custom_part(
                                            "ws_client_frame",
                                            attempt_ordinal,
                                            Some(&chosen_target.provider),
                                            Some(&chosen_target.model),
                                            None,
                                            "{}".to_string(),
                                            &b,
                                            "application/json",
                                        );
                                    }
                                } else {
                                    client_binary_frames += 1;
                                    client_binary_bytes =
                                        client_binary_bytes.saturating_add(b.len() as u64);
                                    if collector.is_active()
                                        && collector.include_binary()
                                        && frame_parts_recorded < LIVE_MAX_CAPTURED_FRAMES
                                        && frame_bytes_buffered < max_frame_capture_budget
                                    {
                                        frame_parts_recorded += 1;
                                        frame_bytes_buffered =
                                            frame_bytes_buffered.saturating_add(b.len());
                                        collector.record_custom_part(
                                            "ws_client_frame",
                                            attempt_ordinal,
                                            Some(&chosen_target.provider),
                                            Some(&chosen_target.model),
                                            None,
                                            "{}".to_string(),
                                            &b,
                                            "application/octet-stream",
                                        );
                                    }
                                }
                                if up_tx.send(UpstreamWsMsg::Binary(b)).await.is_err() {
                                    close_status = 502;
                                    close_error = Some("Failed forwarding binary frame to upstream".to_string());
                                    break;
                                }
                            }
                            AxumWsMsg::Ping(p) => {
                                if up_tx.send(UpstreamWsMsg::Ping(p)).await.is_err() {
                                    close_status = 502;
                                    close_error = Some("Failed forwarding ping to upstream".to_string());
                                    break;
                                }
                            }
                            AxumWsMsg::Pong(p) => {
                                if up_tx.send(UpstreamWsMsg::Pong(p)).await.is_err() {
                                    close_status = 502;
                                    close_error = Some("Failed forwarding pong to upstream".to_string());
                                    break;
                                }
                            }
                            AxumWsMsg::Close(f) => {
                                let echo = f.as_ref().map(|cf| AxumCloseFrame {
                                    code: cf.code,
                                    reason: Cow::Owned(cf.reason.to_string()),
                                });
                                let _ = up_tx.send(UpstreamWsMsg::Close(axum_close_to_tungstenite(f))).await;
                                let _ = to_client_tx.send(AxumWsMsg::Close(echo)).await;
                                break;
                            }
                        }
                    }
                    Some(Err(_)) | None => {
                        let _ = up_tx.send(UpstreamWsMsg::Close(None)).await;
                        break;
                    }
                }
            }
            up_next = up_rx.next() => {
                match up_next {
                    Some(Ok(msg)) => {
                        idle_sleep.as_mut().reset(tokio::time::Instant::now() + idle_timeout);
                        match msg {
                            UpstreamWsMsg::Text(t) => {
                                server_text_frames += 1;
                                tap_server_text(&t, &mut tap_stats);
                                if collector.is_active()
                                    && frame_parts_recorded < LIVE_MAX_CAPTURED_FRAMES
                                    && frame_bytes_buffered < max_frame_capture_budget
                                {
                                    frame_parts_recorded += 1;
                                    frame_bytes_buffered = frame_bytes_buffered.saturating_add(t.len());
                                    collector.record_custom_part(
                                        "ws_server_frame",
                                        attempt_ordinal,
                                        Some(&chosen_target.provider),
                                        Some(&chosen_target.model),
                                        None,
                                        "{}".to_string(),
                                        t.as_bytes(),
                                        if t.trim_start().starts_with('{') {
                                            "application/json"
                                        } else {
                                            "text/plain"
                                        },
                                    );
                                }
                                if let Err(mpsc::error::TrySendError::Full(_)) = to_client_tx.try_send(AxumWsMsg::Text(t)) {
                                    warn!(gateway = %ctx.gateway_id, "Closing live session due to client backpressure");
                                    close_status = 429;
                                    close_error = Some("Client too slow".to_string());
                                    let _ = up_tx.send(UpstreamWsMsg::Close(None)).await;
                                    if let Some(tx) = force_close_tx.take() {
                                        let _ = tx.send(close_msg_axum(1013, "Client too slow"));
                                    }
                                    break;
                                }
                            }
                            UpstreamWsMsg::Binary(b) => {
                                // Gemini Live sends its JSON server messages as binary frames.
                                if b.first() == Some(&b'{') {
                                    server_text_frames += 1;
                                    if let Ok(text) = std::str::from_utf8(&b) {
                                        tap_server_text(text, &mut tap_stats);
                                    }
                                    if collector.is_active()
                                        && frame_parts_recorded < LIVE_MAX_CAPTURED_FRAMES
                                        && frame_bytes_buffered < max_frame_capture_budget
                                    {
                                        frame_parts_recorded += 1;
                                        frame_bytes_buffered =
                                            frame_bytes_buffered.saturating_add(b.len());
                                        collector.record_custom_part(
                                            "ws_server_frame",
                                            attempt_ordinal,
                                            Some(&chosen_target.provider),
                                            Some(&chosen_target.model),
                                            None,
                                            "{}".to_string(),
                                            &b,
                                            "application/json",
                                        );
                                    }
                                } else {
                                    server_binary_frames += 1;
                                    server_binary_bytes =
                                        server_binary_bytes.saturating_add(b.len() as u64);
                                    if collector.is_active()
                                        && collector.include_binary()
                                        && frame_parts_recorded < LIVE_MAX_CAPTURED_FRAMES
                                        && frame_bytes_buffered < max_frame_capture_budget
                                    {
                                        frame_parts_recorded += 1;
                                        frame_bytes_buffered =
                                            frame_bytes_buffered.saturating_add(b.len());
                                        collector.record_custom_part(
                                            "ws_server_frame",
                                            attempt_ordinal,
                                            Some(&chosen_target.provider),
                                            Some(&chosen_target.model),
                                            None,
                                            "{}".to_string(),
                                            &b,
                                            "application/octet-stream",
                                        );
                                    }
                                }
                                if let Err(mpsc::error::TrySendError::Full(_)) = to_client_tx.try_send(AxumWsMsg::Binary(b)) {
                                    warn!(gateway = %ctx.gateway_id, "Closing live session due to client backpressure");
                                    close_status = 429;
                                    close_error = Some("Client too slow".to_string());
                                    let _ = up_tx.send(UpstreamWsMsg::Close(None)).await;
                                    if let Some(tx) = force_close_tx.take() {
                                        let _ = tx.send(close_msg_axum(1013, "Client too slow"));
                                    }
                                    break;
                                }
                            }
                            UpstreamWsMsg::Ping(p) => {
                                let _ = to_client_tx.try_send(AxumWsMsg::Ping(p));
                            }
                            UpstreamWsMsg::Pong(p) => {
                                let _ = to_client_tx.try_send(AxumWsMsg::Pong(p));
                            }
                            UpstreamWsMsg::Close(f) => {
                                if let Some(ref frame) = f {
                                    let code = u16::from(frame.code);
                                    if code != 1000 && code != 1001 {
                                        close_status = 502;
                                        close_error = Some(format!("Upstream closed ({}): {}", code, frame.reason));
                                    }
                                }
                                let _ = to_client_tx.send(AxumWsMsg::Close(tungstenite_close_to_axum(f))).await;
                                break;
                            }
                            UpstreamWsMsg::Frame(_) => {}
                        }
                    }
                    Some(Err(_)) | None => {
                        close_status = 502;
                        close_error = Some("Upstream connection closed".to_string());
                        let _ = to_client_tx.send(close_msg_axum(1011, "Upstream connection closed")).await;
                        break;
                    }
                }
            }
        }
    }

    drop(force_close_tx);
    drop(to_client_tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer_task).await;

    let total_tokens = tap_stats.total_tokens.max(
        tap_stats
            .input_tokens
            .saturating_add(tap_stats.output_tokens),
    );
    let usage = UsageInfo {
        prompt_tokens: tap_stats.input_tokens,
        completion_tokens: tap_stats.output_tokens,
        total_tokens,
        ..UsageInfo::default()
    };
    let cost_usd =
        estimate_live_session_cost_usd(&tap_stats, &chosen_target, chosen_target_cfg.as_ref());
    let latency_ms = session_start.elapsed().as_secs_f64() * 1000.0;
    if collector.is_active() {
        let summary_json = json!({
            "status": close_status,
            "error": &close_error,
            "latency_ms": latency_ms,
            "client_text_frames": client_text_frames,
            "server_text_frames": server_text_frames,
            "client_binary_frames": client_binary_frames,
            "client_binary_bytes": client_binary_bytes,
            "server_binary_frames": server_binary_frames,
            "server_binary_bytes": server_binary_bytes,
            "usage": {
                "prompt_tokens": usage.prompt_tokens,
                "completion_tokens": usage.completion_tokens,
                "total_tokens": usage.total_tokens,
                "cost_usd": cost_usd,
            },
        })
        .to_string();
        collector.record_ingress_response(
            close_status,
            &HeaderMap::new(),
            summary_json.as_bytes(),
            "application/json",
        );
        collector.finish(
            ctx.runtime.llm.capture(),
            close_status,
            latency_ms,
            fallback_count,
        );
    }
    ctx.runtime.llm.record_live_session_usage(
        &ctx.client,
        quota_charge,
        NewUsageLog {
            request_id: session_request_id,
            gateway: ctx.gateway_id.clone(),
            virtual_key_id: ctx.client.virtual_key().map(|k| k.id.clone()),
            virtual_key_name: ctx.client.virtual_key().map(|k| k.name.clone()),
            ingress_format: "live".to_string(),
            requested_model: requested_combo.to_string(),
            resolved_provider: chosen_target.provider.clone(),
            resolved_model: chosen_target.model.clone(),
            upstream_key_label: Some(chosen_key.label.clone()),
            fallback_count,
            stream: true,
            status_code: close_status,
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            total_tokens: usage.total_tokens,
            cost_usd,
            grounded: false,
            prompt_cache: None,
            latency_ms: session_start.elapsed().as_secs_f64() * 1000.0,
            ttft_ms: Some(setup_latency_ms),
            error_message: close_error,
        },
        usage,
        None,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn calculates_modality_and_fallback_live_session_costs() {
        let mut stats = SessionTapStats::default();
        let frame = json!({
            "usageMetadata": {
                "promptTokenCount": 1500,
                "responseTokenCount": 500,
                "totalTokenCount": 2000,
                "promptTokensDetails": [
                    { "modality": "AUDIO", "tokenCount": 1000 },
                    { "modality": "VIDEO", "tokenCount": 300 },
                    { "modality": "TEXT", "tokenCount": 200 }
                ],
                "responseTokensDetails": [
                    { "modality": "AUDIO", "tokenCount": 400 },
                    { "modality": "TEXT", "tokenCount": 100 }
                ]
            }
        })
        .to_string();
        tap_server_text(&frame, &mut stats);
        assert_eq!(stats.audio_input_tokens, 1000);
        assert_eq!(stats.video_input_tokens, 300);
        assert_eq!(stats.text_input_tokens, 200);
        assert_eq!(stats.audio_output_tokens, 400);
        assert_eq!(stats.text_output_tokens, 100);

        let target = ResolvedTarget {
            combo: None,
            provider: "gemini".into(),
            model: "gemini-4-live".into(),
            priority: 1,
            weight: 1,
            input_cost_per_million: 1.0,
            output_cost_per_million: 2.0,
            supports_vision: true,
            supports_audio: true,
            supports_tools: true,
            native_tools: None,
        };
        let tcfg: GatewayTargetConfig = serde_json::from_value(json!({
            "provider": "gemini",
            "model": "gemini-4-live",
            "audio_input_cost_per_million": 10.0,
            "video_input_cost_per_million": 5.0,
            "audio_output_cost_per_million": 20.0
        }))
        .unwrap();

        let cost = estimate_live_session_cost_usd(&stats, &target, Some(&tcfg));
        // Input: (1000*10 + 300*5 + 200*1) / 1e6 = 11700 / 1e6 = 0.0117
        // Output: (400*20 + 100*2) / 1e6 = 8200 / 1e6 = 0.0082
        assert!((cost - 0.0199).abs() < 1e-9, "cost={cost}");
    }
}
