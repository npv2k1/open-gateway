//! Gateway Groups runtime registry and per-kind HTTP/WebSocket routing.

use crate::api_key::SharedApiKeySelector;
use crate::config::{GatewayConfig, GatewayGroupConfig, GatewayKind, LlmConfig, TaskGatewayConfig};
use crate::live_logs::LiveLogHub;
use crate::llm::types::openai_error_response;
use crate::llm::{
    gemini_model_and_action, handle_chat_completions_with, handle_decisions_with,
    handle_embeddings_with, handle_gemini_with, handle_jev_decide_with, handle_messages_with,
    handle_models_with, LlmRouter,
};
use crate::metrics::GatewayMetrics;
use crate::storage::Storage;
use crate::tasks::realtime::{execute_audio_stream_shorthand_with, RealtimeStreamQuery};
use crate::tasks::{
    execute_images_shorthand_with, execute_rerank_shorthand_with, execute_speech_shorthand_with,
    execute_transcription_shorthand_with, TaskGateway,
};
use crate::AppState;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{any, get, post};
use axum::Router;
use indexmap::IndexMap;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tracing::info;

/// Runtime services backing a single `[gateways.<id>]` group.
pub struct GatewayRuntime {
    pub id: String,
    pub config: GatewayGroupConfig,
    pub llm: Arc<LlmRouter>,
    pub tasks: Option<Arc<TaskGateway>>,
}

/// Registry of all configured gateway groups, plus fast lookup by default kind.
#[derive(Clone)]
pub struct GatewayRegistry {
    groups: Arc<IndexMap<String, Arc<GatewayRuntime>>>,
    defaults: Arc<HashMap<GatewayKind, String>>,
}

impl GatewayRegistry {
    pub fn empty() -> Self {
        Self {
            groups: Arc::new(IndexMap::new()),
            defaults: Arc::new(HashMap::new()),
        }
    }

    pub fn from_config(
        config: &GatewayConfig,
        api_key_selectors: &HashMap<String, SharedApiKeySelector>,
        storage: Arc<Storage>,
        metrics: Arc<GatewayMetrics>,
    ) -> Self {
        Self::from_config_with_logs(
            config,
            api_key_selectors,
            storage,
            metrics,
            Arc::new(LiveLogHub::new()),
        )
    }

    pub fn from_config_with_logs(
        config: &GatewayConfig,
        api_key_selectors: &HashMap<String, SharedApiKeySelector>,
        storage: Arc<Storage>,
        metrics: Arc<GatewayMetrics>,
        live_logs: Arc<LiveLogHub>,
    ) -> Self {
        let mut groups = IndexMap::new();
        for (id, group) in &config.gateways {
            let llm_cfg = LlmConfig::from_gateway_group(id, group, &config.llm);
            let llm = Arc::new(
                LlmRouter::new_for_gateway(
                    id.clone(),
                    llm_cfg,
                    api_key_selectors.clone(),
                    storage.clone(),
                    metrics.clone(),
                )
                .with_live_logs(live_logs.clone()),
            );
            let tasks = match group.kind {
                GatewayKind::Stt | GatewayKind::Tts | GatewayKind::Image | GatewayKind::Rerank => {
                    let task_cfg =
                        TaskGatewayConfig::from_gateway_group(id, group, &config.tasks);
                    Some(Arc::new(TaskGateway::new_for_gateway(
                        id.clone(),
                        group,
                        task_cfg,
                        llm.clone(),
                        api_key_selectors.clone(),
                        storage.clone(),
                        metrics.clone(),
                    )))
                }
                GatewayKind::Llm | GatewayKind::Embedding | GatewayKind::Decision => None,
            };
            groups.insert(
                id.clone(),
                Arc::new(GatewayRuntime {
                    id: id.clone(),
                    config: group.clone(),
                    llm,
                    tasks,
                }),
            );
        }

        let mut defaults = HashMap::new();
        for kind in [
            GatewayKind::Llm,
            GatewayKind::Embedding,
            GatewayKind::Decision,
            GatewayKind::Stt,
            GatewayKind::Tts,
            GatewayKind::Image,
            GatewayKind::Rerank,
        ] {
            if let Some((def_id, _)) = config.default_gateway_for_kind(kind) {
                defaults.insert(kind, def_id.to_string());
            }
        }

        let groups = Arc::new(groups);
        let weak_groups = Arc::downgrade(&groups);
        for rt in groups.values() {
            rt.llm.set_gateway_registry(weak_groups.clone());
        }

        Self {
            groups,
            defaults: Arc::new(defaults),
        }
    }

