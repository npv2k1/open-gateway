//! Realtime WebSocket ASR Router
//!
//! Exposes `GET /v1/tasks/:task_id/stream` and `GET /v1/audio/stream` for low-latency
//! streaming speech-to-text over WebSocket:
//! - Native WebSocket bridge for `gemini_live_stt` and `gemini_live_transcribe_stt` (Gemini Live API),
//!   plus `deepgram_live_stt` (Deepgram streaming `/v1/listen`).
//! - Server-side VAD utterance pipeline fallback/streaming for `groq_stt`, `gemini_stt`,
//!   `gcloud_stt`, `openai_stt`, and multi-provider combos like `asr-fallback`.

use super::{compute_task_unit_cost, AdapterResult, TaskGateway, TaskPipelineConfig};
use crate::config::{TaskAdapter, TaskTargetConfig, TaskType};
use crate::live::upstream::connect_and_setup;
use crate::llm::catalog::GEMINI_LIVE_TRANSCRIBE_MODEL;
use crate::llm::types::{openai_error_response, AuthenticatedClient};
use crate::AppState;
use axum::extract::ws::{Message as AxumWsMsg, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as UpstreamWsMsg;
use tracing::{info, warn};

const PREROLL_FRAMES: usize = 10; // 10 x 20ms = 200ms preroll

#[derive(Debug, Clone, Deserialize)]
pub struct RealtimeStreamQuery {
    pub model: Option<String>,
    pub language: Option<String>,
    pub prompt: Option<String>,
    pub sample_rate: Option<u32>,
    pub vad: Option<bool>,
    pub vad_threshold: Option<f32>,
    pub silence_ms: Option<u64>,
    pub max_utterance_sec: Option<f32>,
    pub partials: Option<bool>,
    pub partial_interval_ms: Option<u64>,
    pub api_key: Option<String>,
    pub token: Option<String>,
}

#[derive(Debug, Clone)]
struct RealtimeOptions {
    language: Option<String>,
    prompt: Option<String>,
    sample_rate: u32,
    vad: bool,
    vad_threshold: f32,
    silence_ms: u64,
    max_utterance_sec: f32,
    partials: bool,
    partial_interval_ms: u64,
}

impl From<RealtimeStreamQuery> for RealtimeOptions {
    fn from(q: RealtimeStreamQuery) -> Self {
        Self {
            language: q.language.filter(|s| !s.trim().is_empty()),
            prompt: q.prompt.filter(|s| !s.trim().is_empty()),
            sample_rate: q.sample_rate.unwrap_or(16_000).clamp(8_000, 48_000),
            vad: q.vad.unwrap_or(true),
            vad_threshold: q.vad_threshold.unwrap_or(0.012).clamp(0.0005, 0.5),
            silence_ms: q.silence_ms.unwrap_or(700).clamp(100, 10_000),
            max_utterance_sec: q.max_utterance_sec.unwrap_or(15.0).clamp(1.0, 60.0),
            partials: q.partials.unwrap_or(false),
            partial_interval_ms: q.partial_interval_ms.unwrap_or(1_500).clamp(300, 10_000),
        }
    }
}

/// Canonical realtime ASR WebSocket endpoint: `GET /v1/tasks/:task_id/stream`
pub async fn task_stream_handler(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Query(query): Query<RealtimeStreamQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    upgrade_realtime_stream(state.clone(), state.tasks, task_id, query, headers, ws)
}

/// OpenAI-style realtime ASR shorthand: `GET /v1/audio/stream`
pub async fn audio_stream_shorthand(
    State(state): State<AppState>,
    Query(query): Query<RealtimeStreamQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    execute_audio_stream_shorthand_with(state.clone(), state.tasks, query, headers, ws)
}

pub(crate) fn execute_audio_stream_shorthand_with(
    state: AppState,
    tasks: Arc<TaskGateway>,
    query: RealtimeStreamQuery,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(task_id) = tasks
        .find_pipeline_for_shorthand(TaskType::AudioToText, query.model.as_deref())
        .map(str::to_string)
    else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "No enabled audio_to_text task pipeline configured",
        );
    };
    upgrade_realtime_stream(state, tasks, task_id, query, headers, ws)
}

