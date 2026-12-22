import type { RevisionSummary } from '../../lib/api';
import { cn } from '../../shared/lib/cn';
import { changeCount, formatTime } from './format';

export function RevisionList({
  revisions,
  selected,
  current,
  onSelect,
}: {
  revisions: RevisionSummary[];
  selected: number | null;
  current?: number;
  onSelect: (rev: number) => void;
}) {
  return (
    <div className="overflow-x-auto" role="region" aria-label="Config revisions" tabIndex={0}>
      <table className="w-full text-xs">
        <thead className="border-b border-divider bg-row-hover text-muted-text">
          <tr>
            {['Rev', 'Time', 'Actor', 'Reason', 'Changes'].map((h) => (
              <th key={h} scope="col" className="px-3 py-2 text-left font-medium whitespace-nowrap">
                {h}
              </th>
            ))}
          </tr>
        </thead>
        <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
          {revisions.map((r) => (
            <tr
              key={r.rev}
              aria-selected={selected === r.rev}
              className={cn(
                'cursor-pointer hover:bg-row-hover',
                selected === r.rev && 'bg-blue-50 dark:bg-blue-950/30',
              )}
              onClick={() => onSelect(r.rev)}
            >
              <td className="px-3 py-2 font-mono">
                <button
                  type="button"
                  className="font-semibold text-action-text hover:underline"
                  onClick={() => onSelect(r.rev)}
                >
                  #{r.rev}
                </button>
                {r.rev === current && <span className="ml-1 text-emerald-600">current</span>}
              </td>
              <td className="px-3 py-2 whitespace-nowrap">{formatTime(r.created_at)}</td>
              <td className="px-3 py-2">{r.actor}</td>
              <td className="px-3 py-2 text-slate-500">{r.reason || '—'}</td>
              <td className="px-3 py-2 tabular-nums">{changeCount(r)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