    pub fn get(&self, id: &str) -> Option<&Arc<GatewayRuntime>> {
        self.groups.get(id)
    }

    pub fn default_for_kind(&self, kind: GatewayKind) -> Option<&Arc<GatewayRuntime>> {
        let id = self.defaults.get(&kind)?;
        self.groups.get(id).filter(|rt| rt.config.enabled)
    }

    pub fn llm_for(&self, id: &str) -> Option<&Arc<LlmRouter>> {
        self.groups.get(id).map(|rt| &rt.llm)
    }

    pub fn llm_for_kind(&self, kind: GatewayKind) -> Option<&Arc<LlmRouter>> {
        self.default_for_kind(kind).map(|rt| &rt.llm)
    }

    pub fn tasks_for(&self, id: &str) -> Option<&Arc<TaskGateway>> {
        self.groups.get(id).and_then(|rt| rt.tasks.as_ref())
    }

    pub fn tasks_for_kind(&self, kind: GatewayKind) -> Option<&Arc<TaskGateway>> {
        self.default_for_kind(kind).and_then(|rt| rt.tasks.as_ref())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Arc<GatewayRuntime>)> {
        self.groups.iter()
    }
}

fn join_prefix(prefix: &str, suffix: &str) -> String {
    let base = if prefix == "/" {
        ""
    } else {
        prefix.trim_end_matches('/')
    };
    format!("{}{}", base, suffix)
}

fn resolve_llm<'a>(state: &'a AppState, gw_id: Option<&str>, kind: GatewayKind) -> &'a LlmRouter {
    if let Some(id) = gw_id {
        if let Some(llm) = state.gateways.llm_for(id) {
            return llm.as_ref();
        }
    }
    if let Some(llm) = state.gateways.llm_for_kind(kind) {
        return llm.as_ref();
    }
    state.llm.as_ref()
}

fn resolve_tasks<'a>(
    state: &'a AppState,
    gw_id: Option<&str>,
    kind: GatewayKind,
) -> Arc<TaskGateway> {
    if let Some(id) = gw_id {
        if let Some(tasks) = state.gateways.tasks_for(id) {
            return tasks.clone();
        }
    }
    if let Some(tasks) = state.gateways.tasks_for_kind(kind) {
        return tasks.clone();
    }
    state.tasks.clone()
}

async fn dispatch_chat_completions(
    state: AppState,
    gw_id: Option<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Llm);
    handle_chat_completions_with(llm, &state.master_access_token, headers, body).await
}

async fn dispatch_decision_chat_completions(
    state: AppState,
    gw_id: Option<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON body: {}", e),
            );
        }
    };
    let has_json_schema = parsed
        .get("response_format")
        .and_then(Value::as_object)
        .is_some_and(|rf| {
            rf.get("type").and_then(Value::as_str) == Some("json_schema")
                && rf.get("json_schema").is_some_and(Value::is_object)
        });
    if !has_json_schema {
        return openai_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "Decision gateway /chat/completions requires response_format with type \"json_schema\" and a json_schema object",
        );
    }
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Decision);
    handle_chat_completions_with(llm, &state.master_access_token, headers, body).await
}

async fn dispatch_messages(
    state: AppState,
    gw_id: Option<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Llm);
    handle_messages_with(llm, &state.master_access_token, headers, body).await
}

async fn dispatch_models(state: AppState, gw_id: Option<String>, headers: HeaderMap) -> Response {
    if let Some(id) = gw_id.as_deref() {
        if let Some(rt) = state.gateways.get(id) {
            if rt.config.kind == GatewayKind::Llm {
                return handle_models_with(&rt.llm, &state.master_access_token, headers).await;
            }
            return rt
                .llm
                .list_models_response(&headers, &state.master_access_token);
        }
    }
    let llm = resolve_llm(&state, None, GatewayKind::Llm);
    handle_models_with(llm, &state.master_access_token, headers).await
}

async fn dispatch_gemini(
    state: AppState,
    gw_id: Option<String>,
    model_action: String,
    request: Request,
) -> Response {
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Llm);
    handle_gemini_with(llm, &state, &model_action, request).await
}

