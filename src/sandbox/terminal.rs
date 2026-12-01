use super::{error, spawn_worker};
use axum::{
    body::{Body, Bytes},
    extract::Path,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    convert::Infallible,
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, Semaphore},
    time::timeout,
};
use tokio_stream::wrappers::ReceiverStream;

type Address = (String, String);
static HANDLES: LazyLock<Mutex<HashMap<Address, mpsc::Sender<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static SLOTS: Semaphore = Semaphore::const_new(8);

#[derive(Deserialize, Serialize)]
pub(super) struct Size {
    cols: u16,
    rows: u16,
}
impl Size {
    fn valid(&self) -> bool {
        (1..=1000).contains(&self.rows) && (1..=1000).contains(&self.cols)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Control {
    Input { data: String },
    Resize(Size),
}

pub(super) async fn input(Path(address): Path<Address>, Json(frame): Json<Control>) -> Response {
    if matches!(&frame, Control::Resize(size) if !size.valid()) {
        return error(StatusCode::BAD_REQUEST, "invalid_terminal_size");
    }
    let sender = HANDLES.lock().unwrap().get(&address).cloned();
    let Some(sender) = sender else {
        return error(StatusCode::NOT_FOUND, "terminal_closed");
    };
    match sender.try_send(serde_json::to_string(&frame).unwrap() + "\n") {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(mpsc::error::TrySendError::Full(_)) => {
            error(StatusCode::TOO_MANY_REQUESTS, "terminal_busy")
        }
        Err(_) => error(StatusCode::GONE, "terminal_closed"),
    }
}

pub(super) async fn open(Path(id): Path<String>, Json(size): Json<Size>) -> Response {
    if !size.valid() {
        return error(StatusCode::BAD_REQUEST, "invalid_terminal_size");
    }
    if std::env::var_os("OPEN_GATEWAY_SANDBOX_DB").is_none() {
        return error(StatusCode::SERVICE_UNAVAILABLE, "sandbox_disabled");
    }
    let Ok(permit) = SLOTS.try_acquire() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "terminal_capacity");
    };
    let Ok(mut child) = spawn_worker() else {
        return error(StatusCode::BAD_GATEWAY, "adapter_unavailable");
    };
    let terminal = uuid::Uuid::new_v4().to_string();
    let request =
        json!({"op":"terminal", "id":id, "terminal":terminal, "cols":size.cols, "rows":size.rows});
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let startup = async {
        stdin
            .write_all((request.to_string() + "\n").as_bytes())
            .await?;
        lines.next_line().await
    };
    let first = match timeout(Duration::from_secs(25), startup).await {
        Err(_) => return error(StatusCode::GATEWAY_TIMEOUT, "terminal_timeout"),
        Ok(Ok(Some(line))) => line,
        _ => return error(StatusCode::BAD_GATEWAY, "adapter_unavailable"),
    };
    let reply: Value = serde_json::from_str(&first).unwrap_or_default();
    if reply["terminal"].as_str() != Some(&terminal) {
        let status = reply["status"]
            .as_u64()
            .and_then(|v| u16::try_from(v).ok())
            .and_then(|v| StatusCode::from_u16(v).ok())
            .filter(|v| v.is_client_error() || v.is_server_error())
            .unwrap_or(StatusCode::BAD_GATEWAY);
        return error(
            status,
            reply["body"]["error"].as_str().unwrap_or("terminal_failed"),
        );
    }

    let (controls, mut commands) = mpsc::channel::<String>(32);
    let address = (id, terminal);
    HANDLES.lock().unwrap().insert(address.clone(), controls);
    let (output, stream) = mpsc::channel::<Result<Bytes, Infallible>>(8);
    tokio::spawn(async move {
        let _permit = permit;
        let write_controls = async {
            while let Some(line) = commands.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        };
        let forward = async {
            let mut next = Some(first);
            while let Some(line) = next {
                if output.send(Ok(Bytes::from(line + "\n"))).await.is_err() {
                    break;
                }
                next = lines.next_line().await.unwrap_or_default();
            }
        };
        tokio::select! {
            _ = write_controls => {},
            _ = forward => {},
            _ = output.closed() => {},
            _ = tokio::time::sleep(Duration::from_secs(200)) => {},
        }
        HANDLES.lock().unwrap().remove(&address);
        drop(stdin); // The adapter sees EOF, kills the guest PTY and exits.
        let _ = timeout(Duration::from_secs(7), child.wait()).await;
    });
    (
        [
            ("content-type", "application/x-ndjson"),
            ("cache-control", "no-store"),
            ("x-accel-buffering", "no"),
        ],
        Body::from_stream(ReceiverStream::new(stream)),
    )
        .into_response()
}
