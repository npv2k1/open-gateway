import { Select, SelectItem } from '../shared/ui/Select';
import { useEffect, useState } from 'react';
import { AlertTriangle, CheckCircle2, HelpCircle, Pencil, RefreshCw } from 'lucide-react';
import { Badge } from '../components/Badges';
import { Modal } from '../components/Drawer';
import { api } from '../lib/api';
import type {
  ComboSloReport,
  ComboSloResponse,
  ComboSloStatus,
  ComboSloThreshold,
} from '../types';

const DEFAULT_KEY = '*';
const WINDOWS = [
  { label: '1h', hours: 1 },
  { label: '24h', hours: 24 },
  { label: '7d', hours: 168 },
  { label: '30d', hours: 720 },
];

const STATUS_META: Record<
  ComboSloStatus,
  { label: string; tone: 'emerald' | 'red' | 'neutral'; Icon: typeof CheckCircle2 }
> = {
  ok: { label: 'Within SLO', tone: 'emerald', Icon: CheckCircle2 },
  breach: { label: 'Breaching', tone: 'red', Icon: AlertTriangle },
  insufficient_data: { label: 'Not enough data', tone: 'neutral', Icon: HelpCircle },
};

const pct = (v: number | null) => (v == null ? '—' : `${v.toFixed(v === 100 || v === 0 ? 0 : 2)}%`);
const ms = (v: number | null) =>
  v == null ? '—' : v >= 1000 ? `${(v / 1000).toFixed(2)} s` : `${Math.round(v)} ms`;
const utc = (iso: string) => iso.replace('T', ' ').replace(/(\.\d+)?\+00:00$/, ' UTC');

function StatusBadge({ status }: { status: ComboSloStatus }) {
  const { label, tone, Icon } = STATUS_META[status];
  return (
    <Badge tone={tone}>
      <Icon className="w-3 h-3" aria-hidden />
      {label}
    </Badge>
  );
}

interface EditTarget {
  combo: string;
  title: string;
  current: ComboSloThreshold;
  hasOverride: boolean;
}

