//! Stateful Responses HTTP ingress over the gateway's shared chat pipeline.

mod mapping;
mod output;

use super::{response_cache, AuthenticatedClient, IngressFormat, LlmRouter};
use crate::config::{GatewayKind, LlmRoutingStrategy};
use crate::llm::types::openai_error_response;
use crate::storage::responses::{cutoff, History, ResponseScope};
use crate::storage::Storage;
use crate::AppState;
use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::BytesMut;
use futures::StreamExt;
use mapping::{append_input, Create, MAX_BODY};
use output::{event, Output};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

struct CaptureInput {
    id: String,
    body: Bytes,
    store: bool,
}

tokio::task_local! { static CAPTURE_INPUT: CaptureInput; }

pub(super) fn request_id(ingress: IngressFormat) -> Option<String> {
    (ingress == IngressFormat::Responses)
        .then(|| CAPTURE_INPUT.try_with(|input| input.id.clone()).ok())
        .flatten()
}

pub(super) fn capture_request(ingress: IngressFormat, request_id: &str) -> Option<Bytes> {
    (ingress == IngressFormat::Responses)
        .then(|| {
            CAPTURE_INPUT
                .try_with(|input| (input.id == request_id).then(|| input.body.clone()))
                .ok()
                .flatten()
        })
        .flatten()
}

pub(super) fn allow_persistence(ingress: IngressFormat) -> bool {
    CAPTURE_INPUT
        .try_with(|input| input.store)
        .unwrap_or(ingress != IngressFormat::Responses)
}

pub(crate) fn matches_path(path: &str, base: &str) -> bool {
    let Some(tail) = path.strip_prefix(base) else {
        return false;
    };
    tail.is_empty() || tail.starts_with('/')
}

pub(crate) fn mount(
    mut app: Router<AppState>,
    registered: &mut HashSet<String>,
    base: &str,
    group: Option<String>,
) -> Router<AppState> {
    if registered.insert(base.into()) {
        let group = group.clone();
        app = app.route(
            base,
            post(
                move |State(state): State<AppState>, uri: Uri, headers: HeaderMap, body: Bytes| {
                    create(state, group.clone(), uri, headers, body)
                },
            )
            .layer(DefaultBodyLimit::max(MAX_BODY)),
        );
    }
    for (suffix, op) in [
        ("/:id", Operation::Get),
        ("/:id/input_items", Operation::Inputs),
        ("/:id/cancel", Operation::Cancel),
    ] {
        let path = format!("{base}{suffix}");
        if !registered.insert(path.clone()) {
            continue;
        }
        let read_group = group.clone();
        let handler = move |State(state): State<AppState>,
                            Path(id): Path<String>,
                            Query(query): Query<ListQuery>,
                            headers: HeaderMap| async move {
            manage(&state, read_group.as_deref(), &headers, &id, op, query)
        };
        let route = match op {
            Operation::Get => {
                let delete_group = group.clone();
                get(handler).delete(
                    move |State(state): State<AppState>,
                          Path(id): Path<String>,
                          headers: HeaderMap| async move {
                        manage(
                            &state,
                            delete_group.as_deref(),
                            &headers,
                            &id,
                            Operation::Delete,
                            ListQuery::default(),
                        )
                    },
                )
            }
            Operation::Inputs => get(handler),
            Operation::Cancel => post(handler),
            Operation::Delete => unreachable!(),
        };
        app = app.route(&path, route);
    }
    app
}

fn router(state: &AppState, group: Option<&str>) -> Arc<LlmRouter> {
    group
        .and_then(|id| state.gateways.llm_for(id))
        .or_else(|| state.gateways.llm_for_kind(GatewayKind::Llm))
        .cloned()
        .unwrap_or_else(|| state.llm.clone())
}

fn invalid(message: &str) -> Response {
    openai_error_response(StatusCode::BAD_REQUEST, "invalid_request_error", message)
}

fn not_found() -> Response {
    openai_error_response(
        StatusCode::NOT_FOUND,
        "invalid_request_error",
        "Response not found",
    )
}

fn database_error(_error: anyhow::Error) -> Response {
    tracing::warn!("Responses state operation failed");
    openai_error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "Responses state is unavailable",
    )
}

