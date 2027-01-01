use axum::{
    body::Body,
    extract::DefaultBodyLimit,
    http::Request,
    middleware,
    routing::{get, post},
    Extension, Router,
};
use notify::{RecursiveMode, Watcher};
use std::future::poll_fn;
use std::net::SocketAddr;
use std::sync::{
    atomic::{AtomicU32, AtomicU64, Ordering},
    Arc, RwLock,
};
use std::time::{Duration, Instant};
use std::{collections::HashMap, path::Path};
use tokio::sync::watch;
use tower::Service;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;
use tracing::{error, info, warn};

use crate::api_key::create_selector;
use crate::config::GatewayConfig;
use crate::handlers::*;
use crate::health::HealthChecker;
use crate::llm::{add_llm_routes, LlmRouter};
use crate::mcp::{add_mcp_routes, McpGateway};
use crate::metrics::GatewayMetrics;
use crate::proxy::ProxyService;
use crate::static_files::add_static_file_routes;
use crate::storage::Storage;
use crate::tasks::{add_task_routes, TaskGateway};
use crate::ui::add_ui_routes;
use crate::AppState;

/// Result of applying a configuration update
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// Inner router and all routes/pools/LLM configs were swapped atomically in-place
    HotSwapped,
    /// `server.host` or `server.port` changed; graceful listener restart was scheduled
    ListenerRestartScheduled,
}

/// Shared handle allowing the file watcher to hot-swap the active `LiveGateway`
pub type SharedLiveGateway = Arc<RwLock<Option<Arc<LiveGateway>>>>;

/// Holds persistent server resources (metrics, uptime, SQLite handle, bound address)
/// and atomically swaps the inner Axum `Router` without dropping TCP connections.
pub struct LiveGateway {
    config_path: String,
    metrics: Arc<GatewayMetrics>,
    health: Arc<HealthChecker>,
    listener_addr: (String, u16),
    hosts: std::sync::Mutex<crate::hosts::Hosts>,
    storage_slot: RwLock<(String, Arc<Storage>, u32)>,
    trace_cleanup_wakeup: Arc<tokio::sync::Notify>,
    responses_retention_days: AtomicU32,
    capture: Arc<crate::capture::CaptureService>,
    log_store: std::sync::Mutex<Option<Arc<crate::log_store::Store>>>,
    live_logs: Arc<crate::live_logs::LiveLogHub>,
    oauth: Arc<crate::oauth::OAuthManager>,
    alerts: Arc<crate::alerts::AlertManager>,
    doctor: Arc<crate::doctor::DoctorService>,
    active_router: RwLock<Router>,
    last_applied_toml: RwLock<Option<String>>,
    restart_tx: watch::Sender<bool>,
}

impl LiveGateway {
    /// Reconnect a compute host tunnel, e.g. after its credential was stored.
    pub(crate) fn refresh_host(&self, name: &str) {
        if let Some(tunnel) = self.hosts.lock().unwrap().get(name) {
            tunnel.refresh();
        }
    }

