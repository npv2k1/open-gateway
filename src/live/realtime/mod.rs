//! OpenAI Realtime WebSocket ingress. A provider adapter translates JSON while
//! this module owns routing, limits, transports, and usage accounting.

mod gemini;
mod openai;
mod pcm;

use super::session::{estimate_live_session_cost_usd, LiveSessionContext, SessionTapStats};
use super::upstream::{
    await_gemini_setup, build_gemini_live_ws_url, connect_ws, UpstreamSetupError, UpstreamWsStream,
};
use crate::capture::{redact::redact_headers, CaptureCollector, CaptureService};
use crate::config::{GatewayTargetConfig, LlmProviderConfig, ProviderFormat};
use crate::llm::key_balancer::ResolvedProviderKey;
use crate::llm::selector::{ResolvedRoute, ResolvedTarget};
use crate::llm::types::UsageInfo;
use crate::llm::UpstreamQuotaCharge;
use crate::storage::NewUsageLog;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use axum::http::HeaderMap;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::{protocol::WebSocketConfig, Message as Frame};

const LIVE_MAX_CAPTURED_FRAMES: usize = 64;

fn realtime_audio_payload_bytes(value: &Value) -> Option<usize> {
    match value["type"].as_str() {
        Some("input_audio_buffer.append") => value["audio"].as_str().map(str::len),
        Some("response.output_audio.delta" | "response.audio.delta") => {
            value["delta"].as_str().map(str::len)
        }
        _ => None,
    }
}

struct RealtimeCapture {
    collector: CaptureCollector,
    frame_parts_recorded: usize,
    frame_bytes_buffered: usize,
    max_frame_capture_budget: usize,
    client_text_frames: u64,
    server_text_frames: u64,
    client_binary_frames: u64,
    client_binary_bytes: u64,
    server_binary_frames: u64,
    server_binary_bytes: u64,
}

impl RealtimeCapture {
    fn new(collector: CaptureCollector) -> Self {
        let max_frame_capture_budget = collector.max_body_bytes().saturating_mul(4);
        Self {
            collector,
            frame_parts_recorded: 0,
            frame_bytes_buffered: 0,
            max_frame_capture_budget,
            client_text_frames: 0,
            server_text_frames: 0,
            client_binary_frames: 0,
            client_binary_bytes: 0,
            server_binary_frames: 0,
            server_binary_bytes: 0,
        }
    }

    fn record_event(&mut self, kind: &str, value: &Value, is_client: bool) {
        let audio_bytes = realtime_audio_payload_bytes(value);
        if let Some(bytes_len) = audio_bytes {
            if is_client {
                self.client_binary_frames += 1;
                self.client_binary_bytes += bytes_len as u64;
            } else {
                self.server_binary_frames += 1;
                self.server_binary_bytes += bytes_len as u64;
            }
            if !self.collector.include_binary() {
                return;
            }
        } else if is_client {
            self.client_text_frames += 1;
        } else {
            self.server_text_frames += 1;
        }
        if !self.collector.is_active()
            || self.frame_parts_recorded >= LIVE_MAX_CAPTURED_FRAMES
            || self.frame_bytes_buffered >= self.max_frame_capture_budget
        {
            return;
        }
        let encoded = value.to_string();
        let bytes = encoded.as_bytes();
        self.collector.record_custom_part(
            kind,
            0,
            None,
            None,
            None,
            "{}".to_string(),
            bytes,
            "application/json",
        );
        self.frame_parts_recorded += 1;
        self.frame_bytes_buffered += bytes.len();
    }

    fn record_client_event(&mut self, value: &Value) {
        self.record_event("ws_client_frame", value, true);
    }

    fn record_server_event(&mut self, value: &Value) {
        self.record_event("ws_server_frame", value, false);
    }

