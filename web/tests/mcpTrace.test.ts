import { expect, test } from 'bun:test';
import { mcpRequestOverride, parseMcpTraceComment } from '../src/lib/mcpTrace';

test('MCP stream comments carry a step trace without becoming assistant text', () => {
  const step = { step: 1, request_id: 'req_mcp_child_1', status: 200, duration_ms: 4, tools: [] };
  const trace = { model_calls: 1, cost_usd: 0.00001, total_tokens: 4, steps: [step] };
  expect(parseMcpTraceComment(`: x-og-tool-step ${JSON.stringify(step)}`)).toEqual({ step });
  expect(parseMcpTraceComment(`: x-og-tool-trace ${JSON.stringify(trace)}`)).toEqual({ trace });
  expect(parseMcpTraceComment(': x-og-tool-step invalid')).toBeUndefined();
  expect(parseMcpTraceComment('data: {"choices":[]}')).toBeUndefined();
});

test('Playground can inherit, choose, and explicitly disable MCP servers', () => {
  expect(mcpRequestOverride(true, undefined)).toBeUndefined();
  expect(mcpRequestOverride(true, ['catalog'])).toEqual({ servers: ['catalog'] });
  expect(mcpRequestOverride(false, ['catalog'])).toEqual({ servers: [] });
});