    /// Construct a new `LiveGateway` and build its initial inner router
    pub fn new(
        config_path: String,
        initial_config: GatewayConfig,
        initial_toml: Option<String>,
        restart_tx: watch::Sender<bool>,
    ) -> anyhow::Result<Arc<Self>> {
        initial_config.validate()?;
        let metrics = Arc::new(GatewayMetrics::new());
        let health = Arc::new(HealthChecker::new());
        let storage = Arc::new(Storage::open(&initial_config.llm.db_path)?);
        storage.interrupt_orphaned_responses()?;
        let capture = crate::capture::CaptureService::new(
            initial_config.capture.clone(),
            storage.clone(),
            metrics.clone(),
        );
        let live_logs = Arc::new(crate::live_logs::LiveLogHub::new());
        let alerts = crate::alerts::AlertManager::new(&initial_config, storage.clone());
        let oauth = crate::oauth::OAuthManager::new(
            &initial_config,
            storage.clone(),
            metrics.clone(),
            live_logs.clone(),
        );
        oauth.set_alerts(alerts.clone());
        oauth.start_background_refresh();
        alerts.start_background_tasks();
        let listener_addr = (
            initial_config.server.host.clone(),
            initial_config.server.port,
        );

        let live = Arc::new(Self {
            config_path,
            metrics,
            health,
            listener_addr,
            hosts: Default::default(),
            storage_slot: RwLock::new((
                initial_config.llm.db_path.clone(),
                storage.clone(),
                initial_config.tracing.retention_days,
            )),
            trace_cleanup_wakeup: Arc::new(tokio::sync::Notify::new()),
            responses_retention_days: AtomicU32::new(initial_config.responses.retention_days),
            capture,
            log_store: Default::default(),
            live_logs,
            oauth,
            alerts,
            doctor: Arc::new(crate::doctor::DoctorService::new()),
            active_router: RwLock::new(Router::new()),
            last_applied_toml: RwLock::new(initial_toml),
            restart_tx,
        });

        let router = live.build_router_for_config(initial_config, storage);
        *live
            .active_router
            .write()
            .expect("active_router lock poisoned") = router;

        live.start_responses_cleanup();
        live.start_trace_cleanup();
        Ok(live)
    }

