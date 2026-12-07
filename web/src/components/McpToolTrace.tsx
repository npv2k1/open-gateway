import { useEffect, useState } from 'react';
import { api } from '../lib/api';
import type { McpStepTrace, McpToolLoopTrace, UsageLogRow } from '../types';

export function McpToolTrace({ trace, steps = trace?.steps ?? [] }: {
  trace?: McpToolLoopTrace;
  steps?: McpStepTrace[];
}) {
  if (!steps.length) return null;
  return (
    <details className="space-y-2 rounded-lg border border-slate-200 p-2.5 text-xs dark:border-slate-700">
      <summary className="cursor-pointer font-medium">
        MCP tool steps ({steps.length})
        {trace && <span className="ml-2 font-normal text-slate-500">{trace.total_tokens.toLocaleString()} tokens · ${trace.cost_usd.toFixed(6)}</span>}
      </summary>
      <ol className="space-y-2">
        {steps.map((step) => (
          <li key={step.request_id}>
            <div className="font-medium">Model step {step.step} · HTTP {step.status} · {step.duration_ms} ms</div>
            {step.tools.length > 0 && (
              <ul className="mt-1 space-y-1 border-l border-slate-200 pl-3 dark:border-slate-700">
                {step.tools.map((tool, index) => (
                  <li key={index} className={tool.ok ? 'text-slate-500' : 'text-amber-700 dark:text-amber-300'}>
                    <span className="font-mono">{tool.tool}</span> · {tool.args_bytes.toLocaleString()} B · {tool.duration_ms} ms · {tool.ok ? 'OK' : tool.error || 'Failed'}
                  </li>
                ))}
              </ul>
            )}
          </li>
        ))}
      </ol>
    </details>
  );
}

export function McpUsageTrace({ row }: { row: UsageLogRow }) {
  const parent = row.tool_loop_parent_id;
  const [linked, setLinked] = useState<McpToolLoopTrace>();
  const [loading, setLoading] = useState(Boolean(parent));

  useEffect(() => {
    if (!parent) return;
    let active = true;
    setLoading(true);
    api.getUsageLogs({ search: parent, gateway: row.gateway, limit: 200 })
      .then((page) => {
        if (active) setLinked(page.rows.find((candidate) => candidate.request_id === parent)?.tool_loop);
      })
      .catch(() => { if (active) setLinked(undefined); })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [parent, row.gateway]);

  if (row.tool_loop) return <McpToolTrace trace={row.tool_loop} />;
  if (!parent) return null;
  return (
    <div className="space-y-1 text-xs">
      <p className="break-all text-slate-500">MCP parent request <span className="font-mono">{parent}</span></p>
      {loading ? <p className="text-slate-400">Loading tool steps…</p> : <McpToolTrace trace={linked} />}
    </div>
  );
}
