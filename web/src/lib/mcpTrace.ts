import type { McpStepTrace, McpToolLoopTrace } from '../types';

export function parseMcpTraceComment(line: string): { step: McpStepTrace } | { trace: McpToolLoopTrace } | undefined {
  const match = /^:\s+x-og-tool-(step|trace)\s+(.+)$/.exec(line);
  if (!match) return;
  try {
    const data = JSON.parse(match[2]);
    if (match[1] === 'step' && typeof data?.request_id === 'string' && Array.isArray(data.tools)) {
      return { step: data };
    }
    if (match[1] === 'trace' && typeof data?.cost_usd === 'number' && Array.isArray(data.steps)) {
      return { trace: data };
    }
  } catch {
    // SSE comments may be written by an upstream or intermediary.
  }
}

export function mcpRequestOverride(enabled: boolean, chosen: string[] | undefined) {
  if (!enabled) return { servers: [] };
  return chosen ? { servers: chosen } : undefined;
}