type AccessError = (StatusCode, &'static str, String);

fn access_error((status, kind, message): AccessError) -> Response {
    openai_error_response(status, kind, &message)
}

fn client_identity(
    llm: &LlmRouter,
    state: &AppState,
    headers: &HeaderMap,
) -> Result<AuthenticatedClient, AccessError> {
    let client = llm.authenticate_identity(headers, &state.master_access_token)?;
    llm.check_gateway_acl(&client)?;
    Ok(client)
}

fn scope<'a>(
    llm: &'a LlmRouter,
    client: &'a AuthenticatedClient,
    retention: u32,
) -> Option<ResponseScope<'a>> {
    let owner = match client {
        AuthenticatedClient::Master => None,
        AuthenticatedClient::VirtualKey(key) => Some(key.id.as_str()),
        _ => return None,
    };
    Some(ResponseScope {
        gateway: llm.gateway_id(),
        owner,
        cutoff: cutoff(retention),
    })
}

async fn create(
    state: AppState,
    group: Option<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let llm = router(&state, group.as_deref());
    let client = match client_identity(&llm, &state, &headers) {
        Ok(client) => client,
        Err(err) => return access_error(err),
    };
    create_response(state, llm, client, uri, headers, body).await
}

/// Admin capture replay uses its authenticated management identity and runs statelessly.
pub(crate) async fn replay(
    state: AppState,
    group: &str,
    path: &str,
    headers: HeaderMap,
    mut payload: Value,
) -> Response {
    let llm = router(&state, Some(group));
    let Ok(uri) = path.parse() else {
        return invalid("Invalid captured Responses endpoint");
    };
    payload["stream"] = json!(false);
    payload["store"] = json!(false);
    payload["background"] = json!(false);
    let body = Bytes::from(payload.to_string());
    create_response(state, llm, AuthenticatedClient::Master, uri, headers, body).await
}