    fn start_responses_cleanup(self: &Arc<Self>) {
        let gateway = Arc::downgrade(self);
        let mut shutdown = self.restart_tx.subscribe();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let mut timer = tokio::time::interval(Duration::from_secs(3600));
                loop {
                    tokio::select! {
                        _ = timer.tick() => {}
                        _ = shutdown.wait_for(|restart| *restart) => break,
                    }
                    if !crate::pg::ops_b::is_leader() {
                        continue;
                    }
                    let Some(gateway) = gateway.upgrade() else {
                        break;
                    };
                    let storage = gateway.storage_slot.read().ok().map(|slot| slot.1.clone());
                    if let Some(storage) = storage {
                        let retention = gateway.responses_retention_days.load(Ordering::Relaxed);
                        if storage.cleanup_responses(retention).is_err() {
                            warn!("Responses retention cleanup failed");
                        }
                    }
                    if let Some(pg) = crate::pg::ops_b::global() {
                        if pg
                            .cleanup_expired_mcp_oauth(chrono::Utc::now().timestamp())
                            .await
                            .is_err()
                        {
                            warn!("MCP OAuth expiry cleanup failed");
                        }
                    }
                }
            });
        }
    }

    fn start_trace_cleanup(self: &Arc<Self>) {
        let gateway = Arc::downgrade(self);
        let wakeup = self.trace_cleanup_wakeup.clone();
        let mut shutdown = self.restart_tx.subscribe();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            let mut timer = tokio::time::interval(Duration::from_secs(3600));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = shutdown.wait_for(|restart| *restart) => break,
                    _ = timer.tick() => {}
                    _ = wakeup.notified() => {}
                }
                if !crate::pg::ops_b::is_leader() {
                    continue;
                }
                let Some(live) = gateway.upgrade() else { break };
                let storage = live.storage_slot.read().unwrap().1.clone();
                drop(live);
                let gateway = gateway.clone();
                let shutdown = shutdown.clone();
                let result = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                    let mut conn =
                        crate::storage::request_trace::TraceConnection::open(storage.clone())?;
                    while !*shutdown.borrow() {
                        let Some(live) = gateway.upgrade() else { break };
                        {
                            let slot = live.storage_slot.read().unwrap();
                            if !Arc::ptr_eq(&slot.1, &storage) {
                                break;
                            }
                            let cutoff = chrono::Utc::now()
                                .checked_sub_days(chrono::Days::new(u64::from(slot.2)))
                                .unwrap_or(chrono::DateTime::<chrono::Utc>::MIN_UTC)
                                .to_rfc3339();
                            if conn.cleanup_batch(&cutoff, 256)? == 0 {
                                break;
                            }
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Ok(())
                })
                .await;
                if !matches!(result, Ok(Ok(()))) {
                    warn!("Request trace retention cleanup failed");
                }
            }
        });
    }

    /// Cheaply clone the current inner `Router` (Axum `Router` is `Arc`-backed)
    pub fn current_router(&self) -> Router {
        self.active_router
            .read()
            .expect("active_router lock poisoned")
            .clone()
    }

    /// Persistent outer `Router` passed to `axum::serve`; dispatches every incoming
    /// request to whichever inner `Router` is currently active.
    pub fn outer_router(self: &Arc<Self>) -> Router {
        let live = self.clone();
        Router::new().fallback(move |req: Request<Body>| {
            let live = live.clone();
            async move {
                let mut router = live.current_router();
                let _ =
                    poll_fn(|cx| <Router as Service<Request<Body>>>::poll_ready(&mut router, cx))
                        .await;
                match Service::<Request<Body>>::call(&mut router, req).await {
                    Ok(resp) => resp,
                    Err(infallible) => match infallible {},
                }
            }
        })
    }

    /// Atomically validate, compile, and swap in a new `GatewayConfig` with zero downtime.
    /// Only triggers a listener restart if `server.host` or `server.port` actually changed.
    pub fn apply_config(
        self: &Arc<Self>,
        new_config: GatewayConfig,
        toml_source: Option<&str>,
    ) -> anyhow::Result<ReloadOutcome> {
        let _guard = CONFIG_UPDATE.lock().unwrap_or_else(|e| e.into_inner());
        self.apply_config_locked(new_config, toml_source, || Ok(()))
    }

    // The caller holds CONFIG_UPDATE across any precondition check and this commit.
    pub(crate) fn apply_config_locked(
        self: &Arc<Self>,
        new_config: GatewayConfig,
        toml_source: Option<&str>,
        before_publish: impl FnOnce() -> std::io::Result<()>,
    ) -> anyhow::Result<ReloadOutcome> {
        new_config.validate()?;
        let next_addr = (new_config.server.host.clone(), new_config.server.port);
        let db_path = new_config.llm.db_path.clone();
        let storage = self.get_or_open_storage(&db_path)?;
        let retention = new_config.responses.retention_days;
        let trace_retention = new_config.tracing.retention_days;
        // A rejected write must leave the live registry and its credentials intact.
        let changed = self.hosts.lock().unwrap().changed_identities(&new_config);
        self.storage_slot
            .read()
            .unwrap()
            .1
            .save_host_changes(&changed, before_publish)?;
        let new_router = self.build_router_for_config(new_config, storage.clone());

        self.responses_retention_days
            .store(retention, Ordering::Relaxed);
        *self
            .storage_slot
            .write()
            .expect("storage_slot lock poisoned") = (db_path, storage, trace_retention);
        self.trace_cleanup_wakeup.notify_one();

        *self
            .active_router
            .write()
            .expect("active_router lock poisoned") = new_router;

        if let Some(src) = toml_source {
            *self
                .last_applied_toml
                .write()
                .expect("last_applied_toml lock poisoned") = Some(src.to_string());
        }

        if next_addr != self.listener_addr {
            info!(
                "Server address changed ({}:{} -> {}:{}), scheduling graceful listener restart...",
                self.listener_addr.0, self.listener_addr.1, next_addr.0, next_addr.1
            );
            let _ = self.restart_tx.send(true);
            Ok(ReloadOutcome::ListenerRestartScheduled)
        } else {
            info!("Configuration hot-swapped in-place with zero downtime");
            Ok(ReloadOutcome::HotSwapped)
        }
    }

    /// Reload configuration from `self.config_path` if file contents actually changed.
    pub fn reload_from_disk(self: &Arc<Self>) -> anyhow::Result<Option<ReloadOutcome>> {
        let _guard = CONFIG_UPDATE.lock().unwrap_or_else(|e| e.into_inner());
        let contents = std::fs::read_to_string(&self.config_path)?;
        if let Ok(last) = self.last_applied_toml.read() {
            if last.as_deref() == Some(contents.as_str()) {
                return Ok(None);
            }
        }
        let cfg = GatewayConfig::parse(&contents)?;
        self.apply_config_locked(cfg, Some(&contents), || Ok(()))
            .map(Some)
    }

    fn get_or_open_storage(&self, db_path: &str) -> anyhow::Result<Arc<Storage>> {
        {
            let guard = self
                .storage_slot
                .read()
                .expect("storage_slot lock poisoned");
            if guard.0 == db_path {
                return Ok(guard.1.clone());
            }
        }
        let storage = Storage::open(db_path)?;
        storage.interrupt_orphaned_responses()?;
        Ok(Arc::new(storage))
    }

    fn build_router_for_config(
        self: &Arc<Self>,
        config: GatewayConfig,
        storage: Arc<Storage>,
    ) -> Router {
        let api_key_selectors: HashMap<String, crate::api_key::SharedApiKeySelector> = config
            .api_key_pools
            .iter()
            .map(|(name, pool)| (name.clone(), create_selector(pool)))
            .collect();

        let hosts = {
            let mut hosts = self.hosts.lock().unwrap();
            hosts.reconcile(&config, &storage);
            hosts.clone()
        };
        self.capture.update_config(config.capture.clone());
        crate::pg::logs::set_retention_days(config.tracing.retention_days);
        self.oauth.update_config(&config);
        let live_logs = self.live_logs.clone();
        let mcp = Arc::new(
            McpGateway::new(config.mcp.clone(), api_key_selectors.clone())
                .with_oauth(self.oauth.clone())
                .with_capture(self.capture.clone())
                .with_storage(storage.clone()),
        );
        let llm = Arc::new(
            LlmRouter::new(
                config.llm.clone(),
                api_key_selectors.clone(),
                storage.clone(),
                self.metrics.clone(),
            )
            .with_hosts(hosts.clone())
            .with_live_logs(live_logs.clone())
            .with_capture(self.capture.clone())
            .with_oauth(self.oauth.clone())
            .with_mcp(mcp.clone(), None),
        );
        let tasks = Arc::new(
            TaskGateway::new(
                config.tasks.clone(),
                config.llm.clone(),
                api_key_selectors.clone(),
                storage.clone(),
                self.metrics.clone(),
            )
            .with_live_logs(live_logs.clone())
            .with_capture(self.capture.clone())
            .with_oauth(self.oauth.clone()),
        );
        let gateways = Arc::new(crate::gateways::GatewayRegistry::from_config_with_services(
            &config,
            &api_key_selectors,
            storage.clone(),
            self.metrics.clone(),
            live_logs.clone(),
            crate::gateways::GatewayServices {
                hosts,
                capture: self.capture.clone(),
                oauth: Some(self.oauth.clone()),
                mcp: mcp.clone(),
            },
        ));
        self.alerts
            .update_runtime(&config, gateways.clone(), llm.clone());

        let server = config.get_server();
        let server_routes: Vec<_> = config
            .routes_for_server(server)
            .into_iter()
            .cloned()
            .collect();

        let proxy_routes = ProxyService::routes_from_config(&server_routes, &api_key_selectors);
        let request_timeout = Duration::from_secs(config.server.timeout);
        let proxy = Arc::new(
            ProxyService::new(proxy_routes, self.metrics.clone(), request_timeout)
                .with_oauth(self.oauth.clone()),
        );

        info!("Gateway router compiled:");
        info!(
            "  Routes: {}, API key pools: {}",
            config.routes.len(),
            config.api_key_pools.len()
        );
        info!(
            "  LLM Router: {} ({} provider(s), {} model(s), db={})",
            if config.llm.enabled {
                "enabled"
            } else {
                "disabled"
            },
            config.llm.providers.len(),
            config.llm.models.len(),
            config.llm.db_path
        );
        info!(
            "  MCP Gateway: {} ({} server(s)), Task Gateway: {} ({} pipeline(s))",
            if config.mcp.enabled {
                "enabled"
            } else {
                "disabled"
            },
            config.mcp.servers.len(),
            if config.tasks.enabled {
                "enabled"
            } else {
                "disabled"
            },
            config.tasks.pipelines.len()
        );
        if config.master_access_token.enabled {
            info!(
                "  Master access token guard enabled (header: {})",
                config.master_access_token.header_name
            );
        }

        let state = AppState {
            proxy,
            metrics: self.metrics.clone(),
            health: self.health.clone(),
            master_access_token: config.master_access_token.clone(),
            config: config.clone(),
            config_path: self.config_path.clone(),
            reload_tx: self.restart_tx.clone(),
            storage,
            llm,
            mcp,
            tasks,
            gateways,
            live_logs,
            capture: self.capture.clone(),
            oauth: self.oauth.clone(),
            alerts: self.alerts.clone(),
            doctor: self.doctor.clone(),
            live: Some(self.clone()),
            secrets: crate::pg::secrets::global(),
            config_store: crate::pg::config_store::global(),
            ops_b: crate::pg::ops_b::global(),
            pg_logs: crate::pg::logs::global(),
        };

        build_inner_router(state, &config)
    }
}

