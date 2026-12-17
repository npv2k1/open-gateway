import { Select, SelectItem } from '../shared/ui/Select';
import { useEffect, useState } from 'react';
import { RefreshCw, Trash2 } from 'lucide-react';
import { api } from '../lib/api';
import type { ResponseCacheEntry, ResponseCacheStats } from '../types';

const panel = 'rounded-xl border border-slate-200 bg-white dark:border-slate-800 dark:bg-[#111827]';
const control = 'rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm dark:border-slate-700 dark:bg-slate-900';
const button = 'inline-flex items-center gap-1.5 rounded-lg border border-slate-300 px-3 py-1.5 text-sm font-medium hover:bg-slate-50 disabled:opacity-50 dark:border-slate-700 dark:hover:bg-slate-800';
const count = new Intl.NumberFormat();
const dollars = new Intl.NumberFormat(undefined, { style: 'currency', currency: 'USD', maximumFractionDigits: 6 });
const percent = new Intl.NumberFormat(undefined, { style: 'percent', maximumFractionDigits: 1 });
const date = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });
const scopeKey = (row: { gateway: string; combo: string }) => JSON.stringify([row.gateway, row.combo]);

export function ResponseCachePage({ onToast }: { onToast: (message: string) => void }) {
  const [stats, setStats] = useState<ResponseCacheStats[]>();
  const [entries, setEntries] = useState<ResponseCacheEntry[]>();
  const [scope, setScope] = useState('');
  const [query, setQuery] = useState('');
  const [period, setPeriod] = useState<'all' | 'last24h'>('all');
  const [revision, setRevision] = useState(0);
  const [busy, setBusy] = useState(false);
  const [statsError, setStatsError] = useState('');
  const [entriesError, setEntriesError] = useState('');
  const selectedScope = stats?.find((row) => scopeKey(row) === scope);
  const gateway = selectedScope?.gateway;
  const combo = selectedScope?.combo;

  useEffect(() => {
    const controller = new AbortController();
    setStatsError('');
    api.getResponseCacheStats(controller.signal).then(({ combos }) => {
      if (!controller.signal.aborted) setStats(combos);
    }).catch((error: Error) => {
      if (!controller.signal.aborted) setStatsError(error.message);
    });
    return () => controller.abort();
  }, [revision]);

  useEffect(() => {
    const controller = new AbortController();
    setEntries(undefined);
    setEntriesError('');
    api.getResponseCacheEntries({ gateway, combo, q: query.trim(), limit: 100 }, controller.signal)
      .then(({ entries }) => {
        if (!controller.signal.aborted) setEntries(entries);
      }).catch((error: Error) => {
        if (!controller.signal.aborted) setEntriesError(error.message);
      });
    return () => controller.abort();
  }, [gateway, combo, query, revision]);

  const totals = (stats ?? []).reduce((total, row) => {
    const counters = period === 'last24h' ? row.last_24h : row;
    return {
      entries: total.entries + row.entries,
      hits: total.hits + counters.hits,
      misses: total.misses + counters.misses,
      tokens: total.tokens + counters.tokens_saved,
      savings: total.savings + counters.saved_cost_usd,
    };
  }, { entries: 0, hits: 0, misses: 0, tokens: 0, savings: 0 });
  const requests = totals.hits + totals.misses;
  const tiles = [
    ['Hit rate', percent.format(requests ? totals.hits / requests : 0)],
    ['Upstream cost saved', dollars.format(totals.savings)],
    ['Tokens saved', count.format(totals.tokens)],
    ['Active entries', count.format(totals.entries)],
  ];

  async function remove(key?: string, target?: { gateway: string; combo: string }) {
    const label = key ? 'this entry' : target ? `all entries for ${target.gateway}/${target.combo}` : 'all cache entries';
    if (!window.confirm(`Delete ${label}?`)) return;
    setBusy(true);
    try {
      const result = key ? await api.deleteResponseCacheEntry(key) : await api.purgeResponseCache(target ?? {});
      onToast(`Deleted ${count.format(result.deleted)} cache entries`);
      setRevision((current) => current + 1);
    } catch (error) {
      onToast(error instanceof Error ? error.message : 'Could not delete cache entries');
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="space-y-5">
      <header className="flex flex-wrap items-center justify-between gap-3">
        <h1 className="text-xl font-semibold">Response Cache</h1>
        <div className="flex flex-wrap gap-2">
          <Select aria-label="Statistics period" className={control} value={period} onValueChange={(nextValue) => setPeriod(nextValue === 'last24h' ? 'last24h' : 'all')}>
            <SelectItem value="all">All time</SelectItem>
            <SelectItem value="last24h">Last 24 hours</SelectItem>
          </Select>
          <button type="button" className={button} onClick={() => setRevision((current) => current + 1)}>
            <RefreshCw size={14} /> Refresh
          </button>
        </div>
      </header>

      {statsError && <p role="alert" className="text-sm text-red-700 dark:text-red-300">{statsError}</p>}
      <dl className="grid grid-cols-2 gap-3 xl:grid-cols-4">
        {tiles.map(([label, value]) => (
          <div className={`${panel} p-4`} key={label}>
            <dt className="text-xs font-medium text-slate-500 dark:text-slate-400">{label}</dt>
            <dd className="mt-1 text-xl font-semibold tabular-nums">{stats ? value : '—'}</dd>
          </div>
        ))}
      </dl>

      <section className={`${panel} overflow-hidden`}>
        <h2 className="border-b border-slate-200 px-4 py-3 text-sm font-semibold dark:border-slate-800">By combo</h2>
        {stats?.length ? (
          <div className="overflow-x-auto">
            <table className="w-full whitespace-nowrap text-left text-sm">
              <thead className="bg-slate-50 text-xs text-slate-600 dark:bg-slate-900 dark:text-slate-300">
                <tr>{['Gateway / combo', 'Entries', 'Hits', 'Misses', 'Hit rate', 'Tokens saved', 'Cost saved', ''].map((heading) =>
                  <th className="px-4 py-2" scope="col" key={heading}>{heading}</th>,
                )}</tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                {stats.map((row) => {
                  const counters = period === 'last24h' ? row.last_24h : row;
                  return (
                    <tr key={scopeKey(row)} className="tabular-nums">
                      <td className="px-4 py-2 font-medium">{row.gateway} / {row.combo}</td>
                      <td className="px-4 py-2">{count.format(row.entries)}</td>
                      <td className="px-4 py-2">{count.format(counters.hits)}</td>
                      <td className="px-4 py-2">{count.format(counters.misses)}</td>
                      <td className="px-4 py-2">{percent.format(counters.hit_rate)}</td>
                      <td className="px-4 py-2">{count.format(counters.tokens_saved)}</td>
                      <td className="px-4 py-2">{dollars.format(counters.saved_cost_usd)}</td>
                      <td className="px-4 py-2 text-right">
                        <button className={button} type="button" disabled={busy || !row.entries} onClick={() => void remove(undefined, { gateway: row.gateway, combo: row.combo })}>Purge</button>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        ) : <p className="p-4 text-sm text-slate-500">{stats ? 'No cache-enabled combos or cache activity.' : statsError ? 'Statistics unavailable.' : 'Loading statistics…'}</p>}
      </section>

      <section className={`${panel} overflow-hidden`}>
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-slate-200 p-4 dark:border-slate-800">
          <h2 className="text-sm font-semibold">Entries</h2>
          <div className="flex flex-wrap gap-2">
            <Select aria-label="Filter by combo" className={control} value={scope} onValueChange={setScope}>
              <SelectItem value="">All combos</SelectItem>
              {stats?.map((row) => <SelectItem key={scopeKey(row)} value={scopeKey(row)}>{row.gateway} / {row.combo}</SelectItem>)}
            </Select>
            <input aria-label="Search prompt previews" className={control} placeholder="Search prompt previews" value={query} onChange={(e) => setQuery(e.target.value)} />
            <button className={`${button} text-red-700 dark:text-red-300`} type="button" disabled={busy || !totals.entries} onClick={() => void remove()}>
              <Trash2 size={14} /> Purge all
            </button>
          </div>
        </div>
        {entriesError && <p role="alert" className="p-4 text-sm text-red-700 dark:text-red-300">{entriesError}</p>}
        {entries?.length ? (
          <>
            <ul className="divide-y divide-slate-100 dark:divide-slate-800">
              {entries.map((entry) => (
                <li key={entry.key} className="flex items-start justify-between gap-3 px-4 py-3">
                  <div className="min-w-0 space-y-1">
                    <p className="break-words text-sm font-medium">{entry.prompt_preview || 'Text preview unavailable'}</p>
                    <p className="text-xs text-slate-500 dark:text-slate-400">
                      {entry.gateway} / {entry.combo} · {count.format(entry.hits)} hits · Expires {date.format(entry.expires_at)}
                    </p>
                  </div>
                  <button className={button} type="button" disabled={busy} onClick={() => void remove(entry.key)}>Delete</button>
                </li>
              ))}
            </ul>
            {entries.length === 100 && <p className="px-4 py-2 text-xs text-slate-500">Showing the latest 100 matching entries.</p>}
          </>
        ) : !entriesError && <p className="p-4 text-sm text-slate-500">{entries ? 'No matching entries.' : 'Loading entries…'}</p>}
      </section>
    </div>
  );
}