async fn create_response(
    state: AppState,
    llm: Arc<LlmRouter>,
    client: AuthenticatedClient,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut create: Create = match serde_json::from_slice(&body) {
        Ok(create) => create,
        Err(_) => return invalid("Invalid Responses request body"),
    };
    create.model = create.model.trim().to_owned();
    if create.model.is_empty() {
        return invalid("Missing required field 'model'");
    }
    let route = match llm.resolve_targets_or_empty_gateway_msg(&create.model) {
        Ok(route) => route,
        Err(message) => {
            return openai_error_response(StatusCode::NOT_FOUND, "invalid_request_error", &message)
        }
    };
    if let Err(err) = llm.check_model_acl(&client, &create.model, &route.virtual_model_id) {
        return access_error(err);
    }
    if route.targets.iter().any(|target| target.combo.is_some()) {
        return invalid("Nested combos are available only for ordinary chat requests");
    }
    if route.strategy == LlmRoutingStrategy::Split {
        return invalid("Responses API does not support Split combos");
    }
    if create.background && !create.store {
        return invalid("Background responses require store=true");
    }
    let storage = state.storage.clone();
    let scope = scope(&llm, &client, state.config.responses.retention_days);
    if create.store && scope.is_none() {
        return openai_error_response(StatusCode::UNAUTHORIZED,"authentication_error",
            "Stored responses require a master token or virtual key. Use store=false for anonymous requests");
    }
    let mut messages = Vec::new();
    if let Some(instructions) = create
        .instructions
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        messages.push(json!({"role":"system","content":instructions}));
    }
    if let Some(previous) = &create.previous_response_id {
        let Some(scope) = scope.as_ref() else {
            return not_found();
        };
        match storage.response_history(scope, previous) {
            Ok(History::Items(turns)) => {
                for (input, assistant) in turns {
                    if let Err(message) = append_input(&mut messages, &input) {
                        return invalid(message);
                    }
                    messages.extend(assistant);
                }
            }
            Ok(History::Missing) => return not_found(),
            Ok(History::NotReady) => {
                return openai_error_response(
                    StatusCode::CONFLICT,
                    "invalid_request_error",
                    "A previous response is not complete",
                )
            }
            Ok(History::Limit) => return invalid("Response history exceeds the gateway limit"),
            Err(error) => return database_error(error),
        }
    }
    let input = match create.items() {
        Ok(value) => value,
        Err(error) => return invalid(error),
    };
    if let Err(error) = append_input(&mut messages, &input) {
        return invalid(error);
    }
    let chat = match create.chat(messages) {
        Ok(value) => value,
        Err(error) => return invalid(error),
    };
    if serde_json::to_vec(&chat).map_or(true, |body| body.len() > MAX_BODY) {
        return invalid("The expanded Responses request exceeds 16 MiB");
    }
    if let Err(err) = llm.enforce_client_limits(&client) {
        return access_error(err);
    }
    let response = create.response();
    crate::request_trace::identify(&llm.gateway_id, response["id"].as_str(), None);
    if create.store {
        let scope = scope.as_ref().expect("owner checked");
        if let Err(error) = storage.insert_response(scope, &response, &input) {
            return database_error(error);
        }
    }
    let mut job = Job {
        stored: create.store,
        storage,
        response: response.clone(),
        id: response["id"].as_str().expect("response ID").into(),
        active: true,
    };
    let path = uri.path().to_owned();
    let run_chat = async move {
        let context = CaptureInput {
            id: response["id"].as_str().expect("response ID").into(),
            body,
            store: create.store,
        };
        let bypass = response_cache::request_directive(&headers).eq_ignore_ascii_case("bypass");
        let mut upstream = CAPTURE_INPUT
            .scope(
                context,
                llm.execute_chat_inner(
                    IngressFormat::Responses,
                    &headers,
                    &path,
                    client,
                    chat,
                    true,
                    None,
                ),
            )
            .await;
        if bypass {
            upstream
                .headers_mut()
                .insert("x-og-cache", HeaderValue::from_static("bypass"));
        }
        upstream
    };
    if create.background {
        let queued = job.response.clone();
        if create.stream {
            let (events, reply) = Events::new();
            tokio::spawn(crate::request_trace::inherit(async move {
                job.run_background(run_chat, Some(events)).await
            }));
            return reply.into_response();
        }
        tokio::spawn(crate::request_trace::inherit(async move {
            job.run_background(run_chat, None).await
        }));
        return Json(queued).into_response();
    }
    let upstream = run_chat.await;
    if !upstream.status().is_success() {
        job.fail("upstream_error", "The generation request failed");
        return upstream;
    }
    let headers = upstream.headers().clone();
    let mut reply = if create.stream {
        let (mut events, reply) = Events::new();
        tokio::spawn(async move {
            events
                .send(event("response.created", json!({"response":job.response})))
                .await;
            events
                .send(event(
                    "response.in_progress",
                    json!({"response":job.response}),
                ))
                .await;
            job.consume(upstream, Some(&mut events)).await;
        });
        reply.into_response()
    } else {
        job.consume(upstream, None).await;
        if job.response["status"] == "failed" {
            openai_error_response(
                StatusCode::BAD_GATEWAY,
                "upstream_error",
                job.response["error"]["message"]
                    .as_str()
                    .unwrap_or("The generation request failed"),
            )
        } else {
            Json(job.response.clone()).into_response()
        }
    };
    for (name, value) in &headers {
        if name.as_str().starts_with("x-og-") || name.as_str().starts_with("x-open-gateway-") {
            reply.headers_mut().insert(name.clone(), value.clone());
        }
    }
    reply
}

#[derive(Clone, Copy)]
enum Operation {
    Get,
    Inputs,
    Cancel,
    Delete,
}

#[derive(Default, Deserialize)]
struct ListQuery {
    after: Option<String>,
    before: Option<String>,
    limit: Option<usize>,
    order: Option<String>,
}

fn manage(
    state: &AppState,
    group: Option<&str>,
    headers: &HeaderMap,
    id: &str,
    op: Operation,
    query: ListQuery,
) -> Response {
    let llm = router(state, group);
    let client = match client_identity(&llm, state, headers) {
        Ok(client) => client,
        Err(err) => return access_error(err),
    };
    let Some(scope) = scope(&llm, &client, state.config.responses.retention_days) else {
        return not_found();
    };
    match op {
        Operation::Delete => match state.storage.delete_response(&scope, id) {
            Ok(true) => Json(json!({"id":id,"object":"response","deleted":true})).into_response(),
            Ok(false) => not_found(),
            Err(error) => database_error(error),
        },
        Operation::Cancel => match state.storage.cancel_response(&scope, id) {
            Ok(Some(response)) if response["background"] == true => Json(response).into_response(),
            Ok(Some(_)) => invalid("Only background responses can be cancelled"),
            Ok(None) => not_found(),
            Err(error) => database_error(error),
        },
        Operation::Get | Operation::Inputs => match state.storage.get_response(&scope, id) {
            Ok(Some(record)) if matches!(op, Operation::Get) => {
                Json(record.response).into_response()
            }
            Ok(Some(record)) => list_items(record.input, query),
            Ok(None) => not_found(),
            Err(error) => database_error(error),
        },
    }
}