/// Build the full inner Axum `Router` from `AppState` and `GatewayConfig`
pub fn build_inner_router(state: AppState, config: &GatewayConfig) -> Router {
    let trace_writer =
        crate::request_trace::Writer::start(state.storage.clone(), state.metrics.clone());
    let store = if let Some(live) = &state.live {
        let mut current = live.log_store.lock().unwrap();
        if !current
            .as_ref()
            .is_some_and(|store| store.matches(&config.log_store, &config.llm.db_path))
        {
            *current = crate::log_store::Store::start(&config.log_store, &config.llm.db_path);
        }
        current.clone()
    } else {
        crate::log_store::Store::start(&config.log_store, &config.llm.db_path)
    };
    let body_capture = store.as_ref().map(|store| {
        (
            store.clone(),
            Arc::new(crate::capture::redact::LogBodyRedactor::new(
                &config.capture,
            )),
        )
    });
    let mut app = Router::new()
        .route(&config.health.path, get(health_handler))
        .route(&config.metrics.path, get(metrics_handler));

    if config.admin.enabled {
        app = app
            .route(&config.admin.path, get(get_config_handler))
            .route(&config.admin.path, post(update_config_handler))
            .route(
                &format!("{}/preview", config.admin.path.trim_end_matches('/')),
                post(preview_config_handler),
            )
            .route(
                &format!("{}/route-preview", config.admin.path.trim_end_matches('/')),
                post(route_preview_handler),
            );
    }

    app = crate::gateways::add_gateway_routes(app, config);
    if config.gateways.is_empty() {
        app = add_llm_routes(app, config);
        app = add_task_routes(app, config);
    }
    app = add_mcp_routes(app, config);
    app = crate::sandbox::add_routes(app, &state);
    app = add_ui_routes(app, config);
    app = add_static_file_routes(app, &config.static_files);

    // `route_layer` leaves out the fallback, so the guard never covers reverse proxy routes and a
    // request it rejects never reaches them
    app.route_layer(middleware::from_fn_with_state(
        state.clone(),
        master_access_token_guard,
    ))
    .fallback(proxy_handler)
    .layer(DefaultBodyLimit::max(config.server.max_body_bytes()))
    .layer(Extension(store))
    .layer(middleware::from_fn_with_state(
        (
            trace_writer,
            Arc::new(config.clone()),
            state.live_logs.flow.clone(),
            body_capture,
        ),
        crate::request_trace::middleware,
    ))
    .layer(
        CorsLayer::new()
            .allow_origin(Any)
            .allow_methods(Any)
            .allow_headers(Any)
            .expose_headers([
                axum::http::header::ETAG,
                axum::http::HeaderName::from_static("x-og-native-tools-skipped"),
                axum::http::HeaderName::from_static("x-og-json-guard"),
                axum::http::HeaderName::from_static("x-open-gateway-trace-id"),
            ]),
    )
    .layer(TraceLayer::new_for_http())
    // Room provisioning has a separate workload identity and issues credentials.
    // Keep it outside master/admin auth, the reverse proxy and request body capture.
    .merge(crate::rooms::routes())
    .with_state(state)
}