fn build_effective_headers(headers: &HeaderMap, query: &RealtimeStreamQuery) -> HeaderMap {
    let mut eff = headers.clone();
    if !eff.contains_key("authorization") {
        let tok = query
            .api_key
            .as_deref()
            .or(query.token.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(raw) = tok {
            let formatted = if raw.len() >= 7 && raw[..7].eq_ignore_ascii_case("bearer ") {
                raw.to_string()
            } else {
                format!("Bearer {}", raw)
            };
            if let Ok(hv) = HeaderValue::from_str(&formatted) {
                eff.insert("authorization", hv);
            }
        }
    }
    eff
}

pub(crate) fn upgrade_realtime_stream(
    state: AppState,
    tasks: Arc<TaskGateway>,
    task_id: String,
    query: RealtimeStreamQuery,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let eff_headers = build_effective_headers(&headers, &query);
    let client = match tasks
        .effective_llm(&state.llm)
        .authenticate(&eff_headers, &state.master_access_token)
    {
        Ok(c) => c,
        Err((status, err_type, msg)) => {
            return openai_error_response(status, err_type, &msg);
        }
    };

    let Some(pipeline) = tasks.find_pipeline(&task_id) else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            &format!("Unknown or disabled task pipeline '{}'", task_id),
        );
    };

    if pipeline.task_type != TaskType::AudioToText {
        return openai_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            &format!(
                "Task '{}' has task_type {:?}; realtime streaming requires audio_to_text",
                task_id, pipeline.task_type
            ),
        );
    }

    if let Some(vk) = client.virtual_key() {
        if !vk.allowed_gateways.is_empty()
            && !vk
                .allowed_gateways
                .iter()
                .any(|g| g == "*" || g == tasks.gateway_id())
        {
            return openai_error_response(
                StatusCode::FORBIDDEN,
                "permission_error",
                &format!(
                    "Virtual key '{}' is not permitted to access gateway '{}'",
                    vk.name,
                    tasks.gateway_id()
                ),
            );
        }
        if !vk.allowed_models.is_empty()
            && !vk
                .allowed_models
                .iter()
                .any(|m| m == "*" || m == &task_id || m == &pipeline.id)
        {
            return openai_error_response(
                StatusCode::FORBIDDEN,
                "permission_error",
                &format!(
                    "Virtual key '{}' is not permitted for task '{}'",
                    vk.name, task_id
                ),
            );
        }
    }

    if tasks.order_targets(pipeline).is_empty() {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            &format!(
                "Task '{}' has no enabled targets with enabled providers",
                task_id
            ),
        );
    }

    let opts = RealtimeOptions::from(query);
    ws.on_upgrade(move |socket| {
        handle_realtime_session(socket, state, tasks, task_id, client, opts)
    })
    .into_response()
}

/// Prepend a 44-byte RIFF/WAVE mono 16-bit PCM header to raw little-endian PCM16 samples.
pub fn encode_wav_pcm16_bytes(pcm16_le: &[u8], sample_rate: u32) -> Vec<u8> {
    let data_len = pcm16_le.len() as u32;
    let riff_len = 36u32.saturating_add(data_len);
    let byte_rate = sample_rate.saturating_mul(2);
    let mut out = Vec::with_capacity(44 + pcm16_le.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // format = PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // channels = 1
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm16_le);
    out
}

pub use crate::live::upstream::build_gemini_live_ws_url;

/// Build Deepgram realtime streaming `/v1/listen` WebSocket URL.
pub fn build_deepgram_live_ws_url(
    base_url: &str,
    model: &str,
    sample_rate: u32,
    language: Option<&str>,
) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{}", rest)
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{}", rest)
    } else if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        trimmed.to_string()
    } else {
        "wss://api.deepgram.com".to_string()
    };

    let path = if ws_base.ends_with("/listen") {
        ws_base
    } else if ws_base.ends_with("/v1") {
        format!("{}/listen", ws_base)
    } else {
        format!("{}/v1/listen", ws_base)
    };

    let eff_model = if model.trim().is_empty() {
        "nova-3"
    } else {
        model.trim()
    };
    let mut url = format!(
        "{}{}model={}&encoding=linear16&sample_rate={}&channels=1&interim_results=true&smart_format=true",
        path,
        if path.contains('?') { '&' } else { '?' },
        eff_model,
        sample_rate
    );
    if let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty()) {
        url.push_str(&format!("&language={}", lang));
    }
    url
}

/// Simple energy VAD cutting continuous 16-bit PCM frames into discrete utterances.
pub struct RealtimeSegmenter {
    frame_bytes: usize,
    threshold: f32,
    silence_frames_limit: usize,
    max_speech_bytes: usize,
    pending: Vec<u8>,
    preroll: VecDeque<Vec<u8>>,
    in_speech: bool,
    utterance: Vec<u8>,
    silent_frames: usize,
}

impl RealtimeSegmenter {
    pub fn new(sample_rate: u32, threshold: f32, silence_ms: u64, max_utterance_sec: f32) -> Self {
        let frame_samples = ((sample_rate as usize) / 50).max(160);
        let frame_bytes = frame_samples * 2;
        let silence_frames_limit = ((silence_ms / 20) as usize).max(1);
        let max_speech_bytes =
            ((max_utterance_sec * sample_rate as f32) as usize).max(frame_samples) * 2;
        Self {
            frame_bytes,
            threshold,
            silence_frames_limit,
            max_speech_bytes,
            pending: Vec::new(),
            preroll: VecDeque::with_capacity(PREROLL_FRAMES),
            in_speech: false,
            utterance: Vec::new(),
            silent_frames: 0,
        }
    }