fn list_items(mut items: Vec<Value>, query: ListQuery) -> Response {
    let limit = query.limit.unwrap_or(20);
    if !(1..=100).contains(&limit) {
        return invalid("limit must be between 1 and 100");
    }
    match query.order.as_deref() {
        None | Some("desc") => items.reverse(),
        Some("asc") => {}
        Some(_) => return invalid("order must be asc or desc"),
    }
    let start = if let Some(after) = query.after {
        let Some(index) = items.iter().position(|item| item["id"] == after) else {
            return invalid("Unknown after cursor");
        };
        index + 1
    } else {
        0
    };
    let end = if let Some(before) = query.before {
        let Some(index) = items.iter().position(|item| item["id"] == before) else {
            return invalid("Unknown before cursor");
        };
        index.max(start)
    } else {
        items.len()
    };
    let has_more = end - start > limit;
    let data = &items[start..(start + limit).min(end)];
    Json(json!({"object":"list","data":data,"first_id":data.first().and_then(|item| item["id"].as_str()),
        "last_id":data.last().and_then(|item| item["id"].as_str()),"has_more":has_more})).into_response()
}

struct Events {
    sender: mpsc::Sender<Result<Event, Infallible>>,
    sequence: u64,
}

impl Events {
    fn new() -> (Self, Sse<ReceiverStream<Result<Event, Infallible>>>) {
        let (sender, receiver) = mpsc::channel(32);
        (
            Self {
                sender,
                sequence: 0,
            },
            Sse::new(ReceiverStream::new(receiver)).keep_alive(KeepAlive::default()),
        )
    }
    async fn send(&mut self, mut data: Value) {
        data["sequence_number"] = json!(self.sequence);
        self.sequence += 1;
        let kind = data["type"].as_str().unwrap_or("error");
        let _ = self
            .sender
            .send(Ok(Event::default().event(kind).data(data.to_string())))
            .await;
    }
    async fn send_all(&mut self, events: Vec<Value>) {
        for event in events {
            self.send(event).await;
        }
    }
}

struct Job {
    stored: bool,
    storage: Arc<Storage>,
    response: Value,
    id: String,
    active: bool,
}

impl Job {
    fn save(&mut self, assistant: &[Value]) {
        if self.stored {
            match self.storage.update_response(&self.response, assistant) {
                Ok(true) => {}
                Ok(false) => {
                    self.response["status"] = json!("cancelled");
                    self.response["error"] = Value::Null;
                }
                Err(_) => {
                    tracing::warn!("Could not persist terminal Responses state");
                    self.response["status"] = json!("failed");
                    self.response["error"] =
                        json!({"code":"server_error","message":"Responses state is unavailable"});
                }
            }
        }
        self.active = false;
    }

    fn fail(&mut self, code: &str, message: &str) {
        self.response["status"] = json!("failed");
        self.response["error"] = json!({"code":code,"message":message});
        self.save(&[]);
    }