/// Run the gateway server with persistent TCP listener & zero-downtime router hot-swapping
pub async fn run_servers(
    config_path: &str,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
    live_slot: SharedLiveGateway,
) -> anyhow::Result<()> {
    let (config, raw_toml) = if let Some(store) = crate::pg::config_store::global() {
        let loaded = store.load().await?;
        APPLIED_STORE_REV.store(loaded.revision, Ordering::SeqCst);
        info!(
            "Loaded configuration revision {} from {:?}{}",
            loaded.revision,
            store.kind(),
            if loaded.from_lkg {
                " (last-known-good)"
            } else {
                ""
            }
        );
        (loaded.config, None)
    } else {
        let raw_toml = std::fs::read_to_string(config_path)?;
        let config = GatewayConfig::parse(&raw_toml)?;
        info!("Loaded configuration from {}", config_path);
        (config, Some(raw_toml))
    };

    let server = config.get_server().clone();
    let addr: SocketAddr = GatewayConfig::server_addr_for(&server).parse()?;
    let server_name = server
        .name
        .clone()
        .unwrap_or_else(|| format!("{}:{}", server.host, server.port));

    // OG_STORAGE_BACKEND=postgres: virtual keys, budgets, upstream counters and OAuth
    // connections live in Postgres (schema ops). Default sqlite is a no-op.
    if crate::pg::ops_a::init_from_env().await?.is_some() {
        info!("Operational state (part A) backend: postgres");
    }

    // Postgres mode: connect, migrate and start the leader election before any job runs.
    crate::pg::ops_b::init_from_env().await?;
    // OG_LOGS_BACKEND=timescale moves usage/trace/capture/MCP logs to TimescaleDB; on
    // failure the gateway keeps logging to SQLite.
    match crate::pg::logs::init_from_env(config.tracing.retention_days).await {
        Ok(Some(logs)) => info!(
            "Logs backend: TimescaleDB (timescale extension: {})",
            logs.timescale()
        ),
        Ok(None) => {}
        Err(e) => warn!("OG_LOGS_BACKEND=timescale unavailable, logging to SQLite: {e}"),
    }

    let live = LiveGateway::new(
        config_path.to_string(),
        config.clone(),
        raw_toml,
        shutdown_tx.clone(),
    )?;

    if let Ok(mut slot) = live_slot.write() {
        *slot = Some(live.clone());
    }

    info!("Starting server '{}' on {}", server_name, addr);
    if config.health.enabled {
        info!("  Health endpoint at {}", config.health.path);
    }
    if config.metrics.enabled {
        info!("  Metrics endpoint at {}", config.metrics.path);
    }

    let socket = tokio::net::TcpSocket::new_v4()?;
    #[cfg(not(windows))]
    socket.set_reuseaddr(true)?;
    #[cfg(not(windows))]
    socket.set_reuseport(true)?;
    socket.bind(addr)?;
    let listener = socket.listen(1024)?;

    axum::serve(listener, live.outer_router().into_make_service())
        .with_graceful_shutdown(async move {
            let mut rx = shutdown_rx;
            if *rx.borrow() {
                return;
            }
            while rx.changed().await.is_ok() {
                if *rx.borrow() {
                    break;
                }
            }
        })
        .await?;

    Ok(())
}

