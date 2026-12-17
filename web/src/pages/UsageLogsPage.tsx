import { McpUsageTrace } from '../components/McpToolTrace';
import { SplitUsageGroup } from '../components/SplitStages';
import { groupSplitRows } from '../lib/splitLogs';
import { useEffect, useRef, useState } from 'react';
import { AlertTriangle, Camera, Download, Flame, RefreshCw, Search } from 'lucide-react';
import { Badge, FormatBadge, StatusCodeBadge } from '../components/Badges';
import { Drawer } from '../components/Drawer';
import { LiveLogsPanel } from '../components/LiveLogsPanel';
import {
  BarSeries,
  HorizontalBarChart,
  type BarSeriesKey,
  type HorizontalBarItem,
} from '../components/MiniCharts';
import { api } from '../lib/api';
import { buildCaptureDetailHref, isModifiedEvent } from '../lib/router';
import type {
  ProviderAttempt,
  TimeSeriesBucket,
  UsageLogPage,
  UsageLogRow,
  UsageSummary,
} from '../types';

const formatTokens = (value: number | null | undefined) => value?.toLocaleString() ?? '—';

type ChartScopeMode = 'all' | 'account' | 'key' | 'provider';
type AccountMetric = 'requests' | 'tokens' | 'embedding_tokens' | 'errors';
type KeyMetric = 'errors' | 'requests' | 'tokens' | 'embedding_tokens';

function accountKey(accountId: string | null): string {
  return accountId ?? '__master__';
}

function upstreamKeyId(provider: string, keyLabel: string): string {
  return `${provider}::${keyLabel}`;
}

function parseUpstreamKeyId(id: string): { provider: string; key_label: string } | null {
  const idx = id.indexOf('::');
  if (idx < 0) return null;
  return { provider: id.slice(0, idx), key_label: id.slice(idx + 2) };
}

