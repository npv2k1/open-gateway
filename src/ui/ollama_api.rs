//! Admin routes mounted inside the same token guard as host credentials.
use super::*;
use crate::hosts::{Ollama, Tunnel};
use serde_json::{json, Value};
use std::time::Instant;
use tokio::sync::watch;

pub(super) fn routes(router: Router<AppState>, base: &str) -> Router<AppState> {
    let prefix = format!("{base}/api/hosts/:name/ollama");
    router
        .route(&format!("{prefix}/tags"), get(tags))
        .route(&format!("{prefix}/ps"), get(ps))
        .route(&format!("{prefix}/show"), post(show))
        .route(&format!("{prefix}/pull"), post(pull))
        .route(&format!("{prefix}/pulls"), get(pulls))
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

type Reply = Result<Json<Value>, (StatusCode, String)>;
fn failure(status: StatusCode) -> (StatusCode, String) {
    (status, status.to_string())
}
async fn list(state: &AppState, name: &str, path: &'static str) -> Reply {
    connected(state, name)
        .map_err(failure)?
        .monitor
        .ollama
        .get(path)
        .await
        .filter(|data| data["models"].is_array())
        .map(Json)
        .ok_or_else(|| failure(StatusCode::BAD_GATEWAY))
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
    let data = Ollama::json(request.timeout(Duration::from_secs(60))).await?;
    tunnel.monitor.request_detection();
    Ok(Json(data))
}
async fn show(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(input): Json<Model>,
) -> Reply {
    let api = &connected(&state, &name).map_err(failure)?.monitor.ollama;
    let request = api
        .client
        .post(format!("{}/api/show", api.base))
        .json(&json!({"model": input.checked().map_err(failure)?}))
        .timeout(Duration::from_secs(15));
    Ollama::json(request).await.map(Json)
}
async fn remove(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(input): Json<Model>,
) -> Reply {
    let tunnel = connected(&state, &name).map_err(failure)?;
    let api = &tunnel.monitor.ollama;
    let request = api
        .client
        .delete(format!("{}/api/delete", api.base))
        .json(&json!({"model":input.checked().map_err(failure)?}));
    // Ollama versions differ on whether DELETE returns a JSON body.
    Ollama::send(request.timeout(Duration::from_secs(60))).await?;
    tunnel.monitor.request_detection();
    Ok(Json(json!({})))
}
async fn unload(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(input): Json<Unload>,
) -> Reply {
    let tunnel = connected(&state, &name).map_err(failure)?;
    let api = &tunnel.monitor.ollama;
    let id = Model { model: input.model };
    let (path, body) = if input.embedding {
        (
            "embed",
            json!({"model":id.checked().map_err(failure)?,"input":"","keep_alive":0}),
        )
    } else {
        (
            "generate",
            json!({"model":id.checked().map_err(failure)?,"keep_alive":0,"stream":false}),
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

async fn pulls(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    let api = &connected(&state, &name)?.monitor.ollama;
    let jobs = api.pull_jobs();
    let rows: Vec<_> = jobs
        .iter()
        .map(|(model, rx)| json!({"model":model,"progress":rx.borrow().1}))
        .collect();
    Ok(Json(json!({"pulls":rows})))
}

async fn pull(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(input): Json<Model>,
) -> Result<Response, StatusCode> {
    let api = &connected(&state, &name)?.monitor.ollama;
    let model = input.checked()?;
    let mut jobs = api.pull_jobs();
    let mut rx = if let Some(job) = jobs.get(model).filter(|rx| rx.has_changed().is_ok()) {
        job.clone()
    } else {
        let (tx, rx) = watch::channel((Instant::now(), json!({"status":"Starting"})));
        jobs.insert(model.to_owned(), rx.clone());
        let request = api
            .client
            .post(format!("{}/api/pull", api.base))
            .json(&json!({"model":model,"stream":true}))
            .timeout(Duration::from_secs(7200));
        // The gateway owns the upstream request even with zero SSE subscribers.
        tokio::spawn(async move {
            if let Err(message) = relay(request, &tx).await {
                tx.send_replace((Instant::now(), json!({"error":message})));
            }
        });
        rx
    };
    rx.mark_changed();
    let stream = futures::stream::unfold(rx, |mut rx| async move {
        rx.changed().await.ok()?;
        let event = Event::default().data(rx.borrow_and_update().1.to_string());
        Some((Ok::<_, Infallible>(event), rx))
    });
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response())
}

fn interrupted() -> String {
    "Ollama pull stream interrupted.".into()
}

// HTTP chunks can split a JSON record or contain several records.
async fn relay(
    request: reqwest::RequestBuilder,
    tx: &watch::Sender<(Instant, Value)>,
) -> Result<(), String> {
    let mut response = Ollama::send(request)
        .await
        .map_err(|(_, message)| message)?;
    let mut pending = Vec::new();
    loop {
        let chunk = response.chunk().await.map_err(|_| interrupted())?;
        let bytes = chunk.as_deref().unwrap_or(b"\n");
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            if pending.len() + part.len() > 65536 {
                return Err(interrupted());
            }
            pending.extend_from_slice(part);
            if !pending.ends_with(b"\n") {
                continue;
            }
            if pending.iter().all(u8::is_ascii_whitespace) {
                pending.clear();
                continue;
            }
            let row: Value = serde_json::from_slice(&pending).map_err(|_| interrupted())?;
            pending.clear();
            if row.get("error").is_some() {
                return Err(Ollama::error_message(&row).unwrap_or_else(interrupted));
            }
            let status = row["status"].as_str().ok_or_else(interrupted)?;
            let progress = json!({"status":status,"digest":row["digest"].as_str(),
                "completed":row["completed"].as_u64(),"total":row["total"].as_u64()});
            tx.send_replace((Instant::now(), progress));
            if status == "success" {
                return Ok(());
            }
        }
        if chunk.is_none() {
            return Err(interrupted());
        }
    }
}
