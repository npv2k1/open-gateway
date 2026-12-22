use clap::{Parser, Subcommand};
use std::collections::HashMap;
use std::sync::Arc;

use crate::api_key::create_selector;
use crate::config::GatewayConfig;
use crate::health::HealthChecker;
use crate::metrics::GatewayMetrics;
use crate::proxy::ProxyService;
use crate::tui::MonitorApp;

/// Open Gateway - A simple and fast API gateway service
#[derive(Parser)]
#[command(name = "open-gateway")]
#[command(version, about = "A simple and fast API gateway service", long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Start the gateway server
    Start {
        /// Configuration file path
        #[arg(short, long, default_value = "config.toml")]
        config: String,
        /// Watch config file for changes and hot reload
        #[arg(short, long, default_value = "false")]
        watch: bool,
    },
    /// Start the TUI monitor
    Monitor {
        /// Configuration file path
        #[arg(short, long, default_value = "config.toml")]
        config: String,
    },
    /// Validate the configuration file
    Validate {
        /// Configuration file path
        #[arg(short, long, default_value = "config.toml")]
        config: String,
    },
    /// Read a PIN or password from stdin and print its Argon2 hash for
    /// `master_access_token.password_hash`
    HashPassword,
    /// Generate a sample configuration file
    Init {
        /// Output file path
        #[arg(short, long, default_value = "config.toml")]
        output: String,
        /// Optional comma-separated built-in provider IDs to pre-configure from env vars
        #[arg(long, value_delimiter = ',')]
        providers: Vec<String>,
    },
    /// PostgreSQL maintenance commands (needs OG_DATABASE_URL)
    Pg {
        #[command(subcommand)]
        action: PgCommands,
    },
    /// Import or export the configuration stored in PostgreSQL (needs OG_DATABASE_URL and OPEN_GATEWAY_SECRET_KEY)
    Config {
        #[command(subcommand)]
        action: ConfigCommand,
    },
}

#[derive(Subcommand)]
pub enum ConfigCommand {
    /// Load a TOML file into PostgreSQL as a new revision; credentials move to cfg.secrets
    Import {
        /// TOML configuration file to import
        path: String,
        /// Actor recorded on the revision
        #[arg(long, default_value = "cli")]
        actor: String,
    },
    /// Write the latest stored revision as TOML
    Export {
        /// Output file (default: stdout)
        #[arg(long)]
        out: Option<String>,
        /// Write plaintext credentials instead of secret:// references
        #[arg(long, default_value = "false")]
        reveal_secrets: bool,
    },
}

/// Subcommands of `open-gateway pg`
#[derive(Subcommand)]
pub enum PgCommands {
    /// Copy operational and log tables from a SQLite database into PostgreSQL
    CopySqlite {
        /// Path to the SQLite database (opened read-only)
        path: String,
        /// Only copy these tables (comma-separated); default is every known table
        #[arg(long, value_delimiter = ',')]
        tables: Vec<String>,
        /// Show what would be copied without writing anything
        #[arg(long, default_value = "false")]
        dry_run: bool,
    },
}

/// Start the TUI monitor
pub async fn start_monitor(config_path: &str) -> anyhow::Result<()> {
    // Load configuration
    let config = GatewayConfig::from_file(config_path)?;

    // Create API key selectors
    let api_key_selectors: HashMap<String, crate::api_key::SharedApiKeySelector> = config
        .api_key_pools
        .iter()
        .map(|(name, pool)| (name.clone(), create_selector(pool)))
        .collect();

    // Create metrics (for display, not connected to real server)
    let metrics = Arc::new(GatewayMetrics::new());

    // Create health checker
    let health = Arc::new(HealthChecker::new());

    // Create proxy routes for display
    let proxy_routes = ProxyService::routes_from_config(&config.routes, &api_key_selectors);

    // Run TUI
    let mut app = MonitorApp::new(config, metrics, health, proxy_routes);
    app.run().await?;

    Ok(())
}

