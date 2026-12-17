import { McpUsageTrace } from '../../components/McpToolTrace';
import { SplitUsageGroup } from '../../components/SplitStages';
import { groupSplitRows } from '../../lib/splitLogs';
import { useEffect, useState } from 'react';
import { Activity, Camera, RefreshCw } from 'lucide-react';
import { StatusCodeBadge } from '../../components/Badges';
import { Drawer } from '../../components/Drawer';
import { LiveLogsPanel } from '../../components/LiveLogsPanel';
import { api } from '../../lib/api';
import { buildCaptureDetailHref, isModifiedEvent } from '../../lib/router';
import { type ProviderAttempt, type UsageLogRow } from '../../types';

export function GroupLogsTab({
  gatewayId,
  onToast,
}: {
  gatewayId: string;
  onToast: (msg: string) => void;
}) {
  const [mode, setMode] = useState<'live' | 'history'>('live');
  const [rows, setRows] = useState<UsageLogRow[]>([]);
  const [total, setTotal] = useState(0);
  const [loading, setLoading] = useState(true);
  const [statusClass, setStatusClass] = useState('all');
  const [selected, setSelected] = useState<UsageLogRow | null>(null);
  const [attempts, setAttempts] = useState<ProviderAttempt[] | null>(null);

  const load = async () => {
    setLoading(true);
    try {
      const page = await api.getUsageLogs({
        limit: 50,
        offset: 0,
        gateway: gatewayId,
        status_class: statusClass === 'all' ? undefined : statusClass,
      });
      setRows(page.rows);
      setTotal(page.total);
    } catch (e) {
      onToast((e as Error).message);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    if (mode === 'history') load();
  }, [gatewayId, statusClass, mode]);

  useEffect(() => {
    if (!selected) {
      setAttempts(null);
      return;
    }
    const ctrl = new AbortController();
    api
      .getProviderAttempts(selected.request_id, ctrl.signal)
      .then((res) => !ctrl.signal.aborted && setAttempts(res.attempts))
      .catch(() => {});
    return () => ctrl.abort();
  }, [selected]);

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
        <div className="flex items-center gap-2">
          <div className="inline-flex rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] p-0.5">
            {(['live', 'history'] as const).map((m) => (
              <button
                key={m}
                type="button"
                onClick={() => setMode(m)}
                className={`px-3 py-1 rounded-md font-medium capitalize ${
                  mode === m
                    ? 'bg-[#1155CB] text-white'
                    : 'text-slate-600 dark:text-slate-300'
                }`}
              >
                {m}
              </button>
            ))}
          </div>
          <Activity className="w-4 h-4 text-[#1155CB]" />
          <span className="font-semibold">Logs for {gatewayId}</span>
          {mode === 'history' && <span className="text-slate-400">({total} total)</span>}
        </div>
        {mode === 'history' && (
          <div className="flex items-center gap-2">
            <select
              value={statusClass}
              onChange={(e) => setStatusClass(e.target.value)}
              className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827]"
            >
              <option value="all">All statuses</option>
              <option value="2xx">2xx success</option>
              <option value="4xx">4xx client error</option>
              <option value="5xx">5xx upstream error</option>
            </select>
            <button
              onClick={load}
              className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700"
            >
              <RefreshCw className="w-3.5 h-3.5" /> Refresh
            </button>
          </div>
        )}
      </div>

      {mode === 'live' ? (
        <LiveLogsPanel fixedGateway={gatewayId} onToast={onToast} />
      ) : (
        <>

      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        {loading ? (
          <div className="p-8 text-center text-xs text-slate-400">Loading logs…</div>
        ) : rows.length === 0 ? (
          <div className="p-8 text-center text-xs text-slate-400">
            No requests recorded for "{gatewayId}" yet.
          </div>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-xs">
              <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500 border-b border-slate-200 dark:border-slate-800">
                <tr>
                  <th className="text-left px-3 py-2.5">Time</th>
                  <th className="text-left px-3 py-2.5">Model / Combo</th>
                  <th className="text-left px-3 py-2.5">Provider</th>
                  <th className="text-left px-3 py-2.5">Status</th>
                  <th className="text-right px-3 py-2.5">Cost</th>
                  <th className="text-right px-3 py-2.5">Latency</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                {groupSplitRows(rows).map((r) => (
                  <tr
                    key={r.request_id}
                    onClick={() => setSelected(r)}
                    className="cursor-pointer hover:bg-slate-50 dark:hover:bg-slate-900/40"
                  >
                    <td className="px-3 py-2 text-slate-500 whitespace-nowrap">
                      {new Date(r.timestamp).toLocaleTimeString()}
                    </td>
                    <td className="px-3 py-2 font-mono">
                      {r.split_parent_id && <span className="ml-3 mr-1 text-slate-400" title={r.split_parent_id}>↳</span>}
                      {r.requested_model}
                    </td>
                    <td className="px-3 py-2 font-mono">
                      {r.resolved_provider}/{r.resolved_model}
                    </td>
                    <td className="px-3 py-2">
                      <div className="inline-flex items-center gap-1.5">
                        <StatusCodeBadge code={r.status_code} />
                        {r.capture_id && (
                          <a
                            href={buildCaptureDetailHref(r.capture_id)}
                            onClick={(e) => {
                              e.stopPropagation();
                              if (isModifiedEvent(e)) return;
                              e.preventDefault();
                              window.history.pushState(null, '', buildCaptureDetailHref(r.capture_id!));
                              window.dispatchEvent(new PopStateEvent('popstate'));
                            }}
                            title="Inspect captured payload"
                            className="inline-flex items-center px-1.5 py-0.5 rounded bg-rose-50 dark:bg-rose-950/40 text-rose-600 dark:text-rose-300 border border-rose-200 dark:border-rose-800/60"
                          >
                            <Camera className="w-2.5 h-2.5" />
                          </a>
                        )}
                      </div>
                    </td>
                    <td className="px-3 py-2 text-right font-mono">${r.cost_usd.toFixed(4)}</td>
                    <td className="px-3 py-2 text-right tabular-nums">
                      {r.latency_ms.toFixed(0)} ms
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>

      <Drawer
        open={!!selected}
        title={selected ? `Request ${selected.request_id}` : ''}
        subtitle={selected ? `${selected.resolved_provider} / ${selected.resolved_model}` : ''}
        onClose={() => setSelected(null)}
      >
        {selected && (
          <div className="space-y-3 text-xs">
            <div>
              <span className="text-slate-500">Status:</span>{' '}
              <StatusCodeBadge code={selected.status_code} />
            </div>
            <div>
              <span className="text-slate-500">Tokens:</span>{' '}
              {selected.total_tokens.toLocaleString()} ·{' '}
              <span className="text-slate-500">Cost:</span> ${selected.cost_usd.toFixed(4)}
            </div>
            {selected.error_message && (
              <div className="p-2.5 rounded bg-red-50 dark:bg-red-950/40 text-red-700 dark:text-red-300 font-mono">
                {selected.error_message}
              </div>
            )}
            <McpUsageTrace key={selected.request_id} row={selected} />
            {(selected.split_parent_id || selected.resolved_provider === 'split') && (
              <SplitUsageGroup
                key={selected.split_parent_id ?? selected.request_id}
                parentId={selected.split_parent_id ?? selected.request_id}
              />
            )}
            <div className="border-t border-slate-200 dark:border-slate-800 pt-3">
              <div className="font-semibold mb-2">Attempts</div>
              {!attempts ? (
                <p className="text-slate-400">Loading…</p>
              ) : attempts.length === 0 ? (
                <p className="text-slate-400">No attempts recorded.</p>
              ) : (
                <ul className="space-y-1.5">
                  {attempts.map((a) => (
                    <li
                      key={a.ordinal}
                      className="flex items-center justify-between p-2 rounded border border-slate-200 dark:border-slate-800 font-mono"
                    >
                      <span>
                        #{a.ordinal} {a.provider}/{a.model} ({a.key_label || '—'})
                      </span>
                      <span>
                        {a.outcome} · {a.latency_ms.toFixed(0)}ms
                      </span>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          </div>
        )}
      </Drawer>
        </>
      )}
    </div>
  );
}
