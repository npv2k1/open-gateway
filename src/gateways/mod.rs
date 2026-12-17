//! Gateway Groups runtime registry and per-kind HTTP/WebSocket routing.

use crate::api_key::SharedApiKeySelector;
use crate::config::{
    GatewayConfig, GatewayGroupConfig, GatewayKind, LiveGatewayConfig, LlmConfig, TaskGatewayConfig,
};
use crate::live::routes::{dispatch_live_ws, dispatch_realtime_ws, LiveWsQuery};
use crate::live::LiveSessionTracker;
use crate::live_logs::LiveLogHub;
use crate::llm::types::openai_error_response;
use crate::llm::{
    gemini_model_and_action, handle_chat_completions_with_path, handle_decisions_with_path,
    handle_embeddings_with_path, handle_gemini_with, handle_messages_with_path, handle_models_with,
    LlmRouter,
};
use crate::metrics::GatewayMetrics;
use crate::storage::Storage;
use crate::tasks::realtime::{
    execute_audio_stream_shorthand_with, upgrade_realtime_stream, RealtimeStreamQuery,
};
use crate::tasks::{
    execute_images_shorthand_with_path, execute_rerank_shorthand_with_path,
    execute_speech_shorthand_with_path, execute_transcription_shorthand_with_path, TaskGateway,
};
use crate::AppState;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header::HeaderValue, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tracing::{info, warn};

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
    live_tracker: Arc<LiveSessionTracker>,
}

pub(crate) struct GatewayServices {
    pub hosts: crate::hosts::Hosts,
    pub capture: Arc<crate::capture::CaptureService>,
    pub oauth: Option<Arc<crate::oauth::OAuthManager>>,
    pub mcp: Arc<crate::mcp::McpGateway>,
}