function ThresholdModal({
  target,
  onClose,
  onSaved,
  onToast,
}: {
  target: EditTarget | null;
  onClose: () => void;
  onSaved: () => void;
  onToast: (msg: string) => void;
}) {
  const [success, setSuccess] = useState('');
  const [p95, setP95] = useState('');
  const [minSamples, setMinSamples] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!target) return;
    setSuccess(String(target.current.success_target_pct));
    setP95(target.current.p95_target_ms == null ? '' : String(target.current.p95_target_ms));
    setMinSamples(String(target.current.min_samples));
    setError('');
  }, [target]);

  if (!target) return null;
  const isDefault = target.combo === DEFAULT_KEY;

  const save = async () => {
    const s = Number(success);
    const p = p95.trim() === '' ? null : Number(p95);
    const m = Number(minSamples);
    if (!Number.isFinite(s) || s < 0 || s > 100) return setError('Success target must be between 0 and 100.');
    if (p !== null && (!Number.isFinite(p) || p <= 0)) return setError('p95 target must be a positive number, or empty to skip.');
    if (!Number.isInteger(m) || m < 1) return setError('Minimum samples must be a whole number of at least 1.');
    setBusy(true);
    try {
      await api.saveComboSloThreshold(target.combo, { success_target_pct: s, p95_target_ms: p, min_samples: m });
      onToast(`Saved SLO threshold for ${isDefault ? 'all combos' : target.combo}`);
      onSaved();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const reset = async () => {
    setBusy(true);
    try {
      await api.deleteComboSloThreshold(target.combo);
      onToast(isDefault ? 'Default threshold reset to built-in values' : `${target.combo} now uses the default threshold`);
      onSaved();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const input =
    'mt-1 w-full px-2.5 py-1.5 text-sm rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900 tabular-nums';
  return (
    <Modal
      open
      title={target.title}
      onClose={() => !busy && onClose()}
      footer={
        <>
          {target.hasOverride && (
            <button
              disabled={busy}
              onClick={reset}
              className="mr-auto px-3 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700 disabled:opacity-50"
            >
              {isDefault ? 'Reset to built-in' : 'Use default'}
            </button>
          )}
          <button
            disabled={busy}
            onClick={onClose}
            className="px-3 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700 disabled:opacity-50"
          >
            Cancel
          </button>
          <button
            disabled={busy}
            onClick={save}
            className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white disabled:opacity-50"
          >
            {busy ? 'Saving…' : 'Save threshold'}
          </button>
        </>
      }
    >
      <div className="space-y-3 text-sm">
        {isDefault ? (
          <p className="text-xs text-slate-500">Applies to every combo without its own threshold.</p>
        ) : !target.hasOverride ? (
          <p className="text-xs text-slate-500">This combo uses the default threshold. Saving creates its own.</p>
        ) : null}
        <label className="block">
          <span className="text-xs font-medium">Success rate target (%)</span>
          <input className={input} type="number" min={0} max={100} step="0.1" value={success} onChange={(e) => setSuccess(e.target.value)} />
        </label>
        <label className="block">
          <span className="text-xs font-medium">p95 latency target (ms)</span>
          <input className={input} type="number" min={1} step="1" placeholder="Not checked" value={p95} onChange={(e) => setP95(e.target.value)} />
          <span className="text-[11px] text-slate-500">Leave empty to judge success rate only.</span>
        </label>
        <label className="block">
          <span className="text-xs font-medium">Minimum samples for a verdict</span>
          <input className={input} type="number" min={1} step="1" value={minSamples} onChange={(e) => setMinSamples(e.target.value)} />
          <span className="text-[11px] text-slate-500">Fewer requests in the window show “Not enough data”.</span>
        </label>
        {error && <p role="alert" className="text-xs text-red-600 dark:text-red-400">{error}</p>}
      </div>
    </Modal>
  );
}

export function ComboSloPage({ onToast }: { onToast: (msg: string) => void }) {
  const [hours, setHours] = useState<number | null>(24);
  const [fromUtc, setFromUtc] = useState('');
  const [toUtc, setToUtc] = useState('');
  const [combo, setCombo] = useState('');
  const [comboOptions, setComboOptions] = useState<string[]>([]);
  const [data, setData] = useState<ComboSloResponse | null>(null);
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(false);
  const [reloadTick, setReloadTick] = useState(0);
  const [editing, setEditing] = useState<EditTarget | null>(null);

  const custom = hours === null;

  useEffect(() => {
    if (custom && (!fromUtc || !toUtc)) return;
    const controller = new AbortController();
    setLoading(true);
    // datetime-local values carry no zone; the gateway reads them as UTC.
    api
      .getComboSlo(custom ? { from: fromUtc, to: toUtc, combo } : { hours: hours ?? 24, combo }, controller.signal)
      .then((res) => {
        setData(res);
        setError('');
        if (!combo) setComboOptions(res.combos.map((c) => c.combo));
      })
      .catch((e: Error) => {
        if (!controller.signal.aborted) setError(e.message);
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, [hours, fromUtc, toUtc, combo, custom, reloadTick]);

  const rows = data?.combos ?? [];
  const counts = rows.reduce(
    (acc, r) => ({ ...acc, [r.status]: acc[r.status] + 1 }),
    { ok: 0, breach: 0, insufficient_data: 0 } as Record<ComboSloStatus, number>,
  );
  const ordered = [...rows].sort((a, b) => {
    const rank = { breach: 0, ok: 1, insufficient_data: 2 } as const;
    return rank[a.status] - rank[b.status] || a.combo.localeCompare(b.combo);
  });

  const editRow = (r: ComboSloReport) =>
    setEditing({
      combo: r.combo,
      title: `SLO threshold · ${r.combo}`,
      current: r.threshold,
      hasOverride: r.threshold.source === 'combo',
    });
  const editDefault = () =>
    data &&
    setEditing({
      combo: DEFAULT_KEY,
      title: 'Default SLO threshold',
      current: data.default_threshold,
      hasOverride: data.default_threshold.updated_at != null,
    });

  const card = 'rounded-xl border border-slate-200 bg-white dark:border-slate-800 dark:bg-[#111827]';
  const btn = (active: boolean) =>
    `px-3 py-1.5 rounded-lg text-xs font-medium border ${
      active ? 'bg-[#1155CB] text-white border-[#1155CB]' : 'bg-white dark:bg-[#111827] border-slate-200 dark:border-slate-800'
    }`;
  const field = 'px-2 py-1 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900';

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h2 className="text-base font-semibold">Combo SLO</h2>
          <p className="text-xs text-slate-500">
            Success rate and p95 latency per combo, measured on each request’s final outcome. A fallback that
            recovers is a success.
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {WINDOWS.map((w) => (
            <button key={w.hours} onClick={() => setHours(w.hours)} className={btn(hours === w.hours)}>
              {w.label}
            </button>
          ))}
          <button onClick={() => setHours(null)} className={btn(custom)}>
            Custom
          </button>
          <label className="flex items-center gap-1 text-xs text-slate-500">
            <span className="sr-only">Combo</span>
            <Select value={combo} onValueChange={setCombo} className="text-xs">
              <SelectItem value="">All combos</SelectItem>
              {comboOptions.map((c) => (
                <SelectItem key={c} value={c}>
                  {c}
                </SelectItem>
              ))}
            </Select>
          </label>
          <button
            onClick={() => setReloadTick((t) => t + 1)}
            className="p-1.5 rounded-lg border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] hover:border-[#1155CB]"
            title="Refresh"
            aria-label="Refresh"
          >
            <RefreshCw className={`w-4 h-4 ${loading ? 'animate-spin' : ''}`} />
          </button>
        </div>
      </div>

      {custom && (
        <div className="flex flex-wrap items-center gap-3">
          <label className="flex items-center gap-1 text-xs text-slate-500">
            From (UTC)
            <input type="datetime-local" value={fromUtc} onChange={(e) => setFromUtc(e.target.value)} className={field} />
          </label>
          <label className="flex items-center gap-1 text-xs text-slate-500">
            To (UTC)
            <input type="datetime-local" value={toUtc} onChange={(e) => setToUtc(e.target.value)} className={field} />
          </label>
          {(!fromUtc || !toUtc) && <span className="text-xs text-slate-500">Pick both bounds to load the report.</span>}
        </div>
      )}

      {error && (
        <p role="alert" className="text-sm text-red-600 dark:text-red-400">
          Could not load the SLO report. {error}
        </p>
      )}

      {data && (
        <>
          <dl className="grid grid-cols-2 lg:grid-cols-4 gap-3">
            {(['breach', 'ok', 'insufficient_data'] as ComboSloStatus[]).map((s) => (
              <div key={s} className={`px-4 py-3 ${card}`}>
                <dt className="text-xs text-slate-500">{STATUS_META[s].label}</dt>
                <dd
                  className={`mt-1 text-base font-semibold tabular-nums ${
                    s === 'breach' && counts.breach > 0 ? 'text-red-600 dark:text-red-400' : ''
                  }`}
                >
                  {counts[s]}
                </dd>
              </div>
            ))}
            <div className={`px-4 py-3 ${card}`}>
              <dt className="text-xs text-slate-500 flex items-center justify-between gap-2">
                Default threshold
                <button onClick={editDefault} className="text-[#1155CB] dark:text-blue-300 inline-flex items-center gap-1">
                  <Pencil className="w-3 h-3" aria-hidden /> Edit
                </button>
              </dt>
              <dd className="mt-1 text-sm font-semibold tabular-nums">
                ≥ {data.default_threshold.success_target_pct}% ·{' '}
                {data.default_threshold.p95_target_ms == null ? 'p95 not checked' : `p95 ≤ ${ms(data.default_threshold.p95_target_ms)}`}
              </dd>
              <dd className="mt-0.5 text-[11px] text-slate-400 tabular-nums">
                min {data.default_threshold.min_samples} samples
              </dd>
            </div>
          </dl>

          <p className="text-xs text-slate-500 tabular-nums">
            Window: {utc(data.from)} → {utc(data.to)}
          </p>

          <div className={`${card} overflow-x-auto`}>
            {ordered.length === 0 ? (
              <p className="p-6 text-sm text-slate-500">No combos are configured. Add one under Models &amp; Combos.</p>
            ) : (
              <table className="w-full text-left text-sm">
                <thead className="text-xs text-slate-500 border-b border-slate-200 dark:border-slate-800">
                  <tr>
                    {['Combo', 'Status', 'Success rate', 'p95 latency', 'Samples', 'Rescued by fallback', 'Threshold', ''].map(
                      (label, i) => (
                        <th key={i} scope="col" className="px-4 py-2.5 font-medium whitespace-nowrap">
                          {label}
                        </th>
                      ),
                    )}
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                  {ordered.map((r) => {
                    const t = r.threshold;
                    const rateMiss = r.breaches.includes('success_rate');
                    const p95Miss = r.breaches.includes('p95_latency');
                    return (
                      <tr key={r.combo}>
                        <td className="px-4 py-3 font-mono text-xs">{r.combo}</td>
                        <td className="px-4 py-3">
                          <StatusBadge status={r.status} />
                        </td>
                        <td className="px-4 py-3 tabular-nums whitespace-nowrap">
                          <span className={rateMiss ? 'text-red-600 dark:text-red-400 font-semibold' : ''}>
                            {pct(r.success_rate_pct)}
                          </span>
                          <span className="block text-[11px] text-slate-400">
                            target ≥ {t.success_target_pct}% · {r.failures} failed
                          </span>
                        </td>
                        <td className="px-4 py-3 tabular-nums whitespace-nowrap">
                          <span className={p95Miss ? 'text-red-600 dark:text-red-400 font-semibold' : ''}>
                            {ms(r.p95_latency_ms)}
                          </span>
                          <span className="block text-[11px] text-slate-400">
                            {t.p95_target_ms == null ? 'not checked' : `target ≤ ${ms(t.p95_target_ms)}`}
                          </span>
                        </td>
                        <td className="px-4 py-3 tabular-nums whitespace-nowrap">
                          {r.samples.toLocaleString()}
                          <span className="block text-[11px] text-slate-400">min {t.min_samples}</span>
                        </td>
                        <td className="px-4 py-3 tabular-nums">{r.fallback_successes.toLocaleString()}</td>
                        <td className="px-4 py-3">
                          <Badge tone={t.source === 'combo' ? 'blue' : 'neutral'}>
                            {t.source === 'combo' ? 'Own' : 'Default'}
                          </Badge>
                        </td>
                        <td className="px-4 py-3 text-right">
                          <button
                            onClick={() => editRow(r)}
                            className="inline-flex items-center gap-1 text-xs text-[#1155CB] dark:text-blue-300"
                            aria-label={`Edit threshold for ${r.combo}`}
                          >
                            <Pencil className="w-3 h-3" aria-hidden /> Edit
                          </button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            )}
          </div>

          <details className={`${card} px-4 py-3 text-xs text-slate-600 dark:text-slate-400`}>
            <summary className="cursor-pointer font-medium text-slate-700 dark:text-slate-300">How this is measured</summary>
            <ul className="mt-2 space-y-1 list-disc pl-5">
              <li>{data.method.sample}</li>
              <li>{data.method.success}</li>
              <li>{data.method.combo}</li>
              <li>{data.method.p95}</li>
              <li>{data.method.window}</li>
            </ul>
          </details>
        </>
      )}

      <ThresholdModal
        target={editing}
        onClose={() => setEditing(null)}
        onSaved={() => {
          setEditing(null);
          setReloadTick((t) => t + 1);
        }}
        onToast={onToast}
      />
    </div>
  );
}