/// Validate configuration file
pub fn validate_config(config_path: &str) -> anyhow::Result<()> {
    match GatewayConfig::from_file(config_path) {
        Ok(config) => {
            println!("✓ Configuration is valid!");
            println!();

            // Display server
            let server = config.get_server();
            let name = server
                .name
                .clone()
                .unwrap_or_else(|| format!("{}:{}", server.host, server.port));
            let route_count = config.routes_for_server(server).len();
            println!(
                "Server: {} ({}:{}) - {} route(s)",
                name, server.host, server.port, route_count
            );
            println!();

            println!("Routes: {}", config.routes.len());
            for route in &config.routes {
                let status = if route.enabled { "✓" } else { "✗" };
                let name = route
                    .name
                    .clone()
                    .map(|n| format!("[{}] ", n))
                    .unwrap_or_default();
                println!("  {} {}{} → {}", status, name, route.path, route.target);
            }
            println!();

            println!("API Key Pools: {}", config.api_key_pools.len());
            for (name, pool) in &config.api_key_pools {
                println!("  {} ({:?}, {} keys)", name, pool.strategy, pool.keys.len());
            }
            println!();

            println!(
                "Master Access Token Guard: {}",
                if config.master_access_token.enabled {
                    format!(
                        "enabled (header: {}, {} token(s))",
                        config.master_access_token.header_name,
                        config.master_access_token.tokens.len()
                    )
                } else {
                    "disabled".to_string()
                }
            );
            println!();

            println!(
                "LLM Router: {} (prefix: {}, {} provider(s), {} model(s), db: {})",
                if config.llm.enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                config.llm.base_path(),
                config.llm.providers.len(),
                config.llm.models.len(),
                config.llm.db_path
            );
            for (name, provider) in &config.llm.providers {
                let status = if provider.enabled { "✓" } else { "✗" };
                println!(
                    "  {} [{}] ({:?}) → {}",
                    status, name, provider.format, provider.base_url
                );
            }
            for model in &config.llm.models {
                let status = if model.enabled { "✓" } else { "✗" };
                println!(
                    "  {} model '{}' ({:?}, {} target(s))",
                    status,
                    model.id,
                    model.strategy,
                    model.targets.len()
                );
            }
            if !config.gateways.is_empty() {
                println!();
                println!("Gateway Groups: {}", config.gateways.len());
                for (id, gw) in &config.gateways {
                    let status = if gw.enabled { "✓" } else { "✗" };
                    println!(
                        "  {} [{}] kind={:?}, path={}, {} provider(s), {} combo(s)",
                        status,
                        id,
                        gw.kind,
                        gw.effective_path(id),
                        gw.providers.len(),
                        gw.combos.len()
                    );
                }
            }
            Ok(())
        }
        Err(e) => {
            eprintln!("✗ Configuration is invalid:");
            eprintln!("  {}", e);
            std::process::exit(1);
        }
    }
}

/// Generate sample configuration file
pub fn generate_sample_config(output_path: &str) -> anyhow::Result<()> {
    generate_sample_config_with_providers(output_path, &[])
}

/// Generate sample configuration file optionally pre-populating built-in catalog providers
pub fn generate_sample_config_with_providers(
    output_path: &str,
    provider_ids: &[String],
) -> anyhow::Result<()> {
    let sample_config = render_sample_config(provider_ids)?;
    std::fs::write(output_path, sample_config)?;
    println!("Sample configuration written to {}", output_path);
    Ok(())
}

fn default_sample_config_base() -> &'static str {
    r#"# Open Gateway Configuration
# Features:
# - HTTP and HTTPS target support
# - Hot reload: use `--watch` flag to auto-reload on config changes

[server]
name = "api-gateway"
host = "0.0.0.0"
port = 8080
timeout = 30
# routes = ["api-v1", "api-v2"]  # Optional: Reference routes by name or path. If not set, all enabled routes are used.

[metrics]
enabled = true
path = "/metrics"

[health]
enabled = true
path = "/health"

# Admin API: read (GET) and replace (POST, JSON) the configuration.
# Required for editing from the web UI. Protect it with the master access token.
[admin]
enabled = false
path = "/admin/config"

# Built-in web UI (dashboard + config editor), served at `path`.
# The page itself loads without a token; its API calls send the master token you enter in the UI.
[ui]
enabled = false
path = "/_gateway"