impl GatewayRegistry {
    pub fn empty() -> Self {
        Self {
            groups: Arc::new(IndexMap::new()),
            defaults: Arc::new(HashMap::new()),
            live_tracker: Arc::new(LiveSessionTracker::new(LiveGatewayConfig::default())),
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
        let capture = crate::capture::CaptureService::new(
            config.capture.clone(),
            storage.clone(),
            metrics.clone(),
        );
        Self::from_config_with_capture(
            config,
            api_key_selectors,
            storage,
            metrics,
            live_logs,
            capture,
        )
    }

    pub fn from_config_with_capture(
        config: &GatewayConfig,
        api_key_selectors: &HashMap<String, SharedApiKeySelector>,
        storage: Arc<Storage>,
        metrics: Arc<GatewayMetrics>,
        live_logs: Arc<LiveLogHub>,
        capture: Arc<crate::capture::CaptureService>,
    ) -> Self {
        Self::from_config_full(
            config,
            api_key_selectors,
            storage,
            metrics,
            live_logs,
            capture,
            None,
        )
    }

    pub fn from_config_full(
        config: &GatewayConfig,
        api_key_selectors: &HashMap<String, SharedApiKeySelector>,
        storage: Arc<Storage>,
        metrics: Arc<GatewayMetrics>,
        live_logs: Arc<LiveLogHub>,
        capture: Arc<crate::capture::CaptureService>,
        oauth: Option<Arc<crate::oauth::OAuthManager>>,
    ) -> Self {
        let mcp = crate::mcp::McpGateway::new(config.mcp.clone(), api_key_selectors.clone());
        let mcp = Arc::new(if let Some(manager) = &oauth {
            mcp.with_oauth(manager.clone())
        } else {
            mcp
        });
        let mut hosts = crate::hosts::Hosts::default();
        hosts.reconcile(config, &storage);
        Self::from_config_with_services(
            config,
            api_key_selectors,
            storage,
            metrics,
            live_logs,
            GatewayServices {
                hosts,
                capture,
                oauth,
                mcp,
            },
        )
    }

    pub(crate) fn from_config_with_services(
        config: &GatewayConfig,
        api_key_selectors: &HashMap<String, SharedApiKeySelector>,
        storage: Arc<Storage>,
        metrics: Arc<GatewayMetrics>,
        live_logs: Arc<LiveLogHub>,
        services: GatewayServices,
    ) -> Self {
        let GatewayServices {
            hosts,
            capture,
            oauth,
            mcp,
        } = services;
        let mut groups = IndexMap::new();
        for (id, group) in &config.gateways {
            let llm_cfg = LlmConfig::from_gateway_group(id, group, &config.llm);
            let mut llm_router = LlmRouter::new_for_gateway(
                id.clone(),
                llm_cfg,
                api_key_selectors.clone(),
                storage.clone(),
                metrics.clone(),
            )
            .with_hosts(hosts.clone())
            .with_live_logs(live_logs.clone())
            .with_capture(capture.clone())
            .with_combo_policies(group)
            .with_mcp(mcp.clone(), Some(group));
            if let Some(ref oauth_mgr) = oauth {
                llm_router = llm_router.with_oauth(oauth_mgr.clone());
            }
            let llm = Arc::new(llm_router);
            let tasks = match group.kind {
                GatewayKind::Stt | GatewayKind::Tts | GatewayKind::Image | GatewayKind::Rerank => {
                    let task_cfg = TaskGatewayConfig::from_gateway_group(id, group, &config.tasks);
                    let mut tg = TaskGateway::new_for_gateway(
                        id.clone(),
                        group,
                        task_cfg,
                        llm.clone(),
                        api_key_selectors.clone(),
                        storage.clone(),
                        metrics.clone(),
                    )
                    .with_capture(capture.clone());
                    if let Some(ref oauth_mgr) = oauth {
                        tg = tg.with_oauth(oauth_mgr.clone());
                    }
                    Some(Arc::new(tg))
                }
                GatewayKind::Llm
                | GatewayKind::Embedding
                | GatewayKind::Decision
                | GatewayKind::Live => None,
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
            GatewayKind::Live,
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
            live_tracker: Arc::new(LiveSessionTracker::new(config.live.clone())),
        }
    }

    pub fn live_tracker(&self) -> &Arc<LiveSessionTracker> {
        &self.live_tracker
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

fn resolve_tasks(state: &AppState, gw_id: Option<&str>, kind: GatewayKind) -> Arc<TaskGateway> {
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

fn uri_path_and_query(uri: &axum::http::Uri) -> &str {
    uri.path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or_else(|| uri.path())
}

async fn dispatch_chat_completions(
    state: AppState,
    gw_id: Option<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Llm);
    handle_chat_completions_with_path(
        llm,
        &state.master_access_token,
        Some(uri_path_and_query(&uri)),
        headers,
        body,
    )
    .await
}

static LAST_DECISION_DEPRECATION_WARN_SECS: AtomicU64 = AtomicU64::new(0);

fn attach_decision_deprecation_headers(
    headers: &mut HeaderMap,
    state: &AppState,
    legacy_path: &str,
) {
    let successor = state
        .gateways
        .default_for_kind(GatewayKind::Decision)
        .map(|rt| join_prefix(&rt.config.effective_path(&rt.id), "/decisions"))
        .unwrap_or_else(|| "/decision/v1/decisions".to_string());
    headers.insert("Deprecation", HeaderValue::from_static("true"));
    if let Ok(link_val) =
        HeaderValue::from_str(&format!("<{successor}>; rel=\"successor-version\""))
    {
        headers.insert("Link", link_val);
    }

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let last = LAST_DECISION_DEPRECATION_WARN_SECS.load(Ordering::Relaxed);
    if now_secs.saturating_sub(last) >= 60
        && LAST_DECISION_DEPRECATION_WARN_SECS
            .compare_exchange(last, now_secs, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        warn!(
            legacy_path,
            successor,
            "Deprecated decision endpoint called; migrate callers to canonical /decisions"
        );
    }
}

async fn dispatch_messages(
    state: AppState,
    gw_id: Option<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Llm);
    handle_messages_with_path(
        llm,
        &state.master_access_token,
        Some(uri_path_and_query(&uri)),
        headers,
        body,
    )
    .await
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

async fn dispatch_interactions_create(
    state: AppState,
    gw_id: Option<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Llm);
    crate::llm::interactions::handle_native_create(llm, &headers, &state.master_access_token, body)
        .await
}

async fn dispatch_interactions_get(
    state: AppState,
    gw_id: Option<String>,
    id: String,
    headers: HeaderMap,
) -> Response {
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Llm);
    crate::llm::interactions::handle_native_get_or_cancel(
        llm,
        &headers,
        &state.master_access_token,
        &id,
        false,
    )
    .await
}

async fn dispatch_interactions_cancel(
    state: AppState,
    gw_id: Option<String>,
    id_action: String,
    headers: HeaderMap,
) -> Response {
    let Some(id) = id_action.strip_suffix(":cancel") else {
        return (
            axum::http::StatusCode::NOT_FOUND,
            "Unsupported interaction action; expected '{id}:cancel'",
        )
            .into_response();
    };
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Llm);
    crate::llm::interactions::handle_native_get_or_cancel(
        llm,
        &headers,
        &state.master_access_token,
        id,
        true,
    )
    .await
}

async fn dispatch_embeddings(
    state: AppState,
    gw_id: Option<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Embedding);
    handle_embeddings_with_path(
        llm,
        &state.master_access_token,
        Some(uri_path_and_query(&uri)),
        headers,
        body,
    )
    .await
}

