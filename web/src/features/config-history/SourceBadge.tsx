import { AlertTriangle } from 'lucide-react';
import { Badge } from '../../components/Badges';
import type { ConfigSourceStatus } from '../../lib/api';

export function SourceBadge({ status }: { status: ConfigSourceStatus }) {
  return (
    <span className="inline-flex flex-wrap items-center gap-1.5">
      <Badge tone={status.source === 'postgres' ? 'blue' : 'neutral'}>
        {status.source === 'postgres' ? 'postgres' : 'file'}
      </Badge>
      {status.source === 'postgres' && (
        <Badge tone={status.healthy ? 'emerald' : 'red'}>
          {status.healthy ? 'healthy' : 'unreachable'}
        </Badge>
      )}
      {status.from_lkg && (
        <Badge tone="amber">
          <AlertTriangle className="size-3" aria-hidden />
          running from last-known-good
        </Badge>
      )}
    </span>
  );
}
