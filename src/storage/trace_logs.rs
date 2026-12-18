use super::*;
use crate::live_flow::NodeKind;
use rusqlite::types::Value as SqlValue;

const PAGE_SIZE: usize = 25;
const FAILED: &str =
    "error_type IS NOT NULL AND error_type NOT IN ('cancelled','client_disconnected')";

#[derive(Default, Deserialize)]
pub(crate) struct TraceLogFilter {
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub offset: Option<u32>,
    pub gateway: Option<String>,
    pub combo: Option<String>,
    pub provider: Option<String>,
    pub upstream_key: Option<String>,
    pub error_type: Option<String>,
    pub send_status: Option<u16>,
    pub errors_only: Option<bool>,
    pub attempt_errors: Option<bool>,
    pub fallback: Option<bool>,
    pub blocked: Option<bool>,
    pub traced_only: Option<bool>,
    pub summary_only: Option<bool>,
    pub group_by_key: Option<bool>,
    pub kind: Option<NodeKind>,
    pub label: Option<String>,
    pub depth: Option<u8>,
    pub node_gateway: Option<String>,
    pub node_provider: Option<String>,
}

impl TraceLogFilter {
    pub(crate) fn valid_range(&self) -> bool {
        [self.from, self.to].into_iter().flatten().all(|stamp| {
            chrono::DateTime::from_timestamp(stamp, 0)
                .is_some_and(|time| (0..=9999).contains(&chrono::Datelike::year(&time)))
        }) && self.from.zip(self.to).is_none_or(|(from, to)| from < to)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct TraceLogRow {
    trace_id: Option<String>,
    request_id: Option<String>,
    started_at: Option<String>,
    operation: String,
    pub(crate) gateway: Option<String>,
    combo: Option<String>,
    http_status: Option<u16>,
    upstream_error_status: Option<u16>,
    outcome: String,
    latency_ms: Option<f64>,
    fallback: bool,
    blocked: bool,
}

#[derive(Serialize)]
pub(crate) struct TraceLogPage {
    rows: Vec<TraceLogRow>,
    more: bool,
    counts: TraceCounts,
    statuses: Vec<StatusCount>,
    by_key: Vec<KeyCount>,
}

#[derive(Serialize)]
struct TraceCounts {
    requests: u64,
    sends: u64,
    skips: u64,
    legacy_attempts: u64,
}

#[derive(Serialize)]
struct StatusCount {
    status: u16,
    requests: u64,
}

#[derive(Serialize)]
struct KeyCount {
    key_label: String,
    requests: u64,
    rate_limited_requests: u64,
}

#[derive(Serialize)]
pub(crate) struct TraceTimeline {
    pub(crate) request: TraceLogRow,
    capture_id: Option<String>,
    steps: Vec<TimelineStep>,
    legacy_attempts: Vec<LegacyTimelineAttempt>,
}

#[derive(Serialize)]
struct TimelineStep {
    seq: u32,
    span_id: Option<String>,
    parent_span_id: String,
    kind: String,
    started_at: String,
    request_id: Option<String>,
    gateway: Option<String>,
    combo_path: Vec<String>,
    provider: Option<String>,
    model: Option<String>,
    key_label: Option<String>,
    host: Option<String>,
    http_status: Option<u16>,
    error_type: Option<String>,
    error_message: Option<String>,
    latency_ms: Option<f64>,
    capture_id: Option<String>,
}

#[derive(Serialize)]
struct LegacyTimelineAttempt {
    #[serde(flatten)]
    attempt: NewProviderAttempt,
    history: Option<String>,
}

/// Keep placeholders numbered because the same filter binds roots, legacy
/// candidates and step facets in a single read snapshot.
#[derive(Default)]
struct Bindings(Vec<SqlValue>);

impl Bindings {
    fn bind(&mut self, value: impl Into<SqlValue>) -> String {
        self.0.push(value.into());
        format!("?{}", self.0.len())
    }

    fn optional_equal(&mut self, conditions: &mut Vec<String>, column: &str, value: Option<&str>) {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            conditions.push(format!("{column} = {}", self.bind(value.to_owned())));
        }
    }
}

fn conditions(items: &[String]) -> String {
    if items.is_empty() {
        String::from("1")
    } else {
        items.join(" AND ")
    }
}

fn http_error_type(status: &str) -> String {
    format!(
        "CASE
        WHEN {status} = 429 THEN 'rate_limit'
        WHEN {status} IN (401,403) THEN 'auth'
        WHEN {status} >= 400 AND {status} < 500 THEN 'client_4xx'
        WHEN {status} >= 500 AND {status} < 600 THEN 'server_5xx'
        END"
    )
}

fn legacy_candidates(range: &str) -> String {
    format!(
        "SELECT request_id FROM llm_usage_logs WHERE {range}
             UNION
             SELECT request_id FROM llm_provider_attempts WHERE {range}"
    )
}

const LEGACY_ROOT: &str = "
    SELECT 'legacy:' || ids.request_id AS id, NULL AS trace_id, ids.request_id,
        COALESCE(u.timestamp, (SELECT MIN(a.timestamp) FROM llm_provider_attempts a
                 WHERE a.request_id = ids.request_id)) AS started_at,
        COALESCE(u.ingress_format, 'legacy') AS operation,
        COALESCE(NULLIF(u.gateway,''), (SELECT a.trace_gateway FROM llm_provider_attempts a
                 WHERE a.request_id = ids.request_id AND a.trace_gateway IS NOT NULL LIMIT 1)) AS gateway,
        u.requested_model AS combo, u.virtual_key_id, u.status_code AS http_status,
        'legacy' AS outcome, u.latency_ms, NULL AS upstream_sends, u.fallback_count AS legacy_fallback
    FROM legacy_ids ids
    LEFT JOIN llm_usage_logs u ON u.id = (
        SELECT MAX(recent.id) FROM llm_usage_logs recent WHERE recent.request_id = ids.request_id)
    WHERE NOT EXISTS (SELECT 1 FROM request_traces r WHERE r.request_id = ids.request_id)
      AND NOT EXISTS (SELECT 1 FROM request_trace_steps s JOIN request_traces r USING(trace_id)
                      WHERE s.request_id = ids.request_id)";

const TRACED_ROOT: &str = "
    SELECT 'trace:' || trace_id AS id, trace_id, request_id, started_at, operation, gateway,
        combo, virtual_key_id, http_status, outcome, latency_ms, upstream_sends, 0 AS legacy_fallback
    FROM request_traces";

fn root_scope(
    filter: &TraceLogFilter,
    args: &mut Bindings,
    root: &mut Vec<String>,
    step: &mut Vec<String>,
) {
    args.optional_equal(root, "r.gateway", filter.gateway.as_deref());
    args.optional_equal(root, "r.combo", filter.combo.as_deref());
    args.optional_equal(step, "s.provider", filter.provider.as_deref());
    args.optional_equal(step, "s.key_label", filter.upstream_key.as_deref());
    if let Some((kind, label)) = filter.kind.zip(filter.label.as_deref()) {
        let label = args.bind(label.to_owned());
        match kind {
            NodeKind::VirtualKey => root.push(format!("r.virtual_key_id = {label}")),
            NodeKind::Application => root.push(format!(
                "r.virtual_key_id IS NULL AND r.operation = {label}"
            )),
            NodeKind::Gateway => root.push(if filter.node_gateway.is_some() {
                format!("r.gateway = {label}")
            } else {
                format!("r.gateway IS NULL AND {label} = 'Unresolved gateway'")
            }),
            NodeKind::Combo => {
                args.optional_equal(root, "r.gateway", filter.node_gateway.as_deref());
                let depth = filter.depth.unwrap_or_default().min(7);
                let child = format!(
                    "EXISTS (SELECT 1 FROM request_trace_steps s WHERE s.trace_id = r.trace_id
                     AND s.kind = 'send' AND json_extract(s.combo_path, '$[{depth}]') = {label})"
                );
                root.push(if depth == 0 {
                    format!("(r.combo = {label} OR {child})")
                } else {
                    child
                });
            }
            NodeKind::Provider | NodeKind::Host | NodeKind::Key => {
                args.optional_equal(step, "s.gateway", filter.node_gateway.as_deref());
                args.optional_equal(step, "s.provider", filter.node_provider.as_deref());
                step.push(match kind {
                    NodeKind::Provider => format!("s.host IS NULL AND s.provider = {label}"),
                    NodeKind::Host => format!("s.host = {label}"),
                    _ => format!("s.key_label = {label}"),
                });
                step.push("s.kind <> 'skip'".into());
            }
        }
    }
}

