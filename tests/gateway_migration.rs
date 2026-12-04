use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use open_gateway::{
    cli::generate_sample_config,
    config::{GatewayConfig, GatewayKind, LlmRoutingStrategy},
    server::LiveGateway,
};
use serde_json::json;
use std::path::Path;
use tokio::sync::watch;
use tower::ServiceExt;

#[test]
fn migrate_config_example_toml() {
    let raw = include_str!("../config.example.toml");
    let cfg = GatewayConfig::parse(raw).expect("config.example.toml should parse & migrate");
    assert!(cfg.gateways.contains_key("llm"));
    assert!(cfg.gateways.contains_key("stt"));
    assert_eq!(cfg.gateways["llm"].kind, GatewayKind::Llm);
    assert_eq!(cfg.gateways["stt"].kind, GatewayKind::Stt);
    assert!(cfg.gateways["llm"].combos.iter().any(|c| c.id == "smart-coding"));
    assert!(cfg.gateways["stt"].combos.iter().any(|c| c.id == "asr-fallback"));

    let canonical = cfg.to_canonical_for_save();
    let toml_out = toml::to_string_pretty(&canonical).unwrap();
    assert!(!toml_out.contains("[[llm.models]]"));
    assert!(!toml_out.contains("[[tasks.pipelines]]"));
    let reparsed = GatewayConfig::parse(&toml_out).expect("canonical TOML should reparse");
    assert_eq!(reparsed.gateways.len(), cfg.gateways.len());
}

#[test]
fn migrate_prod_sanitized_fixture() {
    let raw = include_str!("fixtures/prod_sanitized.toml");
    let cfg = GatewayConfig::parse(raw).expect("prod_sanitized.toml should parse & migrate");

    assert!(cfg.gateways.contains_key("llm"));
    assert!(cfg.gateways.contains_key("embedding"));
    assert!(cfg.gateways.contains_key("decision"));
    assert!(cfg.gateways.contains_key("stt"));

    assert_eq!(cfg.gateways["llm"].kind, GatewayKind::Llm);
    assert_eq!(cfg.gateways["embedding"].kind, GatewayKind::Embedding);
    assert_eq!(cfg.gateways["decision"].kind, GatewayKind::Decision);
    assert_eq!(cfg.gateways["stt"].kind, GatewayKind::Stt);

    assert!(cfg.gateways["embedding"]
        .combos
        .iter()
        .any(|c| c.id == "gemini-embedding-2"));
    assert!(cfg.gateways["decision"]
        .combos
        .iter()
        .any(|c| c.id == "gemini-decision"));
    assert!(cfg.gateways["decision"]
        .combos
        .iter()
        .any(|c| c.id == "auto-classifier"));

    let auto_combo = cfg.gateways["llm"]
        .combos
        .iter()
        .find(|c| c.id == "auto")
        .expect("migrated auto combo");
    assert_eq!(auto_combo.strategy, LlmRoutingStrategy::Auto);
    let auto_cfg = auto_combo.auto.as_ref().expect("auto block");
    assert_eq!(auto_cfg.decision_gateway, "decision");
    assert_eq!(auto_cfg.decision_combo, "auto-classifier");
    assert_eq!(auto_cfg.strong_combo.as_deref(), Some("auto-strong"));
    assert_eq!(auto_cfg.fast_combo.as_deref(), Some("auto-fast"));

    assert!(cfg.gateways["stt"]
        .combos
        .iter()
        .any(|c| c.id == "asr-fallback"));
    assert!(cfg.gateways["stt"].combos.iter().any(|c| c.id == "groq-stt"));

    let canonical = cfg.to_canonical_for_save();
    let toml_out = toml::to_string_pretty(&canonical).unwrap();
    let reparsed = GatewayConfig::parse(&toml_out).expect("canonical prod TOML should reparse");
    assert_eq!(reparsed.gateways.len(), cfg.gateways.len());
}

#[test]
fn migrate_local_config_if_present() {
    let path = Path::new("config.toml");
    if !path.exists() {
        return;
    }
    let cfg = GatewayConfig::from_file(path).expect("local config.toml should migrate cleanly");
    assert!(cfg.gateways.contains_key("llm"));
}