async fn dispatch_decisions(
    state: AppState,
    gw_id: Option<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let is_legacy = gw_id.is_none();
    let llm = resolve_llm(&state, gw_id.as_deref(), GatewayKind::Decision);
    let mut resp = handle_decisions_with_path(
        llm,
        &state.master_access_token,
        Some(uri_path_and_query(&uri)),
        headers,
        body,
    )
    .await;
    if is_legacy {
        attach_decision_deprecation_headers(resp.headers_mut(), &state, "/v1/decisions");
    }
    resp
}

async fn dispatch_legacy_decision_alias(
    state: AppState,
    legacy_path: &'static str,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let llm = resolve_llm(&state, None, GatewayKind::Decision);
    let mut resp = handle_decisions_with_path(
        llm,
        &state.master_access_token,
        Some(uri_path_and_query(&uri)),
        headers,
        body,
    )
    .await;
    attach_decision_deprecation_headers(resp.headers_mut(), &state, legacy_path);
    resp
}

async fn dispatch_stt(
    state: AppState,
    gw_id: Option<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let tasks = resolve_tasks(&state, gw_id.as_deref(), GatewayKind::Stt);
    execute_transcription_shorthand_with_path(
        &tasks,
        &state,
        Some(uri_path_and_query(&uri)),
        &headers,
        body,
    )
    .await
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
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let tasks = resolve_tasks(&state, gw_id.as_deref(), GatewayKind::Tts);
    execute_speech_shorthand_with_path(
        &tasks,
        &state,
        Some(uri_path_and_query(&uri)),
        &headers,
        body,
    )
    .await
}

async fn dispatch_image(
    state: AppState,
    gw_id: Option<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let tasks = resolve_tasks(&state, gw_id.as_deref(), GatewayKind::Image);
    execute_images_shorthand_with_path(
        &tasks,
        &state,
        Some(uri_path_and_query(&uri)),
        &headers,
        body,
    )
    .await
}

async fn dispatch_rerank(
    state: AppState,
    gw_id: Option<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let tasks = resolve_tasks(&state, gw_id.as_deref(), GatewayKind::Rerank);
    execute_rerank_shorthand_with_path(
        &tasks,
        &state,
        Some(uri_path_and_query(&uri)),
        &headers,
        body,
    )
    .await
}

#[derive(Deserialize)]
struct LegacyTaskQuery {
    raw: Option<bool>,
}

fn attach_task_deprecation_headers(headers: &mut HeaderMap, successor: Option<&str>) {
    headers.insert("Deprecation", HeaderValue::from_static("true"));
    if let Some(target) = successor {
        if let Ok(link_val) =
            HeaderValue::from_str(&format!("<{}>; rel=\"successor-version\"", target))
        {
            headers.insert("Link", link_val);
        }
    }
}

