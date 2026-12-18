import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { ArrowLeft } from 'lucide-react';
import { api } from '../lib/api';
import { formatDurationMs } from '../shared/lib/format';
import { Badge, StatusCodeBadge } from '../components/Badges';

export function FlowLogsPage({
  query, onClear,
}: {
  query: Record<string, string>;
  onClear?: () => void;
}) {
  const [offset, setOffset] = useState(0);
  const params = new URLSearchParams();
  for (const name of ['from', 'to', 'gateway', 'combo', 'errors_only', 'kind', 'label', 'depth', 'node_gateway', 'node_provider']) {
    if (query[name]) params.set(name, query[name]);
  }
  params.set('offset', String(offset));
  const { data, error, isPending } = useQuery({
    queryKey: ['flow-logs', params.toString()],
    queryFn: ({ signal }) => api.getFlowLogs(params, signal),
  });

  return (
    <section className="space-y-4">
      <div className="flex flex-wrap items-center gap-3">
        {onClear && <button type="button" className="inline-flex items-center gap-1.5 text-sm text-blue-600 dark:text-blue-400" onClick={onClear}>
          <ArrowLeft size={15} /> Usage & Logs
        </button>}
        <h1 className="text-xl font-semibold">Request logs</h1>
      </div>
      <div className="flex flex-wrap gap-2" aria-label="Active flow log filters">
        {query.label && <Badge tone="blue">{query.kind?.replace('_', ' ')} · {query.label}</Badge>}
        {query.gateway && <Badge tone="neutral">Gateway · {query.gateway}</Badge>}
        {query.combo && <Badge tone="neutral">Combo · {query.combo}</Badge>}
        {query.errors_only === 'true' && <Badge tone="red">Errors only</Badge>}
      </div>
      {isPending && <p role="status" className="text-sm text-slate-500">Loading requests…</p>}
      {error && <p role="alert" className="text-sm text-red-600">Failed to load requests: {error.message}</p>}
      {data && (
        <div className="overflow-x-auto rounded-xl border border-slate-200 bg-white dark:border-slate-800 dark:bg-[#111827]">
          <table className="min-w-full text-left text-xs">
            <thead className="border-b border-slate-200 bg-slate-50 text-slate-600 dark:border-slate-800 dark:bg-slate-900 dark:text-slate-300">
              <tr>{['Time', 'Trace', 'Operation', 'Gateway', 'Combo', 'HTTP', 'Upstream error', 'Outcome', 'Latency'].map((label) => (
                <th key={label} scope="col" className="whitespace-nowrap px-3 py-2 font-semibold">{label}</th>
              ))}</tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
              {data.rows.map((row) => (
                <tr key={row.trace_id}>
                  <td className="whitespace-nowrap px-3 py-2">{new Date(row.started_at).toLocaleString()}</td>
                  <td className="px-3 py-2 font-mono" title={row.trace_id}>{row.trace_id.slice(0, 8)}</td>
                  <td className="px-3 py-2">{row.operation}</td>
                  <td className="px-3 py-2">{row.gateway ?? '—'}</td>
                  <td className="px-3 py-2">{row.combo ?? '—'}</td>
                  <td className="px-3 py-2">{row.http_status != null ? <StatusCodeBadge code={row.http_status} /> : '—'}</td>
                  <td className="px-3 py-2">{row.upstream_error_status != null ? <StatusCodeBadge code={row.upstream_error_status} /> : '—'}</td>
                  <td className="px-3 py-2">{row.outcome.replaceAll('_', ' ')}</td>
                  <td className="whitespace-nowrap px-3 py-2 tabular-nums">{formatDurationMs(row.latency_ms)}</td>
                </tr>
              ))}
              {!data.rows.length && <tr><td colSpan={9} className="p-6 text-center text-slate-500">No requests match these filters.</td></tr>}
            </tbody>
          </table>
        </div>
      )}
      {(offset > 0 || data?.more) && (
        <div className="flex gap-2 text-sm">
          <button type="button" disabled={offset === 0} onClick={() => setOffset(offset - 25)} className="rounded border border-slate-300 px-3 py-1 disabled:opacity-40 dark:border-slate-700">Previous</button>
          <button type="button" disabled={!data?.more} onClick={() => setOffset(offset + 25)} className="rounded border border-slate-300 px-3 py-1 disabled:opacity-40 dark:border-slate-700">Next</button>
        </div>
      )}
    </section>
  );
}