    pub fn configure(
        &mut self,
        sample_rate: u32,
        threshold: f32,
        silence_ms: u64,
        max_utterance_sec: f32,
    ) {
        let frame_samples = ((sample_rate as usize) / 50).max(160);
        self.frame_bytes = frame_samples * 2;
        self.threshold = threshold;
        self.silence_frames_limit = ((silence_ms / 20) as usize).max(1);
        self.max_speech_bytes =
            ((max_utterance_sec * sample_rate as f32) as usize).max(frame_samples) * 2;
    }

    fn frame_rms(frame: &[u8]) -> f32 {
        let mut sum = 0.0f64;
        let mut count = 0usize;
        for chunk in frame.as_chunks::<2>().0 {
            let sample = i16::from_le_bytes(*chunk) as f64 / 32768.0;
            sum += sample * sample;
            count += 1;
        }
        if count == 0 {
            0.0
        } else {
            (sum / count as f64).sqrt() as f32
        }
    }

    pub fn push(&mut self, pcm16: &[u8]) -> Vec<Vec<u8>> {
        self.pending.extend_from_slice(pcm16);
        let whole = self.pending.len() - (self.pending.len() % self.frame_bytes);
        let mut completed = Vec::new();
        let mut offset = 0;

        while offset < whole {
            let frame = &self.pending[offset..offset + self.frame_bytes];
            let loud = Self::frame_rms(frame) >= self.threshold;
            if !self.in_speech {
                if !loud {
                    if self.preroll.len() >= PREROLL_FRAMES {
                        self.preroll.pop_front();
                    }
                    self.preroll.push_back(frame.to_vec());
                    offset += self.frame_bytes;
                    continue;
                }
                self.in_speech = true;
                self.silent_frames = 0;
                for pre in self.preroll.drain(..) {
                    self.utterance.extend_from_slice(&pre);
                }
            }

            self.utterance.extend_from_slice(frame);
            if loud {
                self.silent_frames = 0;
            } else {
                self.silent_frames += 1;
            }

            if self.silent_frames >= self.silence_frames_limit
                || self.utterance.len() >= self.max_speech_bytes
            {
                if !self.utterance.is_empty() {
                    completed.push(std::mem::take(&mut self.utterance));
                }
                self.in_speech = false;
                self.silent_frames = 0;
            }

            offset += self.frame_bytes;
        }

        if whole > 0 {
            self.pending.drain(..whole);
        }
        completed
    }

    pub fn current_speech(&self) -> Option<&[u8]> {
        if self.in_speech && !self.utterance.is_empty() {
            Some(&self.utterance)
        } else {
            None
        }
    }

    pub fn flush(&mut self) -> Option<Vec<u8>> {
        self.preroll.clear();
        self.in_speech = false;
        self.silent_frames = 0;
        let rem = self.pending.len() - (self.pending.len() % 2);
        if rem > 0 {
            self.utterance.extend_from_slice(&self.pending[..rem]);
        }
        self.pending.clear();
        if self.utterance.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.utterance))
        }
    }
}

async fn send_ws_json(socket: &mut WebSocket, val: &Value) -> bool {
    socket.send(AxumWsMsg::Text(val.to_string())).await.is_ok()
}

fn is_native_stream_adapter(adapter: TaskAdapter) -> bool {
    matches!(
        adapter,
        TaskAdapter::GeminiLiveStt
            | TaskAdapter::GeminiLiveTranscribeStt
            | TaskAdapter::DeepgramLiveStt
    )
}

async fn handle_realtime_session(
    mut socket: WebSocket,
    state: AppState,
    tasks: Arc<TaskGateway>,
    task_id: String,
    client: AuthenticatedClient,
    mut opts: RealtimeOptions,
) {
    let Some(pipeline) = tasks.find_pipeline(&task_id).cloned() else {
        let _ = send_ws_json(
            &mut socket,
            &json!({ "type": "error", "message": "Task pipeline unavailable" }),
        )
        .await;
        return;
    };

    let ordered = tasks.order_targets(&pipeline);
    let mut native_attempted = false;
    let mut has_utterance_fallback = false;

    for &(target_idx, target) in &ordered {
        if !is_native_stream_adapter(target.adapter) {
            has_utterance_fallback = true;
            continue;
        }
        native_attempted = true;
        match try_native_bridge(
            &mut socket,
            &state,
            &tasks,
            &pipeline,
            target_idx,
            target,
            &client,
            &opts,
        )
        .await
        {
            Ok(()) => return,
            Err(err_msg) => {
                warn!(
                    "Native WS ASR target[{}] ({}) failed: {}",
                    target_idx, target.model, err_msg
                );
            }
        }
    }

    if native_attempted && !has_utterance_fallback {
        let _ = send_ws_json(
            &mut socket,
            &json!({
                "type": "error",
                "message": "All native realtime ASR targets failed to connect"
            }),
        )
        .await;
        return;
    }

    run_utterance_pipeline_session(&mut socket, &state, &tasks, &pipeline, &client, &mut opts)
        .await;
}