fn canonical_successor_for_group(id: &str, group: &GatewayGroupConfig) -> String {
    let prefix = group.effective_path(id);
    match group.kind {
        GatewayKind::Llm => join_prefix(&prefix, "/chat/completions"),
        GatewayKind::Embedding => join_prefix(&prefix, "/embeddings"),
        GatewayKind::Decision => join_prefix(&prefix, "/decisions"),
        GatewayKind::Stt => join_prefix(&prefix, "/audio/transcriptions"),
        GatewayKind::Tts => join_prefix(&prefix, "/audio/speech"),
        GatewayKind::Image => join_prefix(&prefix, "/images/generations"),
        GatewayKind::Rerank => join_prefix(&prefix, "/rerank"),
        GatewayKind::Live => join_prefix(&prefix, "/realtime"),
    }
}

async fn dispatch_legacy_tasks_list(state: AppState, headers: HeaderMap) -> Response {
    let auth_llm = resolve_llm(&state, None, GatewayKind::Llm);
    if let Err((status, err_type, msg)) =
        auth_llm.authenticate(&headers, &state.master_access_token)
    {
        let mut resp = openai_error_response(status, err_type, &msg);
        attach_task_deprecation_headers(resp.headers_mut(), None);
        return resp;
    }

    let mut items: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for (gid, rt) in state.gateways.iter() {
        if !rt.config.enabled || rt.config.kind == GatewayKind::Llm {
            continue;
        }
        if let Some(ref tasks) = rt.tasks {
            for p in &tasks.config().pipelines {
                if p.enabled && seen.insert(p.id.clone()) {
                    items.push(json!({
                        "id": p.id,
                        "task_type": p.task_type,
                        "description": p.description,
                        "strategy": p.strategy,
                        "input_schema": p.input_schema,
                        "output_schema": p.output_schema,
                        "targets_count": p.targets.iter().filter(|t| t.enabled).count(),
                        "gateway": gid,
                    }));
                }
            }
        } else {
            for c in &rt.config.combos {
                if c.enabled && seen.insert(c.id.clone()) {
                    items.push(json!({
                        "id": c.id,
                        "task_type": rt.config.kind.as_str(),
                        "description": c.description,
                        "strategy": c.strategy,
                        "targets_count": c.targets.iter().filter(|t| t.enabled).count(),
                        "gateway": gid,
                    }));
                }
            }
        }
    }

    for p in &state.config.tasks.pipelines {
        if p.enabled && seen.insert(p.id.clone()) {
            items.push(json!({
                "id": p.id,
                "task_type": p.task_type,
                "description": p.description,
                "strategy": p.strategy,
                "input_schema": p.input_schema,
                "output_schema": p.output_schema,
                "targets_count": p.targets.iter().filter(|t| t.enabled).count(),
            }));
        }
    }

    let mut resp = Json(json!({ "tasks": items })).into_response();
    attach_task_deprecation_headers(resp.headers_mut(), None);
    resp
}

fn find_non_llm_group_for_task<'a>(
    state: &'a AppState,
    task_id: &str,
) -> Option<&'a Arc<GatewayRuntime>> {
    for (_, rt) in state.gateways.iter() {
        if !rt.config.enabled || rt.config.kind == GatewayKind::Llm {
            continue;
        }
        if let Some(ref tasks) = rt.tasks {
            if tasks.find_pipeline(task_id).is_some() {
                return Some(rt);
            }
        }
        if rt
            .config
            .combos
            .iter()
            .any(|c| c.enabled && (c.id == task_id || c.aliases.iter().any(|a| a == task_id)))
        {
            return Some(rt);
        }
    }
    None
}

