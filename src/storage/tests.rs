use super::*;

#[test]
fn usage_reports_count_cache_tokens_once_and_keep_unknown_counts_blank() {
    let storage = Storage::open_in_memory().unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    insert_at(
        &storage,
        &now,
        "openai-cached",
        "openai-model",
        200,
        80,
        0.01,
    );
    insert_at(
        &storage,
        &now,
        "claude-cached",
        "claude-model",
        200,
        60,
        0.01,
    );
    insert_at(&storage, &now, "legacy", "legacy-model", 200, 10, 0.01);
    {
        let conn = storage.conn.lock().unwrap();
        for (request_id, provider, uncached, read, write) in [
            ("openai-cached", "openai", 20, 15, 5),
            ("claude-cached", "anthropic", 30, 50, 10),
        ] {
            let cache = serde_json::json!({
                "uncached_input_tokens": uncached,
                "cache_read_input_tokens": read,
                "cache_write_input_tokens": write
            });
            conn.execute(
                "UPDATE llm_usage_logs SET resolved_provider = ?1, prompt_cache_json = ?2 WHERE request_id = ?3",
                params![provider, cache.to_string(), request_id],
            ).unwrap();
        }
    }

    let summary = storage.get_usage_summary(1).unwrap();
    assert_eq!(summary.prompt_tokens, 135);
    assert_eq!(summary.total_tokens, 210);
    assert_eq!(summary.cache_read_input_tokens, Some(65));
    assert_eq!(summary.cache_write_input_tokens, Some(15));
    assert_eq!(
        summary
            .timeseries
            .iter()
            .map(|bucket| bucket.tokens)
            .sum::<u64>(),
        210
    );
    let claude = summary
        .by_model
        .iter()
        .find(|row| row.model == "claude-model")
        .unwrap();
    assert_eq!(claude.total_tokens, 120);
    assert_eq!(claude.cache_read_input_tokens, Some(50));
    let openai = summary
        .by_provider
        .iter()
        .find(|row| row.provider == "openai")
        .unwrap();
    assert_eq!(openai.total_tokens, 80);
    assert_eq!(openai.cache_write_input_tokens, Some(5));
    assert!(summary
        .by_model
        .iter()
        .find(|row| row.model == "legacy-model")
        .unwrap()
        .cache_read_input_tokens
        .is_none());

    let page = storage
        .query_usage_logs(&UsageLogFilter::default())
        .unwrap();
    let row = page
        .rows
        .iter()
        .find(|row| row.request_id == "claude-cached")
        .unwrap();
    assert_eq!(row.prompt_tokens, 30);
    assert_eq!(row.reported_prompt_tokens, 90);
    assert_eq!(row.reported_total_tokens, 120);

    let rows = storage
        .export_usage_logs(&UsageLogFilter::default())
        .unwrap();
    let csv = parse_csv(&usage_logs_to_csv(&rows));
    let csv_row = csv.iter().find(|row| row[1] == "claude-cached").unwrap();
    assert_eq!(&csv_row[6..9], ["90", "30", "120"]);
    assert_eq!(&csv_row[10..13], ["30", "50", "10"]);
}

#[test]
fn test_prompt_cache_schema_upgrade_preserves_existing_usage() {
    let storage = Storage::open_in_memory().unwrap();
    insert_at(
        &storage,
        "2026-11-01T10:00:00Z",
        "legacy",
        "gpt-x",
        200,
        20,
        0.01,
    );
    let conn = Arc::try_unwrap(storage.conn).unwrap().into_inner().unwrap();
    conn.execute(
        "ALTER TABLE llm_usage_logs DROP COLUMN prompt_cache_json",
        [],
    )
    .unwrap();

    let upgraded = Storage::init_conn(conn, None).unwrap();
    let page = upgraded
        .query_usage_logs(&UsageLogFilter::default())
        .unwrap();
    assert_eq!(page.rows[0].request_id, "legacy");
    assert_eq!(page.rows[0].cost_usd, 0.01);
    assert!(page.rows[0].prompt_cache.is_none());

    let conn = Arc::try_unwrap(upgraded.conn)
        .unwrap()
        .into_inner()
        .unwrap();
    let reopened = Storage::init_conn(conn, None).unwrap();
    assert_eq!(
        reopened
            .query_usage_logs(&UsageLogFilter::default())
            .unwrap()
            .total,
        1
    );
}

