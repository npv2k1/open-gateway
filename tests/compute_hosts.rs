use axum::{
    body::{to_bytes, Body},
    http::Request,
    routing::{get, post},
    Json, Router,
};
use open_gateway::{server::LiveGateway, GatewayConfig};
use russh::{
    keys::{
        ssh_key::{private::Ed25519Keypair, LineEnding},
        HashAlg, PrivateKey,
    },
    server, Channel,
};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::watch,
    time::{sleep, timeout},
};
use tower::ServiceExt;

fn key(seed: u8) -> PrivateKey {
    Ed25519Keypair::from_seed(&[seed; 32]).into()
}

#[derive(Clone)]
struct Ssh {
    port: u16,
    logins: Arc<AtomicUsize>,
    reject: Arc<AtomicBool>,
    platform: Arc<AtomicUsize>,
}

impl server::Handler for Ssh {
    type Error = russh::Error;
    async fn auth_password(
        &mut self,
        user: &str,
        password: &str,
    ) -> Result<server::Auth, Self::Error> {
        self.logins.fetch_add(1, Ordering::SeqCst);
        Ok(if user == "runner" && password == "test-only-password" {
            server::Auth::Accept
        } else {
            server::Auth::reject()
        })
    }
    async fn auth_publickey(
        &mut self,
        user: &str,
        verified: server::VerifiedPublicKey<'_>,
    ) -> Result<server::Auth, Self::Error> {
        self.logins.fetch_add(1, Ordering::SeqCst);
        Ok(
            if user == "runner" && verified.public_key == key(2).public_key() {
                server::Auth::Accept
            } else {
                server::Auth::reject()
            },
        )
    }
    async fn channel_open_session(
        &mut self,
        _: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }
    async fn exec_request(
        &mut self,
        id: russh::ChannelId,
        data: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let platform = self.platform.load(Ordering::SeqCst);
        let out = match std::str::from_utf8(data).unwrap() {
            "uname -sm" if platform == 2 => "Darwin x86_64",
            "uname -sm" if platform == 1 => "Darwin arm64",
            "uname -sm" => "Linux x86_64",
            "df -Pk" => "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda 102400 90112 12288 88% /",
            "echo @@stat; cat /proc/stat; echo @@net; cat /proc/net/dev; echo @@disk; cat /proc/diskstats; echo @@uptime; cat /proc/uptime; echo @@thermal; cat /sys/class/thermal/thermal_zone*/temp 2>/dev/null; true" => "@@stat\ncpu  10 0 10 80 0 0 0 0\n@@uptime\n3600.5 1.0\n@@thermal\n55000\n",
            "ps -eo pid=,pmem=,rss=,comm= --sort=-rss | head -n 10" => "812 40.0 3355443 ollama",
            "nproc; grep -m1 'model name' /proc/cpuinfo || true" => "8\nmodel name : Test CPU",
            "top -l 2 -n 0 -s 1" => "CPU usage: 10.0% user, 15.0% sys, 75.0% idle",
            "netstat -ibn" => "",
            "sysctl -n vm.swapusage kern.boottime" => "total = 1024.00M  used = 256.00M  free = 768.00M\n{ sec = 1, usec = 0 }",
            "ps -Amco pid=,pmem=,rss=,comm= | head -n 10" => "99 5.0 1048576 Ollama",
            "ioreg -r -d 1 -c IOAccelerator | grep -o '\"Device Utilization %\"=[0-9]*'" => if platform == 1 { "\"Device Utilization %\"=37" } else { "" },
            "sysctl -n machdep.cpu.brand_string hw.ncpu" => "Apple M2\n8",
            "PATH=/opt/homebrew/bin:/usr/local/bin:/snap/bin:/Applications/Ollama.app/Contents/Resources:$PATH command -v ollama" => "/usr/bin/ollama",
            "cat /etc/os-release" => "PRETTY_NAME=\"Debian\"",
            "cat /proc/meminfo" => "MemTotal: 8388608 kB\nMemAvailable: 1048576 kB",
            "cat /proc/loadavg" => "1.5 1.2 1.1",
            "nvidia-smi --query-gpu=name,memory.total,memory.used,utilization.gpu,temperature.gpu,power.draw --format=csv,noheader,nounits" => if platform == 0 { "RTX, 8192, 6000, 75, 71, 220" } else { "" },
            "rocm-smi --showmeminfo vram --showuse --showtemp --showpower --json" => if platform == 3 {r#"{"card0":{"GPU use (%)":"36"}}"#} else { "" },
            "systemctl show ollama.service -p LoadState --value" => "loaded",
            "sysctl -n hw.memsize" => "8589934592",
            "vm_stat" => "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free: 512.\nPages inactive: 512.",
            "sysctl -n vm.loadavg" => "{ 0.5 0.7 1.0 }",
            "system_profiler SPDisplaysDataType" if platform == 2 => "Chipset Model: Intel Iris",
            "system_profiler SPDisplaysDataType" => "Chipset Model: Apple M2\nTotal Number of Cores: 10",
            "PATH=/opt/homebrew/bin:/usr/local/bin:/snap/bin:/Applications/Ollama.app/Contents/Resources:$PATH brew services list" if platform == 2 => "",
            "test -d /Applications/Ollama.app && echo installed" if platform == 2 => "installed",
            "PATH=/opt/homebrew/bin:/usr/local/bin:/snap/bin:/Applications/Ollama.app/Contents/Resources:$PATH brew services list" => "ollama started runner",
            "test -d /Applications/Ollama.app && echo installed" => "",
            other => panic!("unexpected command {other}"),
        };
        session.channel_success(id)?;
        if !out.is_empty() {
            session.data(id, out.as_bytes())?;
        }
        session.exit_status_request(id, 0)?;
        session.eof(id)?;
        session.close(id)?;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<server::Msg>,
        dest: &str,
        port: u32,
        _: &str,
        _: u32,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if self.reject.swap(false, Ordering::SeqCst)
            || dest != "127.0.0.1"
            || port != self.port as u32
        {
            return Ok(());
        }
        let mut upstream = TcpStream::connect(("127.0.0.1", self.port)).await?;
        reply.accept().await;
        tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut upstream, &mut channel.into_stream()).await;
        });
        Ok(())
    }
}

