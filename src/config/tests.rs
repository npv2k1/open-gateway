use super::*;

#[test]
fn test_default_config() {
    let config = GatewayConfig::default();
    assert_eq!(config.server.host, "0.0.0.0");
    assert_eq!(config.server.port, 8080);
    assert!(config.metrics.enabled);
    assert!(config.health.enabled);
}

#[test]
fn test_parse_config() {
    let toml = r#"
[server]
host = "127.0.0.1"
port = 3000
timeout = 60

[metrics]
enabled = true
path = "/metrics"

[health]
enabled = true
path = "/health"

[[static_files]]
enabled = true
path = "/admin"
assets = "frontend/dist"
rewrite = true

[[routes]]
path = "/api/*"
target = "http://localhost:8081"
strip_prefix = true
api_key_pool = "default"
description = "API route"

[api_key_pools.default]
strategy = "round_robin"
header_name = "X-API-Key"
keys = [
{ key = "key1", weight = 2, enabled = true },
{ key = "key2", weight = 1, enabled = true },
]
"#;

    let config = GatewayConfig::parse(toml).unwrap();
    assert_eq!(config.server.host, "127.0.0.1");
    assert_eq!(config.server.port, 3000);
    assert_eq!(config.routes.len(), 1);
    assert_eq!(config.static_files.len(), 1);
    assert_eq!(config.static_files[0].path, "/admin");
    assert_eq!(config.routes[0].path, "/api/*");
    assert!(config.api_key_pools.contains_key("default"));
    assert_eq!(config.api_key_pools["default"].keys.len(), 2);
}

#[test]
fn test_invalid_pool_reference() {
    let toml = r#"
[[routes]]
path = "/api/*"
target = "http://localhost:8081"
api_key_pool = "nonexistent"
"#;

    let result = GatewayConfig::parse(toml);
    assert!(result.is_err());
}

#[test]
fn test_server_with_all_routes() {
    let toml = r#"
[server]
name = "main-server"
host = "0.0.0.0"
port = 8080
# No routes specified - should use all enabled routes

[[routes]]
path = "/api/v1/*"
target = "http://localhost:3001"

[[routes]]
path = "/api/v2/*"
target = "http://localhost:3002"
"#;

    let config = GatewayConfig::parse(toml).unwrap();
    let routes = config.routes_for_server(&config.server);
    assert_eq!(routes.len(), 2);
}

#[test]
fn test_invalid_server_route_reference() {
    let toml = r#"
[server]
name = "main-server"
host = "0.0.0.0"
port = 8080
routes = ["nonexistent-route"]

[[routes]]
name = "api-v1"
path = "/api/v1/*"
target = "http://localhost:3001"
"#;

    let result = GatewayConfig::parse(toml);
    assert!(result.is_err());
}

#[test]
fn test_master_access_token_default() {
    let config = GatewayConfig::default();
    assert!(!config.master_access_token.enabled);
    assert_eq!(config.master_access_token.header_name, "Authorization");
    assert!(config.master_access_token.tokens.is_empty());
}

#[test]
fn test_master_access_token_parse() {
    let toml = r#"
[master_access_token]
enabled = true
header_name = "X-Gateway-Token"
tokens = ["token1", "token2"]

[[routes]]
path = "/api/*"
target = "http://localhost:8081"
"#;

    let config = GatewayConfig::parse(toml).unwrap();
    assert!(config.master_access_token.enabled);
    assert_eq!(config.master_access_token.header_name, "X-Gateway-Token");
    assert_eq!(config.master_access_token.tokens.len(), 2);
    assert_eq!(config.master_access_token.tokens[0], "token1");
    assert_eq!(config.master_access_token.tokens[1], "token2");
}

#[test]
fn test_master_access_token_validation() {
    let config = MasterAccessTokenConfig {
        enabled: true,
        header_name: "Authorization".to_string(),
        tokens: vec!["valid-token".to_string(), "another-valid-token".to_string()],
        password_hash: None,
    };

    assert!(config.validate_token("valid-token"));
    assert!(config.validate_token("another-valid-token"));
    assert!(!config.validate_token("invalid-token"));
}

