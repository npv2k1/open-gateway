//! Rolling request flow aggregates. Counts come from trace lifecycles, independently of SSE delivery.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex},
};

use chrono::Utc;
use rand::Rng;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::request_trace::{RequestRecord, Step};

const RETENTION_SECONDS: i64 = 900;
const PARTICLES_PER_SECOND: usize = 24;
const LATENCY_MS: [u64; 15] = [
    5,
    10,
    25,
    50,
    100,
    200,
    400,
    800,
    1_600,
    3_200,
    6_400,
    12_800,
    30_000,
    60_000,
    u64::MAX,
];

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NodeKind {
    VirtualKey,
    Application,
    Gateway,
    Combo,
    Provider,
    Host,
    Key,
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub(crate) struct Node {
    pub kind: NodeKind,
    pub label: String,
    pub depth: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

impl Node {
    fn new(kind: NodeKind, label: &str) -> Self {
        Self {
            kind,
            label: label.to_owned(),
            depth: 0,
            gateway: None,
            provider: None,
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct Failure {
    at_ms: i64,
    status: Option<u16>,
    kind: &'static str,
}

#[derive(Clone, Serialize)]
pub(crate) struct FlowSpan {
    trace_id: String,
    span_id: Option<String>,
    seq: u32,
    path: Vec<Node>,
    status: Option<u16>,
    error_type: Option<&'static str>,
    latency_ms: f64,
    outcome: &'static str,
    last: bool,
}

impl FlowSpan {
    pub(crate) fn from_step(step: &Step) -> Option<SendSpan> {
        (step.kind == "send").then(|| SendSpan {
            span_id: step.span_id,
            seq: step.seq,
            gateway: step.gateway.clone(),
            combos: serde_json::from_str(&step.combo_path).unwrap_or_default(),
            provider: step.provider.clone(),
            host: step.host.clone(),
            key: step.key_label.clone(),
            status: step.http_status,
            error_type: step
                .error_type
                .filter(|kind| !matches!(*kind, "cancelled" | "client_disconnected")),
            latency_ms: step.latency_ms.unwrap_or_default(),
            finished_ms: Utc::now().timestamp_millis(),
        })
    }
}

pub(crate) struct SendSpan {
    span_id: Option<Uuid>,
    seq: u32,
    gateway: Option<String>,
    combos: Vec<String>,
    provider: Option<String>,
    host: Option<String>,
    key: Option<String>,
    status: Option<u16>,
    error_type: Option<&'static str>,
    latency_ms: f64,
    finished_ms: i64,
}

#[derive(Default)]
struct Observation {
    latency_ms: f64,
    error: Option<Failure>,
}

impl Observation {
    fn include(&mut self, latency_ms: f64, error: Option<&Failure>) {
        self.latency_ms = self.latency_ms.max(latency_ms);
        if error > self.error.as_ref() {
            self.error = error.cloned();
        }
    }
}

#[derive(Default)]
struct Contribution {
    nodes: HashMap<Node, Observation>,
    edges: HashMap<(Node, Node), Observation>,
}

impl Contribution {
    fn path(&mut self, nodes: &[Node], latency_ms: f64, error: Option<&Failure>) {
        for node in nodes {
            self.nodes
                .entry(node.clone())
                .or_default()
                .include(latency_ms, error);
        }
        for pair in nodes.windows(2) {
            self.edges
                .entry((pair[0].clone(), pair[1].clone()))
                .or_default()
                .include(latency_ms, error);
        }
    }
}

#[derive(Clone, Default)]
struct Metrics {
    requests: u64,
    errors: u64,
    latency: [u64; LATENCY_MS.len()],
    last_error: Option<Failure>,
}

impl Metrics {
    fn record(&mut self, observation: Observation) {
        self.requests += 1;
        self.errors += u64::from(observation.error.is_some());
        let index = LATENCY_MS.partition_point(|&ms| (ms as f64) < observation.latency_ms);
        self.latency[index] += 1;
        self.last_error = self.last_error.take().max(observation.error);
    }

    fn merge(&mut self, other: &Self) {
        self.requests += other.requests;
        self.errors += other.errors;
        for (left, right) in self.latency.iter_mut().zip(other.latency) {
            *left += right;
        }
        if other.last_error > self.last_error {
            self.last_error.clone_from(&other.last_error);
        }
    }

    fn serialize(&self, seconds: u16) -> Summary {
        let rank = (self.requests * 95).div_ceil(100);
        let mut count = 0;
        let p95_ms = self
            .latency
            .iter()
            .zip(LATENCY_MS)
            .find_map(|(bucket, ms)| {
                count += bucket;
                (rank > 0 && count >= rank).then_some(ms.min(60_000))
            })
            .unwrap_or_default();
        Summary {
            requests: self.requests,
            errors: self.errors,
            rps: self.requests as f64 / f64::from(seconds),
            p95_ms,
            last_error: self.last_error.clone(),
        }
    }
}

#[derive(Default)]
struct Graph {
    requests: u64,
    errors: u64,
    nodes: HashMap<Node, Metrics>,
    edges: HashMap<(Node, Node), Metrics>,
}

impl Graph {
    fn record(&mut self, path: &Contribution, failed: bool) {
        self.requests += 1;
        self.errors += u64::from(failed);
        for (node, observation) in &path.nodes {
            self.nodes
                .entry(node.clone())
                .or_default()
                .record(Observation {
                    latency_ms: observation.latency_ms,
                    error: observation.error.clone(),
                });
        }
        for (edge, observation) in &path.edges {
            self.edges
                .entry(edge.clone())
                .or_default()
                .record(Observation {
                    latency_ms: observation.latency_ms,
                    error: observation.error.clone(),
                });
        }
    }

    fn merge(&mut self, other: &Graph) {
        self.requests += other.requests;
        self.errors += other.errors;
        for (node, metrics) in &other.nodes {
            self.nodes.entry(node.clone()).or_default().merge(metrics);
        }
        for (edge, metrics) in &other.edges {
            self.edges.entry(edge.clone()).or_default().merge(metrics);
        }
    }
}

#[derive(Clone, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
struct Group {
    gateway: Option<String>,
    combo: Option<String>,
}

#[derive(Default)]
struct GroupGraphs {
    all: Graph,
    errors: Graph,
}

type Slice = HashMap<Group, GroupGraphs>;

#[derive(Clone, Default, Eq, Hash, PartialEq)]
pub(crate) struct Filter {
    pub gateway: Option<String>,
    pub combo: Option<String>,
    pub errors_only: bool,
    pub seconds: u16,
}

impl Filter {
    fn matches(&self, group: &Group) -> bool {
        self.gateway
            .as_ref()
            .is_none_or(|gateway| group.gateway.as_ref() == Some(gateway))
            && self
                .combo
                .as_ref()
                .is_none_or(|combo| group.combo.as_ref() == Some(combo))
    }

    pub(crate) fn seconds(&self) -> u16 {
        match self.seconds {
            60 | 300 | 900 => self.seconds,
            _ => 60,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Snapshot {
    pub from: i64,
    pub to: i64,
    pub requests: u64,
    pub errors: u64,
    groups: Vec<Group>,
    pub nodes: Vec<NodeSummary>,
    edges: Vec<EdgeSummary>,
}

#[derive(Serialize)]
pub(crate) struct NodeSummary {
    pub node: Node,
    #[serde(flatten)]
    metrics: Summary,
}

#[derive(Serialize)]
struct EdgeSummary {
    source: usize,
    target: usize,
    #[serde(flatten)]
    metrics: Summary,
}

#[derive(Serialize)]
struct Summary {
    requests: u64,
    errors: u64,
    rps: f64,
    p95_ms: u64,
    last_error: Option<Failure>,
}

struct Sample {
    group: Group,
    failed: bool,
    spans: Vec<FlowSpan>,
}

#[derive(Default)]
struct SecondSamples {
    seen: u64,
    traces: Vec<Sample>,
}

#[derive(Default)]
struct Rolling {
    // Completed slices are shared with snapshot readers. Late completions
    // go into a delta slice for the original request second.
    pending: BTreeMap<i64, Slice>,
    frozen: VecDeque<(i64, Arc<Slice>)>,
    samples: BTreeMap<i64, SecondSamples>,
}

#[derive(Default)]
pub(crate) struct FlowHub {
    rolling: Mutex<Rolling>,
    snapshots: Mutex<(i64, HashMap<Filter, Arc<Snapshot>>)>,
}

impl FlowHub {
    pub(crate) fn record(&self, request: RequestRecord, spans: Vec<SendSpan>) {
        let now = Utc::now().timestamp();
        let Ok(start) = chrono::DateTime::parse_from_rfc3339(&request.started_at) else {
            return;
        };
        self.record_at(request, spans, start.timestamp(), now);
    }

    fn record_at(&self, request: RequestRecord, mut spans: Vec<SendSpan>, started: i64, now: i64) {
        if started < now - RETENTION_SECONDS {
            return;
        }
        spans.sort_unstable_by_key(|span| span.seq);
        let group = Group {
            gateway: request.gateway,
            combo: request.combo,
        };
        let mut entrance = vec![match request.virtual_key_id {
            Some(id) => Node::new(NodeKind::VirtualKey, &id),
            None => Node::new(NodeKind::Application, request.operation),
        }];
        let mut gateway = Node::new(
            NodeKind::Gateway,
            group.gateway.as_deref().unwrap_or("Unresolved gateway"),
        );
        gateway.gateway = group.gateway.clone();
        entrance.push(gateway);
        let mut graph = Contribution::default();
        let mut flow_spans = Vec::with_capacity(spans.len().max(1));
        let root_error = if request.outcome == "stream_error" {
            Some("stream_error")
        } else if request.http_status.is_some_and(|status| status >= 400) {
            Some("http_error")
        } else {
            None
        };
        let failed_send = spans.iter().any(|span| span.error_type.is_some());
        let failed = failed_send || root_error.is_some();
        let outcome = if root_error.is_some() {
            "error"
        } else if request.outcome == "client_disconnected" {
            "cancelled"
        } else if failed_send {
            "fallback"
        } else {
            "success"
        };

        if spans.is_empty() {
            spans.push(SendSpan {
                span_id: None,
                seq: 0,
                gateway: group.gateway.clone(),
                combos: group.combo.iter().cloned().collect(),
                provider: None,
                host: None,
                key: None,
                status: request.http_status,
                error_type: root_error,
                latency_ms: request.latency_ms,
                finished_ms: now * 1000,
            });
        }
        let last = spans.len() - 1;
        for (index, span) in spans.into_iter().enumerate() {
            let mut path = entrance.clone();
            for (depth, combo) in span.combos.iter().enumerate() {
                let mut node = Node::new(NodeKind::Combo, combo);
                node.depth = depth;
                node.gateway = group.gateway.clone();
                path.push(node);
            }
            if let Some(provider) = &span.provider {
                let mut node = Node::new(
                    if span.host.is_some() {
                        NodeKind::Host
                    } else {
                        NodeKind::Provider
                    },
                    span.host.as_deref().unwrap_or(provider),
                );
                node.provider = Some(provider.clone());
                node.gateway = span.gateway.clone();
                path.push(node);
                if let Some(key) = &span.key {
                    let mut node = Node::new(NodeKind::Key, key);
                    node.provider = Some(provider.clone());
                    node.gateway = span.gateway.clone();
                    path.push(node);
                }
            }
            let kind = span.error_type.or_else(|| {
                (index == last && !failed_send)
                    .then_some(root_error)
                    .flatten()
            });
            let error = kind.map(|kind| Failure {
                at_ms: span.finished_ms,
                status: span.status,
                kind,
            });
            graph.path(&path, span.latency_ms, error.as_ref());
            flow_spans.push(FlowSpan {
                trace_id: request.trace_id.to_string(),
                span_id: span.span_id.map(|id| id.to_string()),
                seq: span.seq,
                path,
                status: span.status,
                error_type: kind,
                latency_ms: span.latency_ms,
                outcome,
                last: index == last,
            });
        }

        let mut rolling = self.rolling.lock().unwrap();
        rolling.prune(now);
        let set = rolling
            .pending
            .entry(started)
            .or_default()
            .entry(group.clone())
            .or_default();
        set.all.record(&graph, failed);
        if failed {
            set.errors.record(&graph, true);
        }

        let second = rolling.samples.entry(now).or_default();
        second.seen += 1;
        let index = if second.traces.len() < PARTICLES_PER_SECOND {
            second.traces.len()
        } else {
            rand::thread_rng().gen_range(0..second.seen) as usize
        };
        let sample = Sample {
            group,
            failed,
            spans: flow_spans,
        };
        if index == second.traces.len() && index < PARTICLES_PER_SECOND {
            second.traces.push(sample);
        } else if index < PARTICLES_PER_SECOND {
            second.traces[index] = sample;
        }
    }

    pub(crate) fn snapshot(&self, filter: &Filter, now: i64) -> Arc<Snapshot> {
        let mut cached = self.snapshots.lock().unwrap();
        if cached.0 != now {
            *cached = (now, HashMap::new());
        }
        if let Some(snapshot) = cached.1.get(filter) {
            return snapshot.clone();
        }
        let slices = {
            let mut rolling = self.rolling.lock().unwrap();
            rolling.prune(now);
            let current = rolling.pending.split_off(&now);
            for (second, groups) in std::mem::replace(&mut rolling.pending, current) {
                rolling.frozen.push_back((second, Arc::new(groups)));
            }
            rolling.frozen.clone()
        };
        let from = now - i64::from(filter.seconds());
        let mut graph = Graph::default();
        let mut groups = std::collections::BTreeSet::new();
        for (second, slice) in slices {
            if second >= now {
                continue;
            }
            for (group, graphs) in slice.iter() {
                groups.insert(group.clone());
                if second >= from && filter.matches(group) {
                    graph.merge(if filter.errors_only {
                        &graphs.errors
                    } else {
                        &graphs.all
                    });
                }
            }
        }
        let mut ordered: Vec<_> = graph.nodes.into_iter().collect();
        ordered.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        let indexes: HashMap<_, _> = ordered
            .iter()
            .enumerate()
            .map(|(i, (node, _))| (node, i))
            .collect();
        let mut edges: Vec<_> = graph
            .edges
            .into_iter()
            .map(|((source, target), m)| EdgeSummary {
                source: indexes[&source],
                target: indexes[&target],
                metrics: m.serialize(filter.seconds()),
            })
            .collect();
        edges.sort_unstable_by_key(|edge| (edge.source, edge.target));
        let nodes = ordered
            .into_iter()
            .map(|(node, m)| NodeSummary {
                node,
                metrics: m.serialize(filter.seconds()),
            })
            .collect();
        let snapshot = Arc::new(Snapshot {
            from,
            to: now,
            requests: graph.requests,
            errors: graph.errors,
            groups: groups.into_iter().collect(),
            nodes,
            edges,
        });
        if cached.1.len() < 32 {
            cached.1.insert(filter.clone(), snapshot.clone());
        }
        snapshot
    }

    pub(crate) fn samples(&self, filter: &Filter, second: i64) -> Vec<Vec<FlowSpan>> {
        let rolling = self.rolling.lock().unwrap();
        rolling
            .samples
            .get(&second)
            .into_iter()
            .flat_map(|sample| &sample.traces)
            .filter(|sample| {
                filter.matches(&sample.group) && (!filter.errors_only || sample.failed)
            })
            .map(|sample| sample.spans.clone())
            .collect()
    }
}

impl Rolling {
    fn prune(&mut self, now: i64) {
        let from = now - RETENTION_SECONDS;
        self.pending.retain(|&second, _| second >= from);
        self.frozen.retain(|(second, _)| *second >= from);
        self.samples.retain(|&second, _| second >= now - 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(combo: &str) -> RequestRecord {
        RequestRecord {
            trace_id: Uuid::new_v4(),
            started_at: String::new(),
            operation: "chat",
            request_id: None,
            gateway: Some("gateway".into()),
            combo: Some(combo.into()),
            virtual_key_id: Some("source".into()),
            http_status: Some(200),
            outcome: "complete",
            cache_hit: false,
            latency_ms: 40.0,
            upstream_sends: 0,
        }
    }

    fn send(combo: &str, seq: u32, key: &str, failure: bool, at: i64) -> SendSpan {
        SendSpan {
            span_id: Some(Uuid::new_v4()),
            seq,
            gateway: Some("gateway".into()),
            combos: vec![combo.into()],
            provider: Some("provider".into()),
            host: None,
            key: Some(key.into()),
            status: Some(if failure { 429 } else { 200 }),
            error_type: failure.then_some("rate_limit"),
            latency_ms: if failure { 70.0 } else { 25.0 },
            finished_ms: at * 1000,
        }
    }

    #[test]
    fn snapshot_counts_every_request_when_particles_are_sampled_at_50_rps() {
        let hub = FlowHub::default();
        let now = 1_800_000_000;
        let mut fallback_count = 0;
        for second in now - 60..now {
            for request in 0..50 {
                let combo = ["standard", "overflow", "fast"][request % 3];
                let fallback = combo == "overflow";
                fallback_count += u64::from(fallback);
                let mut spans = vec![send(
                    combo,
                    1,
                    if fallback { "busy" } else { "primary" },
                    fallback,
                    second,
                )];
                if fallback {
                    spans.push(send(combo, 2, "backup", false, second));
                }
                hub.record_at(root(combo), spans, second, second);
            }
        }
        let filter = Filter {
            seconds: 60,
            ..Default::default()
        };
        let snapshot = hub.snapshot(&filter, now);
        assert_eq!(snapshot.requests, 3000);
        assert_eq!(snapshot.errors, fallback_count);
        assert_eq!(snapshot.groups.len(), 3);
        let source = snapshot
            .edges
            .iter()
            .find(|edge| snapshot.nodes[edge.source].node.kind == NodeKind::VirtualKey)
            .unwrap();
        assert_eq!(source.metrics.requests, 3000);
        assert_eq!(source.metrics.errors, fallback_count);
        assert_eq!(source.metrics.rps, 50.0);
        assert_eq!(source.metrics.p95_ms, 100);

        let failed = hub.snapshot(
            &Filter {
                combo: Some("overflow".into()),
                errors_only: true,
                ..filter.clone()
            },
            now,
        );
        assert_eq!(failed.requests, fallback_count);
        for (label, errors) in [("busy", fallback_count), ("backup", 0)] {
            let key = failed
                .nodes
                .iter()
                .find(|summary| summary.node.kind == NodeKind::Key && summary.node.label == label)
                .unwrap();
            assert_eq!(key.metrics.requests, fallback_count);
            assert_eq!(key.metrics.errors, errors);
        }
        let samples = hub.samples(&filter, now - 1);
        assert_eq!(samples.len(), PARTICLES_PER_SECOND);
        for spans in samples {
            assert!(spans.last().unwrap().last);
            assert!(spans.windows(2).all(|pair| pair[0].seq < pair[1].seq));
        }
    }

    #[test]
    fn windows_include_late_completions_and_requests_without_sends() {
        let hub = FlowHub::default();
        let now = 1_800_000_000;
        hub.record_at(root("cache"), vec![], now - 400, now - 2);
        hub.record_at(root("cache"), vec![], now - 200, now - 2);
        hub.record_at(root("cache"), vec![], now - 30, now - 2);
        hub.record_at(root("cache"), vec![], now - 901, now - 2);
        for (seconds, requests) in [(60, 1), (300, 2), (900, 3)] {
            let snapshot = hub.snapshot(
                &Filter {
                    seconds,
                    ..Default::default()
                },
                now,
            );
            assert_eq!(snapshot.requests, requests);
            assert_eq!(snapshot.errors, 0);
            assert!(snapshot
                .nodes
                .iter()
                .all(|node| node.node.kind != NodeKind::Key));
        }
    }
}
