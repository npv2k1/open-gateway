import type { ProviderAttempt } from '../types';

export interface TraceLogRow {
  trace_id: string | null;
  request_id: string | null;
  started_at: string | null;
  operation: string;
  gateway: string | null;
  combo: string | null;
  http_status: number | null;
  upstream_error_status: number | null;
  outcome: string;
  latency_ms: number | null;
  fallback: boolean;
  blocked: boolean;
}

export interface TraceLogPage {
  rows: TraceLogRow[];
  more: boolean;
  counts: {
    requests: number;
    sends: number;
    skips: number;
    legacy_attempts: number;
  };
  statuses: { status: number; requests: number }[];
  by_key: { key_label: string; requests: number; rate_limited_requests: number }[];
}

export interface TraceStep {
  seq: number;
  span_id: string | null;
  parent_span_id: string;
  kind: string;
  started_at: string;
  request_id: string | null;
  gateway: string | null;
  combo_path: string[];
  provider: string | null;
  model: string | null;
  key_label: string | null;
  host: string | null;
  http_status: number | null;
  error_type: string | null;
  error_message: string | null;
  latency_ms: number | null;
  capture_id: string | null;
}

export interface TraceBodyPart {
  kind: string;
  span_id: string | null;
  body: unknown;
}

export interface TraceTimelineData {
  body_store_enabled?: boolean;
  request: TraceLogRow;
  capture_id: string | null;
  steps: TraceStep[];
  legacy_attempts: (ProviderAttempt & { history?: string | null })[];
}

export interface TraceBranch {
  step: TraceStep;
  children: TraceBranch[];
}

export function traceTree(steps: readonly TraceStep[]): TraceBranch[] {
  const roots: TraceBranch[] = [];
  const byId = new Map<string, TraceBranch>();
  for (const step of [...steps].sort((a, b) => a.seq - b.seq)) {
    const branch: TraceBranch = { step, children: [] };
    const parent = byId.get(step.parent_span_id);
    if (parent) parent.children.push(branch);
    else roots.push(branch);
    if (step.span_id) byId.set(step.span_id, branch);
  }
  return roots;
}

const filterFields = [
  'from', 'to', 'gateway', 'combo', 'provider', 'upstream_key', 'error_type',
  'send_status', 'errors_only', 'attempt_errors', 'fallback', 'blocked', 'traced_only',
  'kind', 'label', 'depth', 'node_gateway', 'node_provider', 'summary_only', 'group_by_key',
] as const;

export function traceLogParams(query: Record<string, string>, offset = 0) {
  const params = new URLSearchParams();
  for (const field of filterFields) {
    const value = query[field]?.trim();
    if (value) params.set(field, value);
  }
  params.set('offset', String(offset));
  return params;
}

export function traceLogRange(hours: number, nowMs = Date.now()) {
  // Use the same anchored range for the count and the drilldown. Exclude the
  // current partial second so arrivals can't change a count on click.
  const to = Math.floor(nowMs / 1000);
  return { from: String(to - hours * 3600), to: String(to) };
}

export function traceStatusQuery(query: Record<string, string>, status: number) {
  const params = traceLogParams(query);
  params.delete('summary_only');
  params.delete('group_by_key');
  params.delete('offset');
  return { ...Object.fromEntries(params), tab: 'flow', send_status: String(status) };
}