fn log_query(filter: &TraceLogFilter) -> (String, Bindings) {
    let mut args = Bindings::default();
    let mut root = Vec::new();
    let mut range = Vec::new();
    for (stamp, op) in [(filter.from, ">="), (filter.to, "<")] {
        if let Some(stamp) = stamp.and_then(|s| chrono::DateTime::from_timestamp(s, 0)) {
            let stamp = args.bind(stamp.to_rfc3339());
            range.push(format!("timestamp {op} {stamp}"));
            root.push(format!("r.started_at {op} {stamp}"));
        }
    }
    // An empty legacy source keeps graph drilldowns limited to measured traces.
    let legacy_ids = if filter.traced_only.unwrap_or(false) {
        "SELECT NULL AS request_id WHERE 0".to_owned()
    } else {
        legacy_candidates(&conditions(&range))
    };
    let mut step = Vec::new();
    root_scope(filter, &mut args, &mut root, &mut step);
    let explicit_step_scope =
        !step.is_empty() || filter.send_status.is_some() || filter.attempt_errors.unwrap_or(false);
    if let Some(status) = filter.send_status {
        step.push(format!(
            "s.kind <> 'skip' AND s.http_status = {}",
            args.bind(i64::from(status))
        ));
    }
    if filter.attempt_errors.unwrap_or(false) {
        step.push(FAILED.into());
    }
    let error_type = filter
        .error_type
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(|value| args.bind(value.to_owned()));
    if let Some(error_type) = &error_type {
        step.push(format!("s.error_type = {error_type}"));
    }

    let mut pick = Vec::new();
    if explicit_step_scope || error_type.is_some() {
        let found_step =
            "EXISTS (SELECT 1 FROM matching_steps s WHERE s.id = r.id AND s.kind <> 'skip')";
        let found = if let Some(error_type) = error_type.filter(|_| !explicit_step_scope) {
            format!(
                "({found_step} OR (r.blocked = 1 AND {} = {error_type}))",
                http_error_type("r.http_status")
            )
        } else {
            found_step.to_owned()
        };
        pick.push(found);
    }
    if filter.errors_only.unwrap_or(false) {
        pick.push(format!(
            "(r.http_status >= 400 OR r.outcome = 'stream_error' OR EXISTS (
                SELECT 1 FROM observed_steps s WHERE s.id = r.id AND {FAILED}
            ))"
        ));
    }
    for (column, value) in [
        ("r.fallback", filter.fallback),
        ("r.blocked", filter.blocked),
    ] {
        if let Some(value) = value {
            pick.push(format!("{column} = {}", u8::from(value)));
        }
    }

    let legacy_error = http_error_type("a.status_code");
    let query = format!(
        "WITH legacy_ids AS ({legacy_ids}),
         base AS MATERIALIZED (
             SELECT r.* FROM ({TRACED_ROOT} UNION ALL {LEGACY_ROOT}) r WHERE {root_scope}
         ),
         observed_steps AS MATERIALIZED (
             SELECT r.id, s.seq, s.parent_span_id, s.request_id AS step_request_id,
                 CASE WHEN s.kind = 'send' THEN 'send' ELSE 'skip' END AS kind,
                 s.gateway, s.provider, s.key_label, s.host, s.http_status, s.error_type
             FROM base r JOIN request_trace_steps s ON r.trace_id = s.trace_id
             WHERE s.kind IN ('send','quota_skipped','cooldown_skipped')
             UNION ALL
             SELECT r.id, a.ordinal, '', a.request_id,
                 CASE WHEN a.outcome = 'skipped' THEN 'skip' ELSE 'legacy_attempt' END,
                 COALESCE(a.trace_gateway,r.gateway), a.provider, a.key_label, NULL, a.status_code,
                 CASE WHEN a.outcome IN ('skipped','success','cancelled','client_disconnected') THEN NULL
                      ELSE COALESCE({legacy_error},NULLIF(a.outcome,'')) END
             FROM base r JOIN llm_provider_attempts a ON r.request_id = a.request_id
             WHERE r.trace_id IS NULL
         ),
         fallback_ids AS (
             SELECT id FROM observed_steps WHERE kind <> 'skip'
             GROUP BY id,parent_span_id,step_request_id
             HAVING MIN(CASE WHEN {FAILED} THEN seq END) < MAX(seq)
         ),
         flags AS MATERIALIZED (
             SELECT b.*,
                 (COALESCE(b.legacy_fallback,0) > 0 OR b.id IN (SELECT id FROM fallback_ids)) AS fallback,
                 (b.trace_id IS NOT NULL AND COALESCE(b.http_status >= 400,0) AND
                    COALESCE(b.upstream_sends, (
                        SELECT COUNT(*) FROM observed_steps s WHERE s.id = b.id AND s.kind = 'send'
                    )) = 0) AS blocked
             FROM base b
         ),
         matching_steps AS MATERIALIZED (
             SELECT s.* FROM observed_steps s WHERE {step_scope}
         ),
         matched AS MATERIALIZED (
             SELECT r.* FROM flags r WHERE {pick_scope}
         )",
        root_scope = conditions(&root),
        step_scope = conditions(&step),
        pick_scope = conditions(&pick),
    );
    (query, args)
}