# Master Access Token Guard Configuration
# When enabled, all requests must include a valid token in the specified header
# to access the gateway. This protects the gateway from unauthorized access.
# NOTE: This applies to ALL endpoints including /health and /metrics.
[master_access_token]
enabled = false  # Set to true to enable the guard
header_name = "Authorization"  # Header name to check for the token
tokens = [
    # "Bearer your-secret-token-1",
    # "Bearer your-secret-token-2",
]

# Route configurations
# Routes can have a `name` field to be referenced by servers
# Target can be HTTP or HTTPS URLs
[[routes]]
name = "api-v1"
path = "/api/v1/*"
target = "http://localhost:3001"  # HTTP target
strip_prefix = true
methods = ["GET", "POST", "PUT", "DELETE"]
api_key_pool = "default"
description = "api v1 routes"
enabled = true

[[routes]]
name = "api-v2"
path = "/api/v2/*"
target = "https://api.example.com"  # HTTPS target
strip_prefix = true
description = "api v2 routes (HTTPS)"
enabled = true

# API Key Pools
# API keys can be injected as headers (header_name) or query parameters (query_param_name)
[api_key_pools.default]
strategy = "round_robin"  # Options: round_robin, random, weight
header_name = "X-API-Key"  # Inject API key as header
keys = [
    { key = "api-key-1", weight = 1, enabled = true },
    { key = "api-key-2", weight = 2, enabled = true },
    { key = "api-key-3", weight = 1, enabled = true },
]

# Shared LLM storage & timeout defaults
[llm]
enabled = true
db_path = "./open-gateway.db"
default_timeout_seconds = 120
default_cooldown_seconds = 60
default_max_retries = 3

# Gateway Groups (all 7 kinds initialized enabled & empty; add providers/combos via UI or config)
[gateways.llm]
kind = "llm"
path = "/llm/v1"
ingress = ["openai", "anthropic"]
default = true
enabled = true
description = "Chat & multimodal LLM gateway"

[gateways.embedding]
kind = "embedding"
path = "/embedding/v1"
ingress = ["openai"]
default = true
enabled = true
description = "Vector embeddings gateway"

[gateways.decision]
kind = "decision"
path = "/decision/v1"
ingress = ["openai", "gemini_decision"]
default = true
enabled = true
description = "Structured decision & routing classifier gateway"

[gateways.stt]
kind = "stt"
path = "/stt/v1"
ingress = ["openai"]
default = true
enabled = true
description = "Speech-to-text transcription gateway"

[gateways.tts]
kind = "tts"
path = "/tts/v1"
ingress = ["openai"]
default = true
enabled = true
description = "Text-to-speech synthesis gateway"

[gateways.image]
kind = "image"
path = "/image/v1"
ingress = ["openai"]
default = true
enabled = true
description = "Image generation gateway"

[gateways.rerank]
kind = "rerank"
path = "/rerank/v1"
ingress = ["openai"]
default = true
enabled = true
description = "Document relevance reranking gateway"

[gateways.live]
kind = "live"
path = "/live/v1"
ingress = ["gemini_live"]
default = true
enabled = true
description = "Realtime bidirectional audio/video live gateway"

[gateways.live.providers.gemini]
format = "gemini"
base_url = "https://generativelanguage.googleapis.com"
api_key = "$GEMINI_API_KEY"
enabled = true

[[gateways.live.combos]]
id = "gemini-live"
strategy = "priority"
description = "Gemini 4 Live with Gemini 3.8 Live fallback"
enabled = true

[[gateways.live.combos.targets]]
provider = "gemini"
model = "gemini-4-live"
priority = 1
weight = 1
enabled = true

[[gateways.live.combos.targets]]
provider = "gemini"
model = "gemini-3.8-live"
priority = 2
weight = 1
enabled = true
"#
}

fn toml_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{}\"", s.replace('"', "\\\"")))
}

fn provider_gateway_group(p: &crate::llm::catalog::CatalogProvider) -> &'static str {
    let has_chat = p.models.iter().any(|m| m.model_type == "chat");
    let has_embed = p.models.iter().any(|m| m.model_type == "embedding");
    let has_audio = p.models.iter().any(|m| m.model_type == "audio");
    let has_dec = p
        .models
        .iter()
        .any(|m| matches!(m.model_type, "decision" | "jev"));
    if p.id == "gcloud-stt" || p.id == "groq-stt" || p.id == "gemini-live-transcribe" {
        return "stt";
    }
    if p.id == "google-tts" || p.id == "edge-tts" {
        return "tts";
    }
    if has_dec && !has_chat {
        return "decision";
    }
    if has_embed && !has_chat {
        return "embedding";
    }
    if has_audio && !has_chat {
        return "stt";
    }
    "llm"
}