#[derive(Clone, Default)]
struct Gate {
    offline: Arc<AtomicBool>,
    hold: Arc<AtomicBool>,
    pulls: Arc<AtomicUsize>,
    finish_pull: Arc<tokio::sync::Notify>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}
fn missing_model() -> (axum::http::StatusCode, Json<Value>) {
    (
        axum::http::StatusCode::NOT_FOUND,
        Json(json!({"error":"model not found","other":"private upstream"})),
    )
}

async fn mock_pull(gate: Gate, req: Value) -> Result<Body, (axum::http::StatusCode, Json<Value>)> {
    assert_eq!(req["stream"], true);
    if req["model"] == "missing" {
        return Err(missing_model());
    }
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<String, std::convert::Infallible>>(4);
    tokio::spawn(async move {
        let slow = req["model"] == "slow";
        if slow {
            gate.pulls.fetch_add(1, Ordering::SeqCst);
        }
        for part in [
            "{\"sta",
            "tus\":\"pulling\",\"completed\":5,\"total\":10}\n",
        ] {
            if tx.send(Ok(part.into())).await.is_err() {
                return;
            }
        }
        if slow {
            gate.finish_pull.notified().await;
        }
        let last = match req["model"].as_str().unwrap() {
            "llama:8b" | "slow" => json!({"status":"success"}),
            "bad" => json!({"error":"pull model manifest: file does not exist"}),
            "long" => json!({"error":"ế".repeat(350)}),
            _ => return,
        };
        let _ = tx.send(Ok(last.to_string())).await;
    });
    Ok(Body::from_stream(
        tokio_stream::wrappers::ReceiverStream::new(rx),
    ))
}