const LOG_ROW: &str =
    "r.trace_id, r.request_id, r.started_at, r.operation, r.gateway, r.combo, r.http_status";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<TraceLogRow> {
    Ok(TraceLogRow {
        trace_id: r.get(0)?,
        request_id: r.get(1)?,
        started_at: r.get(2)?,
        operation: r.get(3)?,
        gateway: r.get(4)?,
        combo: r.get(5)?,
        http_status: r.get(6)?,
        upstream_error_status: r.get(7)?,
        outcome: r.get(8)?,
        latency_ms: r.get(9)?,
        fallback: r.get(10)?,
        blocked: r.get(11)?,
    })
}

impl Storage {
    fn with_trace_reader<T>(
        &self,
        run: impl FnOnce(&Connection) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        if let Some(path) = &self.path {
            let conn =
                Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            conn.busy_timeout(std::time::Duration::from_secs(1))?;
            let transaction = conn.unchecked_transaction()?;
            run(&transaction)
        } else {
            let conn = self
                .conn
                .lock()
                .map_err(|_| anyhow::anyhow!("DB lock error"))?;
            run(&conn)
        }
    }

    pub(crate) fn flow_logs(&self, filter: &TraceLogFilter) -> anyhow::Result<TraceLogPage> {
        let (query, mut args) = log_query(filter);
        let offset = filter.offset.unwrap_or_default();
        let status_counts = "SELECT s.http_status AS status, COUNT(DISTINCT s.id) AS requests
            FROM matching_steps s JOIN matched r ON s.id = r.id
            WHERE s.kind <> 'skip' AND s.http_status >= 400 GROUP BY s.http_status ORDER BY s.http_status";
        let key_counts = if filter.group_by_key.unwrap_or(false) {
            "(SELECT json_group_array(json_array(key_label, requests, limited)) FROM (
                SELECT s.key_label, COUNT(DISTINCT s.id) AS requests,
                    COUNT(DISTINCT CASE WHEN s.http_status = 429 THEN s.id END) AS limited
                FROM matching_steps s JOIN matched r ON s.id = r.id
                WHERE s.key_label IS NOT NULL AND s.kind <> 'skip' GROUP BY s.key_label
            ))"
        } else {
            "'[]'"
        };
        let include_rows = !filter.summary_only.unwrap_or(false);
        let rows = if include_rows {
            let limit = args.bind(PAGE_SIZE as i64);
            let offset = args.bind(i64::from(offset));
            format!(
                "(SELECT json_group_array(json_object(
                    'trace_id', p.trace_id, 'request_id', p.request_id, 'started_at', p.started_at,
                    'operation', p.operation, 'gateway', p.gateway, 'combo', p.combo,
                    'http_status', p.http_status, 'upstream_error_status', p.upstream_error_status,
                    'outcome', p.outcome, 'latency_ms', p.latency_ms,
                    'fallback', json(CASE p.fallback WHEN 1 THEN 'true' ELSE 'false' END),
                    'blocked', json(CASE p.blocked WHEN 1 THEN 'true' ELSE 'false' END)
                  )) FROM (
                    SELECT {LOG_ROW}, (SELECT s.http_status FROM matching_steps s WHERE s.id = r.id
                       AND {FAILED} ORDER BY s.seq DESC LIMIT 1) AS upstream_error_status,
                       r.outcome,r.latency_ms,r.fallback,r.blocked
                    FROM matched r ORDER BY r.started_at DESC,r.id LIMIT {limit} OFFSET {offset}
                  ) p)"
            )
        } else {
            "'[]'".to_owned()
        };

        // The eligible requests and matching attempts are materialized once.
        // Rows and every facet are projections of that same SQLite snapshot.
        self.with_trace_reader(|conn| {
            let (counts, statuses, by_key, rows) = conn.query_row(
                &format!(
                    "{query} SELECT (SELECT COUNT(*) FROM matched),
                         COUNT(*) FILTER (WHERE s.kind='send'),
                         COUNT(*) FILTER (WHERE s.kind='skip'),
                         COUNT(*) FILTER (WHERE s.kind='legacy_attempt'),
                         (SELECT json_group_array(json_array(status, requests)) FROM ({status_counts})),
                         {key_counts}, {rows}
                     FROM matching_steps s JOIN matched r ON s.id = r.id"
                ), rusqlite::params_from_iter(&args.0), |r| Ok((
                    TraceCounts {
                        requests: r.get::<_, i64>(0)? as u64,
                        sends: r.get::<_, i64>(1)? as u64,
                        skips: r.get::<_, i64>(2)? as u64,
                        legacy_attempts: r.get::<_, i64>(3)? as u64,
                    },
                    r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?,
                )),
            )?;
            let statuses = serde_json::from_str::<Vec<(u16, u64)>>(&statuses)?
                .into_iter().map(|(status, requests)| StatusCount { status, requests }).collect();
            let by_key = serde_json::from_str::<Vec<(String, u64, u64)>>(&by_key)?
                .into_iter().map(|(key_label, requests, rate_limited_requests)| KeyCount {
                    key_label, requests, rate_limited_requests,
                }).collect();
            let rows: Vec<TraceLogRow> = serde_json::from_str(&rows)?;
            let more = include_rows && u64::from(offset) + (rows.len() as u64) < counts.requests;
            Ok(TraceLogPage { rows, more, counts, statuses, by_key })
        })
    }

    pub(crate) fn trace_timeline(
        &self,
        id: &str,
        by_request_id: bool,
    ) -> anyhow::Result<Option<TraceTimeline>> {
        self.with_trace_reader(|conn| {
            let identity = if by_request_id {
                "r.trace_id IN (
                    SELECT trace_id FROM request_traces WHERE request_id = ?1
                    UNION
                    SELECT trace_id FROM request_trace_steps WHERE request_id = ?1
                 )"
            } else {
                "r.trace_id = ?1"
            };
            let request = conn.query_row(&format!(
                "SELECT {LOG_ROW},
                    (SELECT s.http_status FROM request_trace_steps s
                     WHERE s.trace_id = r.trace_id AND s.kind = 'send' AND {FAILED}
                     ORDER BY s.seq DESC LIMIT 1),
                    r.outcome,r.latency_ms,
                    EXISTS(SELECT 1 FROM request_trace_steps a JOIN request_trace_steps b
                        ON b.trace_id = a.trace_id AND b.parent_span_id = a.parent_span_id
                        AND b.request_id IS a.request_id AND b.seq > a.seq
                        WHERE a.trace_id = r.trace_id AND a.kind='send' AND b.kind='send'
                        AND a.error_type NOT IN ('cancelled','client_disconnected')),
                    COALESCE(r.http_status >= 400,0) AND COALESCE(r.upstream_sends,
                        (SELECT COUNT(*) FROM request_trace_steps s WHERE s.trace_id = r.trace_id AND s.kind='send')) = 0
                 FROM request_traces r WHERE {identity} ORDER BY r.started_at DESC LIMIT 1"
            ), [id], row).optional()?;
            if let Some(request) = request {
                let capture_id = capture_for(conn, request.request_id.as_deref())?;
                let steps = conn.prepare(
                    "SELECT s.seq,s.span_id,s.parent_span_id,s.kind,s.started_at,s.request_id,
                       s.gateway,s.combo_path,s.provider,s.model,s.key_label,s.host,s.http_status,s.error_type,s.error_message,s.latency_ms,
                       (SELECT c.id FROM captures c WHERE c.request_id = s.request_id ORDER BY c.created_at DESC,c.id LIMIT 1)
                     FROM request_trace_steps s WHERE s.trace_id = ?1 ORDER BY s.seq"
                )?.query_map([request.trace_id.as_deref()], |r| {
                    let path: String = r.get(7)?;
                    Ok(TimelineStep {
                        seq: r.get(0)?, span_id: r.get(1)?, parent_span_id: r.get(2)?,
                        kind: r.get(3)?, started_at: r.get(4)?, request_id: r.get(5)?,
                        gateway: r.get(6)?, combo_path: serde_json::from_str(&path).unwrap_or_default(),
                        provider: r.get(8)?, model: r.get(9)?, key_label: r.get(10)?,
                        host: r.get(11)?, http_status: r.get(12)?, error_type: r.get(13)?,
                        error_message: r.get(14)?, latency_ms: r.get(15)?, capture_id: r.get(16)?,
                    })
                })?.collect::<rusqlite::Result<Vec<_>>>()?;
                return Ok(Some(TraceTimeline { request, steps, capture_id, legacy_attempts: Vec::new() }));
            }
            if !by_request_id {
                return Ok(None);
            }
            let request = conn.query_row(&format!(
                "WITH legacy_ids AS (
                     SELECT ?1 AS request_id WHERE EXISTS (SELECT 1 FROM llm_usage_logs WHERE request_id = ?1)
                     OR EXISTS (SELECT 1 FROM llm_provider_attempts WHERE request_id = ?1)
                 )
                 SELECT {LOG_ROW},NULL,r.outcome,r.latency_ms,COALESCE(r.legacy_fallback,0)>0,0
                 FROM ({LEGACY_ROOT}) r"
            ), [id], row).optional()?;
            let Some(request) = request else { return Ok(None) };
            let legacy_attempts = conn.prepare(
                "SELECT request_id,ordinal,provider,model,key_label,outcome,status_code,latency_ms,trace_history
                 FROM llm_provider_attempts WHERE request_id = ?1 ORDER BY ordinal"
            )?.query_map([id], |r| Ok(LegacyTimelineAttempt {
                attempt: NewProviderAttempt {
                    request_id: r.get(0)?, ordinal: r.get(1)?, provider: r.get(2)?, model: r.get(3)?,
                    key_label: r.get(4)?, outcome: r.get(5)?, status_code: r.get(6)?, latency_ms: r.get(7)?,
                },
                history: r.get(8)?,
            }))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let capture_id = capture_for(conn, Some(id))?;
            Ok(Some(TraceTimeline { request, steps: Vec::new(), capture_id, legacy_attempts }))
        })
    }
}