/// Revision of the config store snapshot currently running (0 when unused).
static APPLIED_STORE_REV: AtomicU64 = AtomicU64::new(0);

/// Follow a config store (PostgreSQL): whenever it announces a newer revision, load it
/// and hot-swap it into the running gateway. A revision that fails to load or validate
/// is logged and the running configuration stays in place.
pub async fn watch_config_store(
    store: Arc<dyn crate::config::store::ConfigStore>,
    live_slot: SharedLiveGateway,
) {
    let mut rx = store.subscribe();
    info!("Following config store for new revisions");
    while rx.changed().await.is_ok() {
        let announced = *rx.borrow_and_update();
        // Equal revisions are reloaded on purpose: a rotated secret keeps the revision.
        if announced < APPLIED_STORE_REV.load(Ordering::SeqCst) {
            continue;
        }
        let loaded = match store.load().await {
            Ok(loaded) => loaded,
            Err(e) => {
                error!("Config revision {announced} could not be loaded: {e:#}");
                continue;
            }
        };
        if loaded.revision < APPLIED_STORE_REV.load(Ordering::SeqCst) {
            continue;
        }
        let live_opt = live_slot.read().ok().and_then(|g| g.clone());
        let Some(live) = live_opt else {
            // Server is (re)starting and will load the latest revision itself.
            continue;
        };
        match live.apply_config(loaded.config, None) {
            Ok(outcome) => {
                APPLIED_STORE_REV.store(loaded.revision, Ordering::SeqCst);
                info!(
                    "Config revision {} applied ({:?})",
                    loaded.revision, outcome
                );
            }
            Err(e) => {
                error!(
                    "Config revision {} rejected: {e:#}. Keeping current configuration",
                    loaded.revision
                );
            }
        }
    }
}

