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
    assert!(cfg.gateways["llm"]
        .combos
        .iter()
        .any(|c| c.id == "smart-coding"));
    assert!(cfg.gateways["stt"]
        .combos
        .iter()
        .any(|c| c.id == "asr-fallback"));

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
    assert!(cfg.gateways["stt"]
        .combos
        .iter()
        .any(|c| c.id == "groq-stt"));

    // Item 2: STT providers must NOT leak into group `llm`
    assert!(!cfg.gateways["llm"].providers.contains_key("gcloud-stt"));
    assert!(!cfg.gateways["llm"].providers.contains_key("groq-stt"));
    assert!(cfg.gateways["stt"].providers.contains_key("gcloud-stt"));
    assert!(cfg.gateways["stt"].providers.contains_key("groq-stt"));

    // Item 5a: canonical group ordering places `llm` first
    assert_eq!(cfg.gateways.keys().next().map(String::as_str), Some("llm"));

    // Item 5c: priorities are normalized starting at 1 (even for migrated tier=2 auto-fast)
    let auto_fast = cfg.gateways["llm"]
        .combos
        .iter()
        .find(|c| c.id == "auto-fast")
        .expect("auto-fast combo");
    assert_eq!(auto_fast.targets[0].priority, 1);

    let asr_fallback = cfg.gateways["stt"]
        .combos
        .iter()
        .find(|c| c.id == "asr-fallback")
        .expect("asr-fallback combo");
    let asr_priorities: Vec<u32> = asr_fallback.targets.iter().map(|t| t.priority).collect();
    assert_eq!(asr_priorities, vec![1, 2, 3]);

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
    for id in [
        "llm",
        "embedding",
        "decision",
        "stt",
        "tts",
        "image",
        "rerank",
    ] {
        assert!(cfg.gateways.contains_key(id), "missing group {id}");
        assert!(cfg.gateways[id].enabled, "group {id} should be enabled");
        assert!(cfg.gateways[id].default, "group {id} should be default");
    }
    assert_eq!(cfg.gateways["llm"].kind, GatewayKind::Llm);
    assert_eq!(cfg.gateways["embedding"].kind, GatewayKind::Embedding);
    assert_eq!(cfg.gateways["decision"].kind, GatewayKind::Decision);
    assert_eq!(cfg.gateways["stt"].kind, GatewayKind::Stt);
    assert_eq!(cfg.gateways["tts"].kind, GatewayKind::Tts);
    assert_eq!(cfg.gateways["image"].kind, GatewayKind::Image);
    assert_eq!(cfg.gateways["rerank"].kind, GatewayKind::Rerank);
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

#[test]
fn auto_classifier_migration_resolves_custom_model_or_warns_without_hardcoding() {
    // 1. Decision combo on the configured decision_provider determines model & non-default price
    let custom_toml = r#"
[llm]
enabled = true
db_path = ":memory:"

[llm.providers.chat-p]
format = "openai"
base_url = "https://example.invalid/v1"
api_key = "k1"

[llm.providers.custom-dec]
format = "gemini"
base_url = "https://example.invalid/gem"
api_key = "k2"

[llm.auto_routing]
decision_provider = "custom-dec"
strategy = "difficulty"

[[llm.models]]
id = "clf-existing"
targets = [{ provider = "custom-dec", model = "gemini-decision-1", input_cost_per_million = 0.42 }]

[[llm.models]]
id = "auto"
[[llm.models.targets]]
provider = "chat-p"
model = "big"
priority = 1
[[llm.models.targets]]
provider = "chat-p"
model = "small"
priority = 2
"#;
    let cfg = GatewayConfig::parse(custom_toml).unwrap();
    let clf = cfg.gateways["decision"]
        .combos
        .iter()
        .find(|c| c.id == "auto-classifier")
        .expect("auto-classifier");
    assert_eq!(clf.targets[0].model, "gemini-decision-1");
    assert!((clf.targets[0].input_cost_per_million - 0.42).abs() < 1e-6);

    // 2. Custom Gemini provider with neither existing decision combo nor catalog match warns & defaults cost to 0.0
    let unknown_toml = r#"
[llm]
enabled = true
db_path = ":memory:"

[llm.providers.chat-p]
format = "openai"
base_url = "https://example.invalid/v1"
api_key = "k1"

[llm.providers.mystery-dec]
format = "gemini"
base_url = "https://unknown-classifier.invalid/v1"
api_key = "k2"

[llm.auto_routing]
decision_provider = "mystery-dec"
strategy = "difficulty"

[[llm.models]]
id = "auto"
[[llm.models.targets]]
provider = "chat-p"
model = "big"
priority = 1
[[llm.models.targets]]
provider = "chat-p"
model = "small"
priority = 2
"#;
    let unknown_cfg = GatewayConfig::parse(unknown_toml).unwrap();
    let unknown_clf = unknown_cfg.gateways["decision"]
        .combos
        .iter()
        .find(|c| c.id == "auto-classifier")
        .expect("auto-classifier");
    assert_eq!(unknown_clf.targets[0].model, "");
    assert!((unknown_clf.targets[0].input_cost_per_million - 0.0).abs() < 1e-6);
    assert!(unknown_cfg
        .migration_warnings
        .iter()
        .any(|w| w.contains("mystery-dec")));
}