async fn mock_http(text: &'static str, gate: Gate) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let offline = gate.offline.clone();
    let pull_gate = gate.clone();
    let app=Router::new().route("/api/version",get(move ||{
        let down=offline.load(Ordering::SeqCst);
        async move {if down {Err(axum::http::StatusCode::SERVICE_UNAVAILABLE)}else{Ok(Json(json!({"version":"test"})))}}
    })).route("/api/ps",get(|| async {Json(json!({"models":[{"name":"llama:8b"}]}))}))
        .route("/api/tags",get(||async{Json(json!({"models":[{"name":"llama:8b","size":12345}]}))}))
        .route("/api/show",post(|Json(req):Json<Value>|async move{
            if req["model"]=="missing"{return Err(missing_model())}
            assert_eq!(req,json!({"model":"llama:8b"}));
            Ok(Json(json!({"capabilities":["completion"],"details":{"family":"llama"}})))
        }))
        .route("/api/delete",axum::routing::delete(|Json(req):Json<Value>|async move{
            if req["model"]=="missing"{return Err(missing_model())}
            assert_eq!(req,json!({"model":"llama:8b"}));
            Ok(axum::http::StatusCode::NO_CONTENT)
        }))
        .route("/api/generate",post(|Json(req):Json<Value>|async move{
            assert_eq!(req,json!({"model":"llama:8b","keep_alive":0,"stream":false}));
            Json(json!({"done":true}))
        }))
        .route("/api/embed",post(|Json(req):Json<Value>|async move{
            assert_eq!(req,json!({"model":"vector","keep_alive":0,"input":""}));
            Json(json!({}))
        }))
        .route("/api/pull",post(move |Json(req):Json<Value>|mock_pull(pull_gate.clone(),req)))
        .route("/v1/chat/completions",post(move |Json(req):Json<Value>| {
            let gate=gate.clone();
            async move {
            if gate.hold.swap(false,Ordering::SeqCst) {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
            Json(json!({"id":"mock","object":"chat.completion","created":1,"model":req["model"],"choices":[{"index":0,"message":{"role":"assistant","content":text},"finish_reason":"stop"}]}))
        }}));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    port
}

const HOST: &str = "/_gateway/api/hosts/gpu";

async fn start_ssh(handler: Ssh) -> (u16, watch::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ssh_port = listener.local_addr().unwrap().port();
    let (drop_conn, rx) = watch::channel(());
    tokio::spawn(async move {
        let config = Arc::new(server::Config {
            keys: vec![key(1)],
            auth_rejection_time: Duration::ZERO,
            ..Default::default()
        });
        while let Ok((socket, _)) = listener.accept().await {
            let mut shutdown = rx.clone();
            shutdown.borrow_and_update();
            let handler = handler.clone();
            let config = config.clone();
            tokio::spawn(async move {
                if let Ok((_, session)) = server::start_stream(config, socket, handler).await {
                    tokio::select! {_ = session=>{},_ = shutdown.changed()=>{}}
                }
            });
        }
    });
    (ssh_port, drop_conn)
}
async fn call(app: &Router, method: &str, path: &str, body: Value, expected: u16) -> Value {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("Content-Type", "application/json")
                .header("Authorization", "admin-token")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let code = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(!text.contains("test-only-password") && !text.contains("PRIVATE KEY"));
    assert_eq!(code, expected, "{method} {path}: {text}");
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

async fn wait_metrics(app: &Router, os: &str, count: usize) -> Value {
    timeout(Duration::from_secs(10), async {
        loop {
            let value = call(app, "GET", &format!("{HOST}/metrics"), Value::Null, 200).await;
            if value["latest"]["profile"]["os"] == os
                && value["history"].as_array().unwrap().len() >= count
            {
                return value["latest"].clone();
            }
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .unwrap()
}

async fn wait_state(app: &Router, expected: &str) {
    timeout(Duration::from_secs(10), async {
        loop {
            if call(app, "GET", HOST, Value::Null, 200).await["status"] == expected {
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("host did not reach {expected}"));
}

async fn chat(app: &Router, expected: &str) {
    let body = call(
        app,
        "POST",
        "/llm/v1/chat/completions",
        json!({"model":"local-first","messages":[{"role":"user","content":"hello"}]}),
        200,
    )
    .await;
    assert_eq!(body["choices"][0]["message"]["content"], expected);
}

#[test]
fn host_config_is_strict_and_defaults_to_key() {
    let text = "[hosts.gpu]\nhost='gpu.local'\nuser='runner'\n";
    let cfg = GatewayConfig::parse(text).unwrap();
    let host = &cfg.hosts["gpu"];
    assert_eq!(host.port, 22);
    assert_eq!(host.ollama.port, 11434);
    assert_eq!(host.ollama.host, "127.0.0.1");
    assert_eq!(host.auth, open_gateway::config::HostAuth::Key);
    for field in [
        "password='bad'",
        "private_key='bad'",
        "passphrase='bad'",
        "port=0",
        "fingerprint='bad'",
    ] {
        let error = GatewayConfig::parse(&format!("{text}{field}")).unwrap_err();
        assert!(!error.to_string().contains("'bad'"));
    }
    assert!(GatewayConfig::parse(
        "[gateways.llm]\nkind='llm'\n[gateways.llm.providers.x]\nhost='missing'"
    )
    .unwrap_err()
    .to_string()
    .contains("Unknown compute host"));
}

#[tokio::test]
async fn pinned_tunnel_routes_reconnects_and_fails_over() {
    std::env::set_var(
        "OPEN_GATEWAY_SECRET_KEY",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    );
    let gate = Gate::default();
    let reject = Arc::new(AtomicBool::new(false));
    let port = mock_http("ollama", gate.clone()).await;
    let fallback = mock_http("cloud", Gate::default()).await;
    let logins = Arc::new(AtomicUsize::new(0));
    let platform = Arc::new(AtomicUsize::new(0));
    let handler = Ssh {
        platform: platform.clone(),
        port,
        logins: logins.clone(),
        reject: reject.clone(),
    };
    let (ssh_port, drop_conn) = start_ssh(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let db = dir.path().join("hosts.db");
    let text = format!(
        r#"
[ui]
enabled=true
[admin]
enabled=true
[master_access_token]
enabled=true
tokens=["admin-token"]
[llm]
db_path="{}"
[hosts.gpu]
host="127.0.0.1"
port={ssh_port}
user="runner"
auth="password"
[hosts.gpu.ollama]
port={port}
[gateways.llm]
kind="llm"
path="/llm/v1"
default=true
[gateways.llm.providers.local]
host="gpu"
[gateways.llm.providers.cloud]
base_url="http://127.0.0.1:{fallback}/v1"
[[gateways.llm.combos]]
id="local-first"
targets=[{{provider="local",model="qwen",priority=1}},{{provider="cloud",model="backup",priority=2}}]
"#,
        db.display()
    );
    std::fs::write(&path, &text).unwrap();
    let config = GatewayConfig::parse(&text).unwrap();
    let mut host = json!(config.hosts["gpu"]);
    let app = LiveGateway::new(
        path.to_string_lossy().into(),
        config,
        Some(text),
        watch::channel(false).0,
    )
    .unwrap()
    .outer_router();
    let unauthorized = app
        .clone()
        .oneshot(Request::get(HOST).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), 401);
    let list = call(&app, "GET", "/_gateway/api/hosts", Value::Null, 200).await;
    assert_eq!(list["hosts"][0]["status"], "unpinned");
    assert_eq!(list["secret_key_configured"], true);
    let detect = format!("{HOST}/detect");
    call(&app, "POST", &detect, Value::Null, 409).await;
    let test = format!("{HOST}/test");
    let secret = format!("{HOST}/secret");
    let password = json!({"password":"test-only-password"});
    call(&app, "PUT", &secret, password.clone(), 409).await;
    let pin = call(&app, "POST", &test, Value::Null, 200).await["fingerprint"].clone();
    assert_eq!(
        pin,
        key(1).public_key().fingerprint(HashAlg::Sha256).to_string()
    );
    chat(&app, "cloud").await;
    host["fingerprint"] = json!(key(3).public_key().fingerprint(HashAlg::Sha256).to_string());
    call(&app, "PUT", HOST, host.clone(), 200).await;
    call(&app, "PUT", &secret, password.clone(), 204).await;
    wait_state(&app, "fingerprint_mismatch").await;
    assert_eq!(logins.load(Ordering::SeqCst), 0);
    host["fingerprint"] = pin;
    call(&app, "PUT", HOST, host.clone(), 200).await;
    wait_state(&app, "missing_secret").await;
    let stale = app
        .clone()
        .oneshot(
            Request::put(&secret)
                .header("Authorization", "admin-token")
                .header("If-Match", list["revision"].as_str().unwrap())
                .header("Content-Type", "application/json")
                .body(Body::from(password.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stale.status(), 409);
    call(&app, "PUT", &secret, password, 204).await;
    wait_state(&app, "connected").await;
    assert_eq!(
        call(&app, "POST", &test, Value::Null, 200).await["ollama_reachable"],
        true
    );
    chat(&app, "ollama").await;
    chat(&app, "ollama").await;
    assert_eq!(logins.load(Ordering::SeqCst), 1);
    let linux = wait_metrics(&app, "Linux", 1).await;
    assert_eq!(linux["profile"]["gpu_kind"], "nvidia");
    assert_eq!(linux["profile"]["service_manager"], "systemd");
    assert_eq!(linux["profile"]["ollama_port"], port);
    assert_eq!(linux["sample"]["vram_used_mib"], 6000);
    assert_eq!(linux["models"][0], "llama:8b");
    assert_eq!(linux["profile"]["cpu_model"], "Test CPU");
    assert_eq!(linux["profile"]["cpu_cores"], 8);
    assert_eq!(linux["sample"]["uptime_s"], 3600);
    assert_eq!(linux["sample"]["cpu_temp_c"], 55.0);
    assert_eq!(linux["gpus"][0]["name"], "RTX");
    assert_eq!(linux["disks"][0]["used_mib"], 88);
    assert_eq!(linux["processes"][0]["rss_mib"], 3276);
    platform.store(1, Ordering::SeqCst);
    call(&app, "POST", &detect, Value::Null, 202).await;
    let apple = wait_metrics(&app, "macOS", 2).await;
    assert_eq!(apple["profile"]["gpu_kind"], "apple_silicon");
    assert_eq!(apple["profile"]["gpu_cores"], 10);
    assert_eq!(apple["profile"]["service_manager"], "brew");
    assert_eq!(apple["sample"]["gpu_pct"], 37.0);
    assert_eq!(apple["sample"]["cpu_pct"], 25.0);
    assert_eq!(apple["sample"]["swap_used_mib"], 256);
    assert_eq!(apple["profile"]["cpu_model"], "Apple M2");
    assert_eq!(apple["processes"][0]["name"], "Ollama");
    for (index, os, kind, manager) in [
        (2, "macOS", "cpu", "app"),
        (3, "Linux", "amd", "systemd"),
        (4, "Linux", "cpu", "systemd"),
    ] {
        platform.store(index, Ordering::SeqCst);
        call(&app, "POST", &detect, Value::Null, 202).await;
        let snapshot = wait_metrics(&app, os, index + 1).await;
        assert_eq!(snapshot["profile"]["gpu_kind"], kind);
        assert_eq!(snapshot["profile"]["service_manager"], manager);
        assert_eq!(
            snapshot["sample"]["gpu_pct"],
            if index == 3 { json!(36.0) } else { Value::Null }
        );
        assert!(snapshot["sample"]["vram_used_mib"].is_null());
    }
    assert_eq!(linux["profile"]["ollama_version"], "test");
    assert_eq!(linux["ollama_up"], true);
    gate.offline.store(true, Ordering::SeqCst);
    call(&app, "POST", &detect, Value::Null, 202).await;
    assert_eq!(wait_metrics(&app, "Linux", 6).await["ollama_up"], false);
    chat(&app, "cloud").await;
    gate.offline.store(false, Ordering::SeqCst);
    call(&app, "POST", &test, Value::Null, 200).await;
    chat(&app, "ollama").await;
    // An unrelated config reload must reuse the established SSH connection.
    call(
        &app,
        "POST",
        "/_gateway/api/hosts",
        json!({"name":"other","config":{"host":"other.local","user":"runner"}}),
        200,
    )
    .await;
    call(
        &app,
        "DELETE",
        "/_gateway/api/hosts/other",
        Value::Null,
        200,
    )
    .await;
    chat(&app, "ollama").await;
    assert_eq!(logins.load(Ordering::SeqCst), 1);
    // Hold request B open, then reject A on its own channel.
    gate.hold.store(true, Ordering::SeqCst);
    let other = app.clone();
    let pending = tokio::spawn(async move {
        chat(&other, "ollama").await;
    });
    timeout(Duration::from_secs(5), gate.entered.notified())
        .await
        .unwrap();
    reject.store(true, Ordering::SeqCst);
    assert_eq!(
        call(&app, "POST", &test, Value::Null, 200).await["ollama_reachable"],
        false
    );
    assert!(!reject.load(Ordering::SeqCst));
    gate.release.notify_one();
    timeout(Duration::from_secs(5), pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(logins.load(Ordering::SeqCst), 1);
    exercise_ollama(&app, &gate).await;
    drop_conn.send_replace(());
    wait_state(&app, "disconnected").await;
    chat(&app, "cloud").await;
    wait_state(&app, "connected").await;
    chat(&app, "ollama").await;
    let conn = rusqlite::Connection::open(db).unwrap();
    let blob: Vec<u8> = conn
        .query_row(
            "SELECT ciphertext FROM host_secrets WHERE name='gpu'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!String::from_utf8_lossy(&blob).contains("test-only-password"));
    host["auth"] = json!("key");
    call(&app, "PUT", HOST, host, 200).await;
    wait_state(&app, "missing_secret").await;
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM host_secrets", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let pem = key(2).to_openssh(LineEnding::LF).unwrap();
    call(
        &app,
        "PUT",
        &secret,
        json!({"private_key":pem.as_str()}),
        204,
    )
    .await;
    wait_state(&app, "connected").await;
    chat(&app, "ollama").await;
    call(&app, "DELETE", &secret, Value::Null, 204).await;
    wait_state(&app, "missing_secret").await;
    chat(&app, "cloud").await;
    call(&app, "DELETE", HOST, Value::Null, 400).await;
    let saved = std::fs::read_to_string(path).unwrap();
    assert!(!saved.contains("test-only-password") && !saved.contains("PRIVATE KEY"));
}

async fn exercise_ollama(app: &Router, gate: &Gate) {
    let url = |path: &str| format!("{HOST}/ollama/{path}");
    let unauthorized = app
        .clone()
        .oneshot(Request::get(url("tags")).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), 401);
    let stale = app
        .clone()
        .oneshot(
            Request::delete(url("delete"))
                .header("Authorization", "admin-token")
                .header("If-Match", "old-config")
                .header("Content-Type", "application/json")
                .body(Body::from(json!({"model":"llama:8b"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stale.status(), 200);
    for (method, path) in [("DELETE", "delete"), ("POST", "show")] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(url(path))
                    .header("Authorization", "admin-token")
                    .header("Content-Type", "application/json")
                    .body(Body::from(json!({"model":"missing"}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 404);
        assert_eq!(
            to_bytes(response.into_body(), 4096).await.unwrap(),
            "model not found"
        );
    }
    for path in ["tags", "ps"] {
        assert_eq!(
            call(app, "GET", &url(path), Value::Null, 200).await["models"][0]["name"],
            "llama:8b"
        );
    }
    let model = json!({"model":"llama:8b"});
    assert_eq!(
        call(app, "POST", &url("show"), model.clone(), 200).await["details"]["family"],
        "llama"
    );
    call(app, "POST", &url("show"), json!({"model":"../bad"}), 400).await;
    call(
        app,
        "POST",
        &url("pull"),
        json!({"model":"x","insecure":true}),
        422,
    )
    .await;
    // Disconnect after receiving progress. No subscriber remains until the next POST.
    let first = start_pull(app, "slow").await;
    let mut stream = first.into_data_stream();
    use futures::StreamExt;
    timeout(Duration::from_secs(5), async {
        while let Some(chunk) = stream.next().await {
            if std::str::from_utf8(&chunk.unwrap())
                .unwrap()
                .contains("pulling")
            {
                return;
            }
        }
        panic!("stream ended before progress");
    })
    .await
    .unwrap();
    drop(stream);
    let jobs = call(app, "GET", &url("pulls"), Value::Null, 200).await;
    assert_eq!(jobs["pulls"][0]["model"], "slow");
    assert_eq!(jobs["pulls"][0]["progress"]["completed"], 5);
    let mut resumed = start_pull(app, "slow").await.into_data_stream();
    let first = resumed.next().await.unwrap().unwrap();
    assert!(std::str::from_utf8(&first).unwrap().contains("pulling"));
    gate.finish_pull.notify_one();
    let last = timeout(Duration::from_secs(5), resumed.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(std::str::from_utf8(&last).unwrap().contains("success"));
    assert_eq!(gate.pulls.load(Ordering::SeqCst), 1);
    for name in ["llama:8b", "bad", "truncated", "long", "missing"] {
        let body = String::from_utf8(
            to_bytes(start_pull(app, name).await, 4096)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(!body.contains("private upstream"));
        let last: Value = serde_json::from_str(
            body.lines()
                .rev()
                .find_map(|l| l.strip_prefix("data:"))
                .unwrap(),
        )
        .unwrap();
        match name {
            "llama:8b" => assert_eq!(last["status"], "success"),
            "bad" => assert_eq!(last["error"], "pull model manifest: file does not exist"),
            "long" => assert_eq!(last["error"], "ế".repeat(300)),
            "missing" => assert_eq!(last["error"], "model not found"),
            _ => assert!(last["error"].is_string()),
        }
    }
    call(app, "POST", &url("unload"), model.clone(), 200).await;
    call(
        app,
        "POST",
        &url("unload"),
        json!({"model":"vector","embedding":true}),
        200,
    )
    .await;
    call(app, "DELETE", &url("delete"), model, 200).await;
}

async fn start_pull(app: &Router, name: &str) -> Body {
    let response = app
        .clone()
        .oneshot(
            Request::post(format!("{HOST}/ollama/pull"))
                .header("Authorization", "admin-token")
                .header("If-Match", "old-config")
                .header("Content-Type", "application/json")
                .body(Body::from(json!({"model":name}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    response.into_body()
}

#[tokio::test]
async fn connect_logs_in_before_saving_host_and_credential() {
    std::env::set_var(
        "OPEN_GATEWAY_SECRET_KEY",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    );
    let port = mock_http("ollama", Gate::default()).await;
    let (ssh_port, _keep) = start_ssh(Ssh {
        platform: Default::default(),
        port,
        logins: Default::default(),
        reject: Default::default(),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let text = format!(
        "[ui]\nenabled=true\n[admin]\nenabled=true\n[master_access_token]\nenabled=true\ntokens=[\"admin-token\"]\n[llm]\ndb_path=\"{}\"\n",
        dir.path().join("hosts.db").display()
    );
    std::fs::write(&path, &text).unwrap();
    let app = LiveGateway::new(
        path.to_string_lossy().into(),
        GatewayConfig::parse(&text).unwrap(),
        Some(text),
        watch::channel(false).0,
    )
    .unwrap()
    .outer_router();
    let connect = format!("{HOST}/connect");
    let host = json!({"host":"127.0.0.1","port":ssh_port,"user":"runner","auth":"password","ollama":{"port":port}});

    // Wrong password: nothing is saved.
    let wrong = call(
        &app,
        "POST",
        &connect,
        json!({"config":host,"secret":{"password":"nope"}}),
        422,
    )
    .await;
    assert!(wrong["error"].as_str().unwrap().contains("login failed"));
    let list = call(&app, "GET", "/_gateway/api/hosts", Value::Null, 200).await;
    assert_eq!(list["hosts"].as_array().unwrap().len(), 0);
    call(
        &app,
        "POST",
        &connect,
        json!({"config":host,"secret":null}),
        400,
    )
    .await;

    // Right password: host pinned on first use, saved and connected.
    let ok = call(
        &app,
        "POST",
        &connect,
        json!({"config":host,"secret":{"password":"test-only-password"}}),
        200,
    )
    .await;
    let pin = key(1).public_key().fingerprint(HashAlg::Sha256).to_string();
    assert_eq!(
        (ok["fingerprint"].as_str(), ok["first_use"].as_bool()),
        (Some(pin.as_str()), Some(true))
    );
    wait_state(&app, "connected").await;
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains(&pin) && !saved.contains("test-only-password"));

    // Editing without re-entering the password keeps the stored credential.
    let again = call(&app, "POST", &connect, json!({"config":host}), 200).await;
    assert_eq!(again["first_use"], false);
    wait_state(&app, "connected").await;

    // Removing the host clears its credential.
    call(&app, "DELETE", HOST, Value::Null, 200).await;
    let list = call(&app, "GET", "/_gateway/api/hosts", Value::Null, 200).await;
    assert_eq!(list["hosts"].as_array().unwrap().len(), 0);
    call(&app, "POST", &connect, json!({"config":host}), 400).await;
}
