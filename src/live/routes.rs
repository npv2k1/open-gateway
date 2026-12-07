//! Axum WebSocket upgrade & authentication routes for `live` gateways.

use super::session::{run_live_session, LiveSessionContext};
use crate::config::GatewayKind;
use crate::gateways::GatewayRuntime;
use crate::llm::types::openai_error_response;
use crate::AppState;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use serde::Deserialize;
use std::sync::Arc;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct LiveWsQuery {
    pub key: Option<String>,
    pub token: Option<String>,
    pub access_token: Option<String>,
    pub transparent_resume: Option<bool>,
}

/// Auth priority: `Authorization` > `x-goog-api-key` > `?key=` > `?token=` > `?access_token=`.
pub fn build_effective_live_headers(headers: &HeaderMap, query: &LiveWsQuery) -> HeaderMap {
    let mut eff = headers.clone();
    let has_auth_header = eff.contains_key("authorization") || eff.contains_key("x-goog-api-key");
    if !has_auth_header {
        let tok = query
            .key
            .as_deref()
            .or(query.token.as_deref())
            .or(query.access_token.as_deref())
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

pub async fn dispatch_live_ws(
    state: AppState,
    gw_id: Option<String>,
    query: LiveWsQuery,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let runtime: Arc<GatewayRuntime> = if let Some(id) = gw_id.as_deref() {
        let Some(rt) = state.gateways.get(id) else {
            return openai_error_response(
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                &format!("Live gateway '{}' not found", id),
            );
        };
        rt.clone()
    } else {
        let Some(rt) = state.gateways.default_for_kind(GatewayKind::Live) else {
            return openai_error_response(
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                "No enabled 'live' gateway group configured",
            );
        };
        rt.clone()
    };

    if !runtime.config.enabled || runtime.config.kind != GatewayKind::Live {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            &format!("Live gateway '{}' is disabled or wrong kind", runtime.id),
        );
    }

    let eff_headers = build_effective_live_headers(&headers, &query);
    let client = match runtime
        .llm
        .authenticate(&eff_headers, &state.master_access_token)
    {
        Ok(c) => c,
        Err((status, err_type, msg)) => {
            return openai_error_response(status, err_type, &msg);
        }
    };

    if let Err((status, err_type, msg)) = runtime.llm.check_gateway_acl(&client) {
        return openai_error_response(status, err_type, &msg);
    }

    let tracker = state.gateways.live_tracker().clone();
    let vk_id = client.virtual_key().map(|k| k.id.as_str());
    let session_guard = match tracker.try_acquire_session(vk_id) {
        Ok(g) => g,
        Err(msg) => {
            return openai_error_response(StatusCode::TOO_MANY_REQUESTS, "rate_limit_error", &msg);
        }
    };

    let max_frame_bytes = tracker.config().max_frame_bytes.max(1024);
    let ingress_path = gw_id
        .as_deref()
        .map(|id| format!("/g/{id}/live"))
        .unwrap_or_else(|| {
            runtime
                .config
                .path
                .clone()
                .unwrap_or_else(|| "/v1/live".to_string())
        });
    let ctx = LiveSessionContext {
        gateway_id: runtime.id.clone(),
        group_config: runtime.config.clone(),
        runtime,
        tracker,
        client,
        transparent_resume: query.transparent_resume.unwrap_or(true),
        ingress_headers: eff_headers,
        ingress_path,
    };

    ws.max_message_size(max_frame_bytes)
        .on_upgrade(move |socket| async move {
            let _guard = session_guard;
            run_live_session(socket, ctx).await;
        })
}
