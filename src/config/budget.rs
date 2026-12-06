//! Monthly budget configuration (`[budget]`, informational forecasting only).

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetScopeKind {
    VirtualKey,
    Combo,
    Gateway,
}

impl BudgetScopeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VirtualKey => "virtual_key",
            Self::Combo => "combo",
            Self::Gateway => "gateway",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BudgetScopeConfig {
    pub kind: BudgetScopeKind,
    pub id: String,
    pub monthly_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warn_pct: Option<f64>,
}

pub(crate) fn default_budget_warn_pct() -> f64 {
    80.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BudgetConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_usd: Option<f64>,
    #[serde(default = "default_budget_warn_pct")]
    pub warn_pct: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<BudgetScopeConfig>,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            monthly_usd: None,
            warn_pct: default_budget_warn_pct(),
            scopes: Vec::new(),
        }
    }
}

impl BudgetConfig {
    pub fn is_empty(&self) -> bool {
        self.monthly_usd.is_none()
            && self.scopes.is_empty()
            && (self.warn_pct - default_budget_warn_pct()).abs() < 1e-9
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(m) = self.monthly_usd {
            if !m.is_finite() || m <= 0.0 {
                anyhow::bail!("budget.monthly_usd must be a finite number > 0, got {}", m);
            }
        }
        if !self.warn_pct.is_finite() || self.warn_pct <= 0.0 || self.warn_pct > 100.0 {
            anyhow::bail!(
                "budget.warn_pct must be between 0 and 100 (exclusive of 0), got {}",
                self.warn_pct
            );
        }

        let mut seen = HashSet::new();
        for (idx, sc) in self.scopes.iter().enumerate() {
            let trimmed_id = sc.id.trim();
            if trimmed_id.is_empty() {
                anyhow::bail!("budget.scopes[{}].id cannot be empty", idx);
            }
            if !sc.monthly_usd.is_finite() || sc.monthly_usd <= 0.0 {
                anyhow::bail!(
                    "budget.scopes[{}].monthly_usd must be > 0, got {}",
                    idx,
                    sc.monthly_usd
                );
            }
            if let Some(wp) = sc.warn_pct {
                if !wp.is_finite() || wp <= 0.0 || wp > 100.0 {
                    anyhow::bail!(
                        "budget.scopes[{}].warn_pct must be between 0 and 100, got {}",
                        idx,
                        wp
                    );
                }
            }
            if !seen.insert((sc.kind, trimmed_id.to_string())) {
                anyhow::bail!(
                    "Duplicate budget.scopes entry for ({}, '{}')",
                    sc.kind.as_str(),
                    trimmed_id
                );
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn validates_budget_config_and_rejects_bad_values() {
        let ok = crate::config::GatewayConfig::parse(
            r#"
[budget]
monthly_usd = 40.0
warn_pct = 80

[[budget.scopes]]
kind = "virtual_key"
id = "team-a"
monthly_usd = 10.0

[[budget.scopes]]
kind = "combo"
id = "smart"
monthly_usd = 25.0
warn_pct = 90
"#,
        )
        .expect("valid budget TOML");
        assert_eq!(ok.budget.monthly_usd, Some(40.0));
        assert_eq!(ok.budget.warn_pct, 80.0);
        assert_eq!(ok.budget.scopes.len(), 2);

        assert!(crate::config::GatewayConfig::parse(
            r#"
[budget]
monthly_usd = -5.0
"#
        )
        .is_err());

        assert!(crate::config::GatewayConfig::parse(
            r#"
[budget]
warn_pct = 120.0
"#
        )
        .is_err());

        assert!(crate::config::GatewayConfig::parse(
            r#"
[budget]
monthly_usd = 50.0
[[budget.scopes]]
kind = "combo"
id = "smart"
monthly_usd = 10.0
[[budget.scopes]]
kind = "combo"
id = "smart"
monthly_usd = 20.0
"#
        )
        .is_err());
    }
}