fn provider_format_for_group(
    p: &crate::llm::catalog::CatalogProvider,
    group: &str,
) -> &'static str {
    match group {
        "embedding" => match p.format {
            crate::config::ProviderFormat::Gemini => "gemini_embedding",
            _ => "openai_embedding",
        },
        "stt" => match p.id {
            "groq-stt" => "groq_stt",
            "gcloud-stt" => "gcloud_stt",
            "gemini-live-transcribe" => "gemini_live_transcribe_stt",
            _ => "openai_stt",
        },
        "tts" => match p.id {
            "edge-tts" => "edge_tts",
            "google-tts" => "google_tts",
            _ => "openai_tts",
        },
        _ => match p.format {
            crate::config::ProviderFormat::Openai => "openai",
            crate::config::ProviderFormat::Anthropic => "anthropic",
            crate::config::ProviderFormat::Gemini => "gemini",
            crate::config::ProviderFormat::GeminiDecision => "gemini_decision",
            crate::config::ProviderFormat::Jev => "jev",
            crate::config::ProviderFormat::CloudflareClef => "cloudflare_clef",
            crate::config::ProviderFormat::GeminiInteractions => "gemini_interactions",
        },
    }
}

fn default_auth_header_for_format(format: crate::config::ProviderFormat) -> &'static str {
    match format {
        crate::config::ProviderFormat::Anthropic => "x-api-key",
        crate::config::ProviderFormat::Gemini
        | crate::config::ProviderFormat::GeminiDecision
        | crate::config::ProviderFormat::GeminiInteractions => "x-goog-api-key",
        _ => "Authorization",
    }
}

fn resolve_preset_url_with_defaults(p: &crate::llm::catalog::CatalogProvider) -> String {
    let mut url = p.base_url.to_string();
    for field in &p.url_fields {
        if let Some(def) = field.default_value {
            let needle = format!("{{{}}}", field.name);
            url = url.replace(&needle, def);
        }
    }
    url
}

