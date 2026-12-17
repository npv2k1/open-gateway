import { DataTable } from '../../shared/ui/DataTable';
import { Camera } from 'lucide-react';
import { Badge, FormatBadge, StatusCodeBadge } from '../../components/Badges';
import { groupSplitRows } from '../../lib/splitLogs';
import { buildCaptureDetailHref, isModifiedEvent } from '../../lib/router';
import { formatTokens } from '../../shared/lib/format';
import type { UsageLogRow } from '../../types';

export function UsageLogsTable({
  rows,
  loading,
  error,
  retry,
  onOpen,
}: {
  rows: UsageLogRow[];
  loading: boolean;
  error: Error | null;
  retry: () => void;
  onOpen: (row: UsageLogRow) => void;
}) {
  return (
    <DataTable
      label="Usage logs"
      data={groupSplitRows(rows)}
      rowId={(r) => String(r.id)}
      onOpen={onOpen}
      loading={loading}
      error={error ? 'Unable to load usage logs.' : undefined}
      retry={retry}
      empty="No requests match the current filters."
      columns={[
        {
          header: 'Timestamp',
          className: 'text-slate-400 whitespace-nowrap',
          render: (r) => (
            <>
              <button
                type="button"
                className="text-kong-blue underline-offset-2 hover:underline dark:text-blue-300"
                aria-label={'Inspect request ' + r.request_id}
                onClick={() => onOpen(r)}
              >
                {new Date(r.timestamp).toISOString().replace('T', ' ').slice(0, 19)} UTC
              </button>
            </>
          ),
        },
        {
          header: 'Ingress',
          render: (r) => (
            <>
              <FormatBadge format={r.ingress_format} />
            </>
          ),
        },
        {
          header: 'Requested → Resolved',
          className: 'font-mono',
          render: (r) => (
            <>
              {(r.split_parent_id || r.repair_of) && (
                <span className="ml-3 mr-1 text-slate-400" title={r.split_parent_id || r.repair_of}>
                  ↳
                </span>
              )}
              <span className="font-medium">{r.requested_model}</span>
              <span className="text-slate-400"> → </span>
              <span className="text-slate-600 dark:text-slate-300">
                {r.resolved_provider}/{r.resolved_model}
              </span>
              {r.upstream_key_label && (
                <Badge tone="cyan" className="ml-1.5">
                  {r.upstream_key_label}
                </Badge>
              )}
              {r.fallback_count > 0 && (
                <Badge tone="amber" className="ml-1.5">
                  +{r.fallback_count} fb
                </Badge>
              )}
            </>
          ),
        },
        {
          header: 'Account',
          className: 'text-slate-500',
          render: (r) => r.virtual_key_name || 'master/anon',
        },
        {
          header: 'Status',
          render: (r) => (
            <>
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
                    className="inline-flex items-center px-1.5 py-0.5 rounded bg-rose-50 dark:bg-rose-950/40 text-rose-600 dark:text-rose-300 border border-rose-200 dark:border-rose-800/60 hover:border-rose-400"
                  >
                    <Camera className="w-2.5 h-2.5" />
                  </a>
                )}
              </div>
            </>
          ),
        },
        {
          header: 'Tokens',
          align: 'right',
          className: 'tabular-nums',
          render: (r) => formatTokens(r.reported_total_tokens ?? r.total_tokens),
        },
        {
          header: 'Cache read / write',
          align: 'right',
          className: 'whitespace-nowrap tabular-nums',
          render: (r) => (
            <>
              {formatTokens(r.prompt_cache?.cache_read_input_tokens)} /{' '}
              {formatTokens(r.prompt_cache?.cache_write_input_tokens)}
            </>
          ),
        },
        {
          header: 'Cost',
          align: 'right',
          className: 'tabular-nums',
          render: (r) => <>${r.cost_usd.toFixed(5)}</>,
        },
        {
          header: 'Latency',
          align: 'right',
          className: 'tabular-nums',
          render: (r) => <>{r.latency_ms.toFixed(0)} ms</>,
        },
      ]}
    />
  );
}