async fn dispatch_legacy_task_run(
    state: AppState,
    task_id: String,
    uri: axum::http::Uri,
    q: LegacyTaskQuery,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let ingress_path = uri_path_and_query(&uri);
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            let mut resp = openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("Invalid JSON task body: {}", e),
            );
            attach_task_deprecation_headers(resp.headers_mut(), None);
            return resp;
        }
    };
    let accept_raw = headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .map(|a| a.contains("audio/") || a.contains("image/") || a.contains("octet-stream"))
        .unwrap_or(false);
    let want_raw = q.raw.unwrap_or(false) || accept_raw;

    if let Some(rt) = find_non_llm_group_for_task(&state, &task_id) {
        let successor = canonical_successor_for_group(&rt.id, &rt.config);
        let mut resp = if let Some(ref tasks) = rt.tasks {
            tasks
                .execute_task_with_path(
                    &task_id,
                    Some(ingress_path),
                    &headers,
                    &state,
                    parsed,
                    want_raw,
                )
                .await
        } else {
            let mut body_val = parsed;
            if let Some(obj) = body_val.as_object_mut() {
                let needs_model = obj
                    .get("model")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().is_empty())
                    .unwrap_or(true);
                if needs_model {
                    obj.insert("model".to_string(), json!(task_id));
                }
            }
            let payload_bytes =
                axum::body::Bytes::from(serde_json::to_vec(&body_val).unwrap_or_default());
            match rt.config.kind {
                GatewayKind::Decision => {
                    handle_decisions_with_path(
                        &rt.llm,
                        &state.master_access_token,
                        Some(ingress_path),
                        headers,
                        payload_bytes,
                    )
                    .await
                }
                GatewayKind::Embedding => {
                    handle_embeddings_with_path(
                        &rt.llm,
                        &state.master_access_token,
                        Some(ingress_path),
                        headers,
                        payload_bytes,
                    )
                    .await
                }
                _ => openai_error_response(
                    StatusCode::NOT_FOUND,
                    "invalid_request_error",
                    &format!("Unknown or disabled task pipeline '{}'", task_id),
                ),
            }
        };
        attach_task_deprecation_headers(resp.headers_mut(), Some(&successor));
        return resp;
    }

    let mut resp = state
        .tasks
        .execute_task_with_path(
            &task_id,
            Some(ingress_path),
            &headers,
            &state,
            parsed,
            want_raw,
        )
        .await;
    attach_task_deprecation_headers(resp.headers_mut(), None);
    resp
}