#[test]
fn test_master_access_token_disabled_allows_all() {
    let config = MasterAccessTokenConfig {
        enabled: false,
        header_name: "Authorization".to_string(),
        tokens: vec!["valid-token".to_string()],
        password_hash: None,
    };

    // When disabled, any token should be valid
    assert!(config.validate_token("any-token"));
    assert!(config.validate_token(""));
}

#[test]
fn test_master_access_token_enabled_no_tokens_error() {
    let toml = r#"
[master_access_token]
enabled = true
tokens = []

[[routes]]
path = "/api/*"
target = "http://localhost:8081"
"#;

    let result = GatewayConfig::parse(toml);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains(
        "Master access token guard is enabled but no tokens or password_hash are configured"
    ));
}

#[test]
fn test_master_access_token_defense_in_depth() {
    // Test that validate_token returns false when enabled but tokens are empty
    // This is a defense-in-depth check that should never happen in practice
    // because config validation catches this case
    let config = MasterAccessTokenConfig {
        enabled: true,
        header_name: "Authorization".to_string(),
        tokens: vec![], // Empty tokens - should deny access
        password_hash: None,
    };

    // Should deny access even with any token
    assert!(!config.validate_token("any-token"));
    assert!(!config.validate_token(""));
}

#[test]
fn test_ui_config_defaults_and_parse() {
    let config = GatewayConfig::default();
    assert!(!config.ui.enabled);
    assert_eq!(config.ui.path, "/_gateway");

    let config = GatewayConfig::parse(
        r#"
[ui]
enabled = true
path = "/console/"
"#,
    )
    .unwrap();
    assert!(config.ui.enabled);
    assert_eq!(config.ui.base_path(), "/console");
}

#[test]
fn test_ui_config_rejects_root_path() {
    let result = GatewayConfig::parse(
        r#"
[ui]
enabled = true
path = "/"
"#,
    );
    assert!(result.is_err());
}

#[test]
fn test_llm_config_parse_and_validate() {
    let toml = r#"
[llm]
enabled = true
path_prefix = "/v1/"
db_path = "./test.db"

[llm.providers.openai]
format = "openai"
base_url = "https://api.openai.com/v1"
api_key_pool = "openai_pool"

[llm.providers.anthropic]
format = "anthropic"
base_url = "https://api.anthropic.com"
api_key = "sk-ant-test"

[[llm.models]]
id = "smart-coding"
aliases = ["claude-sonnet", "gpt-4o"]
strategy = "priority"

[[llm.models.targets]]
provider = "anthropic"
model = "claude-3-5-sonnet-latest"
priority = 1
input_cost_per_million = 3.0
output_cost_per_million = 15.0

[[llm.models.targets]]
provider = "openai"
model = "gpt-4o"
priority = 2
input_cost_per_million = 2.5
output_cost_per_million = 10.0

[api_key_pools.openai_pool]
strategy = "round_robin"
keys = [{ key = "sk-1", weight = 1, enabled = true }]
"#;

    let config = GatewayConfig::parse(toml).unwrap();
    assert!(config.llm.enabled);
    assert_eq!(config.llm.base_path(), "/v1");
    assert_eq!(config.llm.providers.len(), 2);
    assert_eq!(config.llm.models.len(), 1);
    assert_eq!(config.llm.models[0].targets.len(), 2);
}

#[test]
fn test_llm_config_rejects_unknown_provider_and_pool() {
    let bad_pool = r#"
[llm]
enabled = true

[llm.providers.openai]
base_url = "https://api.openai.com/v1"
api_key_pool = "missing_pool"
"#;
    assert!(GatewayConfig::parse(bad_pool).is_err());

    let bad_provider = r#"
[llm]
enabled = true

[[llm.models]]
id = "my-model"

[[llm.models.targets]]
provider = "missing_provider"
model = "gpt-4o"
"#;
    assert!(GatewayConfig::parse(bad_provider).is_err());

    let bad_prefix = r#"
[llm]
enabled = true
path_prefix = "/"
"#;
    assert!(GatewayConfig::parse(bad_prefix).is_err());
}