#[allow(clippy::too_many_arguments)]
async fn try_native_bridge(
    socket: &mut WebSocket,
    state: &AppState,
    tasks: &TaskGateway,
    pipeline: &TaskPipelineConfig,
    target_idx: usize,
    target: &TaskTargetConfig,
    client: &AuthenticatedClient,
    opts: &RealtimeOptions,
) -> Result<(), String> {
    let (base_url, static_headers, keys, timeout_override) = tasks
        .resolve_target_base_and_keys(&pipeline.id, target_idx, target, &state.llm)
        .map_err(|e| e.to_string())?;
    let cooldown_secs = pipeline
        .cooldown_seconds
        .unwrap_or(tasks.config().default_cooldown_seconds);
    let provider_label = target.provider.clone().unwrap_or_else(|| base_url.clone());

    let transcribe = target.adapter == TaskAdapter::GeminiLiveTranscribeStt;
    let mut last_err = String::from("No available keys for native WS target");

    for key in &keys {
        let quota_ticket = if let Some(quota) = &key.quota {
            match crate::pg::ops_a::ops_a(&state.storage).admit_upstream_key(
                &quota.id,
                quota.limits,
                chrono::Utc::now().timestamp(),
            ) {
                Ok(Some(t)) => Some(t),
                Ok(None) => {
                    last_err = "Upstream API key quota exhausted".into();
                    continue;
                }
                Err(_) => {
                    last_err = "Upstream API key quota check failed".into();
                    continue;
                }
            }
        } else {
            None
        };

        let secret = key.secret.as_deref().unwrap_or("");
        let (ws_url, auth_header): (String, Option<(&str, String)>) = match target.adapter {
            TaskAdapter::GeminiLiveStt | TaskAdapter::GeminiLiveTranscribeStt => {
                let effective_base = if base_url.trim().is_empty() {
                    "https://generativelanguage.googleapis.com"
                } else {
                    base_url.as_str()
                };
                (build_gemini_live_ws_url(effective_base, secret), None)
            }
            TaskAdapter::DeepgramLiveStt => {
                let effective_base = if base_url.trim().is_empty() {
                    "https://api.deepgram.com"
                } else {
                    base_url.as_str()
                };
                let url = build_deepgram_live_ws_url(
                    effective_base,
                    &target.model,
                    opts.sample_rate,
                    opts.language.as_deref(),
                );
                let hdr_name = target
                    .auth_header
                    .as_deref()
                    .or(key.header_name.as_deref())
                    .unwrap_or("Authorization");
                let prefix = target.auth_prefix.as_deref().unwrap_or("Token ");
                let val = if prefix.is_empty()
                    || secret
                        .to_ascii_lowercase()
                        .starts_with(&prefix.to_ascii_lowercase())
                {
                    secret.to_string()
                } else {
                    format!("{}{}", prefix, secret)
                };
                (url, Some((hdr_name, val)))
            }
            _ => return Err("Non-native adapter".into()),
        };

        let mut upstream_ws = if transcribe {
            let model = target.model.trim();
            let model = if model.is_empty() {
                GEMINI_LIVE_TRANSCRIBE_MODEL
            } else {
                model
            };
            let model = model.strip_prefix("models/").unwrap_or(model);
            let language = opts.language.as_deref().map(str::trim);
            let setup = json!({
                "setup": {
                    "model": format!("models/{model}"),
                    "generationConfig": { "responseModalities": ["TEXT"] },
                    "inputAudioTranscription": {
                        "mode": "VERBATIM",
                        "languageCodes": language.as_slice(),
                    },
                },
            });
            let timeout = Duration::from_secs(timeout_override.unwrap_or(5).max(1));
            match connect_and_setup(&ws_url, &static_headers, &setup.to_string(), timeout).await {
                Ok((ws, _)) => ws,
                Err(err) => {
                    last_err = format!(
                        "Gemini Live Transcribe setup failed (code {})",
                        err.close_code
                    );
                    if let Some(ref prov) = target.provider {
                        tasks
                            .effective_llm(&state.llm)
                            .key_balancer()
                            .record_key_failure(
                                prov,
                                key,
                                err.status_code,
                                last_err.clone(),
                                cooldown_secs,
                            );
                    }
                    continue;
                }
            }
        } else {
            let mut req = ws_url
                .as_str()
                .into_client_request()
                .map_err(|e| format!("Invalid upstream WS URL: {}", e))?;
            if let Some((hn, hv)) = auth_header {
                if let (Ok(name), Ok(val)) = (
                    tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(hn.as_bytes()),
                    tokio_tungstenite::tungstenite::http::HeaderValue::from_str(&hv),
                ) {
                    req.headers_mut().insert(name, val);
                }
            }
            for (k, v) in &static_headers {
                if let (Ok(name), Ok(val)) = (
                    tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(k.as_bytes()),
                    tokio_tungstenite::tungstenite::http::HeaderValue::from_str(v),
                ) {
                    req.headers_mut().insert(name, val);
                }
            }

            match connect_async(req).await {
                Ok((ws, _)) => ws,
                Err(e) => {
                    last_err = format!("WebSocket connect failed: {}", e);
                    let active_llm = tasks.effective_llm(&state.llm);
                    if let Some(ref prov) = target.provider {
                        active_llm.key_balancer().record_key_failure(
                            prov,
                            key,
                            Some(502),
                            last_err.clone(),
                            cooldown_secs,
                        );
                    }
                    continue;
                }
            }
        };

        if matches!(target.adapter, TaskAdapter::GeminiLiveStt) {
            let model_name = if target.model.trim().is_empty() {
                "gemini-2.5-flash-native-audio-preview-12-2025".to_string()
            } else {
                target.model.trim().to_string()
            };
            let full_model = if model_name.starts_with("models/") {
                model_name
            } else {
                format!("models/{}", model_name)
            };
            let setup_msg = json!({
                "setup": {
                    "model": full_model,
                    "generationConfig": { "responseModalities": ["AUDIO"] },
                    "inputAudioTranscription": {}
                }
            });
            if let Err(e) = upstream_ws
                .send(UpstreamWsMsg::Text(setup_msg.to_string()))
                .await
            {
                last_err = format!("Gemini Live setup send failed: {}", e);
                continue;
            }

            // Wait briefly for Gemini Live `setupComplete` before emitting client `ready`.
            if let Ok(Some(Ok(UpstreamWsMsg::Close(frame)))) =
                tokio::time::timeout(Duration::from_secs(5), upstream_ws.next()).await
            {
                last_err = format!(
                    "Gemini Live rejected setup: {}",
                    frame.map(|f| f.reason.to_string()).unwrap_or_default()
                );
                continue;
            }
        }

        let started_at = Instant::now();
        let request_id = format!("req_{}", uuid::Uuid::new_v4().simple());
        tasks.record_target_success(&pipeline.id, target_idx, 101);
        let active_llm = tasks.effective_llm(&state.llm);
        if let Some(ref prov) = target.provider {
            active_llm.key_balancer().record_key_success(prov, key);
        }

        let _ = send_ws_json(
            socket,
            &json!({
                "type": "ready",
                "task_id": pipeline.id,
                "mode": "native_stream",
                "provider": provider_label,
                "model": target.model,
                "sample_rate": opts.sample_rate,
            }),
        )
        .await;

        let (mut up_tx, mut up_rx) = upstream_ws.split();
        let mut gemini_buf = String::new();
        let mut audio_bytes_sent: usize = 0;

        'stream: loop {
            tokio::select! {
                client_msg = socket.recv() => {
                    let Some(Ok(msg)) = client_msg else {
                        break;
                    };
                    match msg {
                        AxumWsMsg::Binary(bytes) => {
                            audio_bytes_sent += bytes.len();
                            let up_msg = match target.adapter {
                                TaskAdapter::GeminiLiveStt | TaskAdapter::GeminiLiveTranscribeStt => {
                                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                                    UpstreamWsMsg::Text(json!({
                                        "realtimeInput": {
                                            "audio": {
                                                "data": b64,
                                                "mimeType": format!("audio/pcm;rate={}", opts.sample_rate),
                                            }
                                        }
                                    }).to_string())
                                }
                                TaskAdapter::DeepgramLiveStt => UpstreamWsMsg::Binary(bytes),
                                _ => continue,
                            };
                            if up_tx.send(up_msg).await.is_err() {
                                break;
                            }
                        }
                        AxumWsMsg::Text(txt) => {
                            if let Ok(cmd) = serde_json::from_str::<Value>(&txt) {
                                match cmd.get("type").and_then(Value::as_str) {
                                    Some("ping") => {
                                        if !send_ws_json(socket, &json!({ "type": "pong" })).await {
                                            break;
                                        }
                                    }
                                    Some("flush") | Some("commit") | Some("stop") => {
                                        match target.adapter {
                                            TaskAdapter::GeminiLiveStt => {
                                                let _ = up_tx.send(UpstreamWsMsg::Text(
                                                    json!({ "realtimeInput": { "audioStreamEnd": true } }).to_string(),
                                                )).await;
                                                if !gemini_buf.trim().is_empty() {
                                                    let final_txt = std::mem::take(&mut gemini_buf);
                                                    let _ = send_ws_json(socket, &json!({
                                                        "type": "final",
                                                        "text": final_txt.trim(),
                                                        "provider": provider_label,
                                                        "model": target.model,
                                                    })).await;
                                                }
                                            }
                                            TaskAdapter::GeminiLiveTranscribeStt => {
                                                if up_tx.send(UpstreamWsMsg::Text(
                                                    json!({ "realtimeInput": { "audioStreamEnd": true } }).to_string(),
                                                )).await.is_err() {
                                                    break;
                                                }
                                            }
                                            TaskAdapter::DeepgramLiveStt => {
                                                let _ = up_tx.send(UpstreamWsMsg::Text(
                                                    json!({ "type": "Finalize" }).to_string(),
                                                )).await;
                                            }
                                            _ => {}
                                        }
                                        let _ = send_ws_json(socket, &json!({ "type": "flushed" })).await;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        AxumWsMsg::Ping(p) => {
                            let _ = socket.send(AxumWsMsg::Pong(p)).await;
                        }
                        AxumWsMsg::Close(_) => break,
                        AxumWsMsg::Pong(_) => {}
                    }
                }

                up_msg = up_rx.next() => {
                    let Some(Ok(msg)) = up_msg else {
                        break;
                    };
                    match msg {
                        msg if msg.is_text() || (transcribe && msg.is_binary()) => {
                            if let Ok(parsed) = serde_json::from_slice::<Value>(&msg.into_data()) {
                                match target.adapter {
                                    TaskAdapter::GeminiLiveTranscribeStt => {
                                        for (field, event_type) in [
                                            ("/serverContent/interimInputTranscription/text", "partial"),
                                            ("/serverContent/inputTranscription/text", "final"),
                                        ] {
                                            if let Some(text) = parsed.pointer(field).and_then(Value::as_str)
                                                .map(str::trim).filter(|text| !text.is_empty())
                                            {
                                                if !send_ws_json(socket, &json!({
                                                    "type": event_type,
                                                    "text": text,
                                                    "provider": provider_label,
                                                    "model": target.model,
                                                })).await {
                                                    break 'stream;
                                                }
                                            }
                                        }
                                    }
                                    TaskAdapter::GeminiLiveStt => {
                                        if let Some(chunk) = parsed
                                            .pointer("/serverContent/inputTranscription/text")
                                            .and_then(Value::as_str)
                                        {
                                            gemini_buf.push_str(chunk);
                                            let trimmed = gemini_buf.trim();
                                            if !trimmed.is_empty()
                                                && !send_ws_json(socket, &json!({
                                                    "type": "partial",
                                                    "text": trimmed,
                                                    "provider": provider_label,
                                                    "model": target.model,
                                                })).await
                                            {
                                                break;
                                            }
                                        }
                                        if parsed
                                            .pointer("/serverContent/turnComplete")
                                            .and_then(Value::as_bool)
                                            == Some(true)
                                        {
                                            let final_txt = std::mem::take(&mut gemini_buf);
                                            let trimmed = final_txt.trim();
                                            if !trimmed.is_empty()
                                                && !send_ws_json(socket, &json!({
                                                    "type": "final",
                                                    "text": trimmed,
                                                    "provider": provider_label,
                                                    "model": target.model,
                                                })).await
                                            {
                                                break;
                                            }
                                        }
                                    }
                                    TaskAdapter::DeepgramLiveStt => {
                                        let transcript = parsed
                                            .pointer("/channel/alternatives/0/transcript")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .unwrap_or("");
                                        if !transcript.is_empty() {
                                            let is_final = parsed
                                                .get("is_final")
                                                .and_then(Value::as_bool)
                                                .unwrap_or(false);
                                            let ev_type = if is_final { "final" } else { "partial" };
                                            if !send_ws_json(socket, &json!({
                                                "type": ev_type,
                                                "text": transcript,
                                                "provider": provider_label,
                                                "model": target.model,
                                            })).await {
                                                break;
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        UpstreamWsMsg::Close(_) => break,
                        _ => {}
                    }
                }
            }
        }

        let _ = up_tx.close().await;
        let duration_sec = audio_bytes_sent as f64 / (opts.sample_rate as f64 * 2.0);
        if let Some(ticket) = quota_ticket {
            let _ = crate::pg::ops_a::ops_a(&state.storage).settle_upstream_key_with_audio(
                ticket,
                0,
                duration_sec,
                None,
            );
        }
        let cost_usd = compute_task_unit_cost(
            pipeline.task_type,
            tasks.unit_cost(&pipeline.id, target_idx),
            &Value::Null,
            &AdapterResult::Json(Value::Null),
            Some(duration_sec),
        );
        tasks.record_usage(
            client,
            &request_id,
            pipeline,
            &provider_label,
            &target.model,
            Some(key.label.clone()),
            0,
            101,
            0,
            0,
            0,
            cost_usd,
            started_at.elapsed().as_secs_f64() * 1000.0,
            None,
        );
        info!(
            "Realtime native WS session ended: task={}, provider={}, audio_sec={:.1}",
            pipeline.id, provider_label, duration_sec
        );
        return Ok(());
    }

    tasks.record_target_failure(
        &pipeline.id,
        target_idx,
        Some(502),
        last_err.clone(),
        cooldown_secs,
    );
    Err(last_err)
}

async fn run_utterance_pipeline_session(
    socket: &mut WebSocket,
    state: &AppState,
    tasks: &TaskGateway,
    pipeline: &TaskPipelineConfig,
    client: &AuthenticatedClient,
    opts: &mut RealtimeOptions,
) {
    let ordered = tasks.order_targets(pipeline);
    let primary_provider = ordered
        .first()
        .and_then(|(_, t)| t.provider.clone().or_else(|| t.url.clone()))
        .unwrap_or_default();
    let primary_model = ordered
        .first()
        .map(|(_, t)| t.model.clone())
        .unwrap_or_default();

    if !send_ws_json(
        socket,
        &json!({
            "type": "ready",
            "task_id": pipeline.id,
            "mode": "utterance_pipeline",
            "provider": primary_provider,
            "model": primary_model,
            "sample_rate": opts.sample_rate,
        }),
    )
    .await
    {
        return;
    }

    let mut segmenter = RealtimeSegmenter::new(
        opts.sample_rate,
        opts.vad_threshold,
        opts.silence_ms,
        opts.max_utterance_sec,
    );
    let mut manual_buf: Vec<u8> = Vec::new();
    let mut last_partial_at = Instant::now();
    let mut last_partial_len = 0usize;

    while let Some(Ok(msg)) = socket.recv().await {
        match msg {
            AxumWsMsg::Binary(bytes) => {
                if opts.vad {
                    let completed = segmenter.push(&bytes);
                    for utt in completed {
                        last_partial_len = 0;
                        emit_utterance_result(
                            socket, state, tasks, pipeline, client, opts, &utt, false,
                        )
                        .await;
                    }
                    if opts.partials {
                        if let Some(speech) = segmenter.current_speech() {
                            if speech.len() > last_partial_len
                                && last_partial_at.elapsed()
                                    >= Duration::from_millis(opts.partial_interval_ms)
                            {
                                last_partial_at = Instant::now();
                                last_partial_len = speech.len();
                                let snapshot = speech.to_vec();
                                emit_utterance_result(
                                    socket, state, tasks, pipeline, client, opts, &snapshot, true,
                                )
                                .await;
                            }
                        }
                    }
                } else {
                    manual_buf.extend_from_slice(&bytes);
                    if opts.partials
                        && manual_buf.len() > last_partial_len
                        && last_partial_at.elapsed()
                            >= Duration::from_millis(opts.partial_interval_ms)
                    {
                        last_partial_at = Instant::now();
                        last_partial_len = manual_buf.len();
                        emit_utterance_result(
                            socket,
                            state,
                            tasks,
                            pipeline,
                            client,
                            opts,
                            &manual_buf,
                            true,
                        )
                        .await;
                    }
                }
            }
            AxumWsMsg::Text(txt) => {
                let Ok(cmd) = serde_json::from_str::<Value>(&txt) else {
                    continue;
                };
                match cmd.get("type").and_then(Value::as_str) {
                    Some("ping") => {
                        let _ = send_ws_json(socket, &json!({ "type": "pong" })).await;
                    }
                    Some("config") => {
                        if let Some(lang) = cmd.get("language").and_then(Value::as_str) {
                            opts.language = if lang.trim().is_empty() {
                                None
                            } else {
                                Some(lang.trim().to_string())
                            };
                        }
                        if let Some(prompt) = cmd.get("prompt").and_then(Value::as_str) {
                            opts.prompt = if prompt.trim().is_empty() {
                                None
                            } else {
                                Some(prompt.trim().to_string())
                            };
                        }
                        if let Some(p) = cmd.get("partials").and_then(Value::as_bool) {
                            opts.partials = p;
                        }
                        if let Some(v) = cmd.get("vad").and_then(Value::as_bool) {
                            opts.vad = v;
                        }
                        if let Some(sr) = cmd.get("sample_rate").and_then(Value::as_u64) {
                            opts.sample_rate = (sr as u32).clamp(8_000, 48_000);
                            segmenter.configure(
                                opts.sample_rate,
                                opts.vad_threshold,
                                opts.silence_ms,
                                opts.max_utterance_sec,
                            );
                        }
                    }
                    Some("flush") | Some("commit") | Some("stop") => {
                        let flushed = if opts.vad {
                            segmenter.flush()
                        } else if manual_buf.is_empty() {
                            None
                        } else {
                            Some(std::mem::take(&mut manual_buf))
                        };
                        last_partial_len = 0;
                        if let Some(utt) = flushed {
                            emit_utterance_result(
                                socket, state, tasks, pipeline, client, opts, &utt, false,
                            )
                            .await;
                        }
                        let _ = send_ws_json(socket, &json!({ "type": "flushed" })).await;
                    }
                    _ => {}
                }
            }
            AxumWsMsg::Ping(p) => {
                let _ = socket.send(AxumWsMsg::Pong(p)).await;
            }
            AxumWsMsg::Close(_) => break,
            AxumWsMsg::Pong(_) => {}
        }
    }

    // Flush any remaining tail utterance if client disconnected cleanly mid-speech
    let tail = if opts.vad {
        segmenter.flush()
    } else if !manual_buf.is_empty() {
        Some(std::mem::take(&mut manual_buf))
    } else {
        None
    };
    if let Some(utt) = tail {
        let wav = encode_wav_pcm16_bytes(&utt, opts.sample_rate);
        let input = build_stt_input(&wav, opts);
        let _ = tasks
            .execute_task_structured(&pipeline.id, client, state, input)
            .await;
    }
}

fn build_stt_input(wav_bytes: &[u8], opts: &RealtimeOptions) -> Value {
    let mut input = json!({
        "audio_base64": base64::engine::general_purpose::STANDARD.encode(wav_bytes),
        "format": "wav",
    });
    if let Some(ref lang) = opts.language {
        input["language"] = json!(lang);
    }
    if let Some(ref prompt) = opts.prompt {
        input["prompt"] = json!(prompt);
    }
    input
}

#[allow(clippy::too_many_arguments)]
async fn emit_utterance_result(
    socket: &mut WebSocket,
    state: &AppState,
    tasks: &TaskGateway,
    pipeline: &TaskPipelineConfig,
    client: &AuthenticatedClient,
    opts: &RealtimeOptions,
    pcm16_bytes: &[u8],
    is_partial: bool,
) {
    if pcm16_bytes.len() < 320 {
        return;
    }
    let wav = encode_wav_pcm16_bytes(pcm16_bytes, opts.sample_rate);
    let input = build_stt_input(&wav, opts);
    match tasks
        .execute_task_structured(&pipeline.id, client, state, input)
        .await
    {
        Ok(ok) => {
            if let AdapterResult::Json(val) = ok.adapter_res {
                let text = val.get("text").and_then(Value::as_str).unwrap_or("").trim();
                if text.is_empty() {
                    return;
                }
                let ev_type = if is_partial { "partial" } else { "final" };
                let _ = send_ws_json(
                    socket,
                    &json!({
                        "type": ev_type,
                        "text": text,
                        "language": val.get("language").cloned().unwrap_or(Value::Null),
                        "duration_seconds": val.get("duration_seconds").cloned().unwrap_or(Value::Null),
                        "provider": ok.provider_label,
                        "model": ok.model,
                        "key_label": ok.key_label,
                        "fallbacks": ok.fallbacks,
                    }),
                )
                .await;
            }
        }
        Err((status, _, err_msg)) => {
            if !is_partial {
                let _ = send_ws_json(
                    socket,
                    &json!({
                        "type": "error",
                        "status": status.as_u16(),
                        "message": err_msg,
                    }),
                )
                .await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_wav_writes_valid_riff_header() {
        let pcm = vec![0u8; 640];
        let wav = encode_wav_pcm16_bytes(&pcm, 16_000);
        assert_eq!(wav.len(), 44 + 640);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 640);
    }

    #[test]
    fn segmenter_cuts_utterances_on_trailing_silence() {
        let mut seg = RealtimeSegmenter::new(16_000, 0.01, 200, 10.0);
        let silence_frame = vec![0u8; 640]; // 20ms
        let loud_sample = (0.25 * 32767.0) as i16;
        let loud_frame: Vec<u8> = (0..320).flat_map(|_| loud_sample.to_le_bytes()).collect();

        // Leading silence does not trigger speech
        for _ in 0..15 {
            assert!(seg.push(&silence_frame).is_empty());
        }
        // 20 frames (400ms) speech -> in_speech
        for _ in 0..20 {
            assert!(seg.push(&loud_frame).is_empty());
        }
        assert!(seg.current_speech().is_some());

        // 10 frames (200ms) silence -> emits 1 utterance
        let mut emitted = Vec::new();
        for _ in 0..10 {
            emitted.extend(seg.push(&silence_frame));
        }
        assert_eq!(emitted.len(), 1);
        // 10 preroll + 20 loud + 10 silence = 40 frames * 640B = 25600B
        assert_eq!(emitted[0].len(), 40 * 640);
        assert!(seg.current_speech().is_none());
    }

    #[test]
    fn ws_url_builders_format_endpoints_correctly() {
        assert_eq!(
            build_gemini_live_ws_url("https://generativelanguage.googleapis.com", "AIza123"),
            "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key=AIza123"
        );
        assert_eq!(
            build_deepgram_live_ws_url("https://api.deepgram.com/v1", "nova-3", 16_000, Some("vi")),
            "wss://api.deepgram.com/v1/listen?model=nova-3&encoding=linear16&sample_rate=16000&channels=1&interim_results=true&smart_format=true&language=vi"
        );
    }
}