async fn dispatch_embeddings(
    state: AppState,
    gw_id: Option<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Embedding);
    handle_embeddings_with(llm, &state.master_access_token, headers, body).await
}

async fn dispatch_decisions(
    state: AppState,
    gw_id: Option<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Decision);
    if let Ok(val) = serde_json::from_slice::<Value>(&body) {
        if val.get("questions").is_none() && val.get("options").is_some() {
            return handle_jev_decide_with(llm, &state.master_access_token, headers, body).await;
        }
    }
    handle_decisions_with(llm, &state.master_access_token, headers, body).await
}

async fn dispatch_jev_decide(
    state: AppState,
    gw_id: Option<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Decision);
    handle_jev_decide_with(llm, &state.master_access_token, headers, body).await
}

async fn dispatch_stt(
    state: AppState,
    gw_id: Option<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let tasks = resolve_tasks(&state, gw_id.as_deref(), GatewayKind::Stt);
    execute_transcription_shorthand_with(&tasks, &state, &headers, body).await
}

async fn dispatch_stt_stream(
    state: AppState,
    gw_id: Option<String>,
    query: RealtimeStreamQuery,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let tasks = resolve_tasks(&state, gw_id.as_deref(), GatewayKind::Stt);
    execute_audio_stream_shorthand_with(state, tasks, query, headers, ws)
}

async fn dispatch_tts(
    state: AppState,
    gw_id: Option<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let tasks = resolve_tasks(&state, gw_id.as_deref(), GatewayKind::Tts);
    execute_speech_shorthand_with(&tasks, &state, &headers, body).await
}

async fn dispatch_image(
    state: AppState,
    gw_id: Option<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let tasks = resolve_tasks(&state, gw_id.as_deref(), GatewayKind::Image);
    execute_images_shorthand_with(&tasks, &state, &headers, body).await
}

async fn dispatch_rerank(
    state: AppState,
    gw_id: Option<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let tasks = resolve_tasks(&state, gw_id.as_deref(), GatewayKind::Rerank);
    execute_rerank_shorthand_with(&tasks, &state, &headers, body).await
}

