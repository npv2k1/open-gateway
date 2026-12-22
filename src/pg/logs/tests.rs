use super::*;
use crate::request_trace::{Record, RequestRecord, Step};
use crate::storage::captures::{compress_body, CaptureFilter};
use crate::storage::{McpToolLogQuery, UsageLogFilter, UsageTimeSeriesFilter};
use uuid::Uuid;

fn usage(request_id: &str, gateway: &str, status: u16, cost: f64) -> NewUsageLog {
    NewUsageLog {
        request_id: request_id.to_owned(),
        gateway: gateway.to_owned(),
        virtual_key_id: None,
        virtual_key_name: None,
        ingress_format: "openai_chat".to_owned(),
        requested_model: "combo-a".to_owned(),
        resolved_provider: "prov".to_owned(),
        resolved_model: "model-1".to_owned(),
        upstream_key_label: Some("pool:main/1".to_owned()),
        fallback_count: 0,
        stream: false,
        status_code: status,
        prompt_tokens: 10,
        completion_tokens: 5,
        total_tokens: 15,
        cost_usd: cost,
        grounded: false,
        prompt_cache: None,
        latency_ms: 12.5,
        ttft_ms: Some(3.0),
        error_message: (status >= 400).then(|| "boom".to_owned()),
    }
}

async fn logs() -> Option<Arc<PgLogs>> {
    let db = crate::pg::test_db().await?;
    Some(PgLogs::start(db, 30).await.expect("start PgLogs"))
}

fn random_id(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}

#[test]
fn insert_sql_casts_every_column_from_text_arrays() {
    let sql = insert_sql(&USAGE, "");
    assert!(sql.starts_with("INSERT INTO logs.llm_usage_logs (\"request_id\""));
    assert!(sql.contains("t.\"timestamp\"::timestamptz"));
    assert!(sql.contains("t.\"prompt_cache_json\"::jsonb"));
    assert!(sql.contains(&format!("${}::text[]", USAGE.columns.len())));
    assert!(!sql.contains(&format!("${}::text[]", USAGE.columns.len() + 1)));
    let sql = insert_sql(&TRACE_REQUEST, "ON CONFLICT DO NOTHING");
    assert!(sql.ends_with("ON CONFLICT DO NOTHING"));
}

#[test]
fn row_encoders_match_table_specs() {
    let entry = usage("req_a", "gw", 200, 0.25);
    let cells = usage_cells(
        &entry,
        "2026-12-22T10:00:00+00:00",
        Some(0.1),
        Some((1.0, 2.0)),
        None,
    )
    .unwrap();
    assert_eq!(cells.len(), USAGE.columns.len());
    assert_eq!(cells[2].as_deref(), Some("2026-12-22T10:00:00.000000Z"));
    assert_eq!(cells[11].as_deref(), Some("false"));

    let attempt = crate::storage::NewProviderAttempt {
        request_id: "req_a".into(),
        ordinal: 1,
        provider: "p".into(),
        model: "m".into(),
        key_label: None,
        outcome: "success".into(),
        status_code: Some(200),
        latency_ms: 1.0,
    };
    assert_eq!(
        attempt_cells(&attempt, "garbage").len(),
        ATTEMPT.columns.len()
    );

    let call = McpToolCallLog {
        id: 0,
        call_id: "c".into(),
        parent_id: None,
        timestamp: "2026-12-22T10:00:00Z".into(),
        tool: "t".into(),
        server: "s".into(),
        original_tool: "t".into(),
        combo: None,
        source: "rpc".into(),
        key_label: None,
        ok: true,
        latency_ms: 2.0,
        error: None,
        arguments: None,
        result_preview: None,
    };
    assert_eq!(mcp_cells(&call).len(), MCP_CALL.columns.len());
    assert_eq!(clean("a\0b"), "ab");
}