    async fn run_background(
        &mut self,
        upstream: impl std::future::Future<Output = Response>,
        mut events: Option<Events>,
    ) {
        let storage = self.storage.clone();
        let id = self.id.clone();
        let cancel = async move {
            let mut ticks = tokio::time::interval(Duration::from_millis(150));
            loop {
                ticks.tick().await;
                if matches!(storage.response_is_cancelled(&id), Ok(true)) {
                    return;
                }
            }
        };
        let mut cancel = std::pin::pin!(cancel);
        if let Some(events) = events.as_mut() {
            events
                .send(event("response.created", json!({"response":self.response})))
                .await;
            events
                .send(event("response.queued", json!({"response":self.response})))
                .await;
        }
        self.response["status"] = json!("in_progress");
        if !matches!(self.storage.update_response(&self.response, &[]), Ok(true)) {
            self.active = false;
            return;
        }
        let work = async {
            if let Some(events) = events.as_mut() {
                events
                    .send(event(
                        "response.in_progress",
                        json!({"response":self.response}),
                    ))
                    .await;
            }
            let upstream = upstream.await;
            if upstream.status().is_success() {
                self.consume(upstream, events.as_mut()).await;
            } else {
                self.fail("upstream_error", "The generation request failed");
                if let Some(events) = events.as_mut() {
                    self.terminal(events).await;
                }
            }
        };
        let cancelled = tokio::select! {
            _ = &mut cancel => true,
            _ = work => false,
        };
        if cancelled && self.active {
            self.active = false;
            self.response["status"] = json!("cancelled");
            if let Some(events) = events.as_mut() {
                self.terminal(events).await;
            }
        }
    }

    async fn terminal(&self, events: &mut Events) {
        let status = self.response["status"].as_str().unwrap_or("failed");
        events
            .send(event(
                &format!("response.{status}"),
                json!({"response":self.response}),
            ))
            .await;
    }

    async fn consume(&mut self, upstream: Response, mut events: Option<&mut Events>) {
        let stream = upstream
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"));
        let mut output = Output::default();
        let result = if stream {
            consume_stream(upstream.into_body(), &mut output, events.as_deref_mut()).await
        } else {
            match to_bytes(upstream.into_body(), MAX_BODY)
                .await
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            {
                Some(value) if value["choices"][0]["message"].is_object() => {
                    let delta = output.ingest(&value);
                    if let Some(events) = events.as_deref_mut() {
                        events.send_all(delta).await;
                    }
                    Ok(())
                }
                _ => Err("The upstream response was not a valid chat completion"),
            }
        };
        let (status, reason) = match output.finish.as_deref() {
            Some("length") => ("incomplete", json!({"reason":"max_output_tokens"})),
            Some("content_filter") => ("incomplete", json!({"reason":"content_filter"})),
            _ => ("completed", Value::Null),
        };
        let item_events = output.finish_items(if result.is_ok() { status } else { "failed" });
        self.response["output"] = json!(output.items);
        self.response["usage"] = output.usage.clone();
        if let Some(report) = output.guard.take() {
            self.response["og_json_guard"] = report;
        }
        if let Err(message) = result {
            self.fail("upstream_error", message);
        } else {
            self.response["status"] = json!(status);
            self.response["incomplete_details"] = reason;
            self.save(&output.assistant());
        }
        if let Some(events) = events {
            events.send_all(item_events).await;
            self.terminal(events).await;
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if self.active && self.stored {
            self.fail(
                "server_error",
                "The gateway stopped processing this response",
            );
        }
    }
}

async fn consume_stream(
    body: Body,
    output: &mut Output,
    mut events: Option<&mut Events>,
) -> Result<(), &'static str> {
    let mut stream = body.into_data_stream();
    let mut buffer = BytesMut::new();
    let mut size = 0usize;
    let mut done = false;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| "Upstream stream interrupted")?;
        size = size.saturating_add(chunk.len());
        if size > MAX_BODY {
            return Err("Upstream stream exceeded 16 MiB");
        }
        buffer.extend_from_slice(&chunk);
        while let Some(end) = buffer.iter().position(|&byte| byte == b'\n') {
            let line = buffer.split_to(end + 1);
            let Some(data) = line.strip_prefix(b"data:") else {
                continue;
            };
            let data = std::str::from_utf8(data)
                .map_err(|_| "Invalid upstream event encoding")?
                .trim();
            if data == "[DONE]" {
                done = true;
                continue;
            }
            if data.is_empty() {
                continue;
            }
            let value =
                serde_json::from_str::<Value>(data).map_err(|_| "Invalid upstream event")?;
            if value.get("error").is_some_and(|error| !error.is_null()) {
                return Err("Upstream reported a stream error");
            }
            let frames = output.ingest(&value);
            if let Some(events) = events.as_deref_mut() {
                events.send_all(frames).await;
            }
        }
    }
    if !done && output.finish.is_none() {
        return Err("Upstream stream ended before completion");
    }
    Ok(())
}
