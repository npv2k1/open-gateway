//! Shared, loopback-only OpenSSH direct-tcpip forwards for Ollama.
mod monitor;
mod ollama;
pub(crate) use ollama::Ollama;
mod parse;
mod ssh;
use monitor::Monitor;
pub(crate) use parse::Sample;

use crate::{
    config::{ComputeHost, GatewayConfig, HostAuth},
    storage::Storage,
};
use serde::{Deserialize, Serialize};
pub(crate) use ssh::discover;

/// Log in once with `secret`, checking the pinned fingerprint, then disconnect.
pub(crate) async fn verify(host: &ComputeHost, secret: HostSecret) -> Result<(), Status> {
    match timeout(CONNECT_TIMEOUT, ssh::connect(host, secret)).await {
        Ok(Ok(_session)) => Ok(()),
        Ok(Err(status)) => Err(status),
        Err(_) => Err(Status::Disconnected),
    }
}
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::watch,
    task::JoinSet,
    time::{sleep, timeout},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostSecret {
    private_key: Option<String>,
    passphrase: Option<String>,
    password: Option<String>,
}

impl HostSecret {
    pub(crate) fn matches(&self, auth: HostAuth) -> bool {
        match auth {
            HostAuth::Key => {
                self.password.is_none()
                    && self
                        .private_key
                        .as_ref()
                        .is_some_and(|key| !key.trim().is_empty())
            }
            HostAuth::Password => {
                self.private_key.is_none()
                    && self.passphrase.is_none()
                    && self.password.as_ref().is_some_and(|p| !p.is_empty())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Unpinned,
    MissingSecret,
    InvalidSecret,
    Connecting,
    FingerprintMismatch,
    AuthFailed,
    Disconnected,
    ForwardFailed,
    Connected,
}

#[derive(Clone, Default)]
pub(crate) struct Hosts(HashMap<String, Arc<Tunnel>>);

pub(crate) struct Tunnel {
    config: ComputeHost,
    storage: Arc<Storage>,
    status: watch::Receiver<Status>,
    refresh: watch::Sender<()>,
    pub monitor: Arc<Monitor>,
    pub url: String,
    pub client: reqwest::Client,
}

impl Hosts {
    pub fn changed_identities(&self, config: &GatewayConfig) -> Vec<String> {
        self.0
            .iter()
            .filter_map(|(name, tunnel)| {
                let next = config.hosts.get(name)?;
                let old = &tunnel.config;
                (old.host != next.host
                    || old.port != next.port
                    || old.user != next.user
                    || old.auth != next.auth
                    || old.fingerprint != next.fingerprint)
                    .then(|| name.clone())
            })
            .collect()
    }

    pub fn reconcile(&mut self, config: &GatewayConfig, storage: &Arc<Storage>) {
        self.0.retain(|name, tunnel| {
            config.hosts.get(name) == Some(&tunnel.config) && Arc::ptr_eq(&tunnel.storage, storage)
        });
        for (name, host) in &config.hosts {
            if host.fingerprint.is_none() || self.0.contains_key(name) {
                continue;
            }
            match Tunnel::start(name.clone(), host.clone(), storage.clone()) {
                Ok(tunnel) => {
                    self.0.insert(name.clone(), Arc::new(tunnel));
                }
                Err(_) => tracing::warn!(host = name, "Compute host forward unavailable"),
            }
        }
    }
    pub fn get(&self, name: &str) -> Option<&Tunnel> {
        self.0.get(name).map(Arc::as_ref)
    }
    pub fn ready(&self, name: &str) -> Option<&Tunnel> {
        self.get(name).filter(|t| t.status() == Status::Connected)
    }
}

impl Tunnel {
    fn start(name: String, config: ComputeHost, storage: Arc<Storage>) -> anyhow::Result<Self> {
        let runtime = tokio::runtime::Handle::try_current()?;
        let socket = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        socket.set_nonblocking(true)?;
        let url = format!("http://{}/v1", socket.local_addr()?);
        let listener = TcpListener::from_std(socket)?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let (tx, status) = watch::channel(Status::Connecting);
        let (refresh, rx) = watch::channel(());
        let monitor = Arc::new(Monitor::new(Ollama {
            client: client.clone(),
            base: url.trim_end_matches("/v1").to_owned(),
            pulls: Default::default(),
        }));
        runtime.spawn(run(
            name,
            config.clone(),
            storage.clone(),
            listener,
            tx,
            rx,
            monitor.clone(),
        ));
        Ok(Self {
            config,
            storage,
            status,
            refresh,
            monitor,
            url,
            client,
        })
    }

    pub async fn history(&self, name: &str) -> anyhow::Result<Vec<Sample>> {
        let db = self.storage.clone();
        let host = self.config.clone();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || db.host_history(&name, &host)).await?
    }
    pub fn status(&self) -> Status {
        if self.status.has_changed().is_err() {
            Status::Disconnected
        } else {
            *self.status.borrow()
        }
    }
    pub async fn retry(&self) -> Status {
        let mut rx = self.status.clone();
        rx.borrow_and_update();
        self.refresh();
        timeout(CONNECT_TIMEOUT + Duration::from_secs(1), async {
            rx.changed().await.ok()?;
            let status = rx.wait_for(|s| *s != Status::Connecting).await.ok()?;
            Some(*status)
        })
        .await
        .ok()
        .flatten()
        .unwrap_or(Status::Disconnected)
    }
    pub fn refresh(&self) {
        self.refresh.send_replace(());
    }
}

async fn connect(
    name: &str,
    host: &ComputeHost,
    storage: &Storage,
) -> Result<ssh::Session, Status> {
    let secret = storage
        .host_secret(name, host)
        .map_err(|_| Status::InvalidSecret)?
        .ok_or(Status::MissingSecret)?;
    let session = ssh::connect(host, secret).await?;
    // Do not advertise a healthy target until the server accepts forwarding to Ollama.
    let probe = session
        .channel_open_direct_tcpip(&host.ollama.host, host.ollama.port.into(), "127.0.0.1", 0)
        .await
        .map_err(|_| Status::ForwardFailed)?;
    let _ = probe.close().await;
    Ok(session)
}

async fn run(
    name: String,
    host: ComputeHost,
    storage: Arc<Storage>,
    listener: TcpListener,
    status: watch::Sender<Status>,
    mut refresh: watch::Receiver<()>,
    monitor: Arc<Monitor>,
) {
    let mut delay = 1;
    loop {
        status.send_replace(Status::Connecting);
        let attempt = async {
            let session = match timeout(CONNECT_TIMEOUT, connect(&name, &host, &storage)).await {
                Ok(Ok(session)) => session,
                Ok(Err(error)) => return error,
                Err(_) => return Status::Disconnected,
            };
            monitor.reset();
            status.send_replace(Status::Connected);
            let started = tokio::time::Instant::now();
            let session = Arc::new(session);
            let result = tokio::select! {
                status=forward(session.clone(), &host, &listener)=>status,
                _=monitor.poll(&session,&name,&host,&storage)=>Status::Disconnected,
            };
            if started.elapsed() >= Duration::from_secs(30) {
                delay = 1;
            }
            result
        };
        // Dropping the final registry reference or rotating credentials cancels all channels.
        let error = tokio::select! {
            changed = refresh.changed() => {
                if changed.is_err() { return; }
                delay = 1;
                continue;
            }
            error = attempt => error,
        };
        status.send_replace(error);
        // Never keep retrying a rejected password or a changed host key.
        let retry = matches!(error, Status::Disconnected | Status::ForwardFailed);
        let wait = sleep(Duration::from_secs(delay));
        tokio::pin!(wait);
        delay = (delay * 2).min(60);
        loop {
            tokio::select! {
                changed = refresh.changed() => {
                    if changed.is_err() { return; }
                    delay = 1;
                    break;
                }
                _ = &mut wait, if retry => break,
                accepted = listener.accept() => {
                    if accepted.is_err() { return; }
                }
            }
        }
    }
}

async fn forward(session: Arc<ssh::Session>, host: &ComputeHost, listener: &TcpListener) -> Status {
    let mut channels = JoinSet::new();
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            _ = tick.tick() => {
                if session.is_closed() { return Status::Disconnected; }
            }
            // A rejected channel belongs to one request. Keep other streams alive.
            Some(_) = channels.join_next() => {}
            accepted = listener.accept() => {
                let Ok((mut socket, peer)) = accepted else { return Status::Disconnected };
                let session = session.clone();
                let remote = host.ollama.clone();
                channels.spawn(async move {
                    let open = session.channel_open_direct_tcpip(
                        remote.host, remote.port.into(), "127.0.0.1", peer.port().into(),
                    );
                    let Ok(Ok(channel)) = timeout(CONNECT_TIMEOUT, open).await else { return };
                    let _ = tokio::io::copy_bidirectional(&mut socket, &mut channel.into_stream()).await;
                });
            }
        }
    }
}
