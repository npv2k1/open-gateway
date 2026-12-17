//! MCP combos: named bundles of upstream servers and tools, selected per request by header.

use crate::config::{McpComboConfig, McpGatewayConfig};
use axum::http::HeaderMap;

/// Who is calling a tool and under which combo. Carried through logging and workflow steps.
#[derive(Debug, Clone)]
pub struct McpCallContext {
    /// Selected combo (name, config); `None` exposes every enabled server and tool
    pub combo: Option<(String, McpComboConfig)>,
    /// `rpc` (MCP client), `dashboard` or `workflow`
    pub source: &'static str,
    /// Workflow call id when this call is a workflow step
    pub parent_id: Option<String>,
}

impl McpCallContext {
    pub fn rpc(combo: Option<(String, McpComboConfig)>) -> Self {
        Self {
            combo,
            source: "rpc",
            parent_id: None,
        }
    }

    pub fn dashboard(combo: Option<(String, McpComboConfig)>) -> Self {
        Self {
            combo,
            source: "dashboard",
            parent_id: None,
        }
    }

    /// Context for the steps of a workflow call
    pub fn workflow_step(&self, parent_id: &str) -> Self {
        Self {
            combo: self.combo.clone(),
            source: "workflow",
            parent_id: Some(parent_id.to_string()),
        }
    }

    pub fn combo_name(&self) -> Option<String> {
        self.combo.as_ref().map(|(n, _)| n.clone())
    }

    fn combo_cfg(&self) -> Option<&McpComboConfig> {
        self.combo.as_ref().map(|(_, c)| c)
    }

    pub fn allows_server(&self, server: &str) -> bool {
        combo_allows_server(self.combo_cfg(), server)
    }

    pub fn allows_tool(&self, server: &str, namespaced: &str) -> bool {
        combo_allows_tool(self.combo_cfg(), server, namespaced)
    }

    pub fn allows_workflow(&self, name: &str) -> bool {
        combo_allows_workflow(self.combo_cfg(), name)
    }
}

/// `pat` matches `name` exactly, or as a prefix when it ends with `*`
pub fn pattern_matches(pat: &str, name: &str) -> bool {
    let p = pat.trim();
    if p.is_empty() {
        return false;
    }
    match p.strip_suffix('*') {
        Some(stem) => name.starts_with(stem),
        None => name == p,
    }
}

pub fn combo_allows_server(combo: Option<&McpComboConfig>, server: &str) -> bool {
    match combo {
        None => true,
        Some(c) => c.servers.is_empty() || c.servers.iter().any(|s| s == server),
    }
}

pub fn combo_allows_tool(combo: Option<&McpComboConfig>, server: &str, namespaced: &str) -> bool {
    let Some(c) = combo else {
        return true;
    };
    if !combo_allows_server(combo, server) {
        return false;
    }
    if !c.allowed_tools.is_empty()
        && !c
            .allowed_tools
            .iter()
            .any(|p| pattern_matches(p, namespaced))
    {
        return false;
    }
    !c.disabled_tools
        .iter()
        .any(|p| pattern_matches(p, namespaced))
}

pub fn combo_allows_workflow(combo: Option<&McpComboConfig>, name: &str) -> bool {
    match combo {
        None => true,
        Some(c) => c.workflows.is_empty() || c.workflows.iter().any(|w| w == name),
    }
}

/// Read the combo selected by the request header. Unknown or disabled combos are an error.
pub fn resolve_combo(
    config: &McpGatewayConfig,
    headers: &HeaderMap,
) -> Result<Option<(String, McpComboConfig)>, String> {
    let header = config.combo_header_name();
    let Some(raw) = headers.get(header.as_str()) else {
        return Ok(None);
    };
    let name = raw
        .to_str()
        .map_err(|_| format!("Header '{}' is not valid text", header))?
        .trim();
    if name.is_empty() {
        return Ok(None);
    }
    match config.combos.get(name) {
        Some(c) if c.enabled => Ok(Some((name.to_string(), c.clone()))),
        Some(_) => Err(format!("MCP combo '{}' is disabled", name)),
        None => Err(format!("Unknown MCP combo '{}'", name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn combo() -> McpComboConfig {
        McpComboConfig {
            servers: vec!["github".into()],
            disabled_tools: vec!["gh__delete_*".into()],
            workflows: vec!["triage".into()],
            ..Default::default()
        }
    }

    #[test]
    fn combo_filters_servers_tools_and_workflows() {
        let c = combo();
        assert!(combo_allows_tool(Some(&c), "github", "gh__create_issue"));
        assert!(!combo_allows_tool(Some(&c), "github", "gh__delete_repo"));
        assert!(!combo_allows_tool(Some(&c), "pg", "pg__query"));
        assert!(combo_allows_workflow(Some(&c), "triage"));
        assert!(!combo_allows_workflow(Some(&c), "deploy"));
        assert!(combo_allows_tool(None, "pg", "pg__query"));

        let allow_only = McpComboConfig {
            allowed_tools: vec!["gh__search_*".into()],
            ..Default::default()
        };
        assert!(combo_allows_tool(
            Some(&allow_only),
            "github",
            "gh__search_code"
        ));
        assert!(!combo_allows_tool(
            Some(&allow_only),
            "github",
            "gh__create_issue"
        ));
    }

    #[test]
    fn resolve_combo_from_header() {
        let mut cfg = McpGatewayConfig::default();
        cfg.combos.insert("dev".into(), combo());
        cfg.combos.insert(
            "off".into(),
            McpComboConfig {
                enabled: false,
                ..Default::default()
            },
        );
        let mut h = HeaderMap::new();
        assert!(resolve_combo(&cfg, &h).unwrap().is_none());
        h.insert("x-mcp-combo", HeaderValue::from_static("dev"));
        assert_eq!(resolve_combo(&cfg, &h).unwrap().unwrap().0, "dev");
        h.insert("x-mcp-combo", HeaderValue::from_static("off"));
        assert!(resolve_combo(&cfg, &h).unwrap_err().contains("disabled"));
        h.insert("x-mcp-combo", HeaderValue::from_static("nope"));
        assert!(resolve_combo(&cfg, &h).unwrap_err().contains("Unknown"));
    }
}
