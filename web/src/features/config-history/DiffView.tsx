import { cn } from '../../shared/lib/cn';
import { diffJson, type DiffEntry } from './diffJson';
import { formatValue } from './format';

const KIND: Record<DiffEntry['kind'], { sign: string; row: string }> = {
  added: { sign: '+', row: 'bg-emerald-50 text-emerald-800 dark:bg-emerald-950/40 dark:text-emerald-300' },
  removed: { sign: '-', row: 'bg-red-50 text-red-800 dark:bg-red-950/40 dark:text-red-300' },
  changed: { sign: '~', row: 'bg-amber-50 text-amber-800 dark:bg-amber-950/40 dark:text-amber-300' },
};

export function DiffView({ before, after }: { before: unknown; after: unknown }) {
  const entries = diffJson(before, after);
  if (entries.length === 0) {
    return <p className="text-xs text-slate-500">No differences.</p>;
  }
  return (
    <ul aria-label="Configuration differences" className="space-y-1 font-mono text-xs">
      {entries.map((e) => (
        <li key={`${e.kind}:${e.path}`} className={cn('rounded px-2 py-1 break-all', KIND[e.kind].row)}>
          <span className="font-semibold">
            {KIND[e.kind].sign} {e.path || '(root)'}
          </span>
          {e.kind === 'changed' && (
            <div>
              <span className="opacity-70">{formatValue(e.before)}</span>
              {' → '}
              {formatValue(e.after)}
            </div>
          )}
          {e.kind === 'added' && <div>{formatValue(e.after)}</div>}
          {e.kind === 'removed' && <div className="opacity-70">{formatValue(e.before)}</div>}
        </li>
      ))}
    </ul>
  );
}