    fn finish(
        mut self,
        service: &CaptureService,
        status: u16,
        latency_ms: f64,
        fallbacks: u32,
        usage: &UsageInfo,
        cost_usd: f64,
        close_error: Option<&str>,
    ) -> Option<String> {
        if !self.collector.is_active() {
            return None;
        }
        let summary_json = json!({
            "status": status,
            "error": close_error,
            "latency_ms": latency_ms,
            "client_text_frames": self.client_text_frames,
            "server_text_frames": self.server_text_frames,
            "client_binary_frames": self.client_binary_frames,
            "client_binary_bytes": self.client_binary_bytes,
            "server_binary_frames": self.server_binary_frames,
            "server_binary_bytes": self.server_binary_bytes,
            "frames_captured": self.frame_parts_recorded,
            "usage": {
                "prompt_tokens": usage.prompt_tokens,
                "completion_tokens": usage.completion_tokens,
                "total_tokens": usage.total_tokens,
                "cost_usd": cost_usd,
            },
        })
        .to_string();
        self.collector.record_ingress_response(
            status,
            &HeaderMap::new(),
            summary_json.as_bytes(),
            "application/json",
        );
        self.collector
            .finish(service, status, latency_ms, fallbacks)
    }
}

#[derive(Default)]
struct Meter {
    tokens: SessionTapStats,
    audio_in: f64,
    audio_out: f64,
}

#[derive(Default)]
struct Events {
    client: Vec<Value>,
    upstream: Vec<Value>,
    reconnect: bool,
}

impl Events {
    fn client(value: Value) -> Self {
        Self {
            client: vec![value],
            ..Self::default()
        }
    }
    fn upstream(value: Value) -> Self {
        Self {
            upstream: vec![value],
            ..Self::default()
        }
    }
}

trait Adapter: Send {
    fn client(&mut self, value: Value, meter: &mut Meter) -> Result<Events, &'static str>;
    fn server(&mut self, value: Value, meter: &mut Meter) -> Events;
    fn sent_upstream(&mut self) {}
    fn resume_setup(&self, _original: &Value) -> Option<Value> {
        None
    }
    fn finalize(&mut self, _meter: &mut Meter) {}
}

fn event(kind: &str, mut body: Value) -> Value {
    body["type"] = json!(kind);
    body["event_id"] = json!(format!("evt_{}", uuid::Uuid::new_v4().simple()));
    body
}

fn error(client_event: Option<&Value>, kind: &str, message: &str) -> Value {
    event(
        "error",
        json!({"error":{"type":kind,"message":message,
        "event_id":client_event.and_then(Value::as_str)}}),
    )
}

fn number(value: &Value, key: &str) -> u64 {
    value[key].as_u64().unwrap_or(0)
}

struct Connection {
    ws: UpstreamWsStream,
    url: String,
    headers: HashMap<String, String>,
    config: WebSocketConfig,
}

impl Connection {
    async fn reconnect(
        &mut self,
        setup: Value,
        timeout: Duration,
    ) -> Result<(), UpstreamSetupError> {
        let mut ws = connect_ws(&self.url, &self.headers, timeout, Some(self.config)).await?;
        await_gemini_setup(&mut ws, &setup.to_string(), timeout).await?;
        self.ws = ws;
        Ok(())
    }
}

fn upstream_endpoint(
    provider: &LlmProviderConfig,
    key: &ResolvedProviderKey,
    model: &str,
) -> Option<(String, HashMap<String, String>)> {
    let mut headers = provider.headers.clone();
    headers.extend(key.oauth_extra_headers.clone());
    let url = match provider.format {
        ProviderFormat::Gemini => {
            let secret = key.secret.as_deref().unwrap_or_default();
            let use_header = key.oauth_connection_id.is_some();
            if use_header && !secret.is_empty() {
                let name = key.header_name.as_deref().unwrap_or("authorization");
                let prefix = key.oauth_header_prefix.as_deref().unwrap_or(
                    if name.eq_ignore_ascii_case("authorization") {
                        "Bearer "
                    } else {
                        ""
                    },
                );
                headers.retain(|header, _| !header.eq_ignore_ascii_case(name));
                headers.insert(name.into(), format!("{prefix}{secret}"));
            }
            build_gemini_live_ws_url(&provider.base_url, if use_header { "" } else { secret })
        }
        ProviderFormat::Openai => openai::endpoint(provider, key, model, &mut headers)?,
        _ => return None,
    };
    Some((url, headers))
}

