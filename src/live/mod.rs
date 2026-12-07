//! Realtime Live WebSocket Gateway (`[gateways.<id>]` with `kind = "live"`)
//!
//! Phase A+B provides native Gemini Live `BidiGenerateContent` WebSocket passthrough:
//! - Combo & alias resolution on `setup.model`
//! - Priority/multi-key failover at connect time (before `setupComplete`)
//! - Global, per-virtual-key, and per-target concurrency limits
//! - Bounded backpressure channel & read-only server metadata tapping

pub(super) mod realtime;
pub mod routes;
pub mod session;
pub mod upstream;

use crate::config::LiveGatewayConfig;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct TrackerCounts {
    global: u32,
    by_vk: HashMap<String, u32>,
    by_target: HashMap<(String, String, String), u32>,
}

/// Tracks active live WebSocket sessions globally, per virtual key, and per target.
pub struct LiveSessionTracker {
    config: LiveGatewayConfig,
    counts: Arc<Mutex<TrackerCounts>>,
}

impl LiveSessionTracker {
    pub fn new(config: LiveGatewayConfig) -> Self {
        Self {
            config,
            counts: Arc::new(Mutex::new(TrackerCounts::default())),
        }
    }

    pub fn config(&self) -> &LiveGatewayConfig {
        &self.config
    }

    pub fn active_sessions(&self) -> u32 {
        self.counts.lock().map(|c| c.global).unwrap_or(0)
    }

    /// Acquire a global + optional per-virtual-key live session slot.
    pub fn try_acquire_session(&self, vk_id: Option<&str>) -> Result<LiveSessionGuard, String> {
        let mut counts = self
            .counts
            .lock()
            .map_err(|_| "Live session tracker lock poisoned".to_string())?;
        if self.config.max_sessions > 0 && counts.global >= self.config.max_sessions {
            return Err(format!(
                "Live gateway max_sessions ({}) reached",
                self.config.max_sessions
            ));
        }
        if let Some(id) = vk_id {
            let cur = counts.by_vk.get(id).copied().unwrap_or(0);
            if self.config.max_sessions_per_key > 0 && cur >= self.config.max_sessions_per_key {
                return Err(format!(
                    "Virtual key max concurrent live sessions ({}) reached",
                    self.config.max_sessions_per_key
                ));
            }
            counts.by_vk.insert(id.to_string(), cur + 1);
        }
        counts.global += 1;
        Ok(LiveSessionGuard {
            counts: self.counts.clone(),
            vk_id: vk_id.map(str::to_string),
        })
    }

    /// Acquire a per-target concurrency slot if `max_concurrent` is configured.
    pub fn try_acquire_target(
        &self,
        gateway_id: &str,
        provider: &str,
        model: &str,
        max_concurrent: Option<u32>,
    ) -> Option<LiveTargetGuard> {
        let mut counts = self.counts.lock().ok()?;
        let key = (
            gateway_id.to_string(),
            provider.to_string(),
            model.to_string(),
        );
        let cur = counts.by_target.get(&key).copied().unwrap_or(0);
        if let Some(limit) = max_concurrent {
            if cur >= limit {
                return None;
            }
        }
        counts.by_target.insert(key.clone(), cur + 1);
        Some(LiveTargetGuard {
            counts: self.counts.clone(),
            key,
        })
    }
}

pub struct LiveSessionGuard {
    counts: Arc<Mutex<TrackerCounts>>,
    vk_id: Option<String>,
}

impl Drop for LiveSessionGuard {
    fn drop(&mut self) {
        if let Ok(mut counts) = self.counts.lock() {
            counts.global = counts.global.saturating_sub(1);
            if let Some(ref id) = self.vk_id {
                if let Some(cur) = counts.by_vk.get_mut(id) {
                    *cur = cur.saturating_sub(1);
                    if *cur == 0 {
                        counts.by_vk.remove(id);
                    }
                }
            }
        }
    }
}

pub struct LiveTargetGuard {
    counts: Arc<Mutex<TrackerCounts>>,
    key: (String, String, String),
}

impl Drop for LiveTargetGuard {
    fn drop(&mut self) {
        if let Ok(mut counts) = self.counts.lock() {
            if let Some(cur) = counts.by_target.get_mut(&self.key) {
                *cur = cur.saturating_sub(1);
                if *cur == 0 {
                    counts.by_target.remove(&self.key);
                }
            }
        }
    }
}
