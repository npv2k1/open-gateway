export type FlowNodeKind = 'virtual_key' | 'application' | 'gateway' | 'combo' | 'provider' | 'host' | 'key';

export interface FlowNode {
  kind: FlowNodeKind;
  label: string;
  depth: number;
  gateway?: string;
  provider?: string;
}

interface FlowFailure {
  at_ms: number;
  status: number | null;
  kind: string;
}

export interface FlowMetrics {
  requests: number;
  errors: number;
  rps: number;
  p95_ms: number;
  last_error: FlowFailure | null;
}

export interface FlowSnapshot {
  from: number;
  to: number;
  requests: number;
  errors: number;
  groups: { gateway: string | null; combo: string | null }[];
  nodes: ({ node: FlowNode } & FlowMetrics)[];
  edges: ({ source: number; target: number } & FlowMetrics)[];
  cooling: number[];
}

export type FlowWindow = 60 | 300 | 900;
export interface FlowFilters {
  window: FlowWindow;
  gateway: string;
  combo: string;
  errors_only: boolean;
}

export type ParticleColor = 'success' | 'fallback' | 'error' | 'cancelled';

export interface FlowSpan {
  trace_id: string;
  span_id: string | null;
  seq: number;
  path: FlowNode[];
  status: number | null;
  error_type: string | null;
  latency_ms: number;
  outcome: ParticleColor;
  last: boolean;
}

export interface FlowLogPage {
  rows: {
    trace_id: string;
    request_id: string | null;
    started_at: string;
    operation: string;
    gateway: string | null;
    combo: string | null;
    http_status: number | null;
    upstream_error_status: number | null;
    outcome: string;
    latency_ms: number;
  }[];
  more: boolean;
}

export const flowNodeId = (node: FlowNode) =>
  JSON.stringify([node.kind, node.label, node.depth, node.gateway ?? null, node.provider ?? null]);

export const flowEdgeId = (source: string, target: string) => JSON.stringify([source, target]);

const operationLabels: Record<string, string> = {
  chat: 'OpenAI Chat', messages: 'Anthropic', gemini: 'Gemini', embeddings: 'Embeddings',
  decisions: 'Decisions', responses: 'Responses', interactions: 'Interactions', mcp: 'MCP',
};

export function flowNodeLabel(node: FlowNode, keyNames: ReadonlyMap<string, string>) {
  if (node.kind === 'virtual_key') return keyNames.get(node.label) ?? node.label;
  if (node.kind === 'application') return operationLabels[node.label] ?? node.label;
  return node.label;
}

export function buildFlowGraph(snapshot: FlowSnapshot, keyNames: ReadonlyMap<string, string>) {
  const comboColumns = Math.max(1, ...snapshot.nodes.map(({ node }) => node.kind === 'combo' ? node.depth + 1 : 0));
  const columns = ['Source', 'Gateway', 'Combo'];
  for (let level = 1; level < comboColumns; level++) columns.push('Child combo');
  columns.push('Provider / host', 'Key');
  const cooling = new Set(snapshot.cooling);
  const nodes = snapshot.nodes.map(({ node, ...metrics }, i) => {
    const depth = {
      application: 0, virtual_key: 0, gateway: 1,
      combo: 2 + node.depth, provider: 2 + comboColumns, host: 2 + comboColumns,
      key: 3 + comboColumns,
    }[node.kind];
    return {
      name: flowNodeId(node),
      label: flowNodeLabel(node, keyNames),
      node,
      depth,
      metrics,
      recentError: metrics.last_error !== null && metrics.last_error.at_ms >= (snapshot.to - 30) * 1000,
      cooling: cooling.has(i),
    };
  });
  const links = snapshot.edges.map(({ source, target, ...metrics }) => ({
    source: nodes[source].name,
    target: nodes[target].name,
    node: nodes[target].node,
    label: `${nodes[source].label} → ${nodes[target].label}`,
    value: metrics.requests,
    metrics,
  }));
  return { columns, nodes, links };
}

export function flowLogsQuery(snapshot: FlowSnapshot, filters: FlowFilters, node: FlowNode) {
  return {
    tab: 'flow',
    from: String(snapshot.from),
    to: String(snapshot.to),
    ...(filters.gateway && { gateway: filters.gateway }),
    ...(filters.combo && { combo: filters.combo }),
    ...(filters.errors_only && { errors_only: 'true' }),
    kind: node.kind,
    label: node.label,
    depth: String(node.depth),
    ...(node.gateway && { node_gateway: node.gateway }),
    ...(node.provider && { node_provider: node.provider }),
  };
}

export type ParticleSegment =
  | { edge: string; reverse: boolean; ms: number; color: ParticleColor }
  | { node: string; ms: number; color: 'error' };

export function buildParticle(spans: readonly FlowSpan[]): ParticleSegment[] {
  const route = [...spans].sort((a, b) => a.seq - b.seq);
  const segments: ParticleSegment[] = [];
  let previous: string[] = [];
  for (const span of route) {
    const path = span.path.map(flowNodeId);
    let common = 0;
    while (common < Math.min(previous.length, path.length) && previous[common] === path[common]) common++;
    // A retry with the same upstream revisits the last hop.
    if (common === path.length && common === previous.length && common > 1) common--;
    const pivot = Math.max(0, common - 1);
    for (let i = previous.length - 1; i > pivot; i--) {
      segments.push({
        edge: flowEdgeId(previous[i - 1], previous[i]),
        reverse: true,
        ms: 95,
        color: span.outcome,
      });
    }
    for (let i = pivot; i < path.length - 1; i++) {
      segments.push({
        edge: flowEdgeId(path[i], path[i + 1]),
        reverse: false,
        ms: 130,
        color: span.outcome,
      });
    }
    if (span.error_type && path.length) {
      segments.push({ node: path[path.length - 1], ms: 330, color: 'error' });
    }
    previous = path;
  }
  return segments;
}
