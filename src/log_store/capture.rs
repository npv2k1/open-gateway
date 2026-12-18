use super::{BodyPart, Stats, Store, StoredTrace, MAX_UPSTREAM_BODIES};
use crate::capture::redact::LogBodyRedactor;
use axum::{
    body::{Body, Bytes},
    http::{header, HeaderMap},
};
use http_body::{Body as HttpBody, Frame, SizeHint};
use std::{
    pin::Pin,
    sync::{atomic::Ordering::Relaxed, Arc, Mutex},
    task::{Context, Poll},
};
use tokio::sync::OwnedSemaphorePermit;
use uuid::Uuid;

pub(crate) struct Capture {
    store: Arc<Store>,
    id: Uuid,
    ts: String,
    redactor: Arc<LogBodyRedactor>,
    state: Mutex<CaptureState>,
}

#[derive(Default)]
struct CaptureState {
    // A body is eligible only after the router has authenticated its caller.
    // Once closed, detached work cannot append to this HTTP trace.
    gateway: Option<String>,
    authenticated: bool,
    closed: bool,
    credentials: Vec<String>,
    parts: Vec<RawPart>,
    pending: [Option<RawPart>; 2],
}

impl CaptureState {
    fn close(&mut self) {
        self.closed = true;
        self.parts.clear();
        self.pending = Default::default();
        self.credentials.clear();
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ClientBody {
    Request,
    Response,
}

impl ClientBody {
    fn kind(self) -> &'static str {
        match self {
            Self::Request => "client_request",
            Self::Response => "client_response",
        }
    }
}

struct RawPart {
    kind: &'static str,
    span_id: Option<Uuid>,
    bytes: Vec<u8>,
    _permit: OwnedSemaphorePermit,
}

impl Capture {
    pub(super) fn new(
        store: Arc<Store>,
        id: Uuid,
        ts: String,
        gateway: Option<String>,
        redactor: Arc<LogBodyRedactor>,
    ) -> Self {
        Self {
            store,
            id,
            ts,
            redactor,
            state: Mutex::new(CaptureState {
                gateway,
                ..CaptureState::default()
            }),
        }
    }

    /// Bind legacy requests once to the gateway selected by the router.
    pub(crate) fn identify(&self, gateway: &str) {
        let mut state = self.state.lock().unwrap();
        if state.closed || state.gateway.is_some() {
            return;
        }
        if self.store.enabled_for(gateway) {
            state.gateway = Some(gateway.to_owned());
        } else {
            state.close();
        }
    }

    pub(crate) fn authenticate(&self, credential: &str, allowed: bool) {
        let mut state = self.state.lock().unwrap();
        if state.closed || state.authenticated {
            return;
        }
        if !allowed {
            state.close();
            return;
        }
        state.authenticated = true;
        Self::remember(&mut state, credential);
    }

    fn remember(state: &mut CaptureState, credential: &str) {
        if credential.is_empty() || state.credentials.iter().any(|known| known == credential) {
            return;
        }
        const MAX_CREDENTIAL_BYTES: usize = 32 * 1024;
        let used: usize = state.credentials.iter().map(String::len).sum();
        if credential.len() > MAX_CREDENTIAL_BYTES - used {
            state.close();
        } else {
            state.credentials.push(credential.to_owned());
        }
    }

    pub(crate) fn tap(self: &Arc<Self>, headers: &HeaderMap, body: Body, side: ClientBody) -> Body {
        if body.is_end_stream() || !is_json(headers) || self.state.lock().unwrap().closed {
            return body;
        }
        let limit = self.store.config.max_body_kb * 1024;
        if body.size_hint().lower() > limit as u64 {
            self.omit();
            return body;
        }
        Body::new(TappedBody {
            body,
            capture: self.clone(),
            side,
            limit,
            done: false,
        })
    }

    pub(crate) fn upstream(
        &self,
        gateway: &str,
        span_id: Uuid,
        kind: &'static str,
        body: &[u8],
        secret: Option<&str>,
    ) {
        let mut state = self.state.lock().unwrap();
        if !state.authenticated || state.closed || state.gateway.is_none() {
            return;
        }
        if let Some(secret) = secret {
            Self::remember(&mut state, secret);
        }
        if state.closed || body.is_empty() || state.gateway.as_deref() != Some(gateway) {
            return;
        }
        if state
            .parts
            .iter()
            .filter(|part| part.span_id.is_some())
            .count()
            >= MAX_UPSTREAM_BODIES
            || body.len() > self.store.config.max_body_kb * 1024
        {
            self.omit();
            return;
        }
        let Some(permit) = self.store.reserve(body.len()) else {
            self.omit();
            return;
        };
        state.parts.push(RawPart {
            kind,
            span_id: Some(span_id),
            bytes: body.to_vec(),
            _permit: permit,
        });
    }