struct Selected<'a> {
    target: &'a ResolvedTarget,
    config: Option<&'a GatewayTargetConfig>,
    key: ResolvedProviderKey,
    quota: Option<UpstreamQuotaCharge>,
    fallbacks: u32,
    _guard: super::LiveTargetGuard,
}

pub(super) async fn run(
    mut client: WebSocket,
    ctx: LiveSessionContext,
    model: String,
    route: ResolvedRoute,
) {
    let start = Instant::now();
    let live = ctx.tracker.config();
    let setup_timeout = Duration::from_secs(live.setup_timeout_seconds.max(1));
    let idle = Duration::from_secs(live.idle_timeout_seconds.max(1));
    let limit = live.max_frame_bytes.max(1024);
    let config = WebSocketConfig {
        max_message_size: Some(limit),
        max_frame_size: Some(limit),
        ..Default::default()
    };
    let group_combo = ctx
        .group_config
        .combos
        .iter()
        .find(|combo| combo.id == route.virtual_model_id);
    let llm = &ctx.runtime.llm;
    let session_request_id = format!("live_{}", uuid::Uuid::new_v4());
    let mut collector = llm.capture().begin_request(
        &session_request_id,
        &ctx.gateway_id,
        &route.virtual_model_id,
        ctx.client.virtual_key().map(|k| k.id.as_str()),
        ctx.client.virtual_key().map(|k| k.capture.as_str()),
        &ctx.ingress_headers,
    );
    collector.set_traffic_type("live");
    if collector.is_active() {
        let init_body = json!({
            "protocol": "openai_realtime",
            "model": &model,
            "combo": &route.virtual_model_id,
        });
        collector.record_ingress_request(
            "GET",
            &ctx.ingress_path,
            &ctx.ingress_headers,
            init_body.to_string().as_bytes(),
            "application/json",
        );
    }
    let mut capture = RealtimeCapture::new(collector);
    let mut first = None;
    let mut announced = false;
    let mut attempts = 0u32;
    let mut attempt_ordinal = 0u32;
    let mut busy = false;
    let mut failed = false;

    for target in &route.targets {
        if attempts > route.max_retries {
            break;
        }
        let Some(provider) = llm.config().providers.get(&target.provider) else {
            continue;
        };
        if !matches!(
            provider.format,
            ProviderFormat::Gemini | ProviderFormat::Openai
        ) {
            continue;
        }
        let target_cfg = group_combo.and_then(|combo| {
            combo.targets.iter().find(|cfg| {
                cfg.enabled && cfg.provider == target.provider && cfg.model == target.model
            })
        });
        let Some(guard) = ctx.tracker.try_acquire_target(
            &ctx.gateway_id,
            &target.provider,
            &target.model,
            target_cfg.and_then(|cfg| cfg.max_concurrent_sessions),
        ) else {
            busy = true;
            continue;
        };
        let Ok(keys) = llm.resolve_candidate_keys(&target.provider, provider).await else {
            failed = true;
            continue;
        };
        let mut target_attempted = false;
        for key in keys {
            let Some((url, headers)) = upstream_endpoint(provider, &key, &target.model) else {
                failed = true;
                continue;
            };
            let Ok(quota) = llm.admit_upstream(&key, target) else {
                busy = true;
                continue;
            };
            if !target_attempted {
                attempts += 1;
                target_attempted = true;
            }
            attempt_ordinal += 1;
            if capture.collector.is_active() {
                let hdr_json = serde_json::to_string(&redact_headers(
                    headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
                    capture.collector.redact_headers_config(),
                ))
                .unwrap_or_else(|_| "{}".to_string());
                capture.collector.record_attempt_request(
                    attempt_ordinal,
                    &target.provider,
                    &target.model,
                    &url,
                    hdr_json,
                    b"",
                    "application/json",
                );
            }
            let result = match connect_ws(&url, &headers, setup_timeout, Some(config)).await {
                Ok(mut ws) => {
                    if provider.format == ProviderFormat::Gemini {
                        let mut adapter = gemini::Gemini::new(&model, &target.model, target_cfg);
                        if !announced {
                            let created_evt = adapter.session_event("session.created");
                            capture.record_server_event(&created_evt);
                            if send_client(&mut client, created_evt, setup_timeout)
                                .await
                                .is_err()
                            {
                                capture.finish(
                                    llm.capture(),
                                    499,
                                    start.elapsed().as_secs_f64() * 1000.0,
                                    attempts.saturating_sub(1),
                                    &UsageInfo::default(),
                                    0.0,
                                    Some("Realtime client disconnected during setup"),
                                );
                                return;
                            }
                            announced = true;
                        }
                        if first.is_none() {
                            let Ok(value) = tokio::time::timeout(
                                setup_timeout,
                                initial_client_event(&mut client, &mut adapter, setup_timeout),
                            )
                            .await
                            else {
                                let msg = "Timed out waiting for the first Realtime event";
                                let _ = close(&mut client, 1008, msg).await;
                                capture.finish(
                                    llm.capture(),
                                    408,
                                    start.elapsed().as_secs_f64() * 1000.0,
                                    attempts.saturating_sub(1),
                                    &UsageInfo::default(),
                                    0.0,
                                    Some(msg),
                                );
                                return;
                            };
                            let Some(value) = value else {
                                capture.finish(
                                    llm.capture(),
                                    499,
                                    start.elapsed().as_secs_f64() * 1000.0,
                                    attempts.saturating_sub(1),
                                    &UsageInfo::default(),
                                    0.0,
                                    Some("Realtime client disconnected before first event"),
                                );
                                return;
                            };
                            first = Some(value);
                        } else if let Some(value) = first
                            .as_ref()
                            .filter(|value| value["type"] == "session.update")
                        {
                            if adapter.configure(&value["session"]).is_err() {
                                capture.finish(
                                    llm.capture(),
                                    400,
                                    start.elapsed().as_secs_f64() * 1000.0,
                                    attempts.saturating_sub(1),
                                    &UsageInfo::default(),
                                    0.0,
                                    Some("Invalid Realtime session.update event"),
                                );
                                return;
                            }
                        }
                        let resume = ctx.transparent_resume
                            && target_cfg
                                .is_none_or(GatewayTargetConfig::effective_transparent_resume);
                        let setup = adapter.setup(&target.model, target_cfg, resume);
                        await_gemini_setup(&mut ws, &setup.to_string(), setup_timeout)
                            .await
                            .map(|_| (ws, Box::new(adapter) as Box<dyn Adapter>, None, Some(setup)))
                    } else {
                        wait_openai_session(&mut ws, setup_timeout)
                            .await
                            .map(|created| {
                                (
                                    ws,
                                    Box::new(openai::OpenAi::new(&target.model, &model))
                                        as Box<dyn Adapter>,
                                    Some(created),
                                    None,
                                )
                            })
                    }
                }
                Err(err) => Err(err),
            };
            match result {
                Ok((ws, adapter, created, setup)) => {
                    capture.collector.record_attempt_response(
                        attempt_ordinal,
                        &target.provider,
                        &target.model,
                        Some(101),
                        "{}".to_string(),
                        b"",
                        "application/json",
                    );
                    llm.selector()
                        .record_success(&target.provider, &target.model);
                    llm.key_balancer()
                        .record_key_success(&target.provider, &key);
                    let mut active = Active {
                        connection: Connection {
                            ws,
                            url,
                            headers,
                            config,
                        },
                        adapter,
                        setup,
                        meter: Meter::default(),
                        capture,
                        timeout: idle,
                        setup_timeout,
                    };
                    let selected = Selected {
                        target,
                        config: target_cfg,
                        key,
                        quota,
                        fallbacks: attempts - 1,
                        _guard: guard,
                    };
                    let setup_ms = start.elapsed().as_secs_f64() * 1000.0;
                    let status = active
                        .relay(&mut client, created.filter(|_| !announced), first.take())
                        .await;
                    active.adapter.finalize(&mut active.meter);
                    let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
                    let (usage, cost_usd) =
                        compute_usage_and_cost(&active.meter, selected.target, selected.config);
                    active.capture.finish(
                        llm.capture(),
                        status,
                        latency_ms,
                        selected.fallbacks,
                        &usage,
                        cost_usd,
                        status_error_message(status).as_deref(),
                    );
                    record(
                        &ctx,
                        session_request_id,
                        model,
                        selected,
                        usage,
                        cost_usd,
                        active.meter,
                        latency_ms,
                        setup_ms,
                        status,
                    );
                    return;
                }
                Err(err) => {
                    capture.collector.record_attempt_response(
                        attempt_ordinal,
                        &target.provider,
                        &target.model,
                        err.status_code,
                        "{}".to_string(),
                        err.reason.as_bytes(),
                        "text/plain",
                    );
                    failed = true;
                    // Neither upstream frames nor WebSocket errors may enter logs: they can contain credentials or audio.
                    llm.key_balancer().record_key_failure(
                        &target.provider,
                        &key,
                        err.status_code,
                        "Realtime upstream setup failed".into(),
                        route.cooldown_seconds,
                    );
                }
            }
        }
        if target_attempted {
            llm.selector().record_failure(
                &target.provider,
                &target.model,
                Some(502),
                "Realtime upstream setup failed".into(),
                route.cooldown_seconds,
            );
        }
    }
    let (code, kind, message) = if busy && !failed {
        (1013, "rate_limit_error", "All Realtime targets are busy")
    } else {
        (
            1011,
            "server_error",
            "Could not establish a Realtime upstream session",
        )
    };
    if let Some(ev) = first.as_ref() {
        capture.record_client_event(ev);
    }
    let err_evt = error(None, kind, message);
    capture.record_server_event(&err_evt);
    let _ = send_client(&mut client, err_evt, setup_timeout).await;
    let _ = close(&mut client, code, message).await;
    capture.finish(
        llm.capture(),
        if busy && !failed { 429 } else { 502 },
        start.elapsed().as_secs_f64() * 1000.0,
        attempts.saturating_sub(1),
        &UsageInfo::default(),
        0.0,
        Some(message),
    );
}