function ProviderAttempts({ requestId }: { requestId: string }) {
  const [attempts, setAttempts] = useState<ProviderAttempt[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    api.getProviderAttempts(requestId, controller.signal)
      .then((data) => {
        if (!controller.signal.aborted) setAttempts(data.attempts);
      })
      .catch((err: Error) => {
        if (!controller.signal.aborted) setError(err.message);
      });
    return () => controller.abort();
  }, [requestId]);

  return (
    <section className="border-t border-slate-200 dark:border-slate-800 pt-4 text-xs">
      <h4 className="font-semibold mb-2">Provider attempts</h4>
      {error !== null ? (
        <p role="alert" className="text-red-600 dark:text-red-400">Could not load provider attempts. {error}</p>
      ) : attempts === null ? (
        <p role="status" className="text-slate-500">Loading attempts…</p>
      ) : attempts.length === 0 ? (
        <p className="text-slate-500">No provider attempts recorded for this request.</p>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full text-left">
            <thead className="text-slate-500">
              <tr>
                {['Attempt', 'Provider / model', 'Key', 'Outcome', 'HTTP', 'Latency'].map((label) => (
                  <th key={label} scope="col" className="pr-3 py-1.5 font-medium">{label}</th>
                ))}
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
              {attempts.map((attempt) => (
                <tr key={attempt.ordinal}>
                  <td className="pr-3 py-2 tabular-nums">{attempt.ordinal}</td>
                  <td className="pr-3 py-2 font-mono">{attempt.provider}/{attempt.model}</td>
                  <td className="pr-3 py-2 font-mono text-slate-500">{attempt.key_label || '—'}</td>
                  <td className="pr-3 py-2">{attempt.outcome}</td>
                  <td className="pr-3 py-2">
                    {attempt.status_code == null ? '—' : <StatusCodeBadge code={attempt.status_code} />}
                  </td>
                  <td className="py-2 whitespace-nowrap tabular-nums">{attempt.latency_ms.toFixed(1)} ms</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}

export function UsageLogsPage({
  query,
  onUpdateQuery,
  onToast,
}: {
  query?: Record<string, string>;
  onUpdateQuery?: (
    patch: Record<string, string | null | undefined>,
    opts?: { replace?: boolean },
  ) => void;
  onToast: (msg: string) => void;
}) {
  const activeTab: 'analytics' | 'live' = query?.tab === 'live' ? 'live' : 'analytics';
  const [hours, setHours] = useState(24);
  const [summary, setSummary] = useState<UsageSummary | null>(null);
  const [logs, setLogs] = useState<UsageLogPage | null>(null);

  // Scoped time-series chart state
  const [scopeMode, setScopeMode] = useState<ChartScopeMode>('all');
  const [selectedAccount, setSelectedAccount] = useState<string>('');
  const [selectedKeyId, setSelectedKeyId] = useState<string>('');
  const [selectedProvider, setSelectedProvider] = useState<string>('');
  const [tsMetric, setTsMetric] = useState<BarSeriesKey>('requests');
  const [scopedBuckets, setScopedBuckets] = useState<TimeSeriesBucket[] | null>(null);
  const [scopedLoading, setScopedLoading] = useState(false);

  // Per-account & per-key comparison chart toggles
  const [accountMetric, setAccountMetric] = useState<AccountMetric>('requests');
  const [keyMetric, setKeyMetric] = useState<KeyMetric>('errors');
  const [keyProviderFilter, setKeyProviderFilter] = useState<string>('all');

  // Log table filters
  const [statusClass, setStatusClass] = useState(query?.status_class || 'all');
  const [ingress, setIngress] = useState('');
  const [accountFilter, setAccountFilter] = useState('');
  const [upstreamKeyFilter, setUpstreamKeyFilter] = useState(query?.upstream_key ?? '');
  // Only requests where an attempt on the selected key failed (set from the key pools page)
  const [keyFailedOnly, setKeyFailedOnly] = useState(query?.upstream_key_failed === 'true');
  const logTableRef = useRef<HTMLDivElement>(null);

  // Deep links (e.g. key pools "Logs") filter the table and scroll to it
  useEffect(() => {
    if (!query?.upstream_key) return;
    setOffset(0);
    setUpstreamKeyFilter(query.upstream_key);
    setKeyFailedOnly(query.upstream_key_failed === 'true');
    if (query.status_class) setStatusClass(query.status_class);
    if (query.from) setFromUtc(query.from);
    logTableRef.current?.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }, [query?.upstream_key, query?.upstream_key_failed, query?.status_class, query?.from]);
  const [search, setSearch] = useState('');
  const [appliedSearch, setAppliedSearch] = useState('');
  const [fromUtc, setFromUtc] = useState(query?.from ?? '');
  const [toUtc, setToUtc] = useState('');
  const [exporting, setExporting] = useState(false);
  const [offset, setOffset] = useState(0);
  const [selected, setSelected] = useState<UsageLogRow | null>(null);
  const limit = 25;

  // datetime-local values carry no zone; the gateway reads them as UTC.
  const filterParams = () => ({
    ingress: ingress || undefined,
    status_class: statusClass === 'all' ? undefined : statusClass,
    virtual_key_id: accountFilter || undefined,
    upstream_key: upstreamKeyFilter || undefined,
    upstream_key_failed: upstreamKeyFilter && keyFailedOnly ? 'true' : undefined,
    search: appliedSearch.trim() || undefined,
    from: fromUtc || undefined,
    to: toUtc || undefined,
  });

  const load = async () => {
    try {
      const [s, l] = await Promise.all([
        api.getUsageSummary(hours),
        api.getUsageLogs({ limit, offset, ...filterParams() }),
      ]);
      setSummary(s);
      setLogs(l);
    } catch (e) {
      onToast('Failed to load usage analytics: ' + (e as Error).message);
    }
  };

  useEffect(() => {
    load();
  }, [hours, statusClass, ingress, accountFilter, upstreamKeyFilter, keyFailedOnly, offset, appliedSearch, fromUtc, toUtc]);

  // Keep default selections aligned with available entities
  useEffect(() => {
    if (!summary) return;
    if (scopeMode === 'account' && !selectedAccount && summary.by_account.length > 0) {
      setSelectedAccount(accountKey(summary.by_account[0].account_id));
    }
    if (scopeMode === 'key' && !selectedKeyId && summary.by_upstream_key.length > 0) {
      const first = summary.most_failing_key ?? summary.by_upstream_key[0];
      setSelectedKeyId(upstreamKeyId(first.provider, first.key_label));
    }
    if (scopeMode === 'provider' && !selectedProvider && summary.by_provider.length > 0) {
      setSelectedProvider(summary.by_provider[0].provider);
    }
  }, [summary, scopeMode]);

  // Fetch scoped time-series when scope != 'all'
  useEffect(() => {
    if (scopeMode === 'all') {
      setScopedBuckets(null);
      setScopedLoading(false);
      return;
    }
    const params: { hours?: number; account_id?: string; provider?: string; key_label?: string } = {
      hours,
    };
    if (scopeMode === 'account') {
      if (!selectedAccount) {
        setScopedBuckets([]);
        return;
      }
      params.account_id = selectedAccount;
    } else if (scopeMode === 'key') {
      const parsed = parseUpstreamKeyId(selectedKeyId);
      if (!parsed) {
        setScopedBuckets([]);
        return;
      }
      params.provider = parsed.provider;
      params.key_label = parsed.key_label;
    } else if (scopeMode === 'provider') {
      if (!selectedProvider) {
        setScopedBuckets([]);
        return;
      }
      params.provider = selectedProvider;
    }

    const controller = new AbortController();
    setScopedLoading(true);
    api
      .getUsageTimeSeries(params, controller.signal)
      .then((res) => {
        if (!controller.signal.aborted) {
          setScopedBuckets(res.buckets);
          setScopedLoading(false);
        }
      })
      .catch(() => {
        if (!controller.signal.aborted) {
          setScopedLoading(false);
        }
      });
    return () => controller.abort();
  }, [hours, scopeMode, selectedAccount, selectedKeyId, selectedProvider]);

  const exportCsv = async () => {
    setExporting(true);
    try {
      const { blob, filename } = await api.exportUsageLogsCsv(filterParams());
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = filename;
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
    } catch (e) {
      onToast('CSV export failed: ' + (e as Error).message);
    } finally {
      setExporting(false);
    }
  };

  const inspectKey = (provider: string, keyLabel: string) => {
    setScopeMode('key');
    setSelectedKeyId(upstreamKeyId(provider, keyLabel));
    setTsMetric('errors');
  };

  const inspectAccount = (acctId: string | null) => {
    setScopeMode('account');
    setSelectedAccount(accountKey(acctId));
    setTsMetric('requests');
  };

  const filterLogsByKey = (keyLabel: string) => {
    setOffset(0);
    setUpstreamKeyFilter(keyLabel);
  };

  const activeTimeSeries = scopeMode === 'all' ? (summary?.timeseries ?? []) : (scopedBuckets ?? []);

  const filteredUpstreamKeys = (summary?.by_upstream_key ?? []).filter(
    (k) => keyProviderFilter === 'all' || k.provider === keyProviderFilter,
  );

  const accountChartItems: HorizontalBarItem[] = (summary?.by_account ?? []).map((a) => {
    const val =
      accountMetric === 'requests'
        ? a.requests
        : accountMetric === 'tokens'
          ? a.total_tokens
          : accountMetric === 'embedding_tokens'
            ? a.embedding_tokens
            : a.errors;
    const valueLabel =
      accountMetric === 'requests'
        ? `${a.requests.toLocaleString()} req (${a.errors} err)`
        : accountMetric === 'tokens'
          ? `${a.total_tokens.toLocaleString()} tok`
          : accountMetric === 'embedding_tokens'
            ? `${a.embedding_tokens.toLocaleString()} emb tok`
            : `${a.errors.toLocaleString()} err (${(a.error_rate * 100).toFixed(1)}%)`;
    return {
      id: accountKey(a.account_id),
      label: a.account_name,
      sublabel: a.embedding_tokens > 0 && accountMetric !== 'embedding_tokens'
        ? `${a.embedding_tokens.toLocaleString()} emb`
        : undefined,
      value: val,
      secondaryErrorValue: accountMetric === 'requests' ? a.errors : undefined,
      valueLabel,
      badge: a.errors > 0 && a.error_rate >= 0.25 ? `${(a.error_rate * 100).toFixed(0)}% err` : undefined,
      badgeTone: 'amber',
      tooltip: `${a.account_name}\nRequests: ${a.requests} (${a.errors} err)\nInput: ${a.prompt_tokens.toLocaleString()} · Output: ${a.completion_tokens.toLocaleString()} · Embed: ${a.embedding_tokens.toLocaleString()}\nCost: $${a.cost_usd.toFixed(4)}`,
    };
  });

  const keyChartItems: HorizontalBarItem[] = filteredUpstreamKeys.map((k) => {
    const attemptsOrReq = Math.max(k.attempts, k.requests);
    const val =
      keyMetric === 'errors'
        ? k.error_count
        : keyMetric === 'requests'
          ? attemptsOrReq
          : keyMetric === 'tokens'
            ? k.total_tokens
            : k.embedding_tokens;
    const valueLabel =
      keyMetric === 'errors'
        ? `${k.error_count} err / ${attemptsOrReq} (${(k.error_rate * 100).toFixed(1)}%)`
        : keyMetric === 'requests'
          ? `${attemptsOrReq.toLocaleString()} (${k.error_count} err)`
          : keyMetric === 'tokens'
            ? `${k.total_tokens.toLocaleString()} tok`
            : `${k.embedding_tokens.toLocaleString()} emb tok`;
    const isHighErr = !k.is_most_failing && k.error_count >= 2 && k.error_rate >= 0.25;
    return {
      id: upstreamKeyId(k.provider, k.key_label),
      label: `${k.provider} / ${k.key_label}`,
      sublabel: k.rate_limit_errors > 0 ? `${k.rate_limit_errors}×429` : undefined,
      value: val,
      secondaryErrorValue: keyMetric === 'requests' ? k.error_count : undefined,
      valueLabel,
      badge: k.is_most_failing ? '#1 Most Errors' : isHighErr ? 'High Error' : undefined,
      badgeTone: k.is_most_failing ? 'red' : 'amber',
      highlightDanger: k.is_most_failing,
      tooltip: `${k.provider} / ${k.key_label}\nAttempts: ${k.attempts} · Requests: ${k.requests}\nErrors: ${k.error_count} (${(k.error_rate * 100).toFixed(1)}%) [429:${k.rate_limit_errors}, auth:${k.auth_errors}, other:${k.server_errors}]\nTokens: ${k.total_tokens.toLocaleString()} · Embed input: ${k.embedding_tokens.toLocaleString()}`,
    };
  });

  const mostFailing = summary?.most_failing_key ?? null;
  const runnerUpKeys = (summary?.by_upstream_key ?? [])
    .filter((k) => k.error_count > 0 && !k.is_most_failing)
    .slice(0, 3);
  const distinctUpstreamKeyLabels = Array.from(
    new Set((summary?.by_upstream_key ?? []).map((k) => k.key_label)),
  ).sort();
  const distinctProviders = Array.from(
    new Set([
      ...(summary?.by_provider ?? []).map((p) => p.provider).filter(Boolean),
      ...(summary?.by_upstream_key ?? []).map((k) => k.provider).filter(Boolean),
    ]),
  ).sort();

  const errPct =
    summary && summary.total_requests > 0
      ? ((summary.error_requests / summary.total_requests) * 100).toFixed(1)
      : '0.0';

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex flex-wrap items-center gap-3">
          <div>
            <h2 className="text-base font-semibold">SQLite Usage Analytics &amp; Audit Logs</h2>
            <p className="text-xs text-slate-500">
              Per-key &amp; per-account charts, embedding input token accounting, and live request stream.
            </p>
          </div>
          <div className="inline-flex rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] p-0.5 text-xs">
            <button
              type="button"
              onClick={() => onUpdateQuery?.({ tab: null, event: null }, { replace: false })}
              className={`px-3 py-1 rounded-md font-medium ${
                activeTab === 'analytics'
                  ? 'bg-[#1155CB] text-white'
                  : 'text-slate-600 dark:text-slate-300'
              }`}
            >
              Analytics &amp; History
            </button>
            <button
              type="button"
              onClick={() => onUpdateQuery?.({ tab: 'live' }, { replace: false })}
              className={`px-3 py-1 rounded-md font-medium ${
                activeTab === 'live'
                  ? 'bg-[#1155CB] text-white'
                  : 'text-slate-600 dark:text-slate-300'
              }`}
            >
              Live
            </button>
          </div>
        </div>
        {activeTab === 'analytics' && (
        <div className="flex items-center gap-2">
          {[
            { label: '1h', val: 1 },
            { label: '24h', val: 24 },
            { label: '7d', val: 168 },
            { label: '30d', val: 720 },
          ].map((w) => (
            <button
              key={w.val}
              onClick={() => setHours(w.val)}
              className={`px-3 py-1.5 rounded-lg text-xs font-medium border ${
                hours === w.val
                  ? 'bg-[#1155CB] text-white border-[#1155CB]'
                  : 'bg-white dark:bg-[#111827] border-slate-200 dark:border-slate-800'
              }`}
            >
              {w.label}
            </button>
          ))}
          <button
            onClick={load}
            className="p-1.5 rounded-lg border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] hover:border-[#1155CB]"
            title="Refresh"
          >
            <RefreshCw className="w-4 h-4" />
          </button>
        </div>
        )}
      </div>

      {activeTab === 'live' ? (
        <LiveLogsPanel initialEvent={query?.event} onToast={onToast} />
      ) : (
      <>

      {/* 5-KPI Strip */}
      {summary && (
        <dl className="grid grid-cols-2 lg:grid-cols-5 gap-3">
          <div className="px-4 py-3 rounded-xl border border-slate-200 bg-white dark:border-slate-800 dark:bg-[#111827]">
            <dt className="text-xs text-slate-500">Total Requests</dt>
            <dd className="mt-1 text-base font-semibold tabular-nums">
              {summary.total_requests.toLocaleString()}
            </dd>
            <dd className="mt-0.5 text-[11px] text-slate-400 tabular-nums">
              {summary.error_requests.toLocaleString()} errors ({errPct}%)
            </dd>
          </div>
          <div className="px-4 py-3 rounded-xl border border-slate-200 bg-white dark:border-slate-800 dark:bg-[#111827]">
            <dt className="text-xs text-slate-500">Total Tokens</dt>
            <dd className="mt-1 text-base font-semibold tabular-nums">
              {formatTokens(summary.total_tokens)}
            </dd>
            <dd className="mt-0.5 text-[11px] text-slate-400 tabular-nums">
              {summary.prompt_tokens.toLocaleString()} in · {summary.completion_tokens.toLocaleString()} out
            </dd>
          </div>
          <div className="px-4 py-3 rounded-xl border border-violet-200 bg-violet-50/40 dark:border-violet-900/60 dark:bg-violet-950/20">
            <dt className="text-xs text-violet-700 dark:text-violet-300 font-medium">
              Embedding Input Tokens
            </dt>
            <dd className="mt-1 text-base font-semibold tabular-nums text-violet-900 dark:text-violet-100">
              {formatTokens(summary.embedding_tokens)}
            </dd>
            <dd className="mt-0.5 text-[11px] text-violet-600/80 dark:text-violet-400 tabular-nums">
              {summary.embedding_requests.toLocaleString()} embedding req(s)
            </dd>
          </div>
          <div className="px-4 py-3 rounded-xl border border-slate-200 bg-white dark:border-slate-800 dark:bg-[#111827]">
            <dt className="text-xs text-slate-500">Cache Read / Write</dt>
            <dd className="mt-1 text-base font-semibold tabular-nums">
              {formatTokens(summary.cache_read_input_tokens)} / {formatTokens(summary.cache_write_input_tokens)}
            </dd>
            <dd className="mt-0.5 text-[11px] text-slate-400 tabular-nums">
              {summary.fallback_requests.toLocaleString()} fallback saves
            </dd>
          </div>
          <div className="px-4 py-3 rounded-xl border border-slate-200 bg-white dark:border-slate-800 dark:bg-[#111827]">
            <dt className="text-xs text-slate-500">Est. Cost / Latency</dt>
            <dd className="mt-1 text-base font-semibold tabular-nums">
              ${summary.total_cost_usd.toFixed(4)}
            </dd>
            <dd className="mt-0.5 text-[11px] text-slate-400 tabular-nums">
              avg {summary.avg_latency_ms.toFixed(0)} ms
              {summary.avg_ttft_ms != null ? ` · TTFT ${summary.avg_ttft_ms.toFixed(0)} ms` : ''}
            </dd>
          </div>
        </dl>
      )}

      {/* Most Error-Prone Key Highlight Banner */}
      {mostFailing && (
        <div className="rounded-xl border border-red-200 bg-red-50/70 dark:border-red-900/80 dark:bg-red-950/30 p-4 flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-start gap-3 min-w-0">
            <div className="p-2 rounded-lg bg-red-100 text-red-600 dark:bg-red-900/60 dark:text-red-300 shrink-0">
              <Flame className="w-4 h-4" />
            </div>
            <div className="space-y-1 min-w-0">
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-xs font-semibold text-red-800 dark:text-red-200">
                  Most Error-Prone Key ({hours}h)
                </span>
                <Badge tone="red">#1 Most Errors</Badge>
                <span className="font-mono text-xs font-semibold text-slate-900 dark:text-white">
                  {mostFailing.provider} / {mostFailing.key_label}
                </span>
                {mostFailing.last_error_status && (
                  <StatusCodeBadge code={mostFailing.last_error_status} />
                )}
              </div>
              <div className="text-xs text-red-700/90 dark:text-red-300/90 flex flex-wrap gap-x-3 gap-y-1 tabular-nums">
                <span>
                  <b>{mostFailing.error_count}</b> errors / {Math.max(mostFailing.attempts, mostFailing.requests)} attempts (
                  <b>{(mostFailing.error_rate * 100).toFixed(1)}%</b>)
                </span>
                <span>
                  429: {mostFailing.rate_limit_errors} · 401/403: {mostFailing.auth_errors} · 5xx/other: {mostFailing.server_errors}
                </span>
                {runnerUpKeys.length > 0 && (
                  <span className="text-slate-600 dark:text-slate-400">
                    Next failing:{' '}
                    {runnerUpKeys
                      .map((r) => `${r.provider}/${r.key_label} (${r.error_count})`)
                      .join(', ')}
                  </span>
                )}
              </div>
            </div>
          </div>
          <div className="flex items-center gap-2 shrink-0">
            <button
              type="button"
              onClick={() => inspectKey(mostFailing.provider, mostFailing.key_label)}
              className="px-3 py-1.5 rounded-lg text-xs font-medium bg-red-600 hover:bg-red-700 text-white"
            >
              Inspect key chart
            </button>
            <button
              type="button"
              onClick={() => filterLogsByKey(mostFailing.key_label)}
              className="px-3 py-1.5 rounded-lg text-xs font-medium border border-red-300 dark:border-red-800 bg-white dark:bg-[#111827] text-red-700 dark:text-red-300 hover:bg-red-50 dark:hover:bg-red-950/50"
            >
              Filter logs
            </button>
          </div>
        </div>
      )}

      {/* Interactive Scoped Time-Series Chart */}
      {summary && (
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex flex-wrap items-center gap-2">
              <h3 className="text-xs font-semibold text-slate-700 dark:text-slate-200">
                Time-Series Chart
              </h3>
              <div className="flex rounded-lg border border-slate-200 dark:border-slate-700 overflow-hidden text-[11px]">
                {(
                  [
                    ['all', 'All'],
                    ['account', 'By Account'],
                    ['key', 'By Upstream Key'],
                    ['provider', 'By Provider'],
                  ] as const
                ).map(([mode, lbl]) => (
                  <button
                    key={mode}
                    type="button"
                    onClick={() => setScopeMode(mode)}
                    className={`px-2.5 py-1 font-medium ${
                      scopeMode === mode
                        ? 'bg-[#1155CB] text-white'
                        : 'bg-white dark:bg-slate-900 text-slate-600 dark:text-slate-300'
                    }`}
                  >
                    {lbl}
                  </button>
                ))}
              </div>

              {scopeMode === 'account' && (
                <select
                  value={selectedAccount}
                  onChange={(e) => setSelectedAccount(e.target.value)}
                  className="px-2.5 py-1 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                >
                  {summary.by_account.map((a) => (
                    <option key={accountKey(a.account_id)} value={accountKey(a.account_id)}>
                      {a.account_name} ({a.requests} req)
                    </option>
                  ))}
                  {!summary.by_account.length && <option value="">No accounts</option>}
                </select>
              )}

              {scopeMode === 'key' && (
                <select
                  value={selectedKeyId}
                  onChange={(e) => setSelectedKeyId(e.target.value)}
                  className="px-2.5 py-1 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                >
                  {summary.by_upstream_key.map((k) => {
                    const id = upstreamKeyId(k.provider, k.key_label);
                    return (
                      <option key={id} value={id}>
                        {k.is_most_failing ? '⚠ ' : ''}
                        {k.provider} / {k.key_label} ({k.error_count} err)
                      </option>
                    );
                  })}
                  {!summary.by_upstream_key.length && <option value="">No upstream keys</option>}
                </select>
              )}

              {scopeMode === 'provider' && (
                <select
                  value={selectedProvider}
                  onChange={(e) => setSelectedProvider(e.target.value)}
                  className="px-2.5 py-1 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                >
                  {distinctProviders.map((p) => (
                    <option key={p} value={p}>
                      {p}
                    </option>
                  ))}
                  {!distinctProviders.length && <option value="">No providers</option>}
                </select>
              )}
            </div>

            <div className="flex flex-wrap items-center gap-1 text-[11px]">
              {(
                [
                  ['requests', 'Requests'],
                  ['errors', 'Errors'],
                  ['tokens', 'Tokens'],
                  ['embedding_tokens', 'Embed Tokens'],
                  ['cost_usd', 'Cost'],
                ] as const
              ).map(([metric, lbl]) => (
                <button
                  key={metric}
                  type="button"
                  onClick={() => setTsMetric(metric)}
                  className={`px-2.5 py-1 rounded-md border font-medium ${
                    tsMetric === metric
                      ? 'bg-slate-900 text-white border-slate-900 dark:bg-blue-600 dark:border-blue-600'
                      : 'border-slate-200 dark:border-slate-700 text-slate-600 dark:text-slate-300'
                  }`}
                >
                  {lbl}
                </button>
              ))}
            </div>
          </div>

          {scopedLoading ? (
            <div className="h-[130px] flex items-center justify-center text-xs text-slate-400">
              Loading time-series…
            </div>
          ) : (
            <BarSeries buckets={activeTimeSeries} valueKey={tsMetric} height={130} />
          )}
        </div>
      )}

      {/* Per-Account & Per-Upstream-Key Charts + Tables */}
      {summary && (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
          {/* By Account (Virtual Keys) */}
          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden flex flex-col">
            <div className="px-4 py-2.5 border-b border-slate-200 dark:border-slate-800 flex flex-wrap items-center justify-between gap-2">
              <span className="text-xs font-semibold">By Account (Virtual Keys)</span>
              <div className="flex rounded-md border border-slate-200 dark:border-slate-700 overflow-hidden text-[11px]">
                {(
                  [
                    ['requests', 'Requests'],
                    ['tokens', 'Tokens'],
                    ['embedding_tokens', 'Embed'],
                    ['errors', 'Errors'],
                  ] as const
                ).map(([m, lbl]) => (
                  <button
                    key={m}
                    type="button"
                    onClick={() => setAccountMetric(m)}
                    className={`px-2 py-0.5 ${
                      accountMetric === m
                        ? 'bg-[#1155CB] text-white'
                        : 'bg-white dark:bg-slate-900 text-slate-500'
                    }`}
                  >
                    {lbl}
                  </button>
                ))}
              </div>
            </div>
            <div className="p-3 border-b border-slate-100 dark:border-slate-800 max-h-56 overflow-y-auto">
              <HorizontalBarChart
                items={accountChartItems}
                selectedId={scopeMode === 'account' ? selectedAccount : null}
                onSelect={(id) => inspectAccount(id === '__master__' ? null : id)}
                barColor={accountMetric === 'embedding_tokens' ? 'bg-violet-600 dark:bg-violet-500' : undefined}
              />
            </div>
            <div className="overflow-x-auto max-h-52">
              <table className="w-full text-xs">
                <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500">
                  <tr>
                    <th className="text-left px-3 py-1.5">Account</th>
                    <th className="text-right px-3 py-1.5">Req / Err</th>
                    <th className="text-right px-3 py-1.5">Embed In</th>
                    <th className="text-right px-3 py-1.5">Total Tok</th>
                    <th className="text-right px-3 py-1.5">Cost</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                  {summary.by_account.map((a) => {
                    const id = accountKey(a.account_id);
                    return (
                      <tr
                        key={id}
                        onClick={() => inspectAccount(a.account_id)}
                        className="cursor-pointer hover:bg-slate-50 dark:hover:bg-slate-900/50"
                        title="Click to plot this account's time-series chart"
                      >
                        <td className="px-3 py-1.5 font-mono font-medium">
                          {a.account_name}
                        </td>
                        <td className="px-3 py-1.5 text-right tabular-nums">
                          {a.requests} /{' '}
                          <span className={a.errors > 0 ? 'text-red-600 dark:text-red-400 font-medium' : ''}>
                            {a.errors}
                          </span>
                        </td>
                        <td className="px-3 py-1.5 text-right tabular-nums text-violet-700 dark:text-violet-300">
                          {a.embedding_tokens.toLocaleString()}
                        </td>
                        <td className="px-3 py-1.5 text-right tabular-nums">
                          {a.total_tokens.toLocaleString()}
                        </td>
                        <td className="px-3 py-1.5 text-right tabular-nums">
                          ${a.cost_usd.toFixed(4)}
                        </td>
                      </tr>
                    );
                  })}
                  {!summary.by_account.length && (
                    <tr>
                      <td colSpan={5} className="px-3 py-4 text-center text-slate-400">
                        No account usage recorded
                      </td>
                    </tr>
                  )}
                </tbody>
              </table>
            </div>
          </div>

          {/* By Upstream Key */}
          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden flex flex-col">
            <div className="px-4 py-2.5 border-b border-slate-200 dark:border-slate-800 flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <span className="text-xs font-semibold">By Upstream Key (Health &amp; Usage)</span>
                <select
                  value={keyProviderFilter}
                  onChange={(e) => setKeyProviderFilter(e.target.value)}
                  className="px-2 py-0.5 text-[11px] font-mono rounded border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-900"
                >
                  <option value="all">All providers</option>
                  {distinctProviders.map((p) => (
                    <option key={p} value={p}>
                      {p}
                    </option>
                  ))}
                </select>
              </div>
              <div className="flex rounded-md border border-slate-200 dark:border-slate-700 overflow-hidden text-[11px]">
                {(
                  [
                    ['errors', 'Errors'],
                    ['requests', 'Requests'],
                    ['tokens', 'Tokens'],
                    ['embedding_tokens', 'Embed'],
                  ] as const
                ).map(([m, lbl]) => (
                  <button
                    key={m}
                    type="button"
                    onClick={() => setKeyMetric(m)}
                    className={`px-2 py-0.5 ${
                      keyMetric === m
                        ? 'bg-[#1155CB] text-white'
                        : 'bg-white dark:bg-slate-900 text-slate-500'
                    }`}
                  >
                    {lbl}
                  </button>
                ))}
              </div>
            </div>
            <div className="p-3 border-b border-slate-100 dark:border-slate-800 max-h-56 overflow-y-auto">
              <HorizontalBarChart
                items={keyChartItems}
                selectedId={scopeMode === 'key' ? selectedKeyId : null}
                onSelect={(id) => {
                  const parsed = parseUpstreamKeyId(id);
                  if (parsed) inspectKey(parsed.provider, parsed.key_label);
                }}
                barColor={
                  keyMetric === 'errors'
                    ? 'bg-red-500'
                    : keyMetric === 'embedding_tokens'
                      ? 'bg-violet-600 dark:bg-violet-500'
                      : undefined
                }
              />
            </div>
            <div className="overflow-x-auto max-h-52">
              <table className="w-full text-xs">
                <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500">
                  <tr>
                    <th className="text-left px-3 py-1.5">Provider / Key</th>
                    <th className="text-right px-3 py-1.5">Att</th>
                    <th className="text-right px-3 py-1.5">Err (Rate)</th>
                    <th className="text-right px-3 py-1.5">Embed / Tot</th>
                    <th className="text-right px-3 py-1.5">Avg ms</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                  {filteredUpstreamKeys.map((k) => {
                    const id = upstreamKeyId(k.provider, k.key_label);
                    const isHighErr = !k.is_most_failing && k.error_count >= 2 && k.error_rate >= 0.25;
                    return (
                      <tr
                        key={id}
                        onClick={() => inspectKey(k.provider, k.key_label)}
                        className={`cursor-pointer ${
                          k.is_most_failing
                            ? 'bg-red-50/60 hover:bg-red-50 dark:bg-red-950/25 dark:hover:bg-red-950/40'
                            : 'hover:bg-slate-50 dark:hover:bg-slate-900/50'
                        }`}
                        title="Click to plot this key's time-series chart"
                      >
                        <td className="px-3 py-1.5">
                          <div className="flex flex-wrap items-center gap-1.5 font-mono">
                            <span className="font-medium">
                              {k.provider}/{k.key_label}
                            </span>
                            {k.is_most_failing && (
                              <Badge tone="red">
                                <AlertTriangle className="w-2.5 h-2.5" />
                                #1 Most Errors
                              </Badge>
                            )}
                            {isHighErr && <Badge tone="amber">High Error</Badge>}
                          </div>
                          {k.error_count > 0 && (
                            <div className="text-[10px] text-slate-500 tabular-nums">
                              429:{k.rate_limit_errors} · auth:{k.auth_errors} · other:{k.server_errors}
                            </div>
                          )}
                        </td>
                        <td className="px-3 py-1.5 text-right tabular-nums">
                          {Math.max(k.attempts, k.requests)}
                        </td>
                        <td className="px-3 py-1.5 text-right tabular-nums whitespace-nowrap">
                          <span className={k.error_count > 0 ? 'text-red-600 dark:text-red-400 font-semibold' : ''}>
                            {k.error_count}
                          </span>{' '}
                          <span className="text-slate-400">({(k.error_rate * 100).toFixed(1)}%)</span>
                        </td>
                        <td className="px-3 py-1.5 text-right tabular-nums whitespace-nowrap">
                          <span className="text-violet-700 dark:text-violet-300">
                            {k.embedding_tokens.toLocaleString()}
                          </span>{' '}
                          / {k.total_tokens.toLocaleString()}
                        </td>
                        <td className="px-3 py-1.5 text-right tabular-nums">
                          {k.avg_latency_ms.toFixed(0)}
                        </td>
                      </tr>
                    );
                  })}
                  {!filteredUpstreamKeys.length && (
                    <tr>
                      <td colSpan={5} className="px-3 py-4 text-center text-slate-400">
                        No upstream key activity
                      </td>
                    </tr>
                  )}
                </tbody>
              </table>
            </div>
          </div>
        </div>
      )}

      {/* Breakdown Tables: By Virtual Model & By Provider */}
      {summary && (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
            <div className="px-4 py-2.5 border-b border-slate-200 dark:border-slate-800 text-xs font-semibold">
              By Virtual Model
            </div>
            <div className="overflow-x-auto max-h-48">
              <table className="w-full text-xs">
                <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500">
                  <tr>
                    <th className="text-left px-3 py-1.5">Model</th>
                    <th className="text-right px-3 py-1.5">Req</th>
                    <th className="text-right px-3 py-1.5">Tokens</th>
                    <th className="text-right px-3 py-1.5">Cost</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                  {summary.by_model.map((m) => (
                    <tr key={m.model}>
                      <td className="px-3 py-1.5 font-mono">{m.model}</td>
                      <td className="px-3 py-1.5 text-right tabular-nums">{m.requests}</td>
                      <td className="px-3 py-1.5 text-right tabular-nums">
                        {m.total_tokens.toLocaleString()}
                        {(m.cache_read_input_tokens != null || m.cache_write_input_tokens != null) && (
                          <div className="mt-0.5 whitespace-nowrap text-[10px] text-slate-500">
                            {formatTokens(m.cache_read_input_tokens)} read · {formatTokens(m.cache_write_input_tokens)} write
                          </div>
                        )}
                      </td>
                      <td className="px-3 py-1.5 text-right tabular-nums">
                        ${m.cost_usd.toFixed(4)}
                      </td>
                    </tr>
                  ))}
                  {!summary.by_model.length && (
                    <tr>
                      <td colSpan={4} className="px-3 py-4 text-center text-slate-400">
                        No data
                      </td>
                    </tr>
                  )}
                </tbody>
              </table>
            </div>
          </div>

          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
            <div className="px-4 py-2.5 border-b border-slate-200 dark:border-slate-800 text-xs font-semibold">
              By Provider
            </div>
            <div className="overflow-x-auto max-h-48">
              <table className="w-full text-xs">
                <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500">
                  <tr>
                    <th className="text-left px-3 py-1.5">Provider</th>
                    <th className="text-right px-3 py-1.5">Req</th>
                    <th className="text-right px-3 py-1.5">Err</th>
                    <th className="text-right px-3 py-1.5 whitespace-nowrap">Cache read / write</th>
                    <th className="text-right px-3 py-1.5">Avg ms</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                  {summary.by_provider.map((p) => (
                    <tr key={p.provider}>
                      <td className="px-3 py-1.5 font-mono">{p.provider || '–'}</td>
                      <td className="px-3 py-1.5 text-right tabular-nums">{p.requests}</td>
                      <td className="px-3 py-1.5 text-right tabular-nums">{p.errors}</td>
                      <td className="px-3 py-1.5 text-right whitespace-nowrap tabular-nums">
                        {formatTokens(p.cache_read_input_tokens)} / {formatTokens(p.cache_write_input_tokens)}
                      </td>
                      <td className="px-3 py-1.5 text-right tabular-nums">
                        {p.avg_latency_ms.toFixed(0)}
                      </td>
                    </tr>
                  ))}
                  {!summary.by_provider.length && (
                    <tr>
                      <td colSpan={5} className="px-3 py-4 text-center text-slate-400">
                        No data
                      </td>
                    </tr>
                  )}
                </tbody>
              </table>
            </div>
          </div>
        </div>
      )}

      {/* Request Log Table */}
      <div ref={logTableRef} className="scroll-mt-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        <div className="px-4 py-3 border-b border-slate-200 dark:border-slate-800 flex flex-wrap items-center justify-between gap-3">
          <div className="flex flex-wrap items-center gap-2">
            <div className="relative">
              <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-2" />
              <input
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    setOffset(0);
                    if (search === appliedSearch) load();
                    else setAppliedSearch(search);
                  }
                }}
                placeholder="Search model or request ID…"
                className="pl-8 pr-3 py-1 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900 w-48"
              />
            </div>
            <select
              value={statusClass}
              onChange={(e) => {
                setOffset(0);
                setStatusClass(e.target.value);
              }}
              className="px-2.5 py-1 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="all">All Statuses</option>
              <option value="2xx">2xx Success</option>
              <option value="4xx">4xx Client</option>
              <option value="5xx">5xx Upstream</option>
            </select>
            <select
              aria-label="Ingress format"
              value={ingress}
              onChange={(e) => { setOffset(0); setIngress(e.target.value); }}
              className="px-2.5 py-1 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="">All Ingress Formats</option>
              <option value="responses">OpenAI Responses</option>
              <option value="openai">OpenAI Chat</option>
              <option value="anthropic">Anthropic</option>
              <option value="gemini">Gemini</option>
              <option value="gemini_decision">Gemini Decision</option>
              <option value="live">Live</option>
              <option value="task">Tasks</option>
            </select>
            <select
              value={accountFilter}
              onChange={(e) => {
                setOffset(0);
                setAccountFilter(e.target.value);
              }}
              className="px-2.5 py-1 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="">All Accounts</option>
              {(summary?.by_account ?? []).map((a) => (
                <option key={accountKey(a.account_id)} value={accountKey(a.account_id)}>
                  {a.account_name}
                </option>
              ))}
            </select>
            <select
              value={upstreamKeyFilter}
              onChange={(e) => {
                setOffset(0);
                setUpstreamKeyFilter(e.target.value);
              }}
              className="px-2.5 py-1 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="">All Upstream Keys</option>
              {upstreamKeyFilter && !distinctUpstreamKeyLabels.includes(upstreamKeyFilter) && (
                <option value={upstreamKeyFilter}>{upstreamKeyFilter}</option>
              )}
              {distinctUpstreamKeyLabels.map((lbl) => (
                <option key={lbl} value={lbl}>
                  {lbl}
                </option>
              ))}
            </select>
            {upstreamKeyFilter && keyFailedOnly && (
              <button
                type="button"
                onClick={() => {
                  setOffset(0);
                  setKeyFailedOnly(false);
                }}
                title="Requests where an attempt on this key failed, including ones that succeeded on another key. Click to show all requests on this key."
                className="inline-flex items-center gap-1 px-2 py-1 text-xs rounded-lg bg-red-50 dark:bg-red-950/40 text-red-700 dark:text-red-300 border border-red-200 dark:border-red-900"
              >
                failed attempts on key ✕
              </button>
            )}
            <label className="flex items-center gap-1 text-xs text-slate-500">
              From
              <input
                type="datetime-local"
                value={fromUtc}
                onChange={(e) => {
                  setOffset(0);
                  setFromUtc(e.target.value);
                }}
                className="px-2 py-1 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="flex items-center gap-1 text-xs text-slate-500">
              To
              <input
                type="datetime-local"
                value={toUtc}
                onChange={(e) => {
                  setOffset(0);
                  setToUtc(e.target.value);
                }}
                className="px-2 py-1 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <span className="text-[11px] text-slate-400" title="From is inclusive, To is exclusive">
              UTC
            </span>
          </div>
          <div className="flex items-center gap-3">
            <span className="text-xs text-slate-400">
              Total logs: {(logs?.total ?? 0).toLocaleString()}
            </span>
            <button
              onClick={exportCsv}
              disabled={exporting}
              title="Download every log matching the current filters (not just this page)"
              className="flex items-center gap-1.5 px-3 py-1 text-xs rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] hover:border-[#1155CB] disabled:opacity-50"
            >
              <Download className="w-3.5 h-3.5" />
              {exporting ? 'Exporting…' : 'Export CSV'}
            </button>
          </div>
        </div>

        <div className="overflow-x-auto">
          <table className="w-full text-xs">
            <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500 border-b border-slate-200 dark:border-slate-800">
              <tr>
                <th className="text-left px-4 py-2.5 font-medium">Timestamp</th>
                <th className="text-left px-4 py-2.5 font-medium">Ingress</th>
                <th className="text-left px-4 py-2.5 font-medium">Requested → Resolved</th>
                <th className="text-left px-4 py-2.5 font-medium">Account</th>
                <th className="text-left px-4 py-2.5 font-medium">Status</th>
                <th className="text-right px-4 py-2.5 font-medium">Tokens</th>
                <th className="text-right px-4 py-2.5 font-medium whitespace-nowrap">Cache read / write</th>
                <th className="text-right px-4 py-2.5 font-medium">Cost</th>
                <th className="text-right px-4 py-2.5 font-medium">Latency</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
              {groupSplitRows(logs?.rows || []).map((r) => (
                <tr
                  key={r.id}
                  onClick={() => setSelected(r)}
                  className="cursor-pointer hover:bg-slate-50 dark:hover:bg-slate-900/50"
                >
                  <td className="px-4 py-2.5 text-slate-400 whitespace-nowrap">
                    {new Date(r.timestamp).toISOString().replace('T', ' ').slice(0, 19)} UTC
                  </td>
                  <td className="px-4 py-2.5">
                    <FormatBadge format={r.ingress_format} />
                  </td>
                  <td className="px-4 py-2.5 font-mono">
                    {(r.split_parent_id || r.repair_of) && <span className="ml-3 mr-1 text-slate-400" title={r.split_parent_id || r.repair_of}>↳</span>}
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
                  </td>
                  <td className="px-4 py-2.5 text-slate-500">{r.virtual_key_name || 'master/anon'}</td>
                  <td className="px-4 py-2.5">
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
                  </td>
                  <td className="px-4 py-2.5 text-right tabular-nums">
                    {formatTokens(r.reported_total_tokens ?? r.total_tokens)}
                  </td>
                  <td className="px-4 py-2.5 text-right whitespace-nowrap tabular-nums">
                    {formatTokens(r.prompt_cache?.cache_read_input_tokens)} / {formatTokens(r.prompt_cache?.cache_write_input_tokens)}
                  </td>
                  <td className="px-4 py-2.5 text-right tabular-nums">${r.cost_usd.toFixed(5)}</td>
                  <td className="px-4 py-2.5 text-right tabular-nums">
                    {r.latency_ms.toFixed(0)} ms
                  </td>
                </tr>
              ))}
              {(!logs || logs.rows.length === 0) && (
                <tr>
                  <td colSpan={9} className="px-4 py-8 text-center text-slate-400">
                    No LLM requests logged yet.
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>

        {logs && logs.total > limit && (
          <div className="px-4 py-2.5 border-t border-slate-200 dark:border-slate-800 flex items-center justify-between text-xs">
            <button
              disabled={offset === 0}
              onClick={() => setOffset(Math.max(0, offset - limit))}
              className="px-3 py-1 rounded border border-slate-200 dark:border-slate-700 disabled:opacity-40"
            >
              Previous
            </button>
            <span className="text-slate-400">
              Showing {offset + 1}–{Math.min(offset + limit, logs.total)} of {logs.total}
            </span>
            <button
              disabled={offset + limit >= logs.total}
              onClick={() => setOffset(offset + limit)}
              className="px-3 py-1 rounded border border-slate-200 dark:border-slate-700 disabled:opacity-40"
            >
              Next
            </button>
          </div>
        )}
      </div>

      <Drawer
        open={!!selected}
        title="Request Log Detail"
        subtitle={selected?.request_id}
        onClose={() => setSelected(null)}
      >
        {selected && (
          <dl className="grid grid-cols-2 gap-3 text-xs">
            <div>
              <dt className="text-slate-400">Timestamp</dt>
              <dd className="font-mono mt-0.5">{selected.timestamp}</dd>
            </div>
            <div>
              <dt className="text-slate-400">Status / Stream</dt>
              <dd className="mt-0.5 flex flex-wrap items-center gap-1.5">
                <StatusCodeBadge code={selected.status_code} />
                {selected.stream ? <Badge tone="blue">SSE</Badge> : null}
                {selected.capture_id && (
                  <a
                    href={buildCaptureDetailHref(selected.capture_id)}
                    onClick={(e) => {
                      if (isModifiedEvent(e)) return;
                      e.preventDefault();
                      window.history.pushState(null, '', buildCaptureDetailHref(selected.capture_id!));
                      window.dispatchEvent(new PopStateEvent('popstate'));
                    }}
                    className="inline-flex items-center gap-1 px-2 py-0.5 rounded bg-rose-50 dark:bg-rose-950/40 text-rose-700 dark:text-rose-300 border border-rose-200 dark:border-rose-800 hover:border-rose-400 font-medium"
                  >
                    <Camera className="w-3 h-3" />
                    Inspect Capture
                  </a>
                )}
              </dd>
            </div>
            <div>
              <dt className="text-slate-400">Requested Model</dt>
              <dd className="font-mono mt-0.5">{selected.requested_model}</dd>
            </div>
            {selected.split_parent_id && (
              <div>
                <dt className="text-slate-400">Split parent</dt>
                <dd className="break-all font-mono">{selected.split_parent_id}</dd>
              </div>
            )}
            {selected.repair_of && (
              <div>
                <dt className="text-slate-400">JSON Guard parent</dt>
                <dd className="break-all font-mono">{selected.repair_of}</dd>
              </div>
            )}
            <div>
              <dt className="text-slate-400">Resolved Target</dt>
              <dd className="font-mono mt-0.5">
                {selected.resolved_provider}/{selected.resolved_model}
              </dd>
            </div>
            <div>
              <dt className="text-slate-400">Account / Virtual Key</dt>
              <dd className="font-mono mt-0.5">{selected.virtual_key_name || 'master/anon'}</dd>
            </div>
            <div>
              <dt className="text-slate-400">Upstream Key</dt>
              <dd className="font-mono mt-0.5">{selected.upstream_key_label || '—'}</dd>
            </div>
            <div>
              <dt className="text-slate-400">Tokens (in / out / total)</dt>
              <dd className="font-mono mt-0.5">
                {formatTokens(selected.reported_prompt_tokens ?? selected.prompt_tokens)} / {formatTokens(selected.completion_tokens)} / {formatTokens(selected.reported_total_tokens ?? selected.total_tokens)}
              </dd>
            </div>
            <div>
              <dt className="text-slate-400">Cache tokens (read / write)</dt>
              <dd className="font-mono mt-0.5">
                {formatTokens(selected.prompt_cache?.cache_read_input_tokens)} / {formatTokens(selected.prompt_cache?.cache_write_input_tokens)}
              </dd>
            </div>
            <div className="col-span-2">
              <dt className="text-slate-400">Cost / Latency / TTFT</dt>
              <dd className="font-mono mt-0.5">
                ${selected.cost_usd.toFixed(6)} · {selected.latency_ms.toFixed(1)} ms
                {selected.saved_cost_usd != null && <> · Saved ${selected.saved_cost_usd.toFixed(6)}</>}
                {selected.ttft_ms != null ? ` (TTFT ${selected.ttft_ms.toFixed(1)} ms)` : ''}
              </dd>
            </div>
            {selected.error_message && (
              <div className="col-span-2">
                <dt className="text-slate-400">Error</dt>
                <dd className="mt-1 p-2.5 rounded bg-red-50 dark:bg-red-950/40 text-red-700 dark:text-red-300 font-mono whitespace-pre-wrap">
                  {selected.error_message}
                </dd>
              </div>
            )}
          </dl>
        )}
        {selected && <McpUsageTrace key={selected.request_id} row={selected} />}

        {selected && (selected.split_parent_id || selected.resolved_provider === 'split') && (
          <SplitUsageGroup
            key={selected.split_parent_id ?? selected.request_id}
            parentId={selected.split_parent_id ?? selected.request_id}
          />
        )}
        {selected && <ProviderAttempts key={selected.request_id} requestId={selected.request_id} />}
      </Drawer>
      </>
      )}
    </div>
  );
}