/// Mount all enabled Gateway Group endpoints + legacy `/v1/...` kind aliases.
pub fn add_gateway_routes(mut app: Router<AppState>, config: &GatewayConfig) -> Router<AppState> {
    if config.gateways.is_empty() {
        return app;
    }

    let mut registered: HashSet<String> = HashSet::new();

    for (id, group) in &config.gateways {
        if !group.enabled {
            continue;
        }
        let prefix = group.effective_path(id);
        let ingress = group.effective_ingress();
        info!(
            "  Gateway group '{}' ({}) at {}/*",
            id,
            group.kind.as_str(),
            prefix
        );

        let models_path = join_prefix(&prefix, "/models");
        if registered.insert(models_path.clone()) {
            let gid = id.clone();
            app = app.route(
                &models_path,
                get(move |State(state): State<AppState>, headers: HeaderMap| {
                    dispatch_models(state, Some(gid.clone()), headers)
                }),
            );
        }

        match group.kind {
            GatewayKind::Llm => {
                let chat_path = join_prefix(&prefix, "/chat/completions");
                if registered.insert(chat_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &chat_path,
                        post(
                            move |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                                dispatch_chat_completions(state, Some(gid.clone()), headers, body)
                            },
                        ),
                    );
                }

                if ingress.iter().any(|i| i == "anthropic") {
                    let msg_path = join_prefix(&prefix, "/messages");
                    if registered.insert(msg_path.clone()) {
                        let gid = id.clone();
                        app = app.route(
                            &msg_path,
                            post(
                                move |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                                    dispatch_messages(state, Some(gid.clone()), headers, body)
                                },
                            ),
                        );
                    }
                }

                let gem_path = join_prefix(&prefix, "/models/:model_action");
                if registered.insert(gem_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &gem_path,
                        any(
                            move |State(state): State<AppState>, Path(model_action): Path<String>, req: Request| {
                                dispatch_gemini(state, Some(gid.clone()), model_action, req)
                            },
                        ),
                    );
                }
            }
            GatewayKind::Embedding => {
                let emb_path = join_prefix(&prefix, "/embeddings");
                if registered.insert(emb_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &emb_path,
                        post(
                            move |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                                dispatch_embeddings(state, Some(gid.clone()), headers, body)
                            },
                        ),
                    );
                }
            }
            GatewayKind::Decision => {
                let chat_path = join_prefix(&prefix, "/chat/completions");
                if registered.insert(chat_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &chat_path,
                        post(
                            move |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                                dispatch_decision_chat_completions(
                                    state,
                                    Some(gid.clone()),
                                    headers,
                                    body,
                                )
                            },
                        ),
                    );
                }

                let dec_path = join_prefix(&prefix, "/decisions");
                if registered.insert(dec_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &dec_path,
                        post(
                            move |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                                dispatch_decisions(state, Some(gid.clone()), headers, body)
                            },
                        ),
                    );
                }

                let jev_path = join_prefix(&prefix, "/jev/decide");
                if registered.insert(jev_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &jev_path,
                        post(
                            move |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                                dispatch_jev_decide(state, Some(gid.clone()), headers, body)
                            },
                        ),
                    );
                }
            }
            GatewayKind::Stt => {
                let stt_path = join_prefix(&prefix, "/audio/transcriptions");
                if registered.insert(stt_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &stt_path,
                        post(
                            move |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                                dispatch_stt(state, Some(gid.clone()), headers, body)
                            },
                        ),
                    );
                }

                let stream_path = join_prefix(&prefix, "/audio/stream");
                if registered.insert(stream_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &stream_path,
                        get(
                            move |State(state): State<AppState>,
                                  Query(query): Query<RealtimeStreamQuery>,
                                  headers: HeaderMap,
                                  ws: WebSocketUpgrade| async move {
                                dispatch_stt_stream(state, Some(gid.clone()), query, headers, ws)
                                    .await
                            },
                        ),
                    );
                }
            }
            GatewayKind::Tts => {
                let tts_path = join_prefix(&prefix, "/audio/speech");
                if registered.insert(tts_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &tts_path,
                        post(
                            move |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                                dispatch_tts(state, Some(gid.clone()), headers, body)
                            },
                        ),
                    );
                }
            }
            GatewayKind::Image => {
                let img_path = join_prefix(&prefix, "/images/generations");
                if registered.insert(img_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &img_path,
                        post(
                            move |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                                dispatch_image(state, Some(gid.clone()), headers, body)
                            },
                        ),
                    );
                }
            }
            GatewayKind::Rerank => {
                let rerank_path = join_prefix(&prefix, "/rerank");
                if registered.insert(rerank_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &rerank_path,
                        post(
                            move |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                                dispatch_rerank(state, Some(gid.clone()), headers, body)
                            },
                        ),
                    );
                }
            }
        }
    }

    // Legacy `/v1/...` aliases dispatched by path to each kind's default gateway group.
    let v1 = config.llm.base_path();
    let v1_models = join_prefix(&v1, "/models");
    if registered.insert(v1_models.clone()) {
        app = app.route(
            &v1_models,
            get(|State(state): State<AppState>, headers: HeaderMap| {
                dispatch_models(state, None, headers)
            }),
        );
    }

    let v1_gem = join_prefix(&v1, "/models/:model_action");
    if registered.insert(v1_gem.clone()) {
        app = app.route(
            &v1_gem,
            any(
                |State(state): State<AppState>, Path(model_action): Path<String>, req: Request| {
                    dispatch_gemini(state, None, model_action, req)
                },
            ),
        );
    }

    let v1_chat = join_prefix(&v1, "/chat/completions");
    if registered.insert(v1_chat.clone()) {
        app = app.route(
            &v1_chat,
            post(
                |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                    dispatch_chat_completions(state, None, headers, body)
                },
            ),
        );
    }

    let v1_msg = join_prefix(&v1, "/messages");
    if registered.insert(v1_msg.clone()) {
        app = app.route(
            &v1_msg,
            post(
                |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                    dispatch_messages(state, None, headers, body)
                },
            ),
        );
    }

    let v1_emb = join_prefix(&v1, "/embeddings");
    if registered.insert(v1_emb.clone()) {
        app = app.route(
            &v1_emb,
            post(
                |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                    dispatch_embeddings(state, None, headers, body)
                },
            ),
        );
    }

    let v1_dec = join_prefix(&v1, "/decisions");
    if registered.insert(v1_dec.clone()) {
        app = app.route(
            &v1_dec,
            post(
                |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                    dispatch_decisions(state, None, headers, body)
                },
            ),
        );
    }

    for jev_suffix in ["/jev/decide", "/systemone"] {
        let p = join_prefix(&v1, jev_suffix);
        if registered.insert(p.clone()) {
            app = app.route(
                &p,
                post(
                    |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                        dispatch_jev_decide(state, None, headers, body)
                    },
                ),
            );
        }
    }

    let v1_stt = join_prefix(&v1, "/audio/transcriptions");
    if registered.insert(v1_stt.clone()) {
        app = app.route(
            &v1_stt,
            post(
                |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                    dispatch_stt(state, None, headers, body)
                },
            ),
        );
    }

    let v1_stream = join_prefix(&v1, "/audio/stream");
    if registered.insert(v1_stream.clone()) {
        app = app.route(
            &v1_stream,
            get(
                |State(state): State<AppState>,
                 Query(query): Query<RealtimeStreamQuery>,
                 headers: HeaderMap,
                 ws: WebSocketUpgrade| async move {
                    dispatch_stt_stream(state, None, query, headers, ws).await
                },
            ),
        );
    }

    let v1_tts = join_prefix(&v1, "/audio/speech");
    if registered.insert(v1_tts.clone()) {
        app = app.route(
            &v1_tts,
            post(
                |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                    dispatch_tts(state, None, headers, body)
                },
            ),
        );
    }

    let v1_img = join_prefix(&v1, "/images/generations");
    if registered.insert(v1_img.clone()) {
        app = app.route(
            &v1_img,
            post(
                |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                    dispatch_image(state, None, headers, body)
                },
            ),
        );
    }

    let v1_rerank = join_prefix(&v1, "/rerank");
    if registered.insert(v1_rerank.clone()) {
        app = app.route(
            &v1_rerank,
            post(
                |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                    dispatch_rerank(state, None, headers, body)
                },
            ),
        );
    }

    app
}

