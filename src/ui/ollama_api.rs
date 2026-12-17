//! Admin routes mounted inside the same token guard as host credentials.
use super::*;
use crate::hosts::{Ollama, Tunnel};
use serde_json::{json, Value};

pub(super) fn routes(router: Router<AppState>, base: &str) -> Router<AppState> {
    let prefix = format!("{base}/api/hosts/:name/ollama");
    router
        .route(&format!("{prefix}/tags"), get(tags))
        .route(&format!("{prefix}/ps"), get(ps))
        .route(&format!("{prefix}/show"), post(show))
        .route(&format!("{prefix}/pull"), post(pull))
        .route(&format!("{prefix}/delete"), delete(remove))
        .route(&format!("{prefix}/unload"), post(unload))
}

fn connected<'a>(state: &'a AppState, name: &str) -> Result<&'a Tunnel, StatusCode> {
    if !state.config.hosts.contains_key(name) {
        return Err(StatusCode::NOT_FOUND);
    }
    state
        .llm
        .selector()
        .hosts
        .ready(name)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}

type Reply = Result<Json<Value>, StatusCode>;
async fn list(state: &AppState, name: &str, path: &'static str) -> Reply {
    connected(state, name)?
        .monitor
        .ollama
        .get(path)
        .await
        .filter(|data| data["models"].is_array())
        .map(Json)
        .ok_or(StatusCode::BAD_GATEWAY)
}
async fn tags(State(state): State<AppState>, Path(name): Path<String>) -> Reply {
    list(&state, &name, "tags").await
}
async fn ps(State(state): State<AppState>, Path(name): Path<String>) -> Reply {
    list(&state, &name, "ps").await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Model {
    model: String,
}
impl Model {
    fn checked(&self) -> Result<&str, StatusCode> {
        let id = &self.model;
        if id.is_empty()
            || id.len() > 256
            || !id.split('/').all(|part| {
                part.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
            })
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(id)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Unload {
    model: String,
    #[serde(default)]
    embedding: bool,
}

async fn action(tunnel: &Tunnel, request: reqwest::RequestBuilder) -> Reply {
    let data = Ollama::json(request.timeout(Duration::from_secs(60)))
        .await
        .ok_or(StatusCode::BAD_GATEWAY)?;
    tunnel.monitor.request_detection();
    Ok(Json(data))
}
async fn show(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(input): Json<Model>,
) -> Reply {
    let api = &connected(&state, &name)?.monitor.ollama;
    let request = api
        .client
        .post(format!("{}/api/show", api.base))
        .json(&json!({"model": input.checked()?}))
        .timeout(Duration::from_secs(15));
    Ollama::json(request)
        .await
        .map(Json)
        .ok_or(StatusCode::BAD_GATEWAY)
}
async fn remove(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Model>,
) -> Reply {
    crate::handlers::check_revision(&headers, &state.config).map_err(|_| StatusCode::CONFLICT)?;
    let tunnel = connected(&state, &name)?;
    let api = &tunnel.monitor.ollama;
    let request = api
        .client
        .delete(format!("{}/api/delete", api.base))
        .json(&json!({"model":input.checked()?}));
    // Ollama versions differ on whether DELETE returns a JSON body.
    let response = request
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    if !response.status().is_success() {
        return Err(StatusCode::BAD_GATEWAY);
    }
    tunnel.monitor.request_detection();
    Ok(Json(json!({})))
}
async fn unload(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Unload>,
) -> Reply {
    crate::handlers::check_revision(&headers, &state.config).map_err(|_| StatusCode::CONFLICT)?;
    let tunnel = connected(&state, &name)?;
    let api = &tunnel.monitor.ollama;
    let id = Model { model: input.model };
    let (path, body) = if input.embedding {
        (
            "embed",
            json!({"model":id.checked()?,"input":"","keep_alive":0}),
        )
    } else {
        (
            "generate",
            json!({"model":id.checked()?,"keep_alive":0,"stream":false}),
        )
    };
    action(
        tunnel,
        api.client
            .post(format!("{}/api/{path}", api.base))
            .json(&body),
    )
    .await
}

async fn pull(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Model>,
) -> Result<Response, StatusCode> {
    crate::handlers::check_revision(&headers, &state.config).map_err(|_| StatusCode::CONFLICT)?;
    let api = &connected(&state, &name)?.monitor.ollama;
    let response = api
        .client
        .post(format!("{}/api/pull", api.base))
        .json(&json!({"model":input.checked()?,"stream":true}))
        .timeout(Duration::from_secs(7200))
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    if !response.status().is_success() {
        return Err(StatusCode::BAD_GATEWAY);
    }
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        tokio::select! {
            _ = tx.closed() => {},
            result = relay(response, &tx) => {
                if result.is_err() {
                    let event = Event::default().data(r#"{"error":"Pull failed or stream interrupted"}"#);
                    let _ = tx.send(Ok(event)).await;
                }
            }
        }
    });
    Ok(Sse::new(ReceiverStream::new(rx))
        .keep_alive(KeepAlive::default())
        .into_response())
}

type Progress = mpsc::Sender<Result<Event, Infallible>>;

// HTTP chunks can split a JSON record or contain several records.
async fn relay(mut response: reqwest::Response, tx: &Progress) -> Result<(), ()> {
    let mut pending = Vec::new();
    loop {
        let chunk = response.chunk().await.map_err(|_| ())?;
        let bytes = chunk.as_deref().unwrap_or(b"\n");
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            if pending.len() + part.len() > 65536 {
                return Err(());
            }
            pending.extend_from_slice(part);
            if !pending.ends_with(b"\n") {
                continue;
            }
            if pending.iter().all(u8::is_ascii_whitespace) {
                pending.clear();
                continue;
            }
            let row: Value = serde_json::from_slice(&pending).map_err(|_| ())?;
            pending.clear();
            if row.get("error").is_some() {
                return Err(());
            }
            let status = row["status"].as_str().ok_or(())?;
            let progress = json!({"status":status,"digest":row["digest"].as_str(),
                "completed":row["completed"].as_u64(),"total":row["total"].as_u64()});
            tx.send(Ok(Event::default().json_data(progress).map_err(|_| ())?))
                .await
                .map_err(|_| ())?;
            if status == "success" {
                return Ok(());
            }
        }
        if chunk.is_none() {
            return Err(());
        }
    }
}
