import { useState, type FormEvent } from 'react';
import { useQuery } from '@tanstack/react-query';
import { ArrowLeft } from 'lucide-react';
import { api } from '../lib/api';
import { Select, SelectItem } from '../shared/ui/Select';
import { formatDurationMs } from '../shared/lib/format';
import { Badge, StatusCodeBadge } from '../components/Badges';
import { Drawer } from '../components/Drawer';
import { RequestTimeline } from '../components/RequestTimeline';
import { traceLogParams, traceLogRange, traceStatusQuery, type TraceLogRow } from '../lib/traceLogs';

const inputStyle = 'w-full min-w-0 rounded-md border border-slate-200 bg-white px-2 py-1.5 dark:border-slate-700 dark:bg-slate-900';
const actionStyle = 'rounded-md border border-slate-200 px-3 py-1.5 hover:border-blue-500 disabled:opacity-40 dark:border-slate-700';
const textFilters = {
  gateway: 'Gateway',
  combo: 'Combo',
  provider: 'Tried provider',
  upstream_key: 'Tried key',
  error_type: 'Error type',
  send_status: 'Upstream HTTP',
} as const;
const errorTypes = ['rate_limit', 'auth', 'client_4xx', 'server_5xx', 'timeout', 'transport_error', 'stream_error', 'invalid_json'];