/// Watch config file for changes and trigger zero-downtime hot-swap (or restart if host/port changed)
pub async fn watch_config_file(
    config_path: &str,
    shutdown_tx: watch::Sender<bool>,
    live_slot: SharedLiveGateway,
) {
    let path = Path::new(config_path);
    let parent_dir = match path.parent() {
        Some(p) if p.as_os_str().is_empty() => Path::new("."),
        Some(p) => p,
        None => Path::new("."),
    };
    let config_file_name = path
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("")
        .to_string();

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<notify::Event, notify::Error>>(16);

    let mut watcher = match notify::recommended_watcher(move |res| {
        let _ = tx.try_send(res);
    }) {
        Ok(w) => w,
        Err(e) => {
            error!("Failed to create file watcher: {}", e);
            return;
        }
    };

    if let Err(e) = watcher.watch(parent_dir, RecursiveMode::NonRecursive) {
        error!("Failed to watch config directory: {}", e);
        return;
    }

    info!("Watching {} for changes", config_path);

    let mut last_reload = Instant::now() - Duration::from_secs(1);

    while let Some(result) = rx.recv().await {
        match result {
            Ok(event) => {
                let is_config_file = event.paths.iter().any(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n == config_file_name)
                        .unwrap_or(false)
                });

                if is_config_file {
                    match event.kind {
                        notify::EventKind::Modify(_) | notify::EventKind::Create(_) => {
                            if last_reload.elapsed() < Duration::from_millis(250) {
                                continue;
                            }
                            last_reload = Instant::now();

                            let live_opt = live_slot.read().ok().and_then(|g| g.clone());
                            if let Some(live) = live_opt {
                                match live.reload_from_disk() {
                                    Ok(Some(ReloadOutcome::HotSwapped)) => {
                                        info!("Config file change hot-swapped in-place");
                                    }
                                    Ok(Some(ReloadOutcome::ListenerRestartScheduled)) => {
                                        info!(
                                            "Config file changed listener address, restarting..."
                                        );
                                    }
                                    Ok(None) => {
                                        // Duplicate watcher event for contents already applied via API
                                    }
                                    Err(e) => {
                                        warn!("Config file changed but invalid: {}", e);
                                        warn!("Keeping current configuration");
                                    }
                                }
                            } else {
                                // Server is waiting for valid config to start up
                                match GatewayConfig::from_file(config_path) {
                                    Ok(_) => {
                                        info!("Config file valid, triggering startup retry...");
                                        let _ = shutdown_tx.send(true);
                                    }
                                    Err(e) => {
                                        warn!("Config file changed but invalid: {}", e);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Err(e) => {
                error!("File watch error: {}", e);
            }
        }
    }
}