fn matches_gemini_action(prefix: &str, path: &str) -> bool {
    let models_prefix = join_prefix(prefix, "/models/");
    path.strip_prefix(&models_prefix).is_some_and(|segment| {
        !segment.contains('/')
            && percent_encoding::percent_decode_str(segment)
                .decode_utf8()
                .is_ok_and(|decoded| gemini_model_and_action(&decoded).is_some())
    })
}

/// Returns `true` when `path` matches any enabled Gateway Group route or legacy `/v1/...` alias.
pub fn is_gateway_path(config: &GatewayConfig, path: &str) -> bool {
    if config.gateways.is_empty() {
        return false;
    }

    for (id, group) in &config.gateways {
        if !group.enabled {
            continue;
        }
        let prefix = group.effective_path(id);
        if path == join_prefix(&prefix, "/models") {
            return true;
        }
        let matched = match group.kind {
            GatewayKind::Llm => {
                path == join_prefix(&prefix, "/chat/completions")
                    || (group.effective_ingress().iter().any(|i| i == "anthropic")
                        && path == join_prefix(&prefix, "/messages"))
                    || matches_gemini_action(&prefix, path)
            }
            GatewayKind::Embedding => path == join_prefix(&prefix, "/embeddings"),
            GatewayKind::Decision => {
                path == join_prefix(&prefix, "/chat/completions")
                    || path == join_prefix(&prefix, "/decisions")
                    || path == join_prefix(&prefix, "/jev/decide")
            }
            GatewayKind::Stt => {
                path == join_prefix(&prefix, "/audio/transcriptions")
                    || path == join_prefix(&prefix, "/audio/stream")
            }
            GatewayKind::Tts => path == join_prefix(&prefix, "/audio/speech"),
            GatewayKind::Image => path == join_prefix(&prefix, "/images/generations"),
            GatewayKind::Rerank => path == join_prefix(&prefix, "/rerank"),
        };
        if matched {
            return true;
        }
    }

    let v1 = config.llm.base_path();
    path == join_prefix(&v1, "/models")
        || path == join_prefix(&v1, "/chat/completions")
        || path == join_prefix(&v1, "/messages")
        || path == join_prefix(&v1, "/embeddings")
        || path == join_prefix(&v1, "/decisions")
        || path == join_prefix(&v1, "/jev/decide")
        || path == join_prefix(&v1, "/systemone")
        || path == join_prefix(&v1, "/audio/transcriptions")
        || path == join_prefix(&v1, "/audio/stream")
        || path == join_prefix(&v1, "/audio/speech")
        || path == join_prefix(&v1, "/images/generations")
        || path == join_prefix(&v1, "/rerank")
        || matches_gemini_action(&v1, path)
}
