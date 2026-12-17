import { DataTable } from '../../shared/ui/DataTable';
import { ExternalLink } from 'lucide-react';
import { Badge, StatusCodeBadge } from '../../components/Badges';
import { buildCaptureDetailHref, isModifiedEvent } from '../../lib/router';
import { formatBytes } from '../../shared/lib/format';
import type { CaptureSummary } from '../../types';

export function CapturesTable({
  items,
  loading,
  error,
  retry,
  onOpenCapture,
}: {
  items: CaptureSummary[];
  loading: boolean;
  error: Error | null;
  retry: () => void;
  onOpenCapture: (id: string) => void;
}) {
  return (
    <DataTable
      label="Captures"
      data={items}
      rowId={(item) => item.id}
      onOpen={(item) => onOpenCapture(item.id)}
      loading={loading}
      error={error ? 'Unable to load captures.' : undefined}
      retry={retry}
      empty={
        <div className="text-center space-y-2">
          <div className="text-sm font-medium text-slate-600 dark:text-slate-300">
            No captured traces matching these filters.
          </div>
          <p className="text-xs text-slate-400 max-w-md mx-auto">
            Capture is opt-in. Start a temporary <b>capture session</b>, configure{' '}
            <code className="font-mono">[capture]</code> rules in Settings, or send header{' '}
            <code className="font-mono">x-og-capture: 1</code> on debug requests.
          </p>
        </div>
      }
      columns={[
        {
          header: 'Time',
          className: 'text-slate-500 whitespace-nowrap font-mono',
          render: (item) => new Date(item.created_at).toLocaleString(),
        },
        {
          header: 'Type',
          className: 'font-mono whitespace-nowrap',
          render: (item) => (
            <>
              <Badge tone="neutral">{item.traffic_type || 'chat'}</Badge>
              {item.split_parent_id && (
                <Badge tone="purple" className="ml-1">
                  child
                </Badge>
              )}
            </>
          ),
        },
        {
          header: 'Gateway / Combo',
          className: 'font-mono',
          render: (item) => (
            <>
              <span className="text-slate-400">{item.gateway}</span>
              <span className="text-slate-400"> / </span>
              <span className="font-semibold text-slate-900 dark:text-white">{item.combo}</span>
              {item.truncated && (
                <Badge tone="amber" className="ml-1.5">
                  truncated
                </Badge>
              )}
            </>
          ),
        },
        {
          header: 'Virtual Key',
          className: 'font-mono text-slate-500',
          render: (item) => item.virtual_key_id || 'master/anon',
        },
        {
          header: 'Status',
          render: (item) => (
            <>
              <StatusCodeBadge code={item.status} />
            </>
          ),
        },
        {
          header: 'Attempts / Fallbacks',
          className: 'font-mono',
          render: (item) => (
            <>
              <span>{item.attempt_count}</span>
              {item.fallback_count > 0 && (
                <Badge tone="amber" className="ml-1.5">
                  +{item.fallback_count} fb
                </Badge>
              )}
            </>
          ),
        },
        {
          header: 'Size',
          align: 'right',
          className: 'tabular-nums text-slate-500',
          render: (item) => formatBytes(item.size_bytes),
        },
        {
          header: 'Latency',
          align: 'right',
          className: 'tabular-nums',
          render: (item) => <>{item.latency_ms.toFixed(0)} ms</>,
        },
        {
          header: 'Open',
          align: 'right',
          render: (item) => (
            <>
              <a
                aria-label={'Inspect capture ' + item.id}
                href={buildCaptureDetailHref(item.id)}
                onClick={(e) => {
                  if (isModifiedEvent(e)) return;
                  e.preventDefault();
                  onOpenCapture(item.id);
                }}
                className="inline-flex items-center gap-1 px-2 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-[#1155CB]"
              >
                Inspect <ExternalLink className="w-3 h-3" />
              </a>
            </>
          ),
        },
      ]}
    />
  );
}
