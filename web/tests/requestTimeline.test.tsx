import { describe, expect, test } from 'bun:test';
import { renderToStaticMarkup } from 'react-dom/server';
import { TimelineContent } from '../src/components/RequestTimeline';
import {
  traceLogParams, traceLogRange, traceStatusQuery, traceTree,
  type TraceStep, type TraceTimelineData,
} from '../src/lib/traceLogs';

function step(seq: number, spanId: string | null, parent: string): TraceStep {
  return {
    seq, span_id: spanId, parent_span_id: parent, kind: 'send',
    started_at: '2026-12-18T00:00:00Z', request_id: 'r-child', gateway: 'chat',
    combo_path: ['primary', 'worker'], provider: 'provider', model: 'm', key_label: 'pool:chat/1',
    host: null, http_status: 429, error_type: 'rate_limit', error_message: 'Quota exceeded [REDACTED]',
    latency_ms: 24, capture_id: null,
  };
}

const root: TraceTimelineData['request'] = {
  trace_id: 'trace-root', request_id: 'r-legacy', started_at: null,
  operation: 'chat', gateway: 'chat', combo: 'primary', upstream_error_status: 429,
  http_status: 200, outcome: 'complete', latency_ms: 40, fallback: true, blocked: false,
};

describe('request timeline', () => {
  test('sorts siblings and retains partial branches when their parent is absent', () => {
    const parent: TraceStep = { ...step(2, 'stage', 'trace-root'), kind: 'stage' };
    const tree = traceTree([step(5, 'b', 'stage'), step(8, 'lost', 'dropped'), parent, step(4, 'a', 'stage')]);
    expect(tree.map(({ step }) => step.seq)).toEqual([2, 8]);
    expect(tree[0].children.map(({ step }) => step.seq)).toEqual([4, 5]);
  });

  test('renders the redacted upstream error, HTTP status, latency and Capture link', () => {
    const html = renderToStaticMarkup(<TimelineContent timeline={{
      request: root, capture_id: 'cap-example', steps: [step(1, 'first', 'trace-root')], legacy_attempts: [],
    }} />);
    expect(html).toContain('Quota exceeded [REDACTED]');
    expect(html).toContain('429');
    expect(html).toContain('24 ms');
    expect(html).toContain('pool:chat/1');
    expect(html).toContain('cap-example');
  });

  test('marks legacy attempts and leaves unavailable span fields out', () => {
    const html = renderToStaticMarkup(<TimelineContent timeline={{
      request: { ...root, trace_id: null, outcome: 'legacy', fallback: false },
      capture_id: null, steps: [],
      legacy_attempts: [{
        request_id: 'r-legacy', ordinal: 1, provider: 'legacy-provider', model: 'm',
        key_label: 'default', outcome: 'http_error', status_code: 429, latency_ms: 15,
        history: 'legacy_unresolved',
      }],
    }} />);
    expect(html).toContain('Legacy attempts');
    expect(html).toContain('Partial metadata');
    expect(html).toContain('legacy-provider');
    expect(html).not.toContain('Upstream send');
  });

  test('an upstream status drilldown preserves the panel scope and frozen window', () => {
    const range = traceLogRange(24, 1_800_000_000_999);
    const params = traceLogParams(traceStatusQuery({
      ...range, gateway: 'chat', upstream_key: 'pool:chat/1', provider: 'provider',
      attempt_errors: 'true', summary_only: 'true', group_by_key: 'true', offset: '50',
    }, 429));
    expect(Object.fromEntries(params)).toEqual({
      from: '1799913600', to: '1800000000', gateway: 'chat', provider: 'provider',
      upstream_key: 'pool:chat/1', send_status: '429', attempt_errors: 'true', offset: '0',
    });
  });
});
