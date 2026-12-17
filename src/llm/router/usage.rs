use crate::llm::*;

impl LlmRouter {
    pub(crate) fn record_live_session_usage(
        &self,
        client: &AuthenticatedClient,
        quota: Option<UpstreamQuotaCharge>,
        entry: NewUsageLog,
        usage: UsageInfo,
        audio_seconds: Option<(f64, f64)>,
    ) {
        if let Some(q) = quota {
            q.finish(&self.storage, usage.normalize());
        }
        self.record_completion(client, None, entry, None, None, audio_seconds, None);
    }

    pub(in crate::llm) fn record_completed_usage(
        &self,
        client: &AuthenticatedClient,
        reservation: Option<BudgetReservation>,
        entry: NewUsageLog,
    ) {
        self.record_completed_usage_with_capture(client, reservation, entry, None);
    }

    pub(in crate::llm) fn emit_early_rejection(
        &self,
        request_id: &str,
        combo: &str,
        status: StatusCode,
        reason: &str,
        latency_ms: f64,
    ) {
        self.live_logs.emit(LiveLogEvent::RequestFinished {
            request_id: request_id.to_string(),
            timestamp: now_iso(),
            gateway: self.gateway_id.clone(),
            combo: combo.to_string(),
            provider: String::new(),
            model: String::new(),
            status: status.as_u16(),
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cost_usd: 0.0,
            saved_cost_usd: None,
            latency_ms,
            error: Some(reason.to_string()),
            captured: false,
            capture_id: None,
        });
    }

    pub(in crate::llm) fn record_completed_usage_with_capture(
        &self,
        client: &AuthenticatedClient,
        reservation: Option<BudgetReservation>,
        entry: NewUsageLog,
        capture_id: Option<String>,
    ) {
        self.record_completion(client, reservation, entry, capture_id, None, None, None);
    }

    pub(in crate::llm) fn record_completion(
        &self,
        client: &AuthenticatedClient,
        reservation: Option<BudgetReservation>,
        entry: NewUsageLog,
        capture_id: Option<String>,
        saved_cost_usd: Option<f64>,
        audio_seconds: Option<(f64, f64)>,
        tool_loop: Option<&Value>,
    ) {
        self.metrics.record_llm_usage(
            &entry.requested_model,
            &entry.resolved_provider,
            entry.status_code,
            entry.prompt_tokens,
            entry.completion_tokens,
            entry.fallback_count > 0,
        );

        if let Some(vk) = client.virtual_key() {
            record_spend(&self.storage, &vk.id, entry.cost_usd, reservation);
            if entry.total_tokens > 0 {
                if let Ok(mut rl) = self.rate_limiter.lock() {
                    if let Some(q) = rl.get_mut(&vk.id) {
                        q.push_back((Instant::now(), entry.total_tokens));
                    }
                }
            }
        }

        let _ = self.storage.insert_usage_log_with_metadata(
            &entry,
            saved_cost_usd,
            audio_seconds,
            tool_loop,
        );
        self.live_logs.emit(LiveLogEvent::RequestFinished {
            request_id: entry.request_id,
            timestamp: now_iso(),
            gateway: entry.gateway,
            combo: entry.requested_model,
            provider: entry.resolved_provider,
            model: entry.resolved_model,
            status: entry.status_code,
            prompt_tokens: entry.prompt_tokens,
            completion_tokens: entry.completion_tokens,
            total_tokens: entry.total_tokens,
            cost_usd: entry.cost_usd,
            saved_cost_usd,
            latency_ms: entry.latency_ms,
            error: entry.error_message,
            captured: capture_id.is_some(),
            capture_id,
        });
    }

    /// Expose ordered targets for testing/diagnostics
    pub fn resolve_targets_for_test(&self, model: &str) -> anyhow::Result<Vec<ResolvedTarget>> {
        self.selector.resolve_targets(model).map(|r| r.targets)
    }
}
