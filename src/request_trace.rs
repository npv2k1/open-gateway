//! Best-effort HTTP request metadata and redacted upstream error details.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex,
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    extract::{MatchedPath, Request, State},
    http::{HeaderValue, StatusCode},
    middleware::Next,
    response::Response,
};
use http_body::{Body as HttpBody, Frame, SizeHint};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::{
    config::GatewayConfig,
    live_flow::{FlowHub, FlowSpan, SendSpan},
    live_logs::now_iso,
    metrics::GatewayMetrics,
    storage::{request_trace::TraceConnection, Storage},
};

const QUEUE_CAPACITY: usize = 1024;
const BATCH_SIZE: usize = 64;
const FIELD_BYTES: usize = 160;
const PATH_DEPTH: usize = 8;
const MAX_STEPS: u32 = 256;

fn bounded(value: &str) -> String {
    let mut end = value.len().min(FIELD_BYTES);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

#[derive(Clone)]
pub(crate) struct RequestRecord {
    pub trace_id: Uuid,
    pub started_at: String,
    pub operation: &'static str,
    pub request_id: Option<String>,
    pub gateway: Option<String>,
    pub combo: Option<String>,
    pub virtual_key_id: Option<String>,
    pub http_status: Option<u16>,
    pub outcome: &'static str,
    pub cache_hit: bool,
    pub latency_ms: f64,
    pub upstream_sends: u32,
}

#[derive(Default)]
pub(crate) struct Step {
    pub trace_id: Uuid,
    pub seq: u32,
    pub span_id: Option<Uuid>,
    pub parent_span_id: Uuid,
    pub kind: &'static str,
    pub started_at: String,
    pub request_id: Option<String>,
    pub gateway: Option<String>,
    pub combo_path: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub key_label: Option<String>,
    pub host: Option<String>,
    pub http_status: Option<u16>,
    pub error_type: Option<&'static str>,
    pub error_message: Option<String>,
    pub latency_ms: Option<f64>,
}

pub(crate) enum Record {
    Request(RequestRecord),
    Step(Step),
}

#[derive(Clone)]
pub(crate) struct Writer {
    sender: mpsc::Sender<Record>,
    metrics: Arc<GatewayMetrics>,
}

impl Writer {
    pub(crate) fn start(storage: Arc<Storage>, metrics: Arc<GatewayMetrics>) -> Self {
        let (sender, mut receiver) = mpsc::channel(QUEUE_CAPACITY);
        let writer_metrics = metrics.clone();
        let worker = std::thread::Builder::new()
            .name("request-trace".into())
            .spawn(move || {
                let Ok(mut conn) = TraceConnection::open(storage) else {
                    tracing::warn!("Failed to open request trace writer");
                    return;
                };
                let mut batch = Vec::with_capacity(BATCH_SIZE);
                let mut backfill = true;
                loop {
                    if backfill {
                        match conn.backfill_batch() {
                            Ok(more) => backfill = more,
                            Err(_) => std::thread::sleep(Duration::from_millis(100)),
                        }
                        if let Ok(record) = receiver.try_recv() {
                            batch.push(record);
                        } else if receiver.is_closed() {
                            break;
                        } else if backfill {
                            // Release the write transaction and yield before the next historical batch.
                            std::thread::sleep(Duration::from_millis(10));
                            continue;
                        }
                    }
                    if batch.is_empty() {
                        let Some(record) = receiver.blocking_recv() else {
                            break;
                        };
                        batch.push(record);
                    }
                    while batch.len() < BATCH_SIZE {
                        let Ok(record) = receiver.try_recv() else {
                            break;
                        };
                        batch.push(record);
                    }
                    if let Some(logs) = crate::pg::logs::global() {
                        logs.log_trace_records(&batch);
                    } else if conn.write(&batch).is_err() {
                        writer_metrics.record_trace_dropped(batch.len() as u64);
                    }
                    batch.clear();
                }
            });
        if worker.is_err() {
            tracing::warn!("Failed to start request trace writer");
        }
        Self { sender, metrics }
    }

    fn emit(&self, record: Record) {
        if self.sender.try_send(record).is_err() {
            self.metrics.record_trace_dropped(1);
        }
    }
}

#[derive(Default)]
struct RequestNodes {
    request_id: Option<String>,
    gateway: Option<String>,
    combo: Option<String>,
    virtual_key_id: Option<String>,
}

struct Trace {
    id: Uuid,
    writer: Writer,
    seq: AtomicU32,
    upstream_sends: AtomicU32,
    nodes: Mutex<RequestNodes>,
    stream_failed: AtomicBool,
    body_capture: Option<Arc<crate::log_store::Capture>>,
    flow: Option<FlowLifecycle>,
}

struct FlowLifecycle {
    hub: Arc<FlowHub>,
    spans: Mutex<Vec<SendSpan>>,
    request: Mutex<Option<RequestRecord>>,
}

impl Drop for Trace {
    fn drop(&mut self) {
        if let Some(flow) = &mut self.flow {
            if let Some(request) = flow.request.get_mut().unwrap().take() {
                flow.hub
                    .record(request, std::mem::take(flow.spans.get_mut().unwrap()));
            }
        }
    }
}

#[derive(Clone)]
struct Scope {
    trace: Arc<Trace>,
    parent: Uuid,
    path: Vec<String>,
    gateway: Option<String>,
    request_id: Option<String>,
}

tokio::task_local! {
    static CURRENT: Scope;
}

/// Explicitly carry tracing into a detached producer. Billing continues after
/// HTTP disconnect wherever it already did, and its sends keep the same trace ID.
pub(crate) fn inherit<F: Future>(future: F) -> impl Future<Output = F::Output> {
    let scope = CURRENT.try_with(Clone::clone).ok();
    async move {
        match scope {
            Some(scope) => CURRENT.scope(scope, future).await,
            None => future.await,
        }
    }
}

pub(crate) fn authenticated_body(credential: &str, allowed: bool) {
    let _ = CURRENT.try_with(|scope| {
        if let Some(capture) = &scope.trace.body_capture {
            capture.authenticate(credential, allowed);
        }
    });
}

pub(crate) fn identify(gateway: &str, request_id: Option<&str>, virtual_key_id: Option<&str>) {
    let _ = CURRENT.try_with(|scope| {
        let mut nodes = scope.trace.nodes.lock().unwrap();
        nodes.gateway.get_or_insert_with(|| {
            if let Some(capture) = &scope.trace.body_capture {
                capture.identify(gateway);
            }
            bounded(gateway)
        });
        if let Some(request_id) = request_id {
            nodes.request_id.get_or_insert_with(|| bounded(request_id));
        }
        if let Some(id) = virtual_key_id {
            nodes.virtual_key_id.get_or_insert_with(|| bounded(id));
        }
    });
}

pub(crate) fn combo(name: &str) {
    let _ = CURRENT.try_with(|scope| {
        if scope.path.is_empty() {
            let mut nodes = scope.trace.nodes.lock().unwrap();
            nodes.combo.get_or_insert_with(|| bounded(name));
        }
    });
}

pub(crate) async fn branch<F: Future>(target: Target<'_>, future: F) -> F::Output {
    if let Some(branch) = Branch::start(target) {
        let result = branch.scope(future).await;
        branch.finish(None);
        result
    } else {
        future.await
    }
}

pub(crate) struct Branch {
    span: Span,
    scope: Scope,
}

impl Branch {
    pub(crate) fn start(target: Target<'_>) -> Option<Self> {
        let span = start_step("stage", target, true)?;
        let mut scope = CURRENT.with(Clone::clone);
        scope.parent = span.row.span_id.expect("stage span ID");
        scope.path = scope.combo_path(target.combo);
        if let Some(gateway) = target.gateway {
            scope.gateway = Some(bounded(gateway));
        }
        if let Some(request_id) = target.request_id {
            scope.request_id = Some(bounded(request_id));
        }
        Some(Self { span, scope })
    }

    pub(crate) fn enter<T>(&self, f: impl FnOnce() -> T) -> T {
        CURRENT.sync_scope(self.scope.clone(), f)
    }

    pub(crate) fn scope<F: Future>(&self, future: F) -> impl Future<Output = F::Output> + use<F> {
        CURRENT.scope(self.scope.clone(), future)
    }

    pub(crate) fn finish(mut self, status: Option<StatusCode>) {
        self.span.finish(None);
        if let Some(status) = status {
            self.span.status(status);
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Target<'a> {
    pub request_id: Option<&'a str>,
    pub gateway: Option<&'a str>,
    pub combo: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
    pub key_label: Option<&'a str>,
    pub host: Option<&'a str>,
}

impl Scope {
    fn combo_path(&self, combo: Option<&str>) -> Vec<String> {
        let mut path = self.path.clone();
        if path.is_empty() {
            if let Some(root) = self.trace.nodes.lock().unwrap().combo.clone() {
                path.push(root);
            }
        }
        if let Some(combo) = combo.map(bounded) {
            if path.len() < PATH_DEPTH && path.last() != Some(&combo) {
                path.push(combo);
            }
        }
        path
    }
}

fn start_step(kind: &'static str, target: Target<'_>, is_span: bool) -> Option<Span> {
    CURRENT
        .try_with(|scope| {
            if kind == "send" {
                scope.trace.upstream_sends.fetch_add(1, Ordering::Relaxed);
            }
            let seq = scope.trace.seq.fetch_add(1, Ordering::Relaxed);
            if seq >= MAX_STEPS {
                scope.trace.writer.metrics.record_trace_dropped(1);
                return None;
            }
            let path = scope.combo_path(target.combo);
            let gateway = target
                .gateway
                .map(bounded)
                .or_else(|| scope.gateway.clone())
                .or_else(|| scope.trace.nodes.lock().unwrap().gateway.clone());
            Some(Span {
                trace: scope.trace.clone(),
                started: Instant::now(),
                row: Step {
                    trace_id: scope.trace.id,
                    seq,
                    span_id: is_span.then(Uuid::new_v4),
                    parent_span_id: scope.parent,
                    kind,
                    started_at: now_iso(),
                    request_id: target
                        .request_id
                        .map(bounded)
                        .or_else(|| scope.request_id.clone())
                        .or_else(|| scope.trace.nodes.lock().unwrap().request_id.clone()),
                    gateway,
                    combo_path: serde_json::to_string(&path).expect("string array serializes"),
                    provider: target.provider.map(bounded),
                    model: target.model.map(bounded),
                    key_label: target.key_label.map(bounded),
                    host: target.host.map(bounded),
                    http_status: None,
                    error_type: is_span.then_some("cancelled"),
                    error_message: None,
                    latency_ms: None,
                },
            })
        })
        .ok()
        .flatten()
}

pub(crate) fn event(kind: &'static str, target: Target<'_>) {
    drop(start_step(kind, target, false));
}

pub(crate) struct Span {
    trace: Arc<Trace>,
    row: Step,
    started: Instant,
}

impl Span {
    pub(crate) fn start(target: Target<'_>) -> Option<Self> {
        start_step("send", target, true)
    }

    pub(crate) fn status(&mut self, status: StatusCode) {
        self.row.http_status = Some(status.as_u16());
        if let Some(kind) = http_error_type(status.as_u16()) {
            self.row.error_type = Some(kind);
        }
    }

    pub(crate) fn finish(&mut self, error_type: Option<&'static str>) {
        self.row.error_type = error_type.map(|kind| {
            self.row
                .http_status
                .and_then(http_error_type)
                .unwrap_or(kind)
        });
        if self.row.error_type.is_none() {
            self.row.error_message = None;
        }
    }

    pub(crate) fn log_body(&self, kind: &'static str, raw: &[u8], secret: Option<&str>) {
        if let (Some(capture), Some(id), Some(gateway)) = (
            &self.trace.body_capture,
            self.row.span_id,
            self.row.gateway.as_deref(),
        ) {
            capture.upstream(gateway, id, kind, raw, secret);
        }
    }

    pub(crate) fn error_body(&mut self, raw: &[u8], secret: Option<&str>) {
        if let Ok(text) = std::str::from_utf8(raw) {
            self.row.error_message = crate::capture::redact::upstream_error_preview(text, secret);
        }
    }

    pub(crate) fn error_detail(&mut self, text: &str, secret: Option<&str>) {
        self.row.error_message = crate::capture::redact::redact_error_detail(text, secret);
    }

    pub(crate) fn set_error_preview(&mut self, preview: String) {
        self.row.error_message = Some(preview);
    }

    pub(crate) fn stream_failed(&self) {
        let nodes = self.trace.nodes.lock().unwrap();
        if self.row.parent_span_id == self.trace.id
            || (self.row.request_id.is_some() && self.row.request_id == nodes.request_id)
        {
            self.trace.stream_failed.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn received(&mut self, result: &Result<reqwest::Response, reqwest::Error>) {
        match result {
            Ok(response) => self.status(response.status()),
            Err(error) => {
                self.finish(Some(transport_error(error)));
                self.error_detail(&error.to_string(), None);
            }
        }
    }
}

fn http_error_type(status: u16) -> Option<&'static str> {
    match status {
        429 => Some("rate_limit"),
        401 | 403 => Some("auth"),
        400..=499 => Some("client_4xx"),
        500..=599 => Some("server_5xx"),
        _ => None,
    }
}

/// Read only responses the caller would otherwise discard. A slow error body
/// cannot delay the retry, failover or synchronous usage path.
pub(crate) fn discarded_error(
    mut span: Span,
    mut response: reqwest::Response,
    secret: Option<&str>,
) {
    const MAX_PREVIEW_INPUT: usize = 8192;
    static READERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(32);
    span.finish(Some("http_error"));
    let Ok(permit) = READERS.try_acquire() else {
        return;
    };
    let secret = secret.map(str::to_owned);
    tokio::spawn(async move {
        let _permit = permit;
        let read = async {
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.ok()? {
                if chunk.len() > MAX_PREVIEW_INPUT - bytes.len() {
                    return None;
                }
                bytes.extend_from_slice(&chunk);
            }
            Some(bytes)
        };
        if let Ok(Some(bytes)) = tokio::time::timeout(Duration::from_secs(1), read).await {
            span.log_body("upstream_response", &bytes, secret.as_deref());
            span.error_body(&bytes, secret.as_deref());
        }
    });
}

pub(crate) fn transport_error(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timeout"
    } else {
        "transport_error"
    }
}

/// Start tracing after building the request. A builder failure never submitted
/// an upstream request.
pub(crate) async fn send(
    builder: reqwest::RequestBuilder,
    target: Target<'_>,
) -> (Result<reqwest::Response, reqwest::Error>, Option<Span>) {
    let (client, built) = builder.build_split();
    let built = match built {
        Ok(built) => built,
        Err(error) => return (Err(error), None),
    };
    event("key_selected", target);
    let mut span = Span::start(target);
    if let (Some(span), Some(raw)) = (&span, built.body().and_then(reqwest::Body::as_bytes)) {
        span.log_body("upstream_request", raw, None);
    }
    let result = client.execute(built).await;
    if let Some(span) = &mut span {
        span.received(&result);
    }
    (result, span)
}

impl Drop for Span {
    fn drop(&mut self) {
        if self.row.span_id.is_some() {
            self.row.latency_ms = Some(self.started.elapsed().as_secs_f64() * 1000.0);
        }
        if self.row.error_message.is_none() {
            self.row.error_message = self.row.error_type.map(|kind| {
                match kind {
                    "timeout" => "Upstream timed out",
                    "transport_error" => "Upstream transport failed",
                    "invalid_json" => "Upstream returned an invalid response",
                    "stream_error" => "Upstream stream failed",
                    "client_disconnected" => "Client disconnected",
                    "cancelled" => "Operation cancelled",
                    _ => "Upstream returned an error",
                }
                .to_owned()
            });
        }
        if let Some(flow) = &self.trace.flow {
            if let Some(span) = FlowSpan::from_step(&self.row) {
                flow.spans.lock().unwrap().push(span);
            }
        }
        let row = std::mem::take(&mut self.row);
        self.trace.writer.emit(Record::Step(row));
    }
}

struct RequestGuard {
    trace: Arc<Trace>,
    operation: &'static str,
    started_at: String,
    started: Instant,
    status: Option<u16>,
    outcome: &'static str,
    cache_hit: bool,
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        let nodes = self.trace.nodes.lock().unwrap();
        let outcome =
            if self.outcome == "complete" && self.trace.stream_failed.load(Ordering::Relaxed) {
                "stream_error"
            } else {
                self.outcome
            };
        let record = RequestRecord {
            trace_id: self.trace.id,
            started_at: std::mem::take(&mut self.started_at),
            operation: self.operation,
            request_id: nodes.request_id.clone(),
            gateway: nodes.gateway.clone(),
            combo: nodes.combo.clone(),
            virtual_key_id: nodes.virtual_key_id.clone(),
            http_status: self.status,
            outcome,
            cache_hit: self.cache_hit,
            latency_ms: self.started.elapsed().as_secs_f64() * 1000.0,
            upstream_sends: self.trace.upstream_sends.load(Ordering::Relaxed),
        };
        if let Some(flow) = &self.trace.flow {
            *flow.request.lock().unwrap() = Some(record.clone());
        }
        self.trace.writer.emit(Record::Request(record));
        if let Some(capture) = &self.trace.body_capture {
            capture.finish(self.status);
        }
    }
}

struct TracedBody {
    body: Body,
    guard: Option<RequestGuard>,
}

impl HttpBody for TracedBody {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let frame = Pin::new(&mut this.body).poll_frame(cx);
        let outcome = match &frame {
            Poll::Ready(Some(Err(_))) => Some("stream_error"),
            Poll::Ready(None) => Some("complete"),
            Poll::Ready(Some(Ok(_))) if this.body.is_end_stream() => Some("complete"),
            _ => None,
        };
        if let Some(outcome) = outcome {
            if let Some(mut guard) = this.guard.take() {
                guard.outcome = outcome;
            }
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.guard.is_none() && self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

type BodyCapture = (
    Arc<crate::log_store::Store>,
    Arc<crate::capture::redact::LogBodyRedactor>,
);

pub(crate) async fn middleware(
    State((writer, config, flow, body_capture)): State<(
        Writer,
        Arc<GatewayConfig>,
        Arc<FlowHub>,
        Option<BodyCapture>,
    )>,
    req: Request,
    next: Next,
) -> Response {
    let operation = operation(&config, &req);
    if operation.is_none() && body_capture.is_none() {
        return next.run(req).await;
    }
    let path = req.uri().path();
    let group = config
        .gateways
        .iter()
        .filter(|(id, group)| {
            group.enabled
                && path
                    .strip_prefix(&group.effective_path(id))
                    .is_some_and(|suffix| suffix.starts_with('/'))
        })
        .max_by_key(|(id, group)| group.effective_path(id).len())
        .map(|(id, _)| id.as_str());
    let Some(operation) = operation.or_else(|| {
        let (store, _) = body_capture.as_ref()?;
        (req.method() == axum::http::Method::POST
            && crate::gateways::is_gateway_path(&config, path)
            && req.extensions().get::<MatchedPath>().is_some()
            && store.enabled_for(group?))
        .then_some("gateway")
    }) else {
        return next.run(req).await;
    };
    let gateway = group
        .map(bounded)
        .or_else(|| (operation == "mcp").then(|| "mcp".to_owned()));
    let trace_id = Uuid::new_v4();
    let started_at = now_iso();
    let body_capture = body_capture.and_then(|(store, redactor)| {
        if group.is_none() && operation == "mcp" {
            return None;
        }
        store.capture(trace_id, started_at.clone(), group, &redactor)
    });
    let req = if let Some(capture) = &body_capture {
        let (head, body) = req.into_parts();
        let body = capture.tap(&head.headers, body, crate::log_store::ClientBody::Request);
        Request::from_parts(head, body)
    } else {
        req
    };
    let trace = Arc::new(Trace {
        id: trace_id,
        body_capture,
        writer,
        seq: AtomicU32::new(1),
        upstream_sends: AtomicU32::new(0),
        nodes: Mutex::new(RequestNodes {
            gateway,
            ..Default::default()
        }),
        stream_failed: AtomicBool::new(false),
        flow: Some(FlowLifecycle {
            hub: flow,
            spans: Mutex::default(),
            request: Mutex::default(),
        }),
    });
    let mut guard = RequestGuard {
        trace: trace.clone(),
        operation,
        started_at,
        started: Instant::now(),
        status: None,
        outcome: "client_disconnected",
        cache_hit: false,
    };
    let scope = Scope {
        parent: trace.id,
        trace: trace.clone(),
        path: Vec::new(),
        gateway: None,
        request_id: None,
    };
    let mut response = CURRENT.scope(scope, next.run(req)).await;
    guard.status = Some(response.status().as_u16());
    guard.cache_hit = response
        .headers()
        .get("x-og-cache")
        .is_some_and(|value| value == "hit" || value == "semantic-hit");
    response.headers_mut().insert(
        "x-open-gateway-trace-id",
        HeaderValue::from_str(&trace.id.to_string()).expect("UUID is a valid header"),
    );
    if response.body().is_end_stream() {
        guard.outcome = "complete";
        return response;
    }
    let (head, body) = response.into_parts();
    let body = if let Some(capture) = &trace.body_capture {
        capture.tap(&head.headers, body, crate::log_store::ClientBody::Response)
    } else {
        body
    };
    Response::from_parts(
        head,
        Body::new(TracedBody {
            body,
            guard: Some(guard),
        }),
    )
}

fn operation(config: &GatewayConfig, req: &Request) -> Option<&'static str> {
    let path = req.uri().path();
    if crate::mcp::is_mcp_path(config, path) {
        return (req.method() == axum::http::Method::POST).then_some("mcp");
    }
    if !crate::llm::is_llm_path(config, path) && !crate::gateways::is_gateway_path(config, path) {
        return None;
    }
    let matched = req.extensions().get::<MatchedPath>()?.as_str();
    [
        ("/chat/completions", "chat"),
        ("/messages", "messages"),
        ("/models/:model_action", "gemini"),
        ("/embeddings", "embeddings"),
        ("/rerank", "rerank"),
        ("/decisions", "decisions"),
        ("/jev/decide", "decisions"),
        ("/systemone", "decisions"),
        ("/responses", "responses"),
        ("/v1beta/interactions", "interactions"),
        ("/v1beta/interactions/:id", "interactions"),
        ("/v1beta/interactions/:id/cancel", "interactions"),
    ]
    .into_iter()
    .find_map(|(suffix, operation)| matched.ends_with(suffix).then_some(operation))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_errors_keep_distinct_categories() {
        for (status, kind) in [
            (400, Some("client_4xx")),
            (401, Some("auth")),
            (403, Some("auth")),
            (429, Some("rate_limit")),
            (500, Some("server_5xx")),
            (503, Some("server_5xx")),
            (200, None),
        ] {
            assert_eq!(http_error_type(status), kind);
        }
    }

    #[tokio::test]
    async fn trace_queue_full_drops_metadata_and_keeps_sequence() {
        let (sender, mut receiver) = mpsc::channel(1);
        let metrics = Arc::new(GatewayMetrics::new());
        let trace = Arc::new(Trace {
            id: Uuid::new_v4(),
            writer: Writer {
                sender,
                metrics: metrics.clone(),
            },
            seq: AtomicU32::new(1),
            upstream_sends: AtomicU32::new(0),
            nodes: Mutex::new(RequestNodes::default()),
            stream_failed: AtomicBool::new(false),
            body_capture: None,
            flow: None,
        });
        let scope = Scope {
            parent: trace.id,
            trace,
            path: Vec::new(),
            gateway: None,
            request_id: None,
        };
        CURRENT
            .scope(scope, async {
                event("key_selected", Target::default());
                event("cooldown_deferred", Target::default());
                let Record::Step(first) = receiver.try_recv().unwrap() else {
                    panic!("expected step")
                };
                assert_eq!(first.seq, 1);
                assert!(first.span_id.is_none());
                assert!(receiver.try_recv().is_err());
                let mut span = Span::start(Target::default()).unwrap();
                span.status(StatusCode::OK);
                span.finish(None);
                drop(span);
                let Record::Step(next) = receiver.try_recv().unwrap() else {
                    panic!("expected span")
                };
                assert_eq!(next.seq, 3);
                assert!(next.span_id.is_some());
            })
            .await;
        assert!(metrics
            .prometheus_output()
            .contains("request_trace_dropped_total 1"));
    }
}