#[test]
fn budget_reservations_survive_reload_and_reclaim_orphans_on_cold_open() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("budget.db");
    let path = db.to_str().unwrap();
    let first = Storage::open(path).unwrap();
    let key = first
        .create_virtual_key(
            serde_json::from_value(serde_json::json!({
                "name": "bounded", "max_budget_usd": 1.0
            }))
            .unwrap(),
        )
        .unwrap()
        .record
        .id;

    assert!(first.reserve_budget("r1", &key, 0.75).unwrap());
    let reloaded = Storage::open(path).unwrap();
    assert!(!reloaded.reserve_budget("r2", &key, 0.5).unwrap());
    reloaded.settle_budget("r1", 0.25).unwrap();
    first.settle_budget("r1", 0.25).unwrap();
    assert_eq!(
        first.get_virtual_key(&key).unwrap().unwrap().spend_usd,
        0.25
    );
    assert!(reloaded.reserve_budget("abandoned", &key, 0.75).unwrap());
    drop(first);
    drop(reloaded);

    let recovered = Storage::open(path).unwrap();
    assert!(recovered.reserve_budget("r3", &key, 0.75).unwrap());
    recovered.settle_budget("r3", 0.0).unwrap();
    assert!(!recovered.reserve_budget("r4", &key, 1.0).unwrap());
}

#[test]
fn test_virtual_key_lifecycle() {
    let storage = Storage::open_in_memory().unwrap();
    let created = storage
        .create_virtual_key(CreateVirtualKeyRequest {
            name: "dev-team".to_string(),
            allowed_models: vec!["smart-coding".to_string()],
            allowed_gateways: vec!["llm".to_string()],
            allowed_mcp_servers: Vec::new(),
            capture: None,
            max_budget_usd: Some(10.0),
            rpm_limit: Some(60),
            tpm_limit: Some(100_000),
            enabled: true,
            expires_at: None,
            metadata: Some(serde_json::json!({"env": "dev"})),
        })
        .unwrap();

    assert!(created.raw_key.starts_with("sk-og-"));
    assert_eq!(created.record.name, "dev-team");
    assert_eq!(created.record.spend_usd, 0.0);

    // Lookup by raw key
    let found = storage
        .get_virtual_key_by_raw(&created.raw_key)
        .unwrap()
        .unwrap();
    assert_eq!(found.id, created.record.id);
    assert_eq!(found.allowed_models, vec!["smart-coding"]);

    // Invalid key returns None
    assert!(storage
        .get_virtual_key_by_raw("sk-og-nonexistent")
        .unwrap()
        .is_none());

    // Record spend
    storage.record_virtual_key_spend(&found.id, 1.25).unwrap();
    let updated = storage.get_virtual_key(&found.id).unwrap().unwrap();
    assert!((updated.spend_usd - 1.25).abs() < 1e-9);
    assert!(updated.last_used_at.is_some());

    // Update key
    let patched = storage
        .update_virtual_key(
            &found.id,
            UpdateVirtualKeyRequest {
                name: Some("prod-team".to_string()),
                allowed_models: None,
                allowed_gateways: None,
                allowed_mcp_servers: None,
                capture: None,
                max_budget_usd: Some(Some(25.0)),
                rpm_limit: None,
                tpm_limit: None,
                enabled: Some(false),
                expires_at: None,
                metadata: None,
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(patched.name, "prod-team");
    assert_eq!(patched.max_budget_usd, Some(25.0));
    assert!(!patched.enabled);

    // Reset spend & delete
    assert!(storage.reset_virtual_key_spend(&found.id).unwrap());
    assert_eq!(
        storage
            .get_virtual_key(&found.id)
            .unwrap()
            .unwrap()
            .spend_usd,
        0.0
    );
    assert!(storage.delete_virtual_key(&found.id).unwrap());
    assert!(storage.list_virtual_keys().unwrap().is_empty());
}

#[test]
fn test_usage_logs_and_summary() {
    let storage = Storage::open_in_memory().unwrap();

    storage
        .insert_usage_log(&NewUsageLog {
            request_id: "req-1".to_string(),
            gateway: "llm".to_string(),
            virtual_key_id: Some("vk-1".to_string()),
            virtual_key_name: Some("team-a".to_string()),
            ingress_format: "openai".to_string(),
            requested_model: "smart-coding".to_string(),
            resolved_provider: "anthropic".to_string(),
            resolved_model: "claude-3-5-sonnet".to_string(),
            upstream_key_label: None,
            fallback_count: 0,
            stream: false,
            status_code: 200,
            prompt_tokens: 100,
            completion_tokens: 50,
            total_tokens: 150,
            cost_usd: 0.001,
            grounded: false,
            prompt_cache: None,
            latency_ms: 450.0,
            ttft_ms: None,
            error_message: None,
        })
        .unwrap();

    storage
        .insert_usage_log(&NewUsageLog {
            request_id: "req-2".to_string(),
            gateway: "llm".to_string(),
            virtual_key_id: None,
            virtual_key_name: None,
            ingress_format: "anthropic".to_string(),
            requested_model: "smart-coding".to_string(),
            resolved_provider: "openai".to_string(),
            resolved_model: "gpt-4o".to_string(),
            upstream_key_label: None,
            fallback_count: 1,
            stream: true,
            status_code: 502,
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cost_usd: 0.0,
            grounded: false,
            prompt_cache: None,
            latency_ms: 120.0,
            ttft_ms: Some(80.0),
            error_message: Some("bad gateway".to_string()),
        })
        .unwrap();

    let page = storage
        .query_usage_logs(&UsageLogFilter {
            status_class: Some("5xx".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.rows[0].request_id, "req-2");

    let summary = storage.get_usage_summary(24).unwrap();
    assert_eq!(summary.total_requests, 2);
    assert_eq!(summary.error_requests, 1);
    assert_eq!(summary.fallback_requests, 1);
    assert_eq!(summary.total_tokens, 150);
    assert_eq!(summary.by_model.len(), 1);
    assert_eq!(summary.by_provider.len(), 2);
    assert!(!summary.timeseries.is_empty());
}

fn insert_at(
    storage: &Storage,
    ts: &str,
    req: &str,
    model: &str,
    status: u16,
    tokens: u64,
    cost: f64,
) {
    let conn = storage.conn.lock().unwrap();
    conn.execute(
        "INSERT INTO llm_usage_logs (request_id, timestamp, ingress_format, requested_model,
            resolved_provider, resolved_model, status_code, prompt_tokens, completion_tokens,
            total_tokens, cost_usd, latency_ms)
         VALUES (?1, ?2, 'openai', ?3, 'prov', ?3, ?4, ?5, ?6, ?7, ?8, 10.0)",
        params![
            req,
            ts,
            model,
            status as i64,
            (tokens / 2) as i64,
            (tokens - tokens / 2) as i64,
            tokens as i64,
            cost
        ],
    )
    .unwrap();
}

/// Minimal RFC 4180 parser used to check that exported files round-trip.
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                _ => field.push(c),
            }
        } else {
            match c {
                '"' => quoted = true,
                ',' => row.push(std::mem::take(&mut field)),
                '\r' => {}
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                _ => field.push(c),
            }
        }
    }
    assert!(
        field.is_empty() && row.is_empty(),
        "CSV must end with a newline"
    );
    rows
}