async fn dispatch_legacy_task_stream(
    state: AppState,
    task_id: String,
    query: RealtimeStreamQuery,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let tasks = state
        .gateways
        .iter()
        .find_map(|(_, rt)| {
            if rt.config.enabled && rt.config.kind != GatewayKind::Llm {
                if let Some(ref tg) = rt.tasks {
                    if tg.find_pipeline(&task_id).is_some() {
                        return Some(tg.clone());
                    }
                }
            }
            None
        })
        .unwrap_or_else(|| state.tasks.clone());
    upgrade_realtime_stream(state, tasks, task_id, query, headers, ws)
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
                app = crate::llm::responses::mount(
                    app,
                    &mut registered,
                    &join_prefix(&prefix, "/responses"),
                    Some(id.clone()),
                );
                let chat_path = join_prefix(&prefix, "/chat/completions");
                if registered.insert(chat_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &chat_path,
                        post(
                            move |State(state): State<AppState>,
                                  uri: axum::http::Uri,
                                  headers: HeaderMap,
                                  body: axum::body::Bytes| {
                                dispatch_chat_completions(
                                    state,
                                    Some(gid.clone()),
                                    uri,
                                    headers,
                                    body,
                                )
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
                                move |State(state): State<AppState>,
                                      uri: axum::http::Uri,
                                      headers: HeaderMap,
                                      body: axum::body::Bytes| {
                                    dispatch_messages(state, Some(gid.clone()), uri, headers, body)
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
                            move |State(state): State<AppState>,
                                  Path(model_action): Path<String>,
                                  req: Request| {
                                dispatch_gemini(state, Some(gid.clone()), model_action, req)
                            },
                        ),
                    );
                }

                let int_base = join_prefix(&prefix, "/v1beta/interactions");
                if registered.insert(int_base.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &int_base,
                        post(
                            move |State(state): State<AppState>,
                                  headers: HeaderMap,
                                  body: axum::body::Bytes| {
                                dispatch_interactions_create(
                                    state,
                                    Some(gid.clone()),
                                    headers,
                                    body,
                                )
                            },
                        ),
                    );
                }
                let int_item = join_prefix(&prefix, "/v1beta/interactions/:id");
                if registered.insert(int_item.clone()) {
                    let gid_get = id.clone();
                    let gid_post = id.clone();
                    app = app.route(
                        &int_item,
                        get(
                            move |State(state): State<AppState>,
                                  Path(interaction_id): Path<String>,
                                  headers: HeaderMap| {
                                dispatch_interactions_get(
                                    state,
                                    Some(gid_get.clone()),
                                    interaction_id,
                                    headers,
                                )
                            },
                        )
                        .post(
                            move |State(state): State<AppState>,
                                  Path(id_action): Path<String>,
                                  headers: HeaderMap| {
                                dispatch_interactions_cancel(
                                    state,
                                    Some(gid_post.clone()),
                                    id_action,
                                    headers,
                                )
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
                            move |State(state): State<AppState>,
                                  uri: axum::http::Uri,
                                  headers: HeaderMap,
                                  body: axum::body::Bytes| {
                                dispatch_embeddings(state, Some(gid.clone()), uri, headers, body)
                            },
                        ),
                    );
                }
            }
            GatewayKind::Decision => {
                let dec_path = join_prefix(&prefix, "/decisions");
                if registered.insert(dec_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &dec_path,
                        post(
                            move |State(state): State<AppState>,
                                  uri: axum::http::Uri,
                                  headers: HeaderMap,
                                  body: axum::body::Bytes| {
                                dispatch_decisions(state, Some(gid.clone()), uri, headers, body)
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
                            move |State(state): State<AppState>,
                                  uri: axum::http::Uri,
                                  headers: HeaderMap,
                                  body: axum::body::Bytes| {
                                dispatch_stt(state, Some(gid.clone()), uri, headers, body)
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
                            move |State(state): State<AppState>,
                                  uri: axum::http::Uri,
                                  headers: HeaderMap,
                                  body: axum::body::Bytes| {
                                dispatch_tts(state, Some(gid.clone()), uri, headers, body)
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
                            move |State(state): State<AppState>,
                                  uri: axum::http::Uri,
                                  headers: HeaderMap,
                                  body: axum::body::Bytes| {
                                dispatch_image(state, Some(gid.clone()), uri, headers, body)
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
                            move |State(state): State<AppState>,
                                  uri: axum::http::Uri,
                                  headers: HeaderMap,
                                  body: axum::body::Bytes| {
                                dispatch_rerank(state, Some(gid.clone()), uri, headers, body)
                            },
                        ),
                    );
                }
            }
            GatewayKind::Live => {
                let bidi_path = join_prefix(
                    &prefix,
                    "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent",
                );
                if registered.insert(bidi_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &bidi_path,
                        get(
                            move |State(state): State<AppState>,
                                  Query(query): Query<LiveWsQuery>,
                                  headers: HeaderMap,
                                  ws: WebSocketUpgrade| async move {
                                dispatch_live_ws(state, Some(gid.clone()), query, headers, ws).await
                            },
                        ),
                    );
                }
                let rt_path = join_prefix(&prefix, "/realtime");
                if registered.insert(rt_path.clone()) {
                    let gid = id.clone();
                    app = app.route(
                        &rt_path,
                        get(
                            move |State(state): State<AppState>,
                                  Query(query): Query<LiveWsQuery>,
                                  headers: HeaderMap,
                                  ws: WebSocketUpgrade| async move {
                                dispatch_realtime_ws(state, Some(gid.clone()), query, headers, ws)
                                    .await
                            },
                        ),
                    );
                }
            }
        }
    }

    // Legacy `/v1/...` aliases dispatched by path to each kind's default gateway group.
    let v1 = config.llm.base_path();
    for path in [join_prefix(&v1, "/responses"), "/v1/responses".to_owned()] {
        app = crate::llm::responses::mount(app, &mut registered, &path, None);
    }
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

    for int_root in [
        join_prefix(&v1, "/v1beta/interactions"),
        "/v1beta/interactions".to_string(),
    ] {
        if registered.insert(int_root.clone()) {
            app = app.route(
                &int_root,
                post(
                    |State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes| {
                        dispatch_interactions_create(state, None, headers, body)
                    },
                ),
            );
        }
        let int_item = format!("{int_root}/:id");
        if registered.insert(int_item.clone()) {
            app = app.route(
                &int_item,
                get(
                    |State(state): State<AppState>,
                     Path(interaction_id): Path<String>,
                     headers: HeaderMap| {
                        dispatch_interactions_get(state, None, interaction_id, headers)
                    },
                )
                .post(
                    |State(state): State<AppState>,
                     Path(id_action): Path<String>,
                     headers: HeaderMap| {
                        dispatch_interactions_cancel(state, None, id_action, headers)
                    },
                ),
            );
        }
    }

    let v1_chat = join_prefix(&v1, "/chat/completions");
    if registered.insert(v1_chat.clone()) {
        app = app.route(
            &v1_chat,
            post(
                |State(state): State<AppState>,
                 uri: axum::http::Uri,
                 headers: HeaderMap,
                 body: axum::body::Bytes| {
                    dispatch_chat_completions(state, None, uri, headers, body)
                },
            ),
        );
    }

    let v1_msg = join_prefix(&v1, "/messages");
    if registered.insert(v1_msg.clone()) {
        app = app.route(
            &v1_msg,
            post(
                |State(state): State<AppState>,
                 uri: axum::http::Uri,
                 headers: HeaderMap,
                 body: axum::body::Bytes| {
                    dispatch_messages(state, None, uri, headers, body)
                },
            ),
        );
    }

    let v1_emb = join_prefix(&v1, "/embeddings");
    if registered.insert(v1_emb.clone()) {
        app = app.route(
            &v1_emb,
            post(
                |State(state): State<AppState>,
                 uri: axum::http::Uri,
                 headers: HeaderMap,
                 body: axum::body::Bytes| {
                    dispatch_embeddings(state, None, uri, headers, body)
                },
            ),
        );
    }

    let v1_dec = join_prefix(&v1, "/decisions");
    if registered.insert(v1_dec.clone()) {
        app = app.route(
            &v1_dec,
            post(
                |State(state): State<AppState>,
                 uri: axum::http::Uri,
                 headers: HeaderMap,
                 body: axum::body::Bytes| {
                    dispatch_decisions(state, None, uri, headers, body)
                },
            ),
        );
    }

    for jev_suffix in ["/jev/decide", "/systemone"] {
        let p = join_prefix(&v1, jev_suffix);
        if registered.insert(p.clone()) {
            let legacy_label = if jev_suffix == "/jev/decide" {
                "/v1/jev/decide"
            } else {
                "/v1/systemone"
            };
            app = app.route(
                &p,
                post(
                    move |State(state): State<AppState>,
                          uri: axum::http::Uri,
                          headers: HeaderMap,
                          body: axum::body::Bytes| {
                        dispatch_legacy_decision_alias(state, legacy_label, uri, headers, body)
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
                |State(state): State<AppState>,
                 uri: axum::http::Uri,
                 headers: HeaderMap,
                 body: axum::body::Bytes| {
                    dispatch_stt(state, None, uri, headers, body)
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
                |State(state): State<AppState>,
                 uri: axum::http::Uri,
                 headers: HeaderMap,
                 body: axum::body::Bytes| {
                    dispatch_tts(state, None, uri, headers, body)
                },
            ),
        );
    }

    let v1_img = join_prefix(&v1, "/images/generations");
    if registered.insert(v1_img.clone()) {
        app = app.route(
            &v1_img,
            post(
                |State(state): State<AppState>,
                 uri: axum::http::Uri,
                 headers: HeaderMap,
                 body: axum::body::Bytes| {
                    dispatch_image(state, None, uri, headers, body)
                },
            ),
        );
    }

    let v1_rerank = join_prefix(&v1, "/rerank");
    if registered.insert(v1_rerank.clone()) {
        app = app.route(
            &v1_rerank,
            post(
                |State(state): State<AppState>,
                 uri: axum::http::Uri,
                 headers: HeaderMap,
                 body: axum::body::Bytes| {
                    dispatch_rerank(state, None, uri, headers, body)
                },
            ),
        );
    }

    for path in [join_prefix(&v1, "/realtime"), "/v1/realtime".to_owned()] {
        if registered.insert(path.clone()) {
            app = app.route(
                &path,
                get(
                    |State(state): State<AppState>,
                     Query(query): Query<LiveWsQuery>,
                     headers: HeaderMap,
                     ws: WebSocketUpgrade| {
                        dispatch_realtime_ws(state, None, query, headers, ws)
                    },
                ),
            );
        }
    }

    let v1_live = join_prefix(&v1, "/live");
    if registered.insert(v1_live.clone()) {
        app = app.route(
            &v1_live,
            get(
                |State(state): State<AppState>,
                 Query(query): Query<LiveWsQuery>,
                 headers: HeaderMap,
                 ws: WebSocketUpgrade| async move {
                    dispatch_live_ws(state, None, query, headers, ws).await
                },
            ),
        );
    }

    // Legacy `/v1/tasks` aliases kept after canonical `[gateways.*]` migration
    let tasks_base = config.tasks.base_path();
    let tasks_item = format!("{}/:task_id", tasks_base);
    let tasks_stream = format!("{}/:task_id/stream", tasks_base);
    let mut mounted_legacy_tasks = false;
    if registered.insert(tasks_base.clone()) {
        mounted_legacy_tasks = true;
        app = app.route(
            &tasks_base,
            get(|State(state): State<AppState>, headers: HeaderMap| {
                dispatch_legacy_tasks_list(state, headers)
            }),
        );
    }
    if registered.insert(tasks_item.clone()) {
        mounted_legacy_tasks = true;
        app = app.route(
            &tasks_item,
            post(
                |State(state): State<AppState>,
                 uri: axum::http::Uri,
                 Path(task_id): Path<String>,
                 Query(q): Query<LegacyTaskQuery>,
                 headers: HeaderMap,
                 body: axum::body::Bytes| {
                    dispatch_legacy_task_run(state, task_id, uri, q, headers, body)
                },
            ),
        );
    }
    if registered.insert(tasks_stream.clone()) {
        mounted_legacy_tasks = true;
        app = app.route(
            &tasks_stream,
            get(
                |State(state): State<AppState>,
                 Path(task_id): Path<String>,
                 Query(query): Query<RealtimeStreamQuery>,
                 headers: HeaderMap,
                 ws: WebSocketUpgrade| async move {
                    dispatch_legacy_task_stream(state, task_id, query, headers, ws).await
                },
            ),
        );
    }
    if mounted_legacy_tasks {
        info!("  Legacy Task Gateway aliases at {}/*", tasks_base);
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
        let matched =
            match group.kind {
                GatewayKind::Llm => {
                    path == join_prefix(&prefix, "/chat/completions")
                        || crate::llm::responses::matches_path(
                            path,
                            &join_prefix(&prefix, "/responses"),
                        )
                        || (group.effective_ingress().iter().any(|i| i == "anthropic")
                            && path == join_prefix(&prefix, "/messages"))
                        || path == join_prefix(&prefix, "/v1beta/interactions")
                        || path.starts_with(&join_prefix(&prefix, "/v1beta/interactions/"))
                        || matches_gemini_action(&prefix, path)
                }
                GatewayKind::Embedding => path == join_prefix(&prefix, "/embeddings"),
                GatewayKind::Decision => path == join_prefix(&prefix, "/decisions"),
                GatewayKind::Stt => {
                    path == join_prefix(&prefix, "/audio/transcriptions")
                        || path == join_prefix(&prefix, "/audio/stream")
                }
                GatewayKind::Tts => path == join_prefix(&prefix, "/audio/speech"),
                GatewayKind::Image => path == join_prefix(&prefix, "/images/generations"),
                GatewayKind::Rerank => path == join_prefix(&prefix, "/rerank"),
                GatewayKind::Live => path == join_prefix(
                    &prefix,
                    "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent",
                ) || path == join_prefix(&prefix, "/realtime"),
            };
        if matched {
            return true;
        }
    }

    let tasks_base = config.tasks.base_path();
    if path == tasks_base || path.starts_with(&format!("{}/", tasks_base)) {
        return true;
    }

    let v1 = config.llm.base_path();
    path == join_prefix(&v1, "/models")
        || crate::llm::responses::matches_path(path, "/v1/responses")
        || crate::llm::responses::matches_path(path, &join_prefix(&v1, "/responses"))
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
        || path == join_prefix(&v1, "/live")
        || path == join_prefix(&v1, "/realtime")
        || path == "/v1/realtime"
        || path == join_prefix(&v1, "/v1beta/interactions")
        || path.starts_with(&join_prefix(&v1, "/v1beta/interactions/"))
        || path == "/v1beta/interactions"
        || path.starts_with("/v1beta/interactions/")
        || matches_gemini_action(&v1, path)
}