#[test]
fn test_llm_provider_multi_keys_parse_and_validate() {
    let ok_toml = r#"
[llm]
enabled = true

[llm.providers.openai]
format = "openai"
base_url = "https://api.openai.com/v1"
key_strategy = "weight"
api_keys = [
{ label = "primary", key = "sk-key-1", weight = 3, enabled = true },
{ label = "backup", key = "$OPENAI_KEY_2", weight = 1, enabled = true },
]
"#;
    let cfg = GatewayConfig::parse(ok_toml).unwrap();
    assert_eq!(cfg.llm.providers["openai"].api_keys.len(), 2);
    assert_eq!(
        cfg.llm.providers["openai"].key_strategy,
        ApiKeyStrategy::Weight
    );

    let empty_key = r#"
[llm]
enabled = true

[llm.providers.openai]
base_url = "https://api.openai.com/v1"
api_keys = [{ key = "  ", weight = 1, enabled = true }]
"#;
    assert!(GatewayConfig::parse(empty_key).is_err());

    let all_disabled = r#"
[llm]
enabled = true

[llm.providers.openai]
base_url = "https://api.openai.com/v1"
enabled = true
api_keys = [{ key = "sk-1", weight = 1, enabled = false }]
"#;
    assert!(GatewayConfig::parse(all_disabled).is_err());
}

#[test]
fn test_jev_multimodal_mcp_and_tasks_config_parse_and_validate() {
    let toml = r#"
[llm]
enabled = true
default_vision_fallback_model = "vision-helper"
default_audio_fallback_model = "audio-helper"

[llm.providers.typesafe]
format = "jev"
base_url = "https://api.typesafe.ai"
api_key = "jv_live_test"

[llm.providers.openai]
format = "openai"
base_url = "https://api.openai.com/v1"
api_key = "sk-test"

[[llm.models]]
id = "reasoning-combo"
vision_fallback_model = "vision-helper"
audio_fallback_model = "audio-helper"

[[llm.models.targets]]
provider = "openai"
model = "gpt-4o"
supports_vision = false
supports_audio = false

[mcp]
enabled = true
path = "/mcp"

[mcp.servers.github]
url = "https://mcp.example.com/mcp"
key_strategy = "round_robin"
api_keys = [
  { label = "k1", key = "ghp_1", weight = 1, enabled = true },
  { label = "k2", key = "ghp_2", weight = 2, enabled = true },
]
tool_prefix = "gh"
denied_tools = ["delete_*"]

[tasks]
enabled = true
path_prefix = "/v1/tasks"

[[tasks.pipelines]]
id = "tts"
task_type = "text_to_audio"
strategy = "priority"

[[tasks.pipelines.targets]]
provider = "openai"
adapter = "openai_tts"
model = "gpt-4o-mini-tts"
priority = 1
param_value_map = { voice = { narrator = "alloy" } }
"#;
    let cfg = GatewayConfig::parse(toml).unwrap();
    assert_eq!(cfg.llm.providers["typesafe"].format, ProviderFormat::Jev);
    assert!(!cfg.llm.models[0].targets[0].supports_vision);
    assert!(!cfg.llm.models[0].targets[0].supports_audio);
    assert!(cfg.mcp.enabled);
    assert_eq!(cfg.mcp.servers["github"].api_keys.len(), 2);
    assert!(cfg.tasks.enabled);
    assert_eq!(cfg.tasks.pipelines[0].task_type, TaskType::TextToAudio);

    let bad_mcp = r#"
[mcp]
enabled = true
[mcp.servers.bad]
url = "ftp://invalid"
"#;
    assert!(GatewayConfig::parse(bad_mcp).is_err());

    let bad_task = r#"
[tasks]
enabled = true
[[tasks.pipelines]]
id = "broken"
[[tasks.pipelines.targets]]
adapter = "template"
model = "m1"
"#;
    assert!(GatewayConfig::parse(bad_task).is_err());
}
