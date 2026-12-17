use super::*;

fn ui_config(path: &str) -> GatewayConfig {
    let mut config = GatewayConfig::default();
    config.ui.enabled = true;
    config.ui.path = path.to_string();
    config
}

#[test]
fn js_string_literal_cannot_leave_script_or_string() {
    let out = js_string_literal("a'\"</script>");
    assert_eq!(
        serde_json::from_str::<String>(&out).unwrap(),
        "a'\"</script>"
    );
    assert!(!out.contains('<'));
}

#[test]
fn test_is_ui_asset() {
    let config = ui_config("/_gateway");
    assert!(is_ui_asset(&config, "/_gateway"));
    assert!(is_ui_asset(&config, "/_gateway/"));
    assert!(is_ui_asset(&config, "/_gateway/providers"));
    assert!(is_ui_asset(&config, "/_gateway/models/x"));
    assert!(is_ui_asset(&config, "/_gateway/llm/models"));
    assert!(is_ui_asset(&config, "/_gateway/assets/app.js"));
    assert!(!is_ui_asset(&config, "/_gateway/api/status"));
    assert!(!is_ui_asset(&config, "/_gateway/api/llm/keys"));
    assert!(!is_ui_asset(&config, "/_gatewayx"));
    assert!(!is_ui_asset(&config, "/other"));

    let disabled = GatewayConfig::default();
    assert!(!is_ui_asset(&disabled, "/_gateway/"));
}

#[test]
fn test_inject_base_script() {
    let tpl = "<html><head><!-- __OPEN_GATEWAY_BASE_SCRIPT__ --></head><body></body></html>";
    let html = inject_base_script(tpl, &ui_config("/console/"));
    assert!(html.contains("<base href=\"/console/\">"));
    assert!(html.contains("window.__OPEN_GATEWAY_BASE__ = \"/console\";"));
    assert!(!html.contains(BASE_SCRIPT_PLACEHOLDER));
}

#[test]
fn test_inject_base_tag_default_and_root() {
    let tpl = "<html><head><!-- __OPEN_GATEWAY_BASE_SCRIPT__ --></head><body></body></html>";
    let default_html = inject_base_script(tpl, &ui_config("/_gateway"));
    assert!(default_html.contains("<base href=\"/_gateway/\">"));
    assert!(default_html.contains("window.__OPEN_GATEWAY_BASE__ = \"/_gateway\";"));

    let nested_html = inject_base_script(tpl, &ui_config("/custom/ui/"));
    assert!(nested_html.contains("<base href=\"/custom/ui/\">"));
    assert!(nested_html.contains("window.__OPEN_GATEWAY_BASE__ = \"/custom/ui\";"));

    let root_html = inject_base_script(tpl, &ui_config("/"));
    assert!(root_html.contains("<base href=\"/\">"));
    assert!(root_html.contains("window.__OPEN_GATEWAY_BASE__ = \"\";"));
}

#[test]
fn test_inject_base_tag_precedes_relative_assets() {
    let with_placeholder = "<html><head><!-- __OPEN_GATEWAY_BASE_SCRIPT__ --><script type=\"module\" src=\"./assets/index.js\"></script></head></html>";
    let html1 = inject_base_script(with_placeholder, &ui_config("/_gateway"));
    let base_pos1 = html1.find("<base href=\"/_gateway/\">").unwrap();
    let asset_pos1 = html1.find("src=\"./assets/index.js\"").unwrap();
    assert!(base_pos1 < asset_pos1);

    let without_placeholder =
        "<html><head><script type=\"module\" src=\"./assets/index.js\"></script></head></html>";
    let html2 = inject_base_script(without_placeholder, &ui_config("/_gateway"));
    let base_pos2 = html2.find("<base href=\"/_gateway/\">").unwrap();
    let asset_pos2 = html2.find("src=\"./assets/index.js\"").unwrap();
    assert!(base_pos2 < asset_pos2);
}

#[test]
fn test_inject_base_script_escapes_script_close() {
    let tpl = "<html><head><!-- __OPEN_GATEWAY_BASE_SCRIPT__ --></head></html>";
    let html = inject_base_script(tpl, &ui_config("/x\"</script><script>alert(1)"));
    assert!(!html.contains("/x\"</script>"));
    assert!(html.contains("&quot;&lt;/script&gt;&lt;script&gt;alert(1)/\">"));
}
