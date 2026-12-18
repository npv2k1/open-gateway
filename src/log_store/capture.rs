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
    gateway: String,
    redactor: Arc<LogBodyRedactor>,
    state: Mutex<CaptureState>,
}

#[derive(Default)]
struct CaptureState {
    // A body is eligible only after the router has authenticated its caller.
    // Once closed, detached work cannot append to this HTTP trace.
    authenticated: bool,
    closed: bool,
    credentials: Vec<String>,
    parts: Vec<RawPart>,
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
        gateway: String,
        redactor: Arc<LogBodyRedactor>,
    ) -> Self {
        Self {
            store,
            id,
            ts,
            gateway,
            redactor,
            state: Mutex::new(CaptureState::default()),
        }
    }

    pub(crate) fn authenticate(&self, credential: &str, allowed: bool) {
        let mut state = self.state.lock().unwrap();
        if state.closed || state.authenticated {
            return;
        }
        if !allowed {
            state.closed = true;
            state.parts.clear();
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
            state.closed = true;
            state.parts.clear();
            state.credentials.clear();
        } else {
            state.credentials.push(credential.to_owned());
        }
    }

    pub(crate) fn tap(
        self: &Arc<Self>,
        headers: &HeaderMap,
        body: Body,
        kind: &'static str,
    ) -> Body {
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
            kind,
            limit,
            part: None,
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
        if !state.authenticated || state.closed {
            return;
        }
        if let Some(secret) = secret {
            Self::remember(&mut state, secret);
        }
        if state.closed || body.is_empty() || gateway != self.gateway {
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
        state.closed = true;
        let parts = std::mem::take(&mut state.parts);
        if !state.authenticated || matches!(status, None | Some(401 | 403)) || parts.is_empty() {
            return;
        }
        self.store.enqueue(QueuedTrace {
            id: self.id,
            ts: self.ts.clone(),
            gateway: self.gateway.clone(),
            redactor: self.redactor.clone(),
            credentials: std::mem::take(&mut state.credentials),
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
    kind: &'static str,
    limit: usize,
    part: Option<RawPart>,
    done: bool,
}

impl TappedBody {
    fn push(&mut self, bytes: &Bytes) {
        if self.done || bytes.is_empty() {
            return;
        }
        let used = self.part.as_ref().map_or(0, |part| part.bytes.len());
        if bytes.len() > self.limit - used {
            self.discard();
            return;
        }
        if self.part.is_none() {
            let Some(permit) = self.capture.store.reserve(self.limit) else {
                self.discard();
                return;
            };
            self.part = Some(RawPart {
                kind: self.kind,
                span_id: None,
                bytes: Vec::with_capacity(self.limit),
                _permit: permit,
            });
        }
        if let Some(part) = &mut self.part {
            part.bytes.extend_from_slice(bytes);
        }
    }

    fn complete(&mut self) {
        self.done = true;
        if let Some(part) = self.part.take() {
            let mut state = self.capture.state.lock().unwrap();
            if !state.closed {
                state.parts.push(part);
            }
        }
    }

    fn discard(&mut self) {
        if !self.done {
            self.capture.omit();
            self.done = true;
            self.part = None;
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