#[tokio::test]
async fn batch_write_reads_back_through_every_read_method() {
    let Some(logs) = logs().await else { return };
    let gateway = random_id("gw");
    let request_id = random_id("req");
    let now = chrono::Utc::now().to_rfc3339();

    for (i, (status, cost)) in [(200u16, 0.5f64), (200, 0.25), (500, 0.0)]
        .into_iter()
        .enumerate()
    {
        let mut entry = usage(&format!("{request_id}_{i}"), &gateway, status, cost);
        if i == 0 {
            entry.request_id = request_id.clone();
        }
        logs.log_usage(&entry, &now, None, None, None);
    }
    logs.log_attempt(
        &crate::storage::NewProviderAttempt {
            request_id: request_id.clone(),
            ordinal: 1,
            provider: "prov".into(),
            model: "model-1".into(),
            key_label: Some("pool:main/1".into()),
            outcome: "success".into(),
            status_code: Some(200),
            latency_ms: 4.0,
        },
        &now,
    );

    let tool = random_id("tool");
    logs.log_mcp_call(&McpToolCallLog {
        id: 0,
        call_id: random_id("call"),
        parent_id: None,
        timestamp: now.clone(),
        tool: tool.clone(),
        server: "srv".into(),
        original_tool: "orig".into(),
        combo: None,
        source: "rpc".into(),
        key_label: None,
        ok: false,
        latency_ms: 7.0,
        error: Some("bad".into()),
        arguments: Some("{}".into()),
        result_preview: None,
    });

    let trace_id = Uuid::new_v4();
    let span = Uuid::new_v4();
    logs.log_trace_records(&[
        Record::Request(RequestRecord {
            trace_id,
            started_at: now.clone(),
            operation: "chat",
            request_id: Some(request_id.clone()),
            gateway: Some(gateway.clone()),
            combo: Some("combo-a".into()),
            virtual_key_id: None,
            http_status: Some(200),
            outcome: "complete",
            cache_hit: false,
            latency_ms: 20.0,
            upstream_sends: 1,
        }),
        Record::Step(Step {
            trace_id,
            seq: 1,
            span_id: Some(span),
            parent_span_id: trace_id,
            kind: "send",
            started_at: now.clone(),
            request_id: Some(request_id.clone()),
            gateway: Some(gateway.clone()),
            combo_path: "[\"combo-a\"]".to_owned(),
            provider: Some("prov".into()),
            model: Some("model-1".into()),
            key_label: Some("pool:main/1".into()),
            host: None,
            http_status: Some(200),
            error_type: None,
            error_message: None,
            latency_ms: Some(5.0),
        }),
    ]);

    let capture_id = random_id("cap");
    let part = CapturePartRecord {
        seq: 0,
        kind: "ingress_request".into(),
        attempt_no: 0,
        provider: None,
        model: Some("/v1/chat/completions".into()),
        status: None,
        headers_json: "{\"x\":\"y\"}".into(),
        body_bytes: b"{\"hello\":\"needle-body\"}".to_vec(),
        body_mime: "application/json".into(),
        truncated: false,
    };
    let compressed = compress_body(&part.body_bytes).unwrap();
    let summary = CaptureSummary {
        id: capture_id.clone(),
        request_id: request_id.clone(),
        created_at: now.clone(),
        gateway: gateway.clone(),
        combo: "combo-a".into(),
        virtual_key_id: None,
        status: 200,
        latency_ms: 20.0,
        fallback_count: 0,
        size_bytes: 0,
        truncated: false,
        session_id: None,
        attempt_count: 0,
        traffic_type: "chat".into(),
        split_parent_id: None,
    };
    logs.log_capture(&summary, compressed.len() as u64, vec![(&part, compressed)]);
    logs.flush().await;
    assert_eq!(logs.dropped_rows(), 0);

    // usage list + filter + export
    let page = logs
        .query_usage_logs(&UsageLogFilter {
            gateway: Some(gateway.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(page.total, 3);
    assert_eq!(page.rows.len(), 3);
    assert!(page.rows.iter().any(|r| r.request_id == request_id
        && r.capture_id.as_deref() == Some(capture_id.as_str())
        && r.reported_prompt_tokens == 10
        && r.reported_total_tokens == 15));
    let errors = logs
        .query_usage_logs(&UsageLogFilter {
            gateway: Some(gateway.clone()),
            status_class: Some("errors".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(errors.total, 1);
    let exported = logs
        .export_usage_logs(&UsageLogFilter {
            gateway: Some(gateway.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(exported.len(), 3);

    // attempts
    let attempts = logs.query_provider_attempts(&request_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].key_label.as_deref(), Some("pool:main/1"));

    // summary and key pool stats include the new rows
    let summary_all = logs.get_usage_summary(24).await.unwrap();
    assert!(summary_all.total_requests >= 3);
    assert!(summary_all
        .by_account
        .iter()
        .any(|a| a.account_name == "master/anon"));
    let counts = logs.get_gateway_usage_counts(24).await.unwrap();
    assert_eq!(counts.get(&gateway), Some(&(3, 1)));
    let pool = logs.get_key_pool_stats(24).await.unwrap();
    assert!(pool
        .keys
        .iter()
        .any(|k| k.key_label == "pool:main/1" && k.requests >= 1));
    let failing = logs.get_upstream_key_failure_stats(24).await.unwrap();
    assert!(failing.iter().any(|k| k.provider == "prov"));

    // traces
    let flow = logs
        .flow_logs(&crate::storage::trace_logs::TraceLogFilter {
            gateway: Some(gateway.clone()),
            traced_only: Some(true),
            group_by_key: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(flow["counts"]["requests"], 1);
    assert_eq!(flow["counts"]["sends"], 1);
    assert_eq!(flow["rows"][0]["request_id"], request_id.as_str());
    assert_eq!(flow["by_key"][0]["key_label"], "pool:main/1");
    let timeline = logs
        .trace_timeline(&trace_id.to_string(), false)
        .await
        .unwrap()
        .expect("timeline");
    assert_eq!(timeline["steps"].as_array().unwrap().len(), 1);
    assert_eq!(timeline["steps"][0]["combo_path"][0], "combo-a");
    assert_eq!(timeline["capture_id"], capture_id.as_str());
    let by_request = logs.trace_timeline(&request_id, true).await.unwrap();
    assert!(by_request.is_some());

    // captures
    let list = logs
        .list_captures(&CaptureFilter {
            gateway: Some(gateway.clone()),
            q: Some("needle-body".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].id, capture_id);
    assert_eq!(list.items[0].attempt_count, 0);
    let detail = logs
        .get_capture(&capture_id)
        .await
        .unwrap()
        .expect("capture");
    assert_eq!(detail.parts.len(), 1);
    assert!(detail.parts[0].body.contains("needle-body"));
    assert_eq!(
        detail.parts[0].body_json.as_ref().unwrap()["hello"],
        "needle-body"
    );
    assert!(logs.capture_storage_stats().await.unwrap().0 >= 1);
    assert!(logs.delete_capture(&capture_id).await.unwrap());
    assert!(logs.get_capture(&capture_id).await.unwrap().is_none());

    // mcp
    let calls = logs
        .list_mcp_tool_calls(&McpToolLogQuery {
            tool: Some(tool.clone()),
            status: Some("error".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].ok);
    let stats = logs.mcp_tool_call_stats().await.unwrap();
    assert!(stats.iter().any(|s| s.tool == tool && s.errors == 1));
    assert!(!logs
        .recent_mcp_tool_calls_ascending(50)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn usage_timeseries_buckets_by_hour_and_day() {
    use chrono::{Duration, DurationRound, Utc};
    let Some(logs) = logs().await else { return };
    let gateway = random_id("gw");
    let hour_start = Utc::now().duration_trunc(Duration::hours(1)).unwrap() - Duration::hours(3);
    let stamps = [
        (hour_start + Duration::minutes(10), 200u16, 0.5),
        (hour_start + Duration::minutes(20), 500, 0.25),
        (
            hour_start - Duration::hours(2) + Duration::minutes(30),
            200,
            1.0,
        ),
    ];
    for (i, (at, status, cost)) in stamps.iter().enumerate() {
        logs.log_usage(
            &usage(&random_id(&format!("req{i}")), &gateway, *status, *cost),
            &at.to_rfc3339(),
            None,
            None,
            None,
        );
    }
    logs.flush().await;

    let hourly = logs
        .get_usage_timeseries(&UsageTimeSeriesFilter {
            hours: Some(24),
            gateway: Some(gateway.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let label = |t: chrono::DateTime<Utc>| t.format("%Y-%m-%dT%H").to_string();
    assert_eq!(hourly.buckets.len(), 2);
    assert_eq!(
        hourly.buckets[0].bucket,
        label(hour_start - Duration::hours(2))
    );
    assert_eq!(hourly.buckets[0].requests, 1);
    assert_eq!(hourly.buckets[1].bucket, label(hour_start));
    assert_eq!(hourly.buckets[1].requests, 2);
    assert_eq!(hourly.buckets[1].errors, 1);
    assert_eq!(hourly.buckets[1].prompt_tokens, 20);
    assert_eq!(hourly.buckets[1].tokens, 30);
    assert!((hourly.buckets[1].cost_usd - 0.75).abs() < 1e-9);

    // Beyond 48 hours the buckets are UTC days.
    let daily = logs
        .get_usage_timeseries(&UsageTimeSeriesFilter {
            hours: Some(72),
            gateway: Some(gateway.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut expected: std::collections::BTreeMap<String, u64> = Default::default();
    for (at, _, _) in &stamps {
        *expected
            .entry(at.format("%Y-%m-%d").to_string())
            .or_default() += 1;
    }
    let actual: std::collections::BTreeMap<String, u64> = daily
        .buckets
        .iter()
        .map(|b| (b.bucket.clone(), b.requests))
        .collect();
    assert_eq!(actual, expected);

    // Key label view merges attempt counts with usage metrics.
    let by_key = logs
        .get_usage_timeseries(&UsageTimeSeriesFilter {
            hours: Some(24),
            gateway: Some(gateway),
            key_label: Some("pool:main/1".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(by_key.buckets.iter().map(|b| b.requests).sum::<u64>(), 3);
}

#[tokio::test]
async fn retention_cleanup_removes_expired_rows_only() {
    use chrono::{Duration, Utc};
    let Some(logs) = logs().await else { return };
    let gateway = random_id("gw");
    let old_request = random_id("old");
    let fresh_request = random_id("fresh");
    logs.log_usage(
        &usage(&old_request, &gateway, 200, 0.1),
        &(Utc::now() - Duration::days(40)).to_rfc3339(),
        None,
        None,
        None,
    );
    logs.log_usage(
        &usage(&fresh_request, &gateway, 200, 0.1),
        &Utc::now().to_rfc3339(),
        None,
        None,
        None,
    );
    logs.flush().await;
    let count = |logs: Arc<PgLogs>, gateway: String| async move {
        logs.query_usage_logs(&UsageLogFilter {
            gateway: Some(gateway),
            limit: Some(500),
            ..Default::default()
        })
        .await
        .unwrap()
    };
    assert_eq!(count(logs.clone(), gateway.clone()).await.total, 2);
    logs.cleanup_retention(30).await.unwrap();
    let page = count(logs.clone(), gateway).await;
    assert_eq!(page.total, 1);
    assert_eq!(page.rows[0].request_id, fresh_request);
}
