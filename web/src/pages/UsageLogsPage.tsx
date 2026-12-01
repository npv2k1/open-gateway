import { useEffect, useState } from 'react';
import { Download, RefreshCw, Search } from 'lucide-react';
import { Badge, FormatBadge, StatusCodeBadge } from '../components/Badges';
import { Drawer } from '../components/Drawer';
import { BarSeries } from '../components/MiniCharts';
import { api } from '../lib/api';
import type { ProviderAttempt, UsageLogPage, UsageLogRow, UsageSummary } from '../types';

function ProviderAttempts({ requestId }: { requestId: string }) {
  const [attempts, setAttempts] = useState<ProviderAttempt[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    api.getProviderAttempts(requestId, controller.signal)
      .then((data) => {
        if (!controller.signal.aborted) setAttempts(data.attempts);
      })
      .catch((err: Error) => {
        if (!controller.signal.aborted) setError(err.message);
      });
    return () => controller.abort();
  }, [requestId]);

  return (
    <section className="border-t border-slate-200 dark:border-slate-800 pt-4 text-xs">
      <h4 className="font-semibold mb-2">Provider attempts</h4>
      {error !== null ? (
        <p role="alert" className="text-red-600 dark:text-red-400">Could not load provider attempts. {error}</p>
      ) : attempts === null ? (
        <p role="status" className="text-slate-500">Loading attempts…</p>
      ) : attempts.length === 0 ? (
        <p className="text-slate-500">No provider attempts recorded for this request.</p>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full text-left">
            <thead className="text-slate-500">
              <tr>
                {['Attempt', 'Provider / model', 'Outcome', 'HTTP', 'Latency'].map((label) => (
                  <th key={label} scope="col" className="pr-3 py-1.5 font-medium">{label}</th>
                ))}
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
              {attempts.map((attempt) => (
                <tr key={attempt.ordinal}>
                  <td className="pr-3 py-2 tabular-nums">{attempt.ordinal}</td>
                  <td className="pr-3 py-2 font-mono">{attempt.provider}/{attempt.model}</td>
                  <td className="pr-3 py-2">{attempt.outcome}</td>
                  <td className="pr-3 py-2">
                    {attempt.status_code == null ? '—' : <StatusCodeBadge code={attempt.status_code} />}
                  </td>
                  <td className="py-2 whitespace-nowrap tabular-nums">{attempt.latency_ms.toFixed(1)} ms</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}

export function UsageLogsPage({ onToast }: { onToast: (msg: string) => void }) {
  const [hours, setHours] = useState(24);
  const [summary, setSummary] = useState<UsageSummary | null>(null);
  const [logs, setLogs] = useState<UsageLogPage | null>(null);
  const [statusClass, setStatusClass] = useState('all');
  const [search, setSearch] = useState('');
  const [appliedSearch, setAppliedSearch] = useState('');
  const [fromUtc, setFromUtc] = useState('');
  const [toUtc, setToUtc] = useState('');
  const [exporting, setExporting] = useState(false);
  const [offset, setOffset] = useState(0);
  const [selected, setSelected] = useState<UsageLogRow | null>(null);
  const limit = 25;

  // datetime-local values carry no zone; the gateway reads them as UTC.
  const filterParams = () => ({
    status_class: statusClass === 'all' ? undefined : statusClass,
    search: appliedSearch.trim() || undefined,
    from: fromUtc || undefined,
    to: toUtc || undefined,
  });

  const load = async () => {
    try {
      const [s, l] = await Promise.all([
        api.getUsageSummary(hours),
        api.getUsageLogs({ limit, offset, ...filterParams() }),
      ]);
      setSummary(s);
      setLogs(l);
    } catch (e) {
      onToast('Failed to load usage analytics: ' + (e as Error).message);
    }
  };

  useEffect(() => {
    load();
  }, [hours, statusClass, offset, appliedSearch, fromUtc, toUtc]);

  const exportCsv = async () => {
    setExporting(true);
    try {
      const { blob, filename } = await api.exportUsageLogsCsv(filterParams());
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = filename;
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
    } catch (e) {
      onToast('CSV export failed: ' + (e as Error).message);
    } finally {
      setExporting(false);
    }
  };

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-base font-semibold">SQLite Usage Analytics &amp; Audit Logs</h2>
          <p className="text-xs text-slate-500">
            Persistent token usage, latency, fallback history, and USD cost tracking.
          </p>
        </div>
        <div className="flex items-center gap-2">
          {[
            { label: '1h', val: 1 },
            { label: '24h', val: 24 },
            { label: '7d', val: 168 },
            { label: '30d', val: 720 },
          ].map((w) => (
            <button
              key={w.val}
              onClick={() => setHours(w.val)}
              className={`px-3 py-1.5 rounded-lg text-xs font-medium border ${
                hours === w.val
                  ? 'bg-[#1155CB] text-white border-[#1155CB]'
                  : 'bg-white dark:bg-[#111827] border-slate-200 dark:border-slate-800'
              }`}
            >
              {w.label}
            </button>
          ))}
          <button
            onClick={load}
            className="p-1.5 rounded-lg border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] hover:border-[#1155CB]"
            title="Refresh"
          >
            <RefreshCw className="w-4 h-4" />
          </button>
        </div>
      </div>

      {/* Breakdown Tables + Chart */}
      {summary && (
        <div className="grid grid-cols-1 lg:grid-cols-3 gap-4">
          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4">
            <h3 className="text-xs font-semibold text-slate-700 dark:text-slate-200 mb-3">
              Requests &amp; Cost Over Time
            </h3>
            <BarSeries buckets={summary.timeseries} valueKey="requests" height={120} />
          </div>

          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
            <div className="px-4 py-2.5 border-b border-slate-200 dark:border-slate-800 text-xs font-semibold">
              By Virtual Model
            </div>
            <div className="overflow-x-auto max-h-48">
              <table className="w-full text-xs">
                <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500">
                  <tr>
                    <th className="text-left px-3 py-1.5">Model</th>
                    <th className="text-right px-3 py-1.5">Req</th>
                    <th className="text-right px-3 py-1.5">Tokens</th>
                    <th className="text-right px-3 py-1.5">Cost</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                  {summary.by_model.map((m) => (
                    <tr key={m.model}>
                      <td className="px-3 py-1.5 font-mono">{m.model}</td>
                      <td className="px-3 py-1.5 text-right tabular-nums">{m.requests}</td>
                      <td className="px-3 py-1.5 text-right tabular-nums">
                        {m.total_tokens.toLocaleString()}
                      </td>
                      <td className="px-3 py-1.5 text-right tabular-nums">
                        ${m.cost_usd.toFixed(4)}
                      </td>
                    </tr>
                  ))}
                  {!summary.by_model.length && (
                    <tr>
                      <td colSpan={4} className="px-3 py-4 text-center text-slate-400">
                        No data
                      </td>
                    </tr>
                  )}
                </tbody>
              </table>
            </div>
          </div>

          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
            <div className="px-4 py-2.5 border-b border-slate-200 dark:border-slate-800 text-xs font-semibold">
              By Provider
            </div>
            <div className="overflow-x-auto max-h-48">
              <table className="w-full text-xs">
                <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500">
                  <tr>
                    <th className="text-left px-3 py-1.5">Provider</th>
                    <th className="text-right px-3 py-1.5">Req</th>
                    <th className="text-right px-3 py-1.5">Err</th>
                    <th className="text-right px-3 py-1.5">Avg ms</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                  {summary.by_provider.map((p) => (
                    <tr key={p.provider}>
                      <td className="px-3 py-1.5 font-mono">{p.provider || '–'}</td>
                      <td className="px-3 py-1.5 text-right tabular-nums">{p.requests}</td>
                      <td className="px-3 py-1.5 text-right tabular-nums">{p.errors}</td>
                      <td className="px-3 py-1.5 text-right tabular-nums">
                        {p.avg_latency_ms.toFixed(0)}
                      </td>
                    </tr>
                  ))}
                  {!summary.by_provider.length && (
                    <tr>
                      <td colSpan={4} className="px-3 py-4 text-center text-slate-400">
                        No data
                      </td>
                    </tr>
                  )}
                </tbody>
              </table>
            </div>
          </div>
        </div>
      )}

      {/* Request Log Table */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        <div className="px-4 py-3 border-b border-slate-200 dark:border-slate-800 flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-2">
            <div className="relative">
              <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-2" />
              <input
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    setOffset(0);
                    if (search === appliedSearch) load();
                    else setAppliedSearch(search);
                  }
                }}
                placeholder="Search model or request ID…"
                className="pl-8 pr-3 py-1 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900 w-56"
              />
            </div>
            <select
              value={statusClass}
              onChange={(e) => {
                setOffset(0);
                setStatusClass(e.target.value);
              }}
              className="px-2.5 py-1 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="all">All Statuses</option>
              <option value="2xx">2xx Success</option>
              <option value="4xx">4xx Client</option>
              <option value="5xx">5xx Upstream</option>
            </select>
            <label className="flex items-center gap-1 text-xs text-slate-500">
              From
              <input
                type="datetime-local"
                value={fromUtc}
                onChange={(e) => {
                  setOffset(0);
                  setFromUtc(e.target.value);
                }}
                className="px-2 py-1 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="flex items-center gap-1 text-xs text-slate-500">
              To
              <input
                type="datetime-local"
                value={toUtc}
                onChange={(e) => {
                  setOffset(0);
                  setToUtc(e.target.value);
                }}
                className="px-2 py-1 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <span className="text-[11px] text-slate-400" title="From is inclusive, To is exclusive">
              UTC
            </span>
          </div>
          <div className="flex items-center gap-3">
            <span className="text-xs text-slate-400">
              Total logs: {(logs?.total ?? 0).toLocaleString()}
            </span>
            <button
              onClick={exportCsv}
              disabled={exporting}
              title="Download every log matching the current filters (not just this page)"
              className="flex items-center gap-1.5 px-3 py-1 text-xs rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] hover:border-[#1155CB] disabled:opacity-50"
            >
              <Download className="w-3.5 h-3.5" />
              {exporting ? 'Exporting…' : 'Export CSV'}
            </button>
          </div>
        </div>

        <div className="overflow-x-auto">
          <table className="w-full text-xs">
            <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500 border-b border-slate-200 dark:border-slate-800">
              <tr>
                <th className="text-left px-4 py-2.5 font-medium">Timestamp</th>
                <th className="text-left px-4 py-2.5 font-medium">Ingress</th>
                <th className="text-left px-4 py-2.5 font-medium">Requested → Resolved</th>
                <th className="text-left px-4 py-2.5 font-medium">Consumer</th>
                <th className="text-left px-4 py-2.5 font-medium">Status</th>
                <th className="text-right px-4 py-2.5 font-medium">Tokens</th>
                <th className="text-right px-4 py-2.5 font-medium">Cost</th>
                <th className="text-right px-4 py-2.5 font-medium">Latency</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
              {(logs?.rows || []).map((r) => (
                <tr
                  key={r.id}
                  onClick={() => setSelected(r)}
                  className="cursor-pointer hover:bg-slate-50 dark:hover:bg-slate-900/50"
                >
                  <td className="px-4 py-2.5 text-slate-400 whitespace-nowrap">
                    {new Date(r.timestamp).toISOString().replace('T', ' ').slice(0, 19)} UTC
                  </td>
                  <td className="px-4 py-2.5">
                    <FormatBadge format={r.ingress_format} />
                  </td>
                  <td className="px-4 py-2.5 font-mono">
                    <span className="font-medium">{r.requested_model}</span>
                    <span className="text-slate-400"> → </span>
                    <span className="text-slate-600 dark:text-slate-300">
                      {r.resolved_provider}/{r.resolved_model}
                    </span>
                    {r.fallback_count > 0 && (
                      <Badge tone="amber" className="ml-1.5">
                        +{r.fallback_count} fb
                      </Badge>
                    )}
                  </td>
                  <td className="px-4 py-2.5 text-slate-500">{r.virtual_key_name || 'master/anon'}</td>
                  <td className="px-4 py-2.5">
                    <StatusCodeBadge code={r.status_code} />
                  </td>
                  <td className="px-4 py-2.5 text-right tabular-nums">
                    {r.total_tokens.toLocaleString()}
                  </td>
                  <td className="px-4 py-2.5 text-right tabular-nums">${r.cost_usd.toFixed(5)}</td>
                  <td className="px-4 py-2.5 text-right tabular-nums">
                    {r.latency_ms.toFixed(0)} ms
                  </td>
                </tr>
              ))}
              {(!logs || logs.rows.length === 0) && (
                <tr>
                  <td colSpan={8} className="px-4 py-8 text-center text-slate-400">
                    No LLM requests logged yet.
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>

        {logs && logs.total > limit && (
          <div className="px-4 py-2.5 border-t border-slate-200 dark:border-slate-800 flex items-center justify-between text-xs">
            <button
              disabled={offset === 0}
              onClick={() => setOffset(Math.max(0, offset - limit))}
              className="px-3 py-1 rounded border border-slate-200 dark:border-slate-700 disabled:opacity-40"
            >
              Previous
            </button>
            <span className="text-slate-400">
              Showing {offset + 1}–{Math.min(offset + limit, logs.total)} of {logs.total}
            </span>
            <button
              disabled={offset + limit >= logs.total}
              onClick={() => setOffset(offset + limit)}
              className="px-3 py-1 rounded border border-slate-200 dark:border-slate-700 disabled:opacity-40"
            >
              Next
            </button>
          </div>
        )}
      </div>

      <Drawer
        open={!!selected}
        title="Request Log Detail"
        subtitle={selected?.request_id}
        onClose={() => setSelected(null)}
      >
        {selected && (
          <dl className="grid grid-cols-2 gap-3 text-xs">
            <div>
              <dt className="text-slate-400">Timestamp</dt>
              <dd className="font-mono mt-0.5">{selected.timestamp}</dd>
            </div>
            <div>
              <dt className="text-slate-400">Status / Stream</dt>
              <dd className="mt-0.5">
                <StatusCodeBadge code={selected.status_code} />{' '}
                {selected.stream ? <Badge tone="blue">SSE</Badge> : null}
              </dd>
            </div>
            <div>
              <dt className="text-slate-400">Requested Model</dt>
              <dd className="font-mono mt-0.5">{selected.requested_model}</dd>
            </div>
            <div>
              <dt className="text-slate-400">Resolved Target</dt>
              <dd className="font-mono mt-0.5">
                {selected.resolved_provider}/{selected.resolved_model}
              </dd>
            </div>
            <div>
              <dt className="text-slate-400">Tokens (in / out / total)</dt>
              <dd className="font-mono mt-0.5">
                {selected.prompt_tokens} / {selected.completion_tokens} / {selected.total_tokens}
              </dd>
            </div>
            <div>
              <dt className="text-slate-400">Cost / Latency / TTFT</dt>
              <dd className="font-mono mt-0.5">
                ${selected.cost_usd.toFixed(6)} · {selected.latency_ms.toFixed(1)} ms
                {selected.ttft_ms != null ? ` (TTFT ${selected.ttft_ms.toFixed(1)} ms)` : ''}
              </dd>
            </div>
            {selected.error_message && (
              <div className="col-span-2">
                <dt className="text-slate-400">Error</dt>
                <dd className="mt-1 p-2.5 rounded bg-red-50 dark:bg-red-950/40 text-red-700 dark:text-red-300 font-mono whitespace-pre-wrap">
                  {selected.error_message}
                </dd>
              </div>
            )}
          </dl>
        )}
        {selected && <ProviderAttempts key={selected.request_id} requestId={selected.request_id} />}
      </Drawer>
    </div>
  );
}