#[tokio::test]
async fn canonical_save_reload_preserves_legacy_v1_aliases_including_tasks() {
    use axum::{routing::post, Json, Router};
    use http_body_util::BodyExt;

    let mock_upstream = Router::new()
        .route(
            "/v1/chat/completions",
            post(|| async {
                Json(json!({
                    "id": "chatcmpl-1",
                    "object": "chat.completion",
                    "model": "m-chat",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "ok-chat" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 2, "completion_tokens": 1, "total_tokens": 3 }
                }))
            }),
        )
        .route(
            "/v1/embeddings",
            post(|| async {
                Json(json!({
                    "object": "list",
                    "data": [{ "object": "embedding", "index": 0, "embedding": [0.1, 0.2] }],
                    "model": "text-embedding-3-small",
                    "usage": { "prompt_tokens": 2, "total_tokens": 2 }
                }))
            }),
        )
        .route(
            "/v1beta/decisions",
            post(|| async {
                Json(json!({
                    "answers": { "route": { "type": "choice", "choice": "fast", "probabilities": { "fast": 0.9 } } },
                    "usage": { "total_input_tokens": 4, "total_output_tokens": 0, "total_tokens": 4 }
                }))
            }),
        )
        .route(
            "/v1/audio/transcriptions",
            post(|| async { Json(json!({ "text": "hello transcript" })) }),
        )
        .route(
            "/v1/audio/speech",
            post(|| async { (StatusCode::OK, b"FAKE_MP3".to_vec()) }),
        )
        .route(
            "/v1/images/generations",
            post(|| async { Json(json!({ "data": [{ "b64_json": "AA==" }] })) }),
        )
        .route(
            "/v1/rerank",
            post(|| async {
                Json(json!({ "results": [{ "index": 0, "relevance_score": 0.99 }] }))
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, mock_upstream).await.unwrap();
    });
    let up = format!("http://{up_addr}");

    let legacy_toml = format!(
        r#"
[admin]
enabled = true
path = "/admin/config"

[master_access_token]
enabled = true
header_name = "Authorization"
tokens = ["Bearer test-master"]

[llm]
enabled = true
db_path = ":memory:"

[llm.providers.oa]
format = "openai"
base_url = "{up}/v1"
api_key = "fake-oa"

[llm.providers.gem]
format = "gemini"
base_url = "{up}"
api_key = "fake-gem"

[[llm.models]]
id = "smart-chat"
targets = [{{ provider = "oa", model = "gpt-4o" }}]

[[llm.models]]
id = "emb-small"
targets = [{{ provider = "oa", model = "text-embedding-3-small" }}]

[[llm.models]]
id = "dec-combo"
targets = [{{ provider = "gem", model = "gemini-decision-1" }}]

[tasks]
enabled = true
path_prefix = "/v1/tasks"

[[tasks.pipelines]]
id = "asr-fallback"
task_type = "audio_to_text"
  [[tasks.pipelines.targets]]
  provider = "oa"
  adapter = "openai_stt"
  model = "whisper-1"

[[tasks.pipelines]]
id = "tts-combo"
task_type = "text_to_audio"
  [[tasks.pipelines.targets]]
  provider = "oa"
  adapter = "openai_tts"
  model = "tts-1"

[[tasks.pipelines]]
id = "img-combo"
task_type = "text_to_image"
  [[tasks.pipelines.targets]]
  provider = "oa"
  adapter = "openai_image"
  model = "gpt-image-1"

[[tasks.pipelines]]
id = "rerank-combo"
task_type = "rerank"
  [[tasks.pipelines.targets]]
  provider = "oa"
  adapter = "cohere_rerank"
  model = "rerank-v3"
"#
    );

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, &legacy_toml).unwrap();

    // Simulate admin save -> canonical TOML -> full server restart
    let initial = GatewayConfig::parse(&legacy_toml).unwrap();
    let canonical = initial.to_canonical_for_save();
    let saved_toml = toml::to_string_pretty(&canonical).unwrap();
    assert!(!saved_toml.contains("[[tasks.pipelines]]"));
    let reloaded = GatewayConfig::parse(&saved_toml).unwrap();
    assert!(!reloaded.tasks.enabled);

    let live = LiveGateway::new(
        cfg_path.to_str().unwrap().into(),
        reloaded,
        Some(saved_toml),
        watch::channel(false).0,
    )
    .unwrap();
    let app = live.outer_router();

    // 1. GET /v1/tasks lists migrated pipelines + Deprecation header
    let list_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/v1/tasks")
                .header("authorization", "Bearer test-master")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    assert_eq!(list_resp.headers()["deprecation"], "true");
    let list_json: serde_json::Value =
        serde_json::from_slice(&list_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(list_json["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["id"] == "asr-fallback"));

    // 2. POST /v1/tasks/asr-fallback with empty body returns 400 (NOT 404!) + Deprecation header
    let empty_task = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/tasks/asr-fallback")
                .header("authorization", "Bearer test-master")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(empty_task.status(), StatusCode::BAD_REQUEST);
    assert_eq!(empty_task.headers()["deprecation"], "true");

    // 3. POST /v1/tasks/asr-fallback with valid JSON body returns 200
    let ok_task = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/tasks/asr-fallback")
                .header("authorization", "Bearer test-master")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "audio_base64": "AQID", "filename": "clip.wav" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_task.status(), StatusCode::OK);
    assert_eq!(ok_task.headers()["deprecation"], "true");

    // 4. All other legacy /v1/* aliases work after canonical save & restart
    for (uri, payload, expect_dep) in [
        (
            "/v1/audio/transcriptions",
            json!({ "model": "asr-fallback", "audio_base64": "AQID" }),
            false,
        ),
        (
            "/v1/audio/speech",
            json!({ "model": "tts-combo", "input": "hello" }),
            false,
        ),
        (
            "/v1/images/generations",
            json!({ "model": "img-combo", "prompt": "cat" }),
            false,
        ),
        (
            "/v1/rerank",
            json!({ "model": "rerank-combo", "query": "q", "documents": ["d1"] }),
            false,
        ),
        (
            "/v1/embeddings",
            json!({ "model": "emb-small", "input": "hi" }),
            false,
        ),
        (
            "/v1/decisions",
            json!({
                "model": "dec-combo",
                "input": "classify",
                "questions": { "route": { "type": "choice", "instructions": "Choose route", "criteria": { "fast": "Fast", "strong": "Strong" } } }
            }),
            true,
        ),
        (
            "/v1/jev/decide",
            json!({
                "model": "dec-combo",
                "input": "classify",
                "questions": { "route": { "type": "choice", "instructions": "Choose route", "criteria": { "fast": "Fast", "strong": "Strong" } } }
            }),
            true,
        ),
        (
            "/v1/systemone",
            json!({
                "model": "dec-combo",
                "input": "classify",
                "questions": { "route": { "type": "choice", "instructions": "Choose route", "criteria": { "fast": "Fast", "strong": "Strong" } } }
            }),
            true,
        ),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(uri)
                    .header("authorization", "Bearer test-master")
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "legacy alias {uri} failed");
        if expect_dep {
            assert_eq!(
                resp.headers()["deprecation"],
                "true",
                "missing Deprecation on {uri}"
            );
        }
    }

    // 5. Invalid /v1/decisions returns OpenAI-style error JSON (`error.message`)
    let dec_err = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/decisions")
                .header("authorization", "Bearer test-master")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dec_err.status(), StatusCode::BAD_REQUEST);
    let dec_err_json: serde_json::Value =
        serde_json::from_slice(&dec_err.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(dec_err_json["error"]["message"].is_string());
}
