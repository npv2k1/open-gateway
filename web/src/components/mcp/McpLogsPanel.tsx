import { Select, SelectItem } from '../../shared/ui/Select';
import { Fragment, useState } from 'react';
import { ChevronDown, ChevronRight, RefreshCw, Trash2 } from 'lucide-react';
import { Badge } from '../Badges';
import { api } from '../../lib/api';
import { loggedCode } from '../../lib/mcpCombos';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { ErrorState } from '../../shared/ui';

function pretty(raw: string | null): string {
  if (!raw) return '';
  try {
    return JSON.stringify(JSON.parse(raw), null, 2);
  } catch {
    return raw;
  }
}

const inputCls =
  'px-2.5 py-1.5 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900';

export function McpLogsPanel({
  combos,
  onToast,
}: {
  combos: string[];
  onToast: (msg: string) => void;
}) {
  const [tool, setTool] = useState('');
  const [status, setStatus] = useState('');
  const [combo, setCombo] = useState('');
  const [parentId, setParentId] = useState('');
  const [auto, setAuto] = useState(false);
  const [expanded, setExpanded] = useState<Record<number, boolean>>({});

  const client = useQueryClient();
  const filters = { tool: tool.trim(), status, combo, parent_id: parentId, limit: 300 };
  const logs = useQuery({
    queryKey: ['mcp-logs', 'rows', filters],
    queryFn: ({signal}) => api.getMcpLogs(filters, signal),
    refetchInterval: auto ? 5000 : false,
    gcTime: 0,
  });
  const summary = useQuery({
    queryKey: ['mcp-logs', 'stats'],
    queryFn: ({signal}) => api.getMcpLogStats(signal),
    refetchInterval: auto ? 5000 : false,
  });
  const rows = logs.data ?? [];
  const stats = summary.data ?? [];
  const loading = logs.isFetching || summary.isFetching;
  const load = () => void client.invalidateQueries({ queryKey: ['mcp-logs'] });

  const total = stats.reduce((a, s) => a + s.calls, 0);
  const errors = stats.reduce((a, s) => a + s.errors, 0);

  return (
    <div className="space-y-4">
      {(logs.error || summary.error) && <ErrorState message="Failed to load MCP logs." onRetry={load} />}
      <div className="grid grid-cols-2 md:grid-cols-4 gap-3">
        {[
          ['Calls kept', total.toLocaleString()],
          ['Errors', errors.toLocaleString()],
          ['Error rate', total ? `${((errors / total) * 100).toFixed(1)}%` : '0%'],
          ['Tools used', stats.length.toString()],
        ].map(([label, value]) => (
          <div
            key={label}
            className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-3"
          >
            <div className="text-[11px] text-slate-500">{label}</div>
            <div className="text-lg font-semibold">{value}</div>
          </div>
        ))}
      </div>

      {stats.length > 0 && (
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-3">
          <div className="text-xs font-semibold mb-2">Most used tools</div>
          <div className="flex flex-wrap gap-2">
            {stats.slice(0, 8).map((s) => (
              <button
                key={`${s.tool}-${s.server}`}
                onClick={() => setTool(s.tool)}
                className="text-[11px] font-mono px-2 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                title={`avg ${s.avg_latency_ms.toFixed(0)} ms, last ${s.last_at}`}
              >
                {s.tool} · {s.calls}
                {s.errors > 0 && <span className="text-red-500"> · {s.errors} err</span>}
              </button>
            ))}
          </div>
        </div>
      )}

      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        <div className="px-4 py-3 border-b border-slate-200 dark:border-slate-800 flex flex-wrap items-center gap-2">
          <h3 className="text-sm font-semibold mr-2">Tool call log</h3>
          <input
            value={tool}
            onChange={(e) => setTool(e.target.value)}
            placeholder="Exact tool name"
            className={`${inputCls} font-mono w-48`}
          />
          <Select aria-label="Status" value={status} onValueChange={setStatus} className="text-xs">
            <SelectItem value="">All status</SelectItem>
            <SelectItem value="ok">OK</SelectItem>
            <SelectItem value="error">Error</SelectItem>
          </Select>
          <Select aria-label="Combo" value={combo} onValueChange={setCombo} className="text-xs">
            <SelectItem value="">All combos</SelectItem>
            {combos.map((c) => (
              <SelectItem key={c} value={c}>
                {c}
              </SelectItem>
            ))}
          </Select>
          {parentId && (
            <button onClick={() => setParentId('')} className="text-xs text-[#1155CB] hover:underline">
              Showing the calls of one run · show all
            </button>
          )}
          <div className="ml-auto flex items-center gap-2">
            <label className="flex items-center gap-1 text-xs text-slate-500">
              <input type="checkbox" checked={auto} onChange={(e) => setAuto(e.target.checked)} />
              Auto refresh 5s
            </label>
            <button
              onClick={load}
              className="p-1.5 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
              title="Refresh"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${loading ? 'animate-spin' : ''}`} />
            </button>
            <button
              onClick={() => {
                if (!window.confirm('Delete every MCP tool call log row?')) return;
                api
                  .clearMcpLogs()
                  .then((r) => {
                    onToast(`Deleted ${r.deleted} log rows`);
                    load();
                  })
                  .catch((e) => onToast('Clear failed: ' + (e as Error).message));
              }}
              className="p-1.5 rounded border border-slate-200 dark:border-slate-700 hover:border-red-500 text-red-500"
              title="Clear log"
            >
              <Trash2 className="w-3.5 h-3.5" />
            </button>
          </div>
        </div>
        {rows.length === 0 ? (
          <div className="p-6 text-xs text-slate-500">
            No tool calls yet. Calls through the MCP endpoint, the dashboard tester and workflows
            show up here.
          </div>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-xs">
              <thead className="bg-slate-50 dark:bg-slate-900/60 text-slate-500">
                <tr>
                  <th className="w-6" />
                  <th className="text-left px-2 py-2">Time</th>
                  <th className="text-left px-2 py-2">Tool</th>
                  <th className="text-left px-2 py-2">Server</th>
                  <th className="text-left px-2 py-2">Combo</th>
                  <th className="text-left px-2 py-2">Source</th>
                  <th className="text-left px-2 py-2">Status</th>
                  <th className="text-right px-3 py-2">Latency</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                {rows.map((r) => {
                  const open = !!expanded[r.id];
                  return (
                    <Fragment key={r.id}>
                      <tr
                        className="hover:bg-slate-50 dark:hover:bg-slate-900/40 cursor-pointer"
                        onClick={() => setExpanded((p) => ({ ...p, [r.id]: !open }))}
                      >
                        <td className="pl-2">
                          {open ? <ChevronDown className="w-3 h-3" /> : <ChevronRight className="w-3 h-3" />}
                        </td>
                        <td className="px-2 py-1.5 whitespace-nowrap text-slate-500">
                          {new Date(r.timestamp).toLocaleString()}
                        </td>
                        <td className="px-2 py-1.5 font-mono">
                          {r.parent_id && <span className="text-slate-400">↳ </span>}
                          {r.tool}
                        </td>
                        <td className="px-2 py-1.5 font-mono">{r.server || '—'}</td>
                        <td className="px-2 py-1.5">{r.combo || '—'}</td>
                        <td className="px-2 py-1.5">
                          <Badge tone={r.source === 'workflow' || r.source === 'codemode' ? 'purple' : r.source === 'dashboard' ? 'cyan' : 'blue'}>
                            {r.source}
                          </Badge>
                        </td>
                        <td className="px-2 py-1.5">
                          <Badge tone={r.ok ? 'emerald' : 'red'}>{r.ok ? 'ok' : 'error'}</Badge>
                        </td>
                        <td className="px-3 py-1.5 text-right font-mono">{r.latency_ms.toFixed(0)} ms</td>
                      </tr>
                      {open && (
                        <tr>
                          <td />
                          <td colSpan={7} className="px-2 pb-3 space-y-2">
                            {r.error && <div className="text-red-600 dark:text-red-400 font-mono">{r.error}</div>}
                            <div className="flex flex-wrap gap-3 text-[11px] text-slate-500">
                              <span>call id: <code>{r.call_id}</code></span>
                              {r.key_label && <span>key: {r.key_label}</span>}
                              {r.original_tool && <span>upstream tool: {r.original_tool}</span>}
                              {!r.server && !r.parent_id && (
                                <button
                                  className="text-[#1155CB] hover:underline"
                                  onClick={() => setParentId(r.call_id)}
                                >
                                  Show tool calls
                                </button>
                              )}
                            </div>
                            <div className="grid md:grid-cols-2 gap-2">
                              <div>
                                <div className="text-[11px] text-slate-500 mb-1">Arguments</div>
                                <pre className="p-2 rounded bg-slate-50 dark:bg-slate-900 overflow-auto max-h-60 font-mono text-[11px]">
                                  {loggedCode(r.tool, r.arguments) ?? pretty(r.arguments)}
                                </pre>
                              </div>
                              <div>
                                <div className="text-[11px] text-slate-500 mb-1">Result (truncated)</div>
                                <pre className="p-2 rounded bg-slate-50 dark:bg-slate-900 overflow-auto max-h-60 font-mono text-[11px]">
                                  {pretty(r.result_preview)}
                                </pre>
                              </div>
                            </div>
                          </td>
                        </tr>
                      )}
                    </Fragment>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </div>
  );
}