async fn initial_client_event(
    client: &mut WebSocket,
    adapter: &mut gemini::Gemini,
    timeout: Duration,
) -> Option<Value> {
    loop {
        let frame = client.recv().await?.ok()?;
        let (id, problem) = match parse_client(frame)? {
            Ok(value) => {
                if value["type"] == "session.update" {
                    match adapter.configure(&value["session"]) {
                        Ok(()) => return Some(value),
                        Err(problem) => (value.get("event_id").cloned(), problem),
                    }
                } else if matches!(
                    value["type"].as_str(),
                    Some(
                        "input_audio_buffer.append"
                            | "input_audio_buffer.commit"
                            | "input_audio_buffer.clear"
                            | "conversation.item.create"
                            | "response.create"
                            | "response.cancel"
                    )
                ) {
                    return Some(value);
                } else {
                    (
                        value.get("event_id").cloned(),
                        "Unsupported Realtime client event",
                    )
                }
            }
            Err("") => continue,
            Err(problem) => (None, problem),
        };
        send_client(
            client,
            error(id.as_ref(), "invalid_request_error", problem),
            timeout,
        )
        .await
        .ok()?;
    }
}

async fn wait_openai_session(
    ws: &mut UpstreamWsStream,
    timeout: Duration,
) -> Result<Value, UpstreamSetupError> {
    let created = tokio::time::timeout(timeout, async {
        while let Some(Ok(frame)) = ws.next().await {
            match frame {
                Frame::Ping(_) => ws.flush().await.ok()?,
                Frame::Close(_) => break,
                _ => {
                    if let Some(value) = parse_upstream(frame) {
                        return (value["type"] == "session.created").then_some(value);
                    }
                }
            }
        }
        None
    })
    .await;
    match created {
        Ok(Some(value)) => Ok(value),
        _ => Err(UpstreamSetupError {
            close_code: 1011,
            reason: "OpenAI Realtime setup failed".into(),
            status_code: Some(if created.is_err() { 504 } else { 502 }),
        }),
    }
}