fn capture_for(conn: &Connection, request_id: Option<&str>) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT id FROM captures WHERE request_id = ?1 ORDER BY created_at DESC,id LIMIT 1",
        [request_id],
        |r| r.get(0),
    )
    .optional()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_drilldown_matches_distinct_requests_and_intersects_on_one_attempt() {
        let storage = Storage::open_in_memory().unwrap();
        storage.conn.lock().unwrap().execute_batch(
            r#"INSERT INTO request_traces (trace_id,started_at,operation,request_id,gateway,combo,http_status,outcome,cache_hit,latency_ms,upstream_sends)
             VALUES
                ('trace-a','2026-12-18T00:00:00Z','chat','a','gw','chat',200,'complete',0,60,3),
                ('trace-b','2026-12-18T00:00:00Z','chat','b','gw','chat',401,'complete',0,2,0),
                ('trace-c','2026-12-18T00:00:00Z','chat','c','gw','chat',429,'complete',0,2,1),
                ('trace-d','2026-12-18T00:00:00Z','chat','d','gw','chat',200,'complete',1,1,0);
             INSERT INTO request_trace_steps
                (trace_id,seq,span_id,parent_span_id,kind,started_at,request_id,gateway,combo_path,provider,model,key_label,http_status,error_type,error_message,latency_ms)
             VALUES
                ('trace-a',1,'s1','trace-a','send','2026-12-18T00:00:00Z','a','gw','["chat"]','first','m','pool:p/1',429,'rate_limit','Quota reached [REDACTED]',5),
                ('trace-a',2,'s2','trace-a','send','2026-12-18T00:00:00Z','a','gw','["chat"]','first','m','pool:p/1',429,'rate_limit','Retry was limited',10),
                ('trace-a',3,'s3','trace-a','send','2026-12-18T00:00:00Z','a-worker','gw','["chat"]','fallback','m','pool:p/2',200,NULL,NULL,20),
                ('trace-a',4,NULL,'trace-a','quota_skipped','2026-12-18T00:00:00Z','a','gw','["chat"]','first','m','pool:p/3',NULL,NULL,NULL,NULL),
                ('trace-a',5,NULL,'trace-a','cooldown_deferred','2026-12-18T00:00:00Z','a','gw','["chat"]','first','m','pool:p/1',NULL,NULL,NULL,NULL);
             INSERT INTO llm_provider_attempts
                (request_id,ordinal,provider,model,key_label,outcome,status_code,latency_ms,timestamp,trace_history)
             VALUES
                ('a',1,'first','m','pool:p/1','retryable_http_error',429,5,'2026-12-18T00:00:00Z',NULL),
                ('a-worker',1,'fallback','m','pool:p/2','success',200,20,NULL,NULL),
                ('legacy',1,'first','m','pool:p/1','retryable_http_error',429,5,NULL,'legacy_unresolved');
             INSERT INTO captures (id,request_id,created_at,gateway,combo,status,latency_ms)
             VALUES ('capture-a','a','2026-12-18T00:00:00Z','gw','chat',200,60);"#
        ).unwrap();

        let all = storage
            .flow_logs(&TraceLogFilter {
                group_by_key: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            (
                all.counts.requests,
                all.counts.sends,
                all.counts.skips,
                all.counts.legacy_attempts
            ),
            (5, 3, 1, 1)
        );
        let status = all
            .statuses
            .iter()
            .find(|status| status.status == 429)
            .unwrap();
        assert_eq!(status.requests, 2);
        let key = all
            .by_key
            .iter()
            .find(|key| key.key_label == "pool:p/1")
            .unwrap();
        assert_eq!(key.rate_limited_requests, 2);

        let filtered = storage
            .flow_logs(&TraceLogFilter {
                send_status: Some(429),
                upstream_key: Some("pool:p/1".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(filtered.counts.requests, key.rate_limited_requests);
        assert_eq!(filtered.rows.len(), status.requests as usize);
        assert_eq!(filtered.counts.sends, 2);
        assert_eq!(filtered.counts.skips, 0);
        assert!(filtered.rows[0].fallback);
        assert!(filtered.rows[1].trace_id.is_none());
        assert_eq!(filtered.rows[1].request_id.as_deref(), Some("legacy"));

        let mismatched = storage
            .flow_logs(&TraceLogFilter {
                provider: Some("fallback".into()),
                error_type: Some("rate_limit".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(mismatched.counts.requests, 0);
        let skipped_only = storage
            .flow_logs(&TraceLogFilter {
                upstream_key: Some("pool:p/3".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(skipped_only.counts.requests, 0);
        let blocked = storage
            .flow_logs(&TraceLogFilter {
                blocked: Some(true),
                error_type: Some("auth".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(blocked.rows.len(), 1);
        assert_eq!(blocked.rows[0].request_id.as_deref(), Some("b"));

        let timeline = storage.trace_timeline("a", true).unwrap().unwrap();
        assert_eq!(timeline.capture_id.as_deref(), Some("capture-a"));
        assert!(timeline.request.fallback);
        assert_eq!(
            timeline.steps.iter().map(|s| s.seq).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5]
        );
        assert_eq!(timeline.steps[0].parent_span_id, "trace-a");
        assert_eq!(
            timeline.steps[0].error_message.as_deref(),
            Some("Quota reached [REDACTED]")
        );
        assert!(timeline.legacy_attempts.is_empty());
        let child_timeline = storage.trace_timeline("a-worker", true).unwrap().unwrap();
        assert_eq!(child_timeline.request.trace_id.as_deref(), Some("trace-a"));
        let legacy = storage.trace_timeline("legacy", true).unwrap().unwrap();
        assert_eq!(legacy.legacy_attempts.len(), 1);
        assert_eq!(
            legacy.legacy_attempts[0].history.as_deref(),
            Some("legacy_unresolved")
        );
    }
}