export function FlowLogsPage({
  query, onClear, onFilter,
}: {
  query: Record<string, string>;
  onClear?: () => void;
  onFilter: (query: Record<string, string>) => void;
}) {
  const [offset, setOffset] = useState(0);
  const [selected, setSelected] = useState<TraceLogRow | null>(null);
  const [draft, setDraft] = useState(query);
  const [window, setWindow] = useState('fixed');
  const params = traceLogParams(query, offset);
  const { data, error, isPending, refetch } = useQuery({
    queryKey: ['flow-logs', params.toString()],
    queryFn: ({ signal }) => api.getFlowLogs(params, signal),
  });
  const currentRange = query.from && query.to
    ? `${new Date(Number(query.from) * 1000).toLocaleString()} – ${new Date(Number(query.to) * 1000).toLocaleString()}`
    : 'All time';

  function apply(event: FormEvent) {
    event.preventDefault();
    const values: Record<string, string> = { ...draft, tab: 'flow' };
    if (window === 'all') {
      delete values.from;
      delete values.to;
    } else if (window !== 'fixed') {
      Object.assign(values, traceLogRange(Number(window)));
    }
    const next = traceLogParams(values);
    next.delete('offset');
    onFilter({ ...Object.fromEntries(next), tab: 'flow' });
  }

  function change(field: string, value: string) {
    setDraft((previous) => ({ ...previous, [field]: value }));
  }

  return (
    <section className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex flex-wrap items-center gap-3">
          {onClear && <button type="button" className="inline-flex items-center gap-1.5 text-sm text-blue-600 dark:text-blue-400" onClick={onClear}>
            <ArrowLeft size={15} /> Usage & Logs
          </button>}
          <h1 className="text-xl font-semibold">Request logs</h1>
          <span className="text-xs text-slate-500">{currentRange}</span>
        </div>
        <button type="button" className={`${actionStyle} text-xs`} onClick={() => void refetch()}>Refresh</button>
      </div>

      <form onSubmit={apply} className="space-y-3 rounded-xl border border-slate-200 bg-white p-3 text-xs dark:border-slate-800 dark:bg-[#111827]">
        <div className="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-7">
          {Object.entries(textFilters).map(([name, label]) => (
            <label key={name} className="space-y-1">
              <span>{label}</span>
              <input className={inputStyle} value={draft[name] ?? ''}
                onChange={(event) => change(name, event.target.value)}
                list={name === 'error_type' ? 'trace-error-types' : undefined}
                {...(name === 'send_status' ? { type: 'number', min: 100, max: 599 } : {})} />
            </label>
          ))}
          <datalist id="trace-error-types">{errorTypes.map((kind) => <option key={kind} value={kind} />)}</datalist>
          <label className="space-y-1">
            <span>Time window</span>
            <Select aria-label="Time window" className={inputStyle} value={window} onValueChange={setWindow}>
              <SelectItem value="fixed">Keep current range</SelectItem>
              <SelectItem value="1">Last hour</SelectItem>
              <SelectItem value="24">Last 24 hours</SelectItem>
              <SelectItem value="168">Last 7 days</SelectItem>
              <SelectItem value="720">Last 30 days</SelectItem>
              <SelectItem value="all">All time</SelectItem>
            </Select>
          </label>
        </div>
        <div className="flex flex-wrap items-center gap-3">
          <label className="inline-flex items-center gap-1.5">
            <input type="checkbox" checked={draft.fallback === 'true'}
              onChange={(event) => change('fallback', event.target.checked ? 'true' : '')} /> Fallback / retry
          </label>
          <label className="inline-flex items-center gap-1.5">
            <input type="checkbox" checked={draft.blocked === 'true'}
              onChange={(event) => change('blocked', event.target.checked ? 'true' : '')} /> Blocked before upstream
          </label>
          <label className="inline-flex items-center gap-1.5">
            <input type="checkbox" checked={draft.errors_only === 'true'}
              onChange={(event) => change('errors_only', event.target.checked ? 'true' : '')} /> Requests with errors
          </label>
          <label className="inline-flex items-center gap-1.5">
            <input type="checkbox" checked={draft.traced_only !== 'true'}
              onChange={(event) => change('traced_only', event.target.checked ? '' : 'true')} /> Include legacy
          </label>
          {draft.label && <button type="button" className={actionStyle} onClick={() => setDraft((current) => ({
            ...current, kind: '', label: '', depth: '', node_gateway: '', node_provider: '',
          }))}>Remove flow node · {draft.label}</button>}
          {draft.attempt_errors === 'true' && <button type="button" className={actionStyle}
            onClick={() => change('attempt_errors', '')}>Remove failed-attempt filter</button>}
          <button type="submit" className="rounded-md bg-blue-700 px-3 py-1.5 font-medium text-white hover:bg-blue-800">Apply filters</button>
          <button type="button" className={actionStyle} onClick={() => onFilter({ tab: 'flow', ...traceLogRange(1) })}>Reset</button>
        </div>
      </form>

      {isPending && <p role="status" className="text-sm text-slate-500">Loading requests…</p>}
      {error && <p role="alert" className="text-sm text-red-600">Failed to load requests: {error.message}</p>}
      {data && <>
        <dl className="grid grid-cols-2 gap-3 sm:grid-cols-4">
          {[
            ['Requests', data.counts.requests], ['Upstream sends', data.counts.sends],
            ['Skips', data.counts.skips], ['Legacy attempts', data.counts.legacy_attempts],
          ].map(([label, count]) => <div key={label} className="rounded-lg border border-slate-200 bg-white px-3 py-2 dark:border-slate-800 dark:bg-[#111827]">
            <dt className="text-xs text-slate-500">{label}</dt><dd className="font-semibold tabular-nums">{count.toLocaleString()}</dd>
          </div>)}
        </dl>
        {data.statuses.length > 0 && <div className="flex flex-wrap items-center gap-2 text-xs">
          <span className="text-slate-500">Upstream errors by status · requests</span>
          {data.statuses.map(({ status, requests }) => (
            <button type="button" key={status} className={`${actionStyle} tabular-nums`}
              onClick={() => onFilter(traceStatusQuery(query, status))}>
              {status}: {requests.toLocaleString()}
            </button>
          ))}
        </div>}
        <div className="overflow-x-auto rounded-xl border border-slate-200 bg-white dark:border-slate-800 dark:bg-[#111827]">
          <table className="min-w-full text-left text-xs">
            <thead className="border-b border-slate-200 bg-slate-50 text-slate-600 dark:border-slate-800 dark:bg-slate-900 dark:text-slate-300">
              <tr>{['Time', 'Request', 'Operation', 'Gateway', 'Combo', 'HTTP', 'Upstream error', 'Outcome', 'Latency'].map((label) => (
                <th key={label} scope="col" className="whitespace-nowrap px-3 py-2 font-semibold">{label}</th>
              ))}</tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
              {data.rows.map((row) => (
                <tr key={row.trace_id ?? row.request_id}>
                  <td className="whitespace-nowrap px-3 py-2">{row.started_at ? new Date(row.started_at).toLocaleString() : 'Unknown'}</td>
                  <td className="px-3 py-2">
                    <button type="button" className="font-mono text-blue-600 hover:underline dark:text-blue-400"
                      title={row.request_id ?? row.trace_id ?? undefined} onClick={() => setSelected(row)}>
                      {(row.request_id ?? row.trace_id)?.slice(0, 12) ?? 'Open timeline'}
                    </button>
                  </td>
                  <td className="px-3 py-2">{row.operation}</td>
                  <td className="px-3 py-2">{row.gateway ?? '—'}</td>
                  <td className="px-3 py-2">{row.combo ?? '—'}</td>
                  <td className="px-3 py-2">{row.http_status != null ? <StatusCodeBadge code={row.http_status} /> : '—'}</td>
                  <td className="px-3 py-2">{row.upstream_error_status != null ? <StatusCodeBadge code={row.upstream_error_status} /> : '—'}</td>
                  <td className="px-3 py-2">
                    {row.trace_id ? row.outcome.replaceAll('_', ' ') : <Badge tone="neutral">Legacy</Badge>}
                    {row.fallback && <span className="ml-1 text-amber-700 dark:text-amber-400">Fallback</span>}
                    {row.blocked && <span className="ml-1 text-red-700 dark:text-red-400">Blocked</span>}
                  </td>
                  <td className="whitespace-nowrap px-3 py-2 tabular-nums">{row.latency_ms == null ? '—' : formatDurationMs(row.latency_ms)}</td>
                </tr>
              ))}
              {!data.rows.length && <tr><td colSpan={9} className="p-6 text-center text-slate-500">No requests match these filters.</td></tr>}
            </tbody>
          </table>
        </div>
        {(offset > 0 || data.more) && (
          <div className="flex items-center gap-2 text-xs">
            <button type="button" disabled={offset === 0} onClick={() => setOffset(offset - 25)} className={actionStyle}>Previous</button>
            <span>{offset + 1}–{offset + data.rows.length} of {data.counts.requests.toLocaleString()}</span>
            <button type="button" disabled={!data.more} onClick={() => setOffset(offset + 25)} className={actionStyle}>Next</button>
          </div>
        )}
      </>}
      <Drawer open={selected !== null} title="Request log detail"
        subtitle={selected?.request_id ?? selected?.trace_id ?? undefined} onClose={() => setSelected(null)}>
        {selected && <RequestTimeline traceId={selected.trace_id} requestId={selected.request_id} />}
      </Drawer>
    </section>
  );
}