fn parse_client(frame: Message) -> Option<Result<Value, &'static str>> {
    Some(match frame {
        Message::Close(_) => return None,
        Message::Text(text) => match serde_json::from_str::<Value>(&text) {
            Ok(value) if value["type"].is_string() => Ok(value),
            _ => Err("Expected a JSON object with a string type"),
        },
        Message::Binary(_) => Err("Realtime events must be JSON text frames"),
        Message::Ping(_) | Message::Pong(_) => Err(""),
    })
}

fn parse_upstream(frame: Frame) -> Option<Value> {
    match frame {
        Frame::Text(text) => serde_json::from_str(&text).ok(),
        Frame::Binary(bytes) => serde_json::from_slice(&bytes).ok(),
        _ => None,
    }
}

async fn send_client(client: &mut WebSocket, value: Value, timeout: Duration) -> Result<(), ()> {
    tokio::time::timeout(timeout, client.send(Message::Text(value.to_string())))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
}

async fn close(client: &mut WebSocket, code: u16, reason: &'static str) -> Result<(), ()> {
    tokio::time::timeout(
        Duration::from_secs(2),
        client.send(Message::Close(Some(CloseFrame {
            code,
            reason: Cow::Borrowed(reason),
        }))),
    )
    .await
    .map_err(|_| ())?
    .map_err(|_| ())
}