/// Render sample TOML config, optionally pre-populating providers + pools + default combos from the catalog.
pub fn render_sample_config(provider_ids: &[String]) -> anyhow::Result<String> {
    let mut out = default_sample_config_base().to_string();
    let cleaned: Vec<String> = provider_ids
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned.is_empty() {
        return Ok(out);
    }

    let catalog = crate::llm::catalog::builtin_provider_catalog();
    let mut selected = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut unknown = Vec::new();
    for req_id in cleaned {
        if let Some(entry) = catalog.iter().find(|p| p.id.eq_ignore_ascii_case(&req_id)) {
            if seen.insert(entry.id) {
                selected.push(entry.clone());
            }
        } else {
            unknown.push(req_id);
        }
    }
    if !unknown.is_empty() {
        anyhow::bail!(
            "Unknown catalog provider(s): {}. Available IDs include: openai, anthropic, gemini, azure-openai, vertex-ai, aws-bedrock, perplexity, deepseek, openrouter, groq, huggingface, nvidia-nim, sambanova, deepinfra, novita, hyperbolic, nebius, minimax, zai, baseten, featherless, chutes, kilo, opencode-zen, ollama",
            unknown.join(", ")
        );
    }

    out.push_str("\n# Pre-configured Common Providers (--providers)\n");

    let mut llm_providers = Vec::new();
    let mut non_llm_targets: std::collections::BTreeMap<&'static str, Vec<(String, String)>> =
        std::collections::BTreeMap::new();

    for p in &selected {
        let group = provider_gateway_group(p);
        let fmt_str = provider_format_for_group(p, group);
        let base_url = resolve_preset_url_with_defaults(p);
        let remaining_placeholders = crate::llm::catalog::extract_url_placeholders(&base_url);
        let pool_name = if p.requires_api_key && p.env_var.is_some() {
            Some(p.id.replace('-', "_"))
        } else {
            None
        };

        if let (Some(ref pool_id), Some(env_name)) = (&pool_name, p.env_var) {
            let header_name = p
                .auth_header
                .unwrap_or_else(|| default_auth_header_for_format(p.format));
            out.push_str(&format!("\n[api_key_pools.{}]\n", pool_id));
            out.push_str("strategy = \"round_robin\"\n");
            out.push_str(&format!("header_name = {}\n", toml_quote(header_name)));
            out.push_str("keys = [\n");
            out.push_str(&format!(
                "    {{ key = {}, weight = 1, enabled = true }},\n",
                toml_quote(&format!("${}", env_name))
            ));
            out.push_str("]\n");
        }

        out.push_str(&format!("\n[gateways.{}.providers.{}]\n", group, p.id));
        if !remaining_placeholders.is_empty() {
            out.push_str(&format!(
                "# Fill templated URL placeholder(s): {}\n",
                remaining_placeholders.join(", ")
            ));
        }
        out.push_str(&format!("format = {}\n", toml_quote(fmt_str)));
        out.push_str(&format!("base_url = {}\n", toml_quote(&base_url)));
        if let Some(ref pool_id) = pool_name {
            out.push_str(&format!("api_key_pool = {}\n", toml_quote(pool_id)));
        }
        if let Some(ah) = p.auth_header {
            out.push_str(&format!("auth_header = {}\n", toml_quote(ah)));
        }
        if let Some(ap) = p.auth_prefix {
            out.push_str(&format!("auth_prefix = {}\n", toml_quote(ap)));
        }
        if p.format == crate::config::ProviderFormat::CloudflareClef {
            out.push_str("account_id = \"$CLOUDFLARE_ACCOUNT_ID\"\n");
        }
        out.push_str(&format!("description = {}\n", toml_quote(p.description)));
        out.push_str("enabled = true\n");
        if !p.default_headers.is_empty() {
            out.push_str(&format!(
                "[gateways.{}.providers.{}.headers]\n",
                group, p.id
            ));
            for h in &p.default_headers {
                out.push_str(&format!(
                    "{} = {}\n",
                    toml_quote(h.name),
                    toml_quote(h.value)
                ));
            }
        }

        if group == "llm" {
            llm_providers.push(p.clone());
        } else {
            let preferred_model = p
                .models
                .iter()
                .find(|m| match group {
                    "embedding" => m.model_type == "embedding",
                    "decision" => matches!(m.model_type, "decision" | "jev" | "chat"),
                    _ => m.model_type != "chat",
                })
                .or_else(|| p.models.first());
            if let Some(m) = preferred_model {
                non_llm_targets
                    .entry(group)
                    .or_default()
                    .push((p.id.to_string(), m.id.to_string()));
            }
        }
    }

    if !llm_providers.is_empty() {
        let mut smart_targets = Vec::new();
        let mut fast_targets = Vec::new();
        let mut free_targets = Vec::new();

        for p in &llm_providers {
            let chat_models: Vec<&crate::llm::catalog::CatalogModel> =
                p.models.iter().filter(|m| m.model_type == "chat").collect();
            if let Some(best) = chat_models.first() {
                smart_targets.push((p.id, *best));
            }
            if let Some(cheapest) = chat_models.iter().min_by(|a, b| {
                let ca = a.input_cost_per_million + a.output_cost_per_million;
                let cb = b.input_cost_per_million + b.output_cost_per_million;
                ca.partial_cmp(&cb).unwrap_or(std::cmp::Ordering::Equal)
            }) {
                fast_targets.push((p.id, *cheapest));
            }
            if let Some(free_m) = chat_models
                .iter()
                .find(|m| m.input_cost_per_million == 0.0 && m.output_cost_per_million == 0.0)
            {
                free_targets.push((p.id, *free_m));
            }
        }

        for (combo_id, desc, list) in [
            (
                "smart",
                "Primary frontier/best models across selected providers",
                smart_targets,
            ),
            (
                "fast",
                "Fastest / lowest-cost models across selected providers",
                fast_targets,
            ),
            (
                "free",
                "Zero-cost / local models across selected providers",
                free_targets,
            ),
        ] {
            if list.is_empty() {
                continue;
            }
            out.push_str("\n[[gateways.llm.combos]]\n");
            out.push_str(&format!("id = {}\n", toml_quote(combo_id)));
            out.push_str("strategy = \"priority\"\n");
            out.push_str(&format!("description = {}\n", toml_quote(desc)));
            out.push_str("enabled = true\n");
            for (idx, (prov_id, m)) in list.into_iter().enumerate() {
                out.push_str("\n[[gateways.llm.combos.targets]]\n");
                out.push_str(&format!("provider = {}\n", toml_quote(prov_id)));
                out.push_str(&format!("model = {}\n", toml_quote(m.id)));
                out.push_str(&format!("priority = {}\n", idx + 1));
                out.push_str("weight = 1\n");
                out.push_str(&format!(
                    "input_cost_per_million = {}\n",
                    m.input_cost_per_million
                ));
                out.push_str(&format!(
                    "output_cost_per_million = {}\n",
                    m.output_cost_per_million
                ));
                out.push_str(&format!("supports_vision = {}\n", m.supports_vision));
                out.push_str(&format!("supports_audio = {}\n", m.supports_audio));
                out.push_str(&format!("supports_tools = {}\n", m.supports_tools));
                out.push_str("enabled = true\n");
            }
        }
    }

    for (group, list) in non_llm_targets {
        out.push_str(&format!("\n[[gateways.{}.combos]]\n", group));
        out.push_str("id = \"default\"\n");
        out.push_str("strategy = \"priority\"\n");
        out.push_str("description = \"Default combo across selected providers\"\n");
        out.push_str("enabled = true\n");
        for (idx, (prov_id, model_id)) in list.into_iter().enumerate() {
            out.push_str(&format!("\n[[gateways.{}.combos.targets]]\n", group));
            out.push_str(&format!("provider = {}\n", toml_quote(&prov_id)));
            out.push_str(&format!("model = {}\n", toml_quote(&model_id)));
            out.push_str(&format!("priority = {}\n", idx + 1));
            out.push_str("weight = 1\n");
            out.push_str("enabled = true\n");
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cli_init_providers_flag_parse() {
        let cli = Cli::try_parse_from([
            "open-gateway",
            "init",
            "-o",
            "out.toml",
            "--providers",
            "openai,anthropic,azure-openai",
        ])
        .unwrap();
        match cli.command {
            Commands::Init { output, providers } => {
                assert_eq!(output, "out.toml");
                assert_eq!(providers, vec!["openai", "anthropic", "azure-openai"]);
            }
            _ => panic!("expected Init command"),
        }
    }

    #[test]
    fn test_render_sample_config_with_providers_parses_as_valid_config() {
        let toml_text = render_sample_config(&[
            "openai".to_string(),
            "anthropic".to_string(),
            "azure-openai".to_string(),
            "ollama".to_string(),
        ])
        .unwrap();
        assert!(toml_text.contains("$OPENAI_API_KEY"));
        assert!(toml_text.contains("$ANTHROPIC_API_KEY"));
        assert!(toml_text.contains("$AZURE_OPENAI_API_KEY"));
        assert!(toml_text.contains("header_name = \"api-key\""));
        assert!(toml_text.contains("id = \"smart\""));
        assert!(toml_text.contains("id = \"fast\""));
        assert!(toml_text.contains("id = \"free\""));

        let parsed = GatewayConfig::parse(&toml_text).expect("generated TOML must parse");
        let llm = parsed.gateways.get("llm").expect("llm gateway");
        assert!(llm.providers.contains_key("openai"));
        assert!(llm.providers.contains_key("anthropic"));
        assert!(llm.providers.contains_key("azure-openai"));
        assert!(llm.providers.contains_key("ollama"));
        assert_eq!(
            llm.providers
                .get("azure-openai")
                .unwrap()
                .auth_header
                .as_deref(),
            Some("api-key")
        );
        assert!(parsed.api_key_pools.contains_key("openai"));
        assert!(parsed.api_key_pools.contains_key("azure_openai"));
        assert!(!parsed.api_key_pools.contains_key("ollama"));
    }

    #[test]
    fn test_render_sample_config_rejects_unknown_provider() {
        let err = render_sample_config(&["does-not-exist".to_string()]).unwrap_err();
        assert!(err.to_string().contains("does-not-exist"));
    }
}