#[test]
fn test_export_ignores_pagination_and_respects_filters() {
    let storage = Storage::open_in_memory().unwrap();
    // 60 matching 2xx rows inside [10:00, 11:00) UTC, the first exactly on the lower bound.
    for i in 0..60u64 {
        let ts = format!("2026-11-01T10:{:02}:00.5{:02}+00:00", i, i);
        let ts = if i == 0 {
            "2026-11-01T10:00:00+00:00".to_string()
        } else {
            ts
        };
        insert_at(
            &storage,
            &ts,
            &format!("ok-{i}"),
            "gpt-x",
            200,
            10 + i,
            0.001 * (i + 1) as f64,
        );
    }
    // Last nanosecond before the upper bound: included.
    insert_at(
        &storage,
        "2026-11-01T10:59:59.999999999+00:00",
        "edge-in",
        "gpt-x",
        201,
        7,
        0.5,
    );
    // Exactly on the upper bound (exclusive): excluded.
    insert_at(
        &storage,
        "2026-11-01T11:00:00+00:00",
        "edge-out",
        "gpt-x",
        200,
        1000,
        9.0,
    );
    // Before the lower bound: excluded.
    insert_at(
        &storage,
        "2026-11-01T09:59:59.999+00:00",
        "early",
        "gpt-x",
        200,
        1000,
        9.0,
    );
    // Inside the window but other statuses.
    insert_at(
        &storage,
        "2026-11-01T10:30:00+00:00",
        "bad-4",
        "gpt-x",
        429,
        3,
        0.0,
    );
    insert_at(
        &storage,
        "2026-11-01T10:31:00+00:00",
        "bad-5",
        "gpt-x",
        503,
        4,
        0.0,
    );
    // Inside the window, other model (keyword filter).
    insert_at(
        &storage,
        "2026-11-01T10:32:00+00:00",
        "other",
        "claude-y",
        200,
        5,
        0.25,
    );

    let base = UsageLogFilter {
        from: Some("2026-11-01T10:00".to_string()),
        to: Some("2026-11-01T12:00:00+01:00".to_string()), // = 11:00Z
        search: Some("gpt".to_string()),
        status_class: Some("2xx".to_string()),
        limit: Some(25),
        offset: Some(0),
        ..Default::default()
    };

    let page = storage.query_usage_logs(&base).unwrap();
    assert_eq!(page.total, 61);
    assert_eq!(page.rows.len(), 25);

    let rows = storage.export_usage_logs(&base).unwrap();
    assert_eq!(rows.len(), 61, "export must ignore limit/offset");
    assert_eq!(rows.first().unwrap().request_id, "ok-0");
    assert_eq!(rows.last().unwrap().request_id, "edge-in");

    let csv = usage_logs_to_csv(&rows);
    let parsed = parse_csv(&csv);
    assert_eq!(parsed[0].join(","), USAGE_CSV_HEADER);
    assert_eq!(parsed.len(), 62);
    let tokens: u64 = parsed[1..]
        .iter()
        .map(|r| r[8].parse::<u64>().unwrap())
        .sum();
    let cost: f64 = parsed[1..]
        .iter()
        .map(|r| r[9].parse::<f64>().unwrap())
        .sum();
    let expected_tokens: u64 = (0..60u64).map(|i| 10 + i).sum::<u64>() + 7;
    let expected_cost: f64 = (0..60u64).map(|i| 0.001 * (i + 1) as f64).sum::<f64>() + 0.5;
    assert_eq!(tokens, expected_tokens);
    assert!((cost - expected_cost).abs() < 1e-9);
    assert_eq!(parsed[1][0], "2026-11-01T10:00:00.000000Z");

    // Status filters select disjoint sets inside the same window.
    let only = |sc: &str| {
        storage
            .export_usage_logs(&UsageLogFilter {
                status_class: Some(sc.to_string()),
                ..base.clone()
            })
            .unwrap()
            .into_iter()
            .map(|r| r.request_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(only("4xx"), vec!["bad-4"]);
    assert_eq!(only("5xx"), vec!["bad-5"]);
    assert_eq!(only("all").len(), 63);
}

#[test]
fn test_export_csv_escaping_and_empty_result() {
    let storage = Storage::open_in_memory().unwrap();
    insert_at(
        &storage,
        "2026-11-01T10:00:00+00:00",
        "r1",
        "acme, \"turbo\" v2",
        200,
        2,
        0.1,
    );
    insert_at(
        &storage,
        "2026-11-01T10:01:00+00:00",
        "r2",
        "=HYPERLINK(\"x\")",
        200,
        2,
        0.1,
    );
    insert_at(
        &storage,
        "2026-11-01T10:02:00+00:00",
        "r3",
        "mô-hình\nhai dòng",
        200,
        2,
        0.1,
    );

    let rows = storage
        .export_usage_logs(&UsageLogFilter::default())
        .unwrap();
    let csv = usage_logs_to_csv(&rows);
    let parsed = parse_csv(&csv);
    assert_eq!(parsed.len(), 4);
    assert!(parsed.iter().all(|row| row.len() == parsed[0].len()));
    assert!(parsed[1][10..].iter().all(String::is_empty));
    assert_eq!(parsed[1][2], "acme, \"turbo\" v2");
    assert_eq!(parsed[2][2], "'=HYPERLINK(\"x\")");
    assert_eq!(parsed[3][2], "mô-hình\nhai dòng");

    let empty = storage
        .export_usage_logs(&UsageLogFilter {
            search: Some("no-such-model".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(empty.is_empty());
    assert_eq!(
        usage_logs_to_csv(&empty),
        format!("{}\r\n", USAGE_CSV_HEADER)
    );
}

#[test]
fn test_usage_filter_rejects_bad_time() {
    let storage = Storage::open_in_memory().unwrap();
    let err = storage
        .export_usage_logs(&UsageLogFilter {
            from: Some("yesterday".into()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(matches!(err, UsageQueryError::InvalidFilter(_)));
    assert_eq!(
        parse_utc_bound("2026-11-01").unwrap(),
        "2026-11-01T00:00:00+00:00"
    );
    assert_eq!(
        parse_utc_bound("2026-11-01T07:00:00-03:00").unwrap(),
        "2026-11-01T10:00:00+00:00"
    );
}

#[test]
fn test_key_account_analytics_schema_upgrade_and_queries() {
    let storage = Storage::open_in_memory().unwrap();
    insert_at(
        &storage,
        "2026-11-01T10:00:00Z",
        "legacy-req",
        "gpt-x",
        200,
        20,
        0.01,
    );
    let conn = Arc::try_unwrap(storage.conn).unwrap().into_inner().unwrap();
    conn.execute_batch(
        "
        DROP INDEX IF EXISTS idx_llm_logs_upstream_key;
        DROP INDEX IF EXISTS idx_llm_attempts_ts;
        DROP INDEX IF EXISTS idx_llm_attempts_provider_key;
        ALTER TABLE llm_usage_logs DROP COLUMN upstream_key_label;
        ALTER TABLE llm_provider_attempts DROP COLUMN key_label;
        ALTER TABLE llm_provider_attempts DROP COLUMN timestamp;
        ",
    )
    .unwrap();

    let upgraded = Storage::init_conn(conn, None).unwrap();
    let page = upgraded
        .query_usage_logs(&UsageLogFilter::default())
        .unwrap();
    assert_eq!(page.total, 1);
    assert!(page.rows[0].upstream_key_label.is_none());
    let summary = upgraded.get_usage_summary(24).unwrap();
    assert!(summary.most_failing_key.is_none());
}

#[test]
fn test_summary_and_timeseries_by_account_key_and_embedding() {
    let storage = Storage::open_in_memory().unwrap();

    // Account 1: chat success on key-good after key-bad failed with 429
    storage
        .insert_provider_attempt(&NewProviderAttempt {
            request_id: "r1".into(),
            ordinal: 1,
            provider: "openrouter".into(),
            model: "m1".into(),
            key_label: Some("key-bad".into()),
            outcome: "retryable_http_error".into(),
            status_code: Some(429),
            latency_ms: 40.0,
        })
        .unwrap();
    storage
        .insert_provider_attempt(&NewProviderAttempt {
            request_id: "r1".into(),
            ordinal: 2,
            provider: "openrouter".into(),
            model: "m1".into(),
            key_label: Some("key-good".into()),
            outcome: "success".into(),
            status_code: Some(200),
            latency_ms: 100.0,
        })
        .unwrap();
    storage
        .insert_usage_log(&NewUsageLog {
            request_id: "r1".into(),
            gateway: "llm".into(),
            virtual_key_id: Some("vk-1".into()),
            virtual_key_name: Some("acct-1".into()),
            ingress_format: "openai".into(),
            requested_model: "smart".into(),
            resolved_provider: "openrouter".into(),
            resolved_model: "m1".into(),
            upstream_key_label: Some("key-good".into()),
            fallback_count: 0,
            stream: false,
            status_code: 200,
            prompt_tokens: 100,
            completion_tokens: 50,
            total_tokens: 150,
            cost_usd: 0.002,
            grounded: false,
            prompt_cache: None,
            latency_ms: 140.0,
            ttft_ms: None,
            error_message: None,
        })
        .unwrap();

    // Second failure on key-bad
    storage
        .insert_provider_attempt(&NewProviderAttempt {
            request_id: "r2".into(),
            ordinal: 1,
            provider: "openrouter".into(),
            model: "m1".into(),
            key_label: Some("key-bad".into()),
            outcome: "retryable_http_error".into(),
            status_code: Some(429),
            latency_ms: 30.0,
        })
        .unwrap();
    storage
        .insert_usage_log(&NewUsageLog {
            request_id: "r2".into(),
            gateway: "llm".into(),
            virtual_key_id: Some("vk-1".into()),
            virtual_key_name: Some("acct-1".into()),
            ingress_format: "openai".into(),
            requested_model: "smart".into(),
            resolved_provider: "openrouter".into(),
            resolved_model: "m1".into(),
            upstream_key_label: Some("key-bad".into()),
            fallback_count: 0,
            stream: false,
            status_code: 429,
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cost_usd: 0.0,
            grounded: false,
            prompt_cache: None,
            latency_ms: 30.0,
            ttft_ms: None,
            error_message: Some("rate limited".into()),
        })
        .unwrap();

    // Account 2 (memory): embedding request on gemini pool key
    storage
        .insert_provider_attempt(&NewProviderAttempt {
            request_id: "r3".into(),
            ordinal: 1,
            provider: "gemini".into(),
            model: "gemini-embedding-2".into(),
            key_label: Some("pool:gemini-free/1".into()),
            outcome: "success".into(),
            status_code: Some(200),
            latency_ms: 55.0,
        })
        .unwrap();
    storage
        .insert_usage_log(&NewUsageLog {
            request_id: "r3".into(),
            gateway: "embedding".into(),
            virtual_key_id: Some("vk-2".into()),
            virtual_key_name: Some("memory".into()),
            ingress_format: "openai_embeddings".into(),
            requested_model: "gemini-embedding-2".into(),
            resolved_provider: "gemini".into(),
            resolved_model: "gemini-embedding-2".into(),
            upstream_key_label: Some("pool:gemini-free/1".into()),
            fallback_count: 0,
            stream: false,
            status_code: 200,
            prompt_tokens: 84,
            completion_tokens: 0,
            total_tokens: 84,
            cost_usd: 0.0,
            grounded: false,
            prompt_cache: None,
            latency_ms: 55.0,
            ttft_ms: None,
            error_message: None,
        })
        .unwrap();

    // Master/anon request
    storage
        .insert_usage_log(&NewUsageLog {
            request_id: "r4".into(),
            gateway: "llm".into(),
            virtual_key_id: None,
            virtual_key_name: None,
            ingress_format: "openai".into(),
            requested_model: "smart".into(),
            resolved_provider: "openrouter".into(),
            resolved_model: "m1".into(),
            upstream_key_label: Some("key-good".into()),
            fallback_count: 0,
            stream: false,
            status_code: 200,
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            cost_usd: 0.0001,
            grounded: false,
            prompt_cache: None,
            latency_ms: 20.0,
            ttft_ms: None,
            error_message: None,
        })
        .unwrap();

    let summary = storage.get_usage_summary(24).unwrap();
    assert_eq!(summary.embedding_tokens, 84);
    assert_eq!(summary.embedding_requests, 1);
    assert_eq!(summary.by_account.len(), 3);
    let mem_acct = summary
        .by_account
        .iter()
        .find(|a| a.account_name == "memory")
        .unwrap();
    assert_eq!(mem_acct.embedding_tokens, 84);
    let acct1 = summary
        .by_account
        .iter()
        .find(|a| a.account_name == "acct-1")
        .unwrap();
    assert_eq!(acct1.requests, 2);
    assert_eq!(acct1.errors, 1);

    let most_bad = summary.most_failing_key.as_ref().unwrap();
    assert_eq!(most_bad.provider, "openrouter");
    assert_eq!(most_bad.key_label, "key-bad");
    assert_eq!(most_bad.error_count, 2);
    assert_eq!(most_bad.rate_limit_errors, 2);
    assert_eq!(most_bad.error_rank, Some(1));
    assert!(most_bad.is_most_failing);

    // Filtered timeseries for account vk-2
    let ts_mem = storage
        .get_usage_timeseries(&UsageTimeSeriesFilter {
            hours: Some(24),
            account_id: Some("vk-2".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(ts_mem.buckets.len(), 1);
    assert_eq!(ts_mem.buckets[0].embedding_tokens, 84);

    // Filtered timeseries for master/anon
    let ts_master = storage
        .get_usage_timeseries(&UsageTimeSeriesFilter {
            hours: Some(24),
            account_id: Some("__master__".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(ts_master.buckets.iter().map(|b| b.requests).sum::<u64>(), 1);

    // Filtered timeseries for failing upstream key
    let ts_bad_key = storage
        .get_usage_timeseries(&UsageTimeSeriesFilter {
            hours: Some(24),
            provider: Some("openrouter".into()),
            key_label: Some("key-bad".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(ts_bad_key.buckets.iter().map(|b| b.errors).sum::<u64>(), 2);

    // Log filter by upstream_key includes r1 (failed on key-bad before failover) and r2
    let bad_logs = storage
        .query_usage_logs(&UsageLogFilter {
            upstream_key: Some("key-bad".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(bad_logs.total, 2);

    // Failed attempts on key-bad: r1 (recovered on key-good, final 200) and r2
    let failed_on = |key: &str| {
        storage
            .query_usage_logs(&UsageLogFilter {
                upstream_key: Some(key.into()),
                upstream_key_failed: true,
                ..Default::default()
            })
            .unwrap()
            .total
    };
    assert_eq!(failed_on("key-bad"), 2);
    assert_eq!(failed_on("key-good"), 0);
    let final_errors = storage
        .query_usage_logs(&UsageLogFilter {
            upstream_key: Some("key-bad".into()),
            status_class: Some("errors".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(final_errors.total, 1);
}
