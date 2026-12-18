import { describe, expect, test } from 'bun:test';
import {
  buildFlowGraph, buildParticle, flowEdgeId, flowLogsQuery, flowNodeId,
  type FlowMetrics, type FlowNode, type FlowSnapshot, type FlowSpan,
} from '../src/lib/liveFlow';
import { createEventStreamParser } from '../src/lib/liveLogsParser';

const source: FlowNode = { kind: 'virtual_key', label: 'vk-1', depth: 0 };
const gateway: FlowNode = { kind: 'gateway', label: 'chat', depth: 0 };
const combo: FlowNode = { kind: 'combo', label: 'general', depth: 0, gateway: 'chat' };
const child: FlowNode = { kind: 'combo', label: 'fast', depth: 1, gateway: 'chat' };
const host: FlowNode = { kind: 'host', label: 'local', depth: 0, gateway: 'chat', provider: 'ollama' };
const provider: FlowNode = { kind: 'provider', label: 'remote', depth: 0, gateway: 'chat', provider: 'remote' };
const key: FlowNode = { kind: 'key', label: 'default', depth: 0, gateway: 'chat', provider: 'ollama' };
const fallback: FlowNode = { kind: 'key', label: 'default', depth: 0, gateway: 'chat', provider: 'remote' };
const metrics: FlowMetrics = { requests: 750, errors: 20, rps: 12.5, p95_ms: 50, last_error: null };

const snapshot: FlowSnapshot = {
  from: 40, to: 100, requests: 750, errors: 20, groups: [{ gateway: 'chat', combo: 'general' }],
  nodes: [source, gateway, combo, child, host, key, provider, fallback].map((node) => ({ node, ...metrics })),
  edges: [[0, 1], [1, 2], [2, 3], [3, 4], [4, 5], [3, 6], [6, 7]].map(([source, target]) => ({ source, target, ...metrics })),
  cooling: [5],
};
snapshot.nodes[5].last_error = { at_ms: 92_000, status: 429, kind: 'rate_limit' };
snapshot.nodes[7].last_error = { at_ms: 60_000, status: 429, kind: 'rate_limit' };

describe('live flow chart data', () => {
  test('assigns source-to-key columns and uses server request counts as ribbon weights', () => {
    const graph = buildFlowGraph(snapshot, new Map([['vk-1', 'QA Client']]));
    expect(graph.columns).toEqual(['Source', 'Gateway', 'Combo', 'Child combo', 'Provider / host', 'Key']);
    expect(graph.nodes.map((node) => node.depth)).toEqual([0, 1, 2, 3, 4, 5, 4, 5]);
    expect(graph.nodes[0].label).toBe('QA Client');
    expect(graph.links[0].value).toBe(snapshot.requests);
    expect(graph.nodes[5].name).not.toBe(graph.nodes[7].name);
    expect(graph.nodes[5].cooling).toBe(true);
    expect(graph.nodes[5].recentError).toBe(true);
    expect(graph.nodes[7].recentError).toBe(false);
    expect(flowLogsQuery(snapshot, { window: 60, gateway: 'chat', combo: 'general', errors_only: true }, fallback)).toEqual({
      tab: 'flow', traced_only: 'true', from: '40', to: '100', gateway: 'chat', combo: 'general', errors_only: 'true',
      kind: 'key', label: 'default', depth: '0', node_gateway: 'chat', node_provider: 'remote',
    });
  });

  test('puts both nested combo depths in separate columns and links root fallback directly', () => {
    const grandchild: FlowNode = { kind: 'combo', label: 'fast-local', depth: 2, gateway: 'chat' };
    const graph = buildFlowGraph({
      ...snapshot,
      nodes: [...snapshot.nodes, { ...metrics, node: grandchild }],
      edges: [[0, 1], [1, 2], [2, 3], [3, 8], [8, 4], [4, 5], [2, 6], [6, 7]]
        .map(([source, target]) => ({ source, target, ...metrics })),
    }, new Map());
    expect(graph.columns).toEqual(['Source', 'Gateway', 'Combo', 'Child combo', 'Child combo', 'Provider / host', 'Key']);
    expect(graph.nodes.map((node) => node.depth)).toEqual([0, 1, 2, 3, 5, 6, 5, 6, 4]);
    expect(graph.links.some((link) =>
      link.source === flowNodeId(combo) && link.target === flowNodeId(provider),
    )).toBe(true);
  });

  test('one particle stops at the error and reverses to the branch before taking the fallback', () => {
    const spans: FlowSpan[] = [
      { trace_id: 'trace', span_id: 'second', seq: 4, path: [source, gateway, combo, child, provider, fallback],
        status: 200, latency_ms: 30, error_type: null, outcome: 'fallback', last: true },
      { trace_id: 'trace', span_id: 'first', seq: 2, path: [source, gateway, combo, child, host, key],
        status: 429, latency_ms: 12, error_type: 'rate_limit', outcome: 'fallback', last: false },
    ];
    const path = buildParticle(spans);
    expect(path.slice(5)).toEqual([
      { node: flowNodeId(key), color: 'error', ms: 330 },
      { edge: flowEdgeId(flowNodeId(host), flowNodeId(key)), reverse: true, color: 'fallback', ms: 95 },
      { edge: flowEdgeId(flowNodeId(child), flowNodeId(host)), reverse: true, color: 'fallback', ms: 95 },
      { edge: flowEdgeId(flowNodeId(child), flowNodeId(provider)), reverse: false, color: 'fallback', ms: 130 },
      { edge: flowEdgeId(flowNodeId(provider), flowNodeId(fallback)), reverse: false, color: 'fallback', ms: 130 },
    ]);
  });

  test('keeps event names when a snapshot and span are split across SSE chunks', () => {
    const frames: string[] = [];
    const parser = createEventStreamParser((event, raw) => frames.push(`${event}:${raw}`));
    parser.push(': heartbeat\r\nevent: snapshot\r\ndata: {"requests":');
    parser.push('50}\r\n\r\nevent: span\ndata: {"seq":1}\n\n');
    expect(frames).toEqual(['snapshot:{"requests":50}', 'span:{"seq":1}']);
  });
});