#[test]
fn init_generates_four_default_gateway_groups() {
    let dir = tempfile::tempdir().unwrap();
    let out_path = dir.path().join("init.toml");
    generate_sample_config(out_path.to_str().unwrap()).unwrap();
    let cfg = GatewayConfig::from_file(&out_path).expect("init config should validate");
    for id in ["llm", "embedding", "decision", "stt"] {
        assert!(cfg.gateways.contains_key(id), "missing group {id}");
    }
    assert_eq!(cfg.gateways["llm"].kind, GatewayKind::Llm);
    assert_eq!(cfg.gateways["embedding"].kind, GatewayKind::Embedding);
    assert_eq!(cfg.gateways["decision"].kind, GatewayKind::Decision);
    assert_eq!(cfg.gateways["stt"].kind, GatewayKind::Stt);
}

#[test]
fn validate_rejects_invalid_gateway_configurations() {
    // Duplicate path across groups
    let dup_path = r#"
[gateways.llm_a]
kind = "llm"
path = "/shared/v1"

[gateways.llm_b]
kind = "llm"
path = "/shared/v1"
"#;
    assert!(GatewayConfig::parse(dup_path).is_err());

    // Collision with admin path
    let admin_clash = r#"
[admin]
enabled = true
path = "/admin/config"

[gateways.llm]
kind = "llm"
path = "/admin/config"
"#;
    assert!(GatewayConfig::parse(admin_clash).is_err());

    // Anthropic ingress disallowed on non-llm group
    let bad_ingress = r#"
[gateways.emb]
kind = "embedding"
ingress = ["anthropic"]
"#;
    assert!(GatewayConfig::parse(bad_ingress).is_err());

    // Format mismatch with kind
    let bad_format = r#"
[gateways.emb]
kind = "embedding"

[gateways.emb.providers.c]
format = "cohere_rerank"
base_url = "https://api.cohere.com"
"#;
    assert!(GatewayConfig::parse(bad_format).is_err());

    // Target referencing provider outside its group
    let cross_provider = r#"
[gateways.a]
kind = "llm"
[gateways.a.providers.p1]
format = "openai"
base_url = "https://api.openai.com/v1"

[gateways.b]
kind = "llm"
[[gateways.b.combos]]
id = "c1"
targets = [{ provider = "p1", model = "gpt-4o" }]
"#;
    assert!(GatewayConfig::parse(cross_provider).is_err());

    // Auto strategy cycle rejection
    let auto_cycle = r#"
[gateways.decision]
kind = "decision"
[gateways.decision.providers.gem]
format = "gemini"
base_url = "https://generativelanguage.googleapis.com"
[[gateways.decision.combos]]
id = "clf"
targets = [{ provider = "gem", model = "gemini-decision-1" }]

[gateways.llm]
kind = "llm"
[[gateways.llm.combos]]
id = "auto1"
strategy = "auto"
[gateways.llm.combos.auto]
decision_gateway = "decision"
decision_combo = "clf"
strong_combo = "auto2"

[[gateways.llm.combos]]
id = "auto2"
strategy = "auto"
[gateways.llm.combos.auto]
decision_gateway = "decision"
decision_combo = "clf"
strong_combo = "auto1"
"#;
    assert!(GatewayConfig::parse(auto_cycle).is_err());
}

#[tokio::test]
async fn admin_save_writes_canonical_schema_and_creates_backup() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let legacy_toml = r#"
[admin]
enabled = true
path = "/admin/config"

[llm]
enabled = true
db_path = ":memory:"

[llm.providers.openai]
format = "openai"
base_url = "https://api.openai.com/v1"
api_key = "sk-test"

[[llm.models]]
id = "chat-default"
targets = [{ provider = "openai", model = "gpt-4o" }]
"#;
    std::fs::write(&cfg_path, legacy_toml).unwrap();
    let cfg = GatewayConfig::parse(legacy_toml).unwrap();
    let live = LiveGateway::new(
        cfg_path.to_str().unwrap().into(),
        cfg.clone(),
        Some(legacy_toml.to_string()),
        watch::channel(false).0,
    )
    .unwrap();
    let app = live.outer_router();

    let mut payload = json!(cfg);
    payload["gateways"]["llm"]["description"] = json!("Canonical LLM group");
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/admin/config")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let saved = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(saved.contains("[gateways.llm]"));
    assert!(!saved.contains("[[llm.models]]"));

    let backup_entries: Vec<_> = std::fs::read_dir(dir.path().join("backups"))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(backup_entries.len(), 1);
    let backed_up = std::fs::read_to_string(backup_entries[0].path()).unwrap();
    assert_eq!(backed_up, legacy_toml);
}
