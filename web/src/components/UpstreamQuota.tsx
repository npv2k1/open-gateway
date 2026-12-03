import { useState } from 'react';
import { api } from '../lib/api';
import type { ProviderKeyHealthSnapshot, UpstreamCounter, UpstreamKeyLimits } from '../types';

const counters: { key: UpstreamCounter; label: string; short: string }[] = [
  { key: 'rpm', label: 'Requests / minute', short: 'RPM' },
  { key: 'rpd', label: 'Requests / day (UTC)', short: 'RPD' },
  { key: 'tpm', label: 'Tokens / minute', short: 'TPM' },
  { key: 'tpd', label: 'Tokens / day (UTC)', short: 'TPD' },
  { key: 'ash', label: 'Audio seconds / hour', short: 'ASH' },
  { key: 'asd', label: 'Audio seconds / day (UTC)', short: 'ASD' },
  { key: 'max_tokens', label: 'Total tokens', short: 'MAX' },
  { key: 'max_budget_usd', label: 'Budget (USD)', short: 'USD' },
];

export function formatQuotaSummary(limits?: UpstreamKeyLimits): string {
  if (!limits) return '';
  return counters
    .filter(({ key }) => limits[key] != null)
    .map(({ key, short }) => `${Number(limits[key]).toLocaleString()} ${short}`)
    .join(' · ');
}

export function quotaKeyMatches(raw: string, health?: ProviderKeyHealthSnapshot) {
  if (!health?.quota_id) return false;
  const key = raw.trim();
  const characters = Array.from(key);
  const hint = key.startsWith('$') ? key : characters.length <= 8
    ? '••••'
    : `${characters.slice(0, 4).join('')}…${characters.slice(-4).join('')}`;
  return hint === health.key_hint;
}

export function UpstreamQuota({
  limits,
  onChange,
  health,
  onReset,
  onToast,
}: {
  limits?: UpstreamKeyLimits;
  onChange: (limits: UpstreamKeyLimits) => void;
  health?: ProviderKeyHealthSnapshot;
  onReset: () => void;
  onToast: (message: string) => void;
}) {
  const [pending, setPending] = useState<UpstreamCounter | null>(null);

  const reset = async (counter: UpstreamCounter) => {
    if (!health?.quota_id) return;
    setPending(counter);
    try {
      await api.resetUpstreamQuota(health.quota_id, counter);
      onReset();
    } catch (error) {
      onToast(error instanceof Error ? error.message : 'Unable to reset quota');
    } finally {
      setPending(null);
    }
  };

  const exhausted = health?.quota_counters?.filter((counter) => counter.exhausted) ?? [];
  const configuredSummary = formatQuotaSummary(limits);
  return (
    <details className="rounded border border-slate-200 p-2 text-left text-xs dark:border-slate-700">
      <summary className="cursor-pointer font-medium text-slate-600 dark:text-slate-300">
        Quotas
        {configuredSummary && (
          <span className="ml-1.5 font-normal text-slate-400">({configuredSummary})</span>
        )}
        {exhausted.length > 0 && <span className="text-amber-600"> · Limit reached</span>}
      </summary>
      <div className="mt-2 space-y-1.5">
        {counters.map(({ key, label }) => {
          const counter = health?.quota_counters?.find((entry) => entry.counter === key);
          return (
            <div key={key} className="flex flex-wrap items-center gap-2">
              <label className="flex min-w-48 flex-1 items-center justify-between gap-2">
                <span>{label}</span>
                <input
                  type="number"
                  min={0}
                  step={key === 'max_budget_usd' ? 'any' : 1}
                  placeholder="Unlimited"
                  value={limits?.[key] ?? ''}
                  onChange={(event) => {
                    const next = { ...limits };
                    const raw = event.target.value;
                    if (raw === '') {
                      delete next[key];
                    } else {
                      const value = Number(raw);
                      if (!Number.isFinite(value) || value < 0 || (key !== 'max_budget_usd' && !Number.isSafeInteger(value))) return;
                      next[key] = value;
                    }
                    onChange(next);
                  }}
                  className="w-24 rounded border border-slate-300 bg-white px-1.5 py-0.5 text-right dark:border-slate-700 dark:bg-slate-900"
                />
              </label>
              {counter && (
                <>
                  <span className={counter.exhausted ? 'text-amber-600' : 'text-slate-500'}>
                    {Number(counter.used.toPrecision(8))} / {counter.limit}
                  </span>
                  <button
                    type="button"
                    title={`Reset ${label}`}
                    disabled={pending !== null}
                    onClick={() => void reset(key)}
                    className="rounded border border-slate-200 px-1.5 py-0.5 dark:border-slate-700"
                  >
                    {pending === key ? 'Resetting…' : 'Reset'}
                  </button>
                </>
              )}
            </div>
          );
        })}
      </div>
    </details>
  );
}
