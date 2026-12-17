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
    pub model: Option<String>,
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
            let formatted = if raw.len() >= 7
                && raw
                    .get(..7)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("bearer "))
            {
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
    dispatch(state, gw_id, query, headers, ws, false).await
}

pub async fn dispatch_realtime_ws(
    state: AppState,
    gw_id: Option<String>,
    query: LiveWsQuery,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    dispatch(state, gw_id, query, headers, ws, true).await
}

async fn dispatch(
    state: AppState,
    gw_id: Option<String>,
    query: LiveWsQuery,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
    realtime: bool,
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

    let mut eff_headers = build_effective_live_headers(&headers, &query);
    if realtime
        && !eff_headers.contains_key("authorization")
        && !eff_headers.contains_key("x-goog-api-key")
    {
        if let Some(key) = headers
            .get_all("sec-websocket-protocol")
            .iter()
            .filter_map(|header| header.to_str().ok())
            .flat_map(|header| header.split(','))
            .find_map(|protocol| {
                protocol
                    .trim()
                    .strip_prefix("openai-insecure-api-key.")
                    .filter(|key| !key.is_empty())
            })
        {
            if let Ok(value) = HeaderValue::from_str(&format!("Bearer {key}")) {
                eff_headers.insert("authorization", value);
            }
        }
    }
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

    let realtime_route = if realtime {
        let Some(model) = query
            .model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
        else {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Missing required query parameter 'model'",
            );
        };
        let route = match runtime.llm.resolve_targets_or_empty_gateway_msg(model) {
            Ok(route) => route,
            Err(msg) => {
                return openai_error_response(StatusCode::NOT_FOUND, "invalid_request_error", &msg)
            }
        };
        if let Err((status, kind, msg)) =
            runtime
                .llm
                .check_model_acl(&client, model, &route.virtual_model_id)
        {
            return openai_error_response(status, kind, &msg);
        }
        Some((model.to_owned(), route))
    } else {
        None
    };

    let tracker = state.gateways.live_tracker().clone();
    let vk_id = client.virtual_key().map(|k| k.id.as_str());
    let session_guard = match tracker.try_acquire_session(vk_id) {
        Ok(g) => g,
        Err(msg) => {
            return openai_error_response(StatusCode::TOO_MANY_REQUESTS, "rate_limit_error", &msg);
        }
    };

    let max_frame_bytes = tracker.config().max_frame_bytes.max(1024);
    let ingress_path = if realtime {
        gw_id
            .as_deref()
            .map(|id| format!("/g/{id}/realtime"))
            .unwrap_or_else(|| "/v1/realtime".to_string())
    } else {
        gw_id
            .as_deref()
            .map(|id| format!("/g/{id}/live"))
            .unwrap_or_else(|| {
                runtime
                    .config
                    .path
                    .clone()
                    .unwrap_or_else(|| "/v1/live".to_string())
            })
    };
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

    let ws = if realtime {
        ws.protocols(["realtime"])
    } else {
        ws
    };
    ws.max_message_size(max_frame_bytes)
        .on_upgrade(move |socket| async move {
            let _guard = session_guard;
            if let Some((model, route)) = realtime_route {
                super::realtime::run(socket, ctx, model, route).await;
            } else {
                run_live_session(socket, ctx).await;
            }
        })
}