struct Active {
    connection: Connection,
    adapter: Box<dyn Adapter>,
    setup: Option<Value>,
    meter: Meter,
    capture: RealtimeCapture,
    timeout: Duration,
    setup_timeout: Duration,
}

impl Active {
    async fn deliver(&mut self, client: &mut WebSocket, events: Events) -> Result<(), u16> {
        if !events.upstream.is_empty() {
            self.adapter.sent_upstream();
        }
        for frame in events.upstream {
            tokio::time::timeout(
                self.timeout,
                self.connection.ws.send(Frame::Text(frame.to_string())),
            )
            .await
            .map_err(|_| 504u16)?
            .map_err(|_| 502u16)?;
        }
        for frame in events.client {
            self.capture.record_server_event(&frame);
            send_client(client, frame, self.timeout)
                .await
                .map_err(|_| 499u16)?;
        }
        Ok(())
    }

    async fn handle_client(&mut self, client: &mut WebSocket, value: Value) -> Result<(), u16> {
        self.capture.record_client_event(&value);
        let id = value.get("event_id").cloned();
        let events = self
            .adapter
            .client(value, &mut self.meter)
            .unwrap_or_else(|problem| {
                Events::client(error(id.as_ref(), "invalid_request_error", problem))
            });
        self.deliver(client, events).await
    }

    async fn relay(
        &mut self,
        client: &mut WebSocket,
        created: Option<Value>,
        first: Option<Value>,
    ) -> u16 {
        let status = self
            .pump(client, created, first)
            .await
            .unwrap_or_else(|status| status);
        let _ = tokio::time::timeout(Duration::from_secs(2), self.connection.ws.close(None)).await;
        let (code, message) = match status {
            200 | 499 => (1000, "Realtime session closed"),
            408 => (1001, "Realtime session idle timeout"),
            _ => (1011, "Realtime upstream connection ended"),
        };
        let _ = close(client, code, message).await;
        status
    }