    pub(crate) fn finish(&self, status: Option<u16>) {
        let mut state = self.state.lock().unwrap();
        let parts = std::mem::take(&mut state.parts);
        let gateway = state.gateway.take();
        let credentials = std::mem::take(&mut state.credentials);
        state.close();
        let Some(gateway) = gateway else {
            return;
        };
        if !state.authenticated || matches!(status, None | Some(401 | 403)) || parts.is_empty() {
            return;
        }
        self.store.enqueue(QueuedTrace {
            id: self.id,
            ts: self.ts.clone(),
            gateway,
            redactor: self.redactor.clone(),
            credentials,
            parts,
            max_bytes: self.store.config.max_body_kb * 1024,
        });
    }

    fn omit(&self) {
        self.store.stats.omitted_bodies.fetch_add(1, Relaxed);
    }
}

fn is_json(headers: &HeaderMap) -> bool {
    if headers
        .get(header::CONTENT_ENCODING)
        .is_some_and(|value| value != "identity")
    {
        return false;
    }
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            let mime = value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            mime == "application/json"
                || (mime.starts_with("application/") && mime.ends_with("+json"))
        })
}

struct TappedBody {
    body: Body,
    capture: Arc<Capture>,
    side: ClientBody,
    limit: usize,
    done: bool,
}

impl TappedBody {
    fn push(&mut self, bytes: &Bytes) {
        if self.done || bytes.is_empty() {
            return;
        }
        let mut state = self.capture.state.lock().unwrap();
        if state.closed {
            self.done = true;
            return;
        }
        // Keep partial frames in the capture state too, so closing the capture
        // immediately releases the byte reservation even if the HTTP body is still alive.
        let part = &mut state.pending[self.side as usize];
        let used = part.as_ref().map_or(0, |part| part.bytes.len());
        if bytes.len() > self.limit - used {
            *part = None;
            self.capture.omit();
            self.done = true;
            return;
        }
        if part.is_none() {
            let Some(permit) = self.capture.store.reserve(self.limit) else {
                self.capture.omit();
                self.done = true;
                return;
            };
            *part = Some(RawPart {
                kind: self.side.kind(),
                span_id: None,
                bytes: Vec::with_capacity(self.limit),
                _permit: permit,
            });
        }
        if let Some(part) = part {
            part.bytes.extend_from_slice(bytes);
        }
    }

    fn complete(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        let mut state = self.capture.state.lock().unwrap();
        if let Some(part) = state.pending[self.side as usize].take() {
            state.parts.push(part);
        }
    }

    fn discard(&mut self) {
        if !self.done {
            let mut state = self.capture.state.lock().unwrap();
            if !state.closed {
                self.capture.omit();
            }
            state.pending[self.side as usize] = None;
            self.done = true;
        }
    }
}

impl Drop for TappedBody {
    fn drop(&mut self) {
        if !self.done {
            self.capture.state.lock().unwrap().pending[self.side as usize] = None;
        }
    }
}

impl HttpBody for TappedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let frame = Pin::new(&mut self.body).poll_frame(cx);
        match &frame {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(bytes) = frame.data_ref() {
                    self.push(bytes);
                }
                if self.body.is_end_stream() {
                    self.complete();
                }
            }
            Poll::Ready(None) => self.complete(),
            Poll::Ready(Some(Err(_))) => self.discard(),
            Poll::Pending => {}
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.done && self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

pub(super) struct QueuedTrace {
    id: Uuid,
    ts: String,
    gateway: String,
    redactor: Arc<LogBodyRedactor>,
    credentials: Vec<String>,
    parts: Vec<RawPart>,
    max_bytes: usize,
}

impl QueuedTrace {
    pub(super) fn redact(mut self, stats: &Stats) -> Option<StoredTrace> {
        self.credentials
            .sort_unstable_by_key(|token| std::cmp::Reverse(token.len()));
        let bodies: Vec<_> = self
            .parts
            .into_iter()
            .filter_map(|part| {
                match self
                    .redactor
                    .redact(&part.bytes, self.max_bytes, &self.credentials)
                {
                    Some(body) => Some(BodyPart {
                        kind: part.kind.to_owned(),
                        span_id: part.span_id,
                        body,
                    }),
                    None => {
                        stats.omitted_bodies.fetch_add(1, Relaxed);
                        None
                    }
                }
            })
            .collect();
        (!bodies.is_empty()).then_some(StoredTrace {
            trace_id: self.id,
            ts: self.ts,
            gateway: self.gateway,
            bodies,
        })
    }
}
