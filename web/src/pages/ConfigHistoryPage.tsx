import { useCallback, useEffect, useState } from 'react';
import { RotateCcw } from 'lucide-react';
import { Modal } from '../components/Drawer';
import {
  ConfigConflictError,
  getConfigRevision,
  getConfigSource,
  listConfigRevisions,
  notifyConfigChanged,
  rollbackConfigRevision,
  type ConfigSourceStatus,
  type RevisionDetail,
  type RevisionSummary,
} from '../lib/api';
import { DiffView } from '../features/config-history/DiffView';
import { RevisionList } from '../features/config-history/RevisionList';
import { SourceBadge } from '../features/config-history/SourceBadge';
import { revisionChanges } from '../features/config-history/format';
import { Button } from '../shared/ui/Button';
import { EmptyState, ErrorState, Skeleton } from '../shared/ui/Feedback';
import { Select, SelectItem } from '../shared/ui/Select';

export interface ConfigHistoryClient {
  getConfigSource: () => Promise<ConfigSourceStatus>;
  listConfigRevisions: (limit?: number) => Promise<RevisionSummary[]>;
  getConfigRevision: (rev: number) => Promise<RevisionDetail>;
  rollbackConfigRevision: (rev: number) => Promise<{ ok: boolean; revision: number }>;
}

const defaultClient: ConfigHistoryClient = {
  getConfigSource: () => getConfigSource(),
  listConfigRevisions: (limit) => listConfigRevisions(limit),
  getConfigRevision: (rev) => getConfigRevision(rev),
  rollbackConfigRevision,
};

const card =
  'rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-5 space-y-3';

interface Comparison {
  before: RevisionDetail | null;
  after: RevisionDetail;
}