    async fn pump(
        &mut self,
        client: &mut WebSocket,
        created: Option<Value>,
        first: Option<Value>,
    ) -> Result<u16, u16> {
        if let Some(value) = created {
            let events = self.adapter.server(value, &mut self.meter);
            self.deliver(client, events).await?;
        }
        if let Some(value) = first {
            self.handle_client(client, value).await?;
        }
        loop {
            let next = tokio::time::timeout(self.timeout, async {
                tokio::select! {
                    value = client.recv() => Ok(value),
                    value = self.connection.ws.next() => Err(value),
                }
            })
            .await;
            match next {
                Ok(Ok(Some(Ok(frame)))) => match parse_client(frame) {
                    None => return Ok(200),
                    Some(Ok(value)) => self.handle_client(client, value).await?,
                    Some(Err("")) => {}
                    Some(Err(problem)) => {
                        self.deliver(
                            client,
                            Events::client(error(None, "invalid_request_error", problem)),
                        )
                        .await?
                    }
                },
                Ok(Ok(_)) => return Ok(499),
                Ok(Err(Some(Ok(Frame::Ping(_))))) => {
                    tokio::time::timeout(self.timeout, self.connection.ws.flush())
                        .await
                        .map_err(|_| 504u16)?
                        .map_err(|_| 502u16)?;
                }
                Ok(Err(Some(Ok(Frame::Close(frame))))) => {
                    if self.try_resume().await {
                        continue;
                    }
                    let abnormal =
                        frame.is_some_and(|frame| !matches!(u16::from(frame.code), 1000 | 1001));
                    return Ok(if abnormal { 502 } else { 200 });
                }
                Ok(Err(Some(Ok(frame)))) => {
                    if let Some(value) = parse_upstream(frame) {
                        let events = self.adapter.server(value, &mut self.meter);
                        let reconnect = events.reconnect;
                        self.deliver(client, events).await?;
                        if reconnect && !self.try_resume().await {
                            self.deliver(client, Events::client(error(None, "server_error",
                                "Gemini is ending the upstream session. Reconnect to start a new session"))).await?;
                            return Ok(502);
                        }
                    }
                }
                Ok(Err(_)) if self.try_resume().await => {}
                Ok(Err(_)) => return Ok(502),
                Err(_) => return Ok(408),
            }
        }
    }

    async fn try_resume(&mut self) -> bool {
        let Some(setup) = self
            .setup
            .as_ref()
            .and_then(|setup| self.adapter.resume_setup(setup))
        else {
            return false;
        };
        self.adapter.sent_upstream();
        self.connection
            .reconnect(setup, self.setup_timeout)
            .await
            .is_ok()
    }
}

fn status_error_message(status: u16) -> Option<String> {
    match status {
        200 => None,
        408 => Some("Realtime session idle timeout".into()),
        499 => Some("Realtime client disconnected".into()),
        _ => Some("Realtime upstream connection ended".into()),
    }
}

fn compute_usage_and_cost(
    meter: &Meter,
    target: &ResolvedTarget,
    config: Option<&GatewayTargetConfig>,
) -> (UsageInfo, f64) {
    let usage = UsageInfo {
        prompt_tokens: meter.tokens.input_tokens,
        completion_tokens: meter.tokens.output_tokens,
        total_tokens: meter.tokens.total_tokens.max(
            meter
                .tokens
                .input_tokens
                .saturating_add(meter.tokens.output_tokens),
        ),
        ..UsageInfo::default()
    };
    let cost = estimate_live_session_cost_usd(&meter.tokens, target, config);
    (usage, cost)
}

#[allow(clippy::too_many_arguments)]
fn record(
    ctx: &LiveSessionContext,
    request_id: String,
    model: String,
    selected: Selected<'_>,
    usage: UsageInfo,
    cost: f64,
    meter: Meter,
    latency_ms: f64,
    setup_ms: f64,
    status: u16,
) {
    let vk = ctx.client.virtual_key();
    ctx.runtime.llm.record_live_session_usage(
        &ctx.client,
        selected.quota,
        NewUsageLog {
            request_id,
            gateway: ctx.gateway_id.clone(),
            virtual_key_id: vk.map(|key| key.id.clone()),
            virtual_key_name: vk.map(|key| key.name.clone()),
            ingress_format: "live".into(),
            requested_model: model,
            resolved_provider: selected.target.provider.clone(),
            resolved_model: selected.target.model.clone(),
            upstream_key_label: Some(selected.key.label),
            fallback_count: selected.fallbacks,
            stream: true,
            status_code: status,
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            total_tokens: usage.total_tokens,
            cost_usd: cost,
            grounded: false,
            prompt_cache: None,
            latency_ms,
            ttft_ms: Some(setup_ms),
            error_message: status_error_message(status),
        },
        usage,
        Some((meter.audio_in, meter.audio_out)),
    );
}