export function ConfigHistoryPage({
  client = defaultClient,
  onToast,
}: {
  client?: ConfigHistoryClient;
  onToast?: (msg: string) => void;
}) {
  const [status, setStatus] = useState<ConfigSourceStatus | null>(null);
  const [revisions, setRevisions] = useState<RevisionSummary[]>([]);
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);
  const [selected, setSelected] = useState<number | null>(null);
  const [compare, setCompare] = useState(false);
  const [from, setFrom] = useState('');
  const [to, setTo] = useState('');
  const [view, setView] = useState<Comparison | null>(null);
  const [viewError, setViewError] = useState('');
  const [viewLoading, setViewLoading] = useState(false);
  const [confirmRev, setConfirmRev] = useState<number | null>(null);
  const [rollingBack, setRollingBack] = useState(false);
  const [rollbackError, setRollbackError] = useState('');

  const load = useCallback(async () => {
    setError('');
    try {
      const s = await client.getConfigSource();
      setStatus(s);
      if (s.source === 'postgres') {
        const list = await client.listConfigRevisions(50);
        setRevisions(list);
        setSelected((cur) => (cur !== null && list.some((r) => r.rev === cur) ? cur : (list[0]?.rev ?? null)));
      } else {
        setRevisions([]);
      }
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setLoading(false);
    }
  }, [client]);

  useEffect(() => {
    void load();
  }, [load]);

  // Fetch the snapshots needed for the current diff.
  useEffect(() => {
    let live = true;
    let beforeRev: number | null = null;
    let afterRev: number | null = null;
    if (compare) {
      if (from && to) {
        beforeRev = Number(from);
        afterRev = Number(to);
      }
    } else if (selected !== null) {
      afterRev = selected;
      const idx = revisions.findIndex((r) => r.rev === selected);
      beforeRev = idx >= 0 ? (revisions[idx + 1]?.rev ?? null) : null;
    }
    if (afterRev === null) {
      setView(null);
      return;
    }
    setViewLoading(true);
    setViewError('');
    Promise.all([
      beforeRev === null ? Promise.resolve(null) : client.getConfigRevision(beforeRev),
      client.getConfigRevision(afterRev),
    ])
      .then(([before, after]) => live && setView({ before, after }))
      .catch((e) => {
        if (!live) return;
        setView(null);
        setViewError((e as Error).message);
      })
      .finally(() => live && setViewLoading(false));
    return () => {
      live = false;
    };
  }, [client, compare, from, to, selected, revisions]);

  const startCompare = () => {
    setCompare(true);
    setTo(String(selected ?? revisions[0]?.rev ?? ''));
    const idx = revisions.findIndex((r) => r.rev === selected);
    setFrom(String(revisions[idx + 1]?.rev ?? revisions[1]?.rev ?? ''));
  };

  const rollback = async () => {
    if (confirmRev === null) return;
    setRollingBack(true);
    setRollbackError('');
    try {
      const res = await client.rollbackConfigRevision(confirmRev);
      onToast?.(`Rolled back to revision ${confirmRev} as new revision ${res.revision}.`);
      setConfirmRev(null);
      notifyConfigChanged();
      await load();
      setSelected(res.revision);
      setCompare(false);
    } catch (e) {
      setRollbackError(
        e instanceof ConfigConflictError
          ? 'Rollback needs OG_CONFIG_SOURCE=postgres.'
          : (e as Error).message,
      );
    } finally {
      setRollingBack(false);
    }
  };

  if (loading) return <Skeleton className="h-40" />;
  if (error && !status) return <ErrorState message={error} onRetry={() => void load()} />;

  if (status?.source !== 'postgres') {
    return (
      <div className={card}>
        {status && <SourceBadge status={status} />}
        <EmptyState title="Config history is not available in file mode">
          <p className="text-xs text-slate-500">
            Revisions are recorded only when the gateway reads its configuration from PostgreSQL.
            Set <code className="font-mono">OG_CONFIG_SOURCE=postgres</code> (and{' '}
            <code className="font-mono">OG_DATABASE_URL</code>) and restart the gateway.
          </p>
        </EmptyState>
      </div>
    );
  }

  const selectedDetail = !compare ? view?.after : null;
  const changes = selectedDetail ? revisionChanges(selectedDetail) : [];

  return (
    <div className="space-y-4">
      <div className={card}>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h2 className="text-sm font-semibold">Config Source</h2>
            <p className="text-xs text-slate-500">Current revision #{status.revision}</p>
          </div>
          <SourceBadge status={status} />
        </div>
        {status.from_lkg && (
          <p role="alert" className="text-xs text-amber-700 dark:text-amber-300">
            The database is unreachable, so the gateway is running the last-known-good config
            from disk. Changes made now cannot be saved until the database is back.
          </p>
        )}
        {status.detail && <p className="text-xs text-slate-500">{status.detail}</p>}
      </div>

      <div className={card}>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 className="text-sm font-semibold">Revisions</h2>
          <Button
            variant="secondary"
            size="sm"
            disabled={revisions.length < 2}
            onClick={() => (compare ? setCompare(false) : startCompare())}
          >
            {compare ? 'Back to revision view' : 'Compare two revisions'}
          </Button>
        </div>
        {revisions.length === 0 ? (
          <EmptyState title="No revisions yet" />
        ) : (
          <RevisionList
            revisions={revisions}
            selected={compare ? null : selected}
            current={status.revision}
            onSelect={(rev) => {
              setCompare(false);
              setSelected(rev);
            }}
          />
        )}
      </div>

      {compare && (
        <div className={card}>
          <div className="flex flex-wrap items-center gap-2 text-xs">
            <span>From</span>
            <Select aria-label="From revision" value={from} onValueChange={setFrom}>
              {revisions.map((r) => (
                <SelectItem key={r.rev} value={String(r.rev)}>
                  #{r.rev}
                </SelectItem>
              ))}
            </Select>
            <span>to</span>
            <Select aria-label="To revision" value={to} onValueChange={setTo}>
              {revisions.map((r) => (
                <SelectItem key={r.rev} value={String(r.rev)}>
                  #{r.rev}
                </SelectItem>
              ))}
            </Select>
          </div>
        </div>
      )}

      {(selected !== null || compare) && (
        <div className={card}>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h2 className="text-sm font-semibold">
              {compare
                ? `Diff #${from} → #${to}`
                : `Revision #${selected}${view?.before ? ` vs #${view.before.rev}` : ''}`}
            </h2>
            {!compare && selected !== null && (
              <Button
                variant="secondary"
                size="sm"
                disabled={selected === status.revision}
                onClick={() => {
                  setRollbackError('');
                  setConfirmRev(selected);
                }}
              >
                <RotateCcw className="size-3.5" aria-hidden />
                Rollback
              </Button>
            )}
          </div>
          {changes.length > 0 && (
            <ul aria-label="Changes" className="flex flex-wrap gap-1.5 text-xs">
              {changes.map((c, i) => (
                <li
                  key={`${c.kind}:${c.name}:${i}`}
                  className="rounded border border-slate-200 dark:border-slate-700 px-1.5 py-0.5 font-mono"
                >
                  {c.op} {c.kind}/{c.name}
                </li>
              ))}
            </ul>
          )}
          {viewError && <ErrorState message={viewError} />}
          {viewLoading && !view && <Skeleton className="h-20" />}
          {view && !viewError && (
            <>
              {!compare && !view.before && (
                <p className="text-xs text-slate-500">
                  This is the oldest revision, so everything is shown as added.
                </p>
              )}
              <DiffView before={view.before?.snapshot ?? {}} after={view.after.snapshot} />
            </>
          )}
        </div>
      )}

      <Modal
        open={confirmRev !== null}
        title={`Rollback to revision ${confirmRev ?? ''}`}
        onClose={() => !rollingBack && setConfirmRev(null)}
        footer={
          <>
            <Button variant="secondary" size="sm" disabled={rollingBack} onClick={() => setConfirmRev(null)}>
              Cancel
            </Button>
            <Button size="sm" loading={rollingBack} onClick={() => void rollback()}>
              Rollback
            </Button>
          </>
        }
      >
        <p className="text-sm">Tạo revision mới có nội dung giống revision {confirmRev}.</p>
        {rollbackError && (
          <p role="alert" className="mt-2 text-xs text-red-600">
            {rollbackError}
          </p>
        )}
      </Modal>
    </div>
  );
}
