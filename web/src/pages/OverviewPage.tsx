import { useQuery } from '@tanstack/react-query';
import { useRequestRates } from '../features/overview/useRequestRates';
import {
  Activity,
  AlertTriangle,
  ArrowRight,
  Boxes,
  CheckCircle2,
  Circle,
  Cpu,
  Flame,
  KeyRound,
  Layers,
  Network,
  Plug,
  RefreshCw,
  Sparkles,
  Stethoscope,
  TrendingUp,
} from 'lucide-react';
import { lazy, Suspense, useState } from 'react';
import { Badge, StatusCodeBadge } from '../components/Badges';
import { BarSeries, HorizontalBarChart, SparklineArea } from '../components/MiniCharts';

import { api } from '../lib/api';
import { ADMIN_DISABLED_MESSAGE, computeOnboardingSteps, gatewayIcon } from '../lib/gatewayMeta';
import { buildGatewayHref, buildHref, isModifiedEvent, type GatewayTab, type NavTab } from '../lib/router';
import type { GatewayConfig, TargetHealthSnapshot, UiStatus } from '../types';

const LiveFlowChart = lazy(() =>
  import('../components/LiveFlowChart').then((m) => ({ default: m.LiveFlowChart })),
);

const ProviderSetupWizardModal = lazy(() => import('../components/ProviderSetupWizardModal')
  .then(m => ({ default: m.ProviderSetupWizardModal })));

export function OverviewPage({
  status,
  draft,
  authError,
  onOpenToken,
  healthSnapshots,
  statusUpdatedAt,
  onNavigate,
  onChangeDraft,
  onToast,
  onResetAllCooldowns,
}: {
  status: UiStatus | null;
  draft?: GatewayConfig | null;
  authError?: boolean;
  onOpenToken?: () => void;
  healthSnapshots: TargetHealthSnapshot[];
  statusUpdatedAt: number;
  onNavigate: (
    tab: NavTab,
    query?: Record<string, string>,
    opts?: { gatewayId?: string; gatewayTab?: GatewayTab },
  ) => void;
  onChangeDraft?: (fn: (d: GatewayConfig) => void) => void;
  onToast?: (msg: string) => void;
  onResetAllCooldowns: () => void;
}) {
  const rpsSeries = useRequestRates(!!status && !authError, status?.metrics.total_requests, statusUpdatedAt);
  const [wizardOpen, setWizardOpen] = useState(false);
  const {data: doctorReport} = useQuery({
    queryKey: ['gateway','doctor'],
    queryFn: ({signal}) => api.getLastDoctorReport(signal),
    enabled: !!status && !authError,
    refetchInterval: 30000,
  });
  const {data: forecast} = useQuery({
    queryKey: ['gateway','forecast'],
    queryFn: ({signal}) => api.getCostForecast(undefined, signal),
    enabled: !!status && !authError,
    refetchInterval: 60000,
  });

  if (!status) {
    if (authError) {
      return (
        <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-amber-200 dark:border-amber-900/60 text-center space-y-3 max-w-lg mx-auto my-8">
          <div className="inline-flex items-center justify-center w-11 h-11 rounded-full bg-amber-50 dark:bg-amber-950/60 text-amber-600 dark:text-amber-400">
            <KeyRound className="w-5 h-5" />
          </div>
          <h2 className="text-base font-semibold text-slate-900 dark:text-white">
            Access token required
          </h2>
          <p className="text-xs text-slate-500 dark:text-slate-400">
            The control plane needs the Master Access Token to show configuration and status.
          </p>
          {onOpenToken && (
            <div>
              <button
                onClick={onOpenToken}
                className="inline-flex items-center gap-1.5 px-4 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
              >
                <KeyRound className="w-3.5 h-3.5" /> Set token
              </button>
            </div>
          )}
        </div>
      );
    }
    return (
      <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center text-sm text-slate-500">
        Connecting to Open Gateway control plane…
      </div>
    );
  }

  const u = status.llm.usage_24h;
  const latestRps = rpsSeries.length ? rpsSeries[rpsSeries.length - 1] : null;
  const activeRoutes = status.routes.filter((r) => r.active).length;

  const gatewaysList = status.gateways || [];
  const draftGateways = Object.values(draft?.gateways || {});
  const draftProviders = draftGateways.reduce(
    (acc, g) => acc + Object.keys(g.providers || {}).length,
    0,
  );
  const draftCombos = draftGateways.reduce((acc, g) => acc + (g.combos?.length || 0), 0);
  const liveCombos = gatewaysList.reduce((acc, g) => acc + g.combos_count, 0) || status.llm.models_count;
  const liveProviders =
    gatewaysList.reduce((acc, g) => acc + g.providers_count, 0) || status.llm.providers_count;
  const totalCombos = Math.max(liveCombos, draftCombos);
  const totalProviders = Math.max(liveProviders, draftProviders);
  const totalRequests = Math.max(status.metrics.total_requests ?? 0, u?.total_requests ?? 0);
  const defaultGatewayId = gatewaysList[0]?.id || Object.keys(draft?.gateways || {})[0] || 'llm';
  const onboardingSteps = computeOnboardingSteps({
    totalProviders,
    totalCombos,
    totalRequests,
    defaultGatewayId,
  });

  const entityCounters: {
    label: string;
    value: string | number;
    sub: string;
    tab: NavTab;
    gatewayId?: string;
    gatewayTab?: GatewayTab;
    icon: typeof Cpu;
  }[] = [
    {
      label: 'Gateway Groups',
      value: gatewaysList.filter((g) => g.enabled).length || (status.llm.enabled ? 1 : 0),
      sub: `${totalProviders} providers · ${totalCombos} combos`,
      tab: 'gateway',
      gatewayId: gatewaysList[0]?.id || 'llm',
      gatewayTab: 'overview',
      icon: Layers,
    },
    {
      label: 'Virtual API Keys',
      value: status.llm.virtual_keys_count,
      sub: 'SQLite-backed budgets & ACLs',
      tab: 'virtual-keys',
      icon: KeyRound,
    },
    {
      label: 'MCP Gateway',
      value: `${status.mcp?.enabled_servers_count ?? 0}/${status.mcp?.servers_count ?? 0}`,
      sub: status.mcp?.enabled ? `Unified at ${status.mcp.path}` : 'MCP Gateway disabled',
      tab: 'mcp',
      icon: Plug,
    },
    {
      label: 'Gateway Routes',
      value: `${activeRoutes}/${status.routes.length}`,
      sub: 'Active HTTP / MCP proxies',
      tab: 'routes',
      icon: Network,
    },
    {
      label: 'API Key Pools',
      value: status.api_key_pools.length,
      sub: `${status.api_key_pools.reduce((a, p) => a + p.keys_enabled, 0)} keys enabled`,
      tab: 'key-pools',
      icon: Boxes,
    },
  ];

  const kpis = [
    {
      label: '24h AI Requests',
      value: (u?.total_requests ?? 0).toLocaleString(),
      sub: `${u?.error_requests ?? 0} errors`,
    },
    {
      label: '24h Total Tokens',
      value: (u?.total_tokens ?? 0).toLocaleString(),
      sub:
        (u?.embedding_tokens ?? 0) > 0
          ? `${(u?.prompt_tokens ?? 0).toLocaleString()} in · ${(u?.completion_tokens ?? 0).toLocaleString()} out · ${(u?.embedding_tokens ?? 0).toLocaleString()} emb`
          : `${(u?.prompt_tokens ?? 0).toLocaleString()} in · ${(u?.completion_tokens ?? 0).toLocaleString()} out`,
    },
    {
      label: '24h Est. Cost',
      value: `$${(u?.total_cost_usd ?? 0).toFixed(4)}`,
      sub: 'Calculated from target pricing',
    },
    {
      label: 'Fallback Saves',
      value: (u?.fallback_requests ?? 0).toLocaleString(),
      sub: 'Auto-rerouted across tiers',
    },
    {
      label: 'Avg Latency / TTFT',
      value: `${(u?.avg_latency_ms ?? 0).toFixed(0)} ms`,
      sub: u?.avg_ttft_ms != null ? `TTFT ${u.avg_ttft_ms.toFixed(0)} ms` : 'HTTP Req/s: ' + (latestRps != null ? latestRps.toFixed(2) : '–'),
    },
  ];

  return (
    <div className="space-y-5">
      <Suspense fallback={null}>
        <LiveFlowChart compact onNavigate={onNavigate} />
      </Suspense>
      {/* Gateway Doctor quick health score badge */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 px-4 py-2.5 flex flex-wrap items-center justify-between gap-3 shadow-xs">
        <div className="flex items-center gap-2.5 text-xs">
          <Stethoscope className="w-4 h-4 text-[#1155CB] dark:text-blue-400 shrink-0" />
          <span className="font-semibold text-slate-800 dark:text-slate-100">Gateway Doctor</span>
          {doctorReport ? (
            <>
              <Badge
                tone={
                  doctorReport.score >= 90 ? 'emerald' : doctorReport.score >= 70 ? 'amber' : 'red'
                }
              >
                Score {doctorReport.score}/100
              </Badge>
              <span className="text-slate-500 dark:text-slate-400">
                {doctorReport.summary.error} error · {doctorReport.summary.warn} warn ·{' '}
                {doctorReport.summary.ok} ok
              </span>
            </>
          ) : (
            <span className="text-slate-500 dark:text-slate-400">No checkup run yet</span>
          )}
        </div>
        <a
          href={buildHref('doctor')}
          onClick={(e) => {
            if (isModifiedEvent(e)) return;
            e.preventDefault();
            onNavigate('doctor');
          }}
          className="inline-flex items-center gap-1 text-xs font-semibold text-[#1155CB] dark:text-blue-400 hover:underline"
        >
          {doctorReport ? 'View Doctor report' : 'Run checkup'} <ArrowRight className="w-3.5 h-3.5" />
        </a>
      </div>

      {/* Monthly Cost Forecast summary tile */}
      {forecast && (
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 px-4 py-2.5 flex flex-wrap items-center justify-between gap-3 shadow-xs">
          <div className="flex flex-wrap items-center gap-2.5 text-xs">
            <TrendingUp className="w-4 h-4 text-[#1155CB] dark:text-blue-400 shrink-0" />
            <span className="font-semibold text-slate-800 dark:text-slate-100">
              {forecast.month} Forecast:
            </span>
            <span className="font-bold text-slate-900 dark:text-white tabular-nums">
              ${forecast.totals.projected_usd.toFixed(2)}
            </span>
            <span className="text-slate-500 dark:text-slate-400 tabular-nums">
              (MTD ${forecast.totals.mtd_usd.toFixed(2)})
            </span>
            {forecast.budgets.global && (
              <Badge
                tone={
                  forecast.budgets.global.state === 'ok'
                    ? 'emerald'
                    : forecast.budgets.global.state === 'warn'
                      ? 'amber'
                      : 'red'
                }
              >
                Budget ${forecast.budgets.global.monthly_usd.toFixed(0)} · {forecast.budgets.global.state}
              </Badge>
            )}
          </div>
          <a
            href={buildHref('forecast')}
            onClick={(e) => {
              if (isModifiedEvent(e)) return;
              e.preventDefault();
              onNavigate('forecast');
            }}
            className="inline-flex items-center gap-1 text-xs font-semibold text-[#1155CB] dark:text-blue-400 hover:underline"
          >
            Cost Forecast details <ArrowRight className="w-3.5 h-3.5" />
          </a>
        </div>
      )}

      {/* Kong Entity Counters */}
      <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-5 gap-3.5">
        {entityCounters.map((c) => {
          const Icon = c.icon;
          const href =
            c.tab === 'gateway' && c.gatewayId
              ? buildGatewayHref(c.gatewayId, c.gatewayTab || 'overview')
              : buildHref(c.tab);
          return (
            <a
              key={c.label}
              href={href}
              onClick={(e) => {
                if (isModifiedEvent(e)) return;
                e.preventDefault();
                onNavigate(c.tab, undefined, {
                  gatewayId: c.gatewayId,
                  gatewayTab: c.gatewayTab,
                });
              }}
              className="group block text-left p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 hover:border-[#1155CB] transition-all shadow-xs"
            >
              <div className="flex items-center justify-between text-xs text-slate-500 dark:text-slate-400">
                <span className="font-medium">{c.label}</span>
                <Icon className="w-4 h-4 text-[#1155CB] dark:text-blue-400" />
              </div>
              <div className="mt-2 flex items-baseline justify-between">
                <span className="text-2xl font-bold text-slate-900 dark:text-white tabular-nums">
                  {c.value}
                </span>
                <ArrowRight className="w-3.5 h-3.5 text-slate-300 group-hover:text-[#1155CB] transition-colors" />
              </div>
              <div className="mt-1 text-[11px] text-slate-500 dark:text-slate-400 truncate">
                {c.sub}
              </div>
            </a>
          );
        })}
      </div>

      {/* OAuth needs_reauth warning banner */}
      {(status.oauth_needs_reauth ?? 0) > 0 && (
        <div className="rounded-xl border border-red-200 bg-red-50/70 dark:border-red-900/70 dark:bg-red-950/30 px-4 py-3 flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-2.5 text-xs">
            <AlertTriangle className="w-4 h-4 text-red-600 dark:text-red-400 shrink-0" />
            <span className="font-semibold text-red-800 dark:text-red-200">
              {status.oauth_needs_reauth} OAuth connection(s) need to be reconnected (needs_reauth).
            </span>
            <span className="text-red-700 dark:text-red-300">
              The token expired or was revoked; the gateway stopped using the connection.
            </span>
          </div>
          <a
            href={buildHref('oauth-pools')}
            onClick={(e) => {
              if (isModifiedEvent(e)) return;
              e.preventDefault();
              onNavigate('oauth-pools');
            }}
            className="text-xs font-semibold text-red-700 dark:text-red-300 hover:underline"
          >
            Open OAuth Pools to reconnect →
          </a>
        </div>
      )}

      {/* Onboarding Get Started checklist when no combos are configured yet */}
      {!status.endpoints.admin.enabled && (
        <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-xs text-slate-500">
          {ADMIN_DISABLED_MESSAGE}
        </div>
      )}

      {status.endpoints.admin.enabled && liveCombos === 0 && (
        <div className="p-5 rounded-xl bg-white dark:bg-[#111827] border border-blue-200 dark:border-blue-900/60 space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <h2 className="text-sm font-semibold text-slate-900 dark:text-white">Get started</h2>
              <p className="text-xs text-slate-500 dark:text-slate-400">
                Set up the gateway in 3 steps to send your first request.
              </p>
            </div>
            <div className="flex items-center gap-2.5">
              {draft && onChangeDraft && (
                <button
                  type="button"
                  onClick={() => setWizardOpen(true)}
                  className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
                >
                  <Sparkles className="w-3.5 h-3.5" /> Add common providers
                </button>
              )}
              <span className="text-[11px] font-medium text-slate-500">
                {onboardingSteps.filter((s) => s.done).length} / {onboardingSteps.length} done
              </span>
            </div>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
            {onboardingSteps.map((step) => (
              <div
                key={step.id}
                className={`p-3.5 rounded-lg border flex flex-col justify-between gap-2.5 ${
                  step.done
                    ? 'border-emerald-200 dark:border-emerald-900/60 bg-emerald-50/40 dark:bg-emerald-950/20'
                    : 'border-slate-200 dark:border-slate-800 bg-slate-50/60 dark:bg-slate-900/40'
                }`}
              >
                <div className="flex items-start gap-2">
                  {step.done ? (
                    <CheckCircle2 className="w-4 h-4 text-emerald-600 dark:text-emerald-400 shrink-0 mt-0.5" />
                  ) : (
                    <Circle className="w-4 h-4 text-slate-400 shrink-0 mt-0.5" />
                  )}
                  <div className="min-w-0">
                    <div className="text-xs font-semibold text-slate-900 dark:text-white">
                      {step.title}
                    </div>
                    <div className="text-[11px] text-slate-500 dark:text-slate-400 mt-0.5">
                      {step.description}
                    </div>
                  </div>
                </div>
                <a
                  href={buildGatewayHref(step.gatewayId, step.gatewayTab)}
                  onClick={(e) => {
                    if (isModifiedEvent(e)) return;
                    e.preventDefault();
                    onNavigate('gateway', undefined, {
                      gatewayId: step.gatewayId,
                      gatewayTab: step.gatewayTab,
                    });
                  }}
                  className="inline-flex items-center gap-1 text-xs font-medium text-[#1155CB] dark:text-blue-400 hover:underline self-start"
                >
                  {step.cta} <ArrowRight className="w-3 h-3" />
                </a>
              </div>
            ))}
          </div>
        </div>
      )}

      {/* Gateway Groups Quick Grid */}
      {gatewaysList.length > 0 && (
        <div className="space-y-2">
          {status.endpoints.admin.enabled && liveCombos > 0 && draft && onChangeDraft && (
            <div className="flex justify-end">
              <button
                type="button"
                onClick={() => setWizardOpen(true)}
                className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] bg-white dark:bg-[#111827]"
              >
                <Sparkles className="w-3.5 h-3.5 text-[#1155CB]" /> Add common providers
              </button>
            </div>
          )}
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
            {gatewaysList.map((gw) => {
            const Icon = gatewayIcon(gw.kind);
            const href = buildGatewayHref(gw.id, 'overview');
            return (
              <a
                key={gw.id}
                href={href}
                onClick={(e) => {
                  if (isModifiedEvent(e)) return;
                  e.preventDefault();
                  onNavigate('gateway', undefined, { gatewayId: gw.id, gatewayTab: 'overview' });
                }}
                className="flex items-center justify-between p-3.5 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 hover:border-[#1155CB] transition-colors"
              >
                <div className="min-w-0">
                  <div className="flex items-center gap-2">
                    <Icon className="w-4 h-4 text-[#1155CB] shrink-0" />
                    <span className="font-mono font-semibold text-xs truncate">{gw.id}</span>
                    <Badge tone={gw.enabled ? 'emerald' : 'neutral'}>{gw.kind}</Badge>
                  </div>
                  <div className="mt-1 text-[11px] font-mono text-slate-500 truncate">
                    {gw.path} · {gw.providers_count}p / {gw.combos_count}c
                  </div>
                </div>
                <div className="text-right shrink-0 ml-2 text-[11px] tabular-nums">
                  <div className="font-semibold">{gw.requests_24h} req</div>
                  <div className={gw.errors_24h > 0 ? 'text-red-500' : 'text-slate-400'}>
                    {gw.errors_24h} err
                  </div>
                </div>
              </a>
            );
            })}
          </div>
        </div>
      )}

      {draft && onChangeDraft && wizardOpen && (
        <Suspense fallback={<p role="status">Loading setup…</p>}>
        <ProviderSetupWizardModal
          open={wizardOpen}
          gatewayId={defaultGatewayId}
          gatewayKind={draft.gateways?.[defaultGatewayId]?.kind || 'llm'}
          draft={draft}
          onClose={() => setWizardOpen(false)}
          onChangeDraft={onChangeDraft}
          onToast={onToast || (() => {})}
        />
        </Suspense>
      )}

      {/* 24h AI Gateway KPIs */}
      <div className="grid grid-cols-2 lg:grid-cols-5 gap-3.5">
        {kpis.map((k) => (
          <div
            key={k.label}
            className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800"
          >
            <div className="text-xs text-slate-500 dark:text-slate-400">{k.label}</div>
            <div className="text-xl font-bold text-slate-900 dark:text-white mt-1 tabular-nums">
              {k.value}
            </div>
            <div className="text-[11px] text-slate-400 mt-0.5 truncate">{k.sub}</div>
          </div>
        ))}
      </div>

      {/* Most Error-Prone Key Alert */}
      {u?.most_failing_key && (
        <div className="rounded-xl border border-red-200 bg-red-50/70 dark:border-red-900/70 dark:bg-red-950/30 px-4 py-3 flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-2.5 text-xs">
            <Flame className="w-4 h-4 text-red-600 dark:text-red-400 shrink-0" />
            <span className="font-semibold text-red-800 dark:text-red-200">
              Most Error-Prone Key (24h):
            </span>
            <span className="font-mono font-semibold text-slate-900 dark:text-white">
              {u.most_failing_key.provider} / {u.most_failing_key.key_label}
            </span>
            <Badge tone="red">#1 Most Errors</Badge>
            <span className="text-red-700 dark:text-red-300 tabular-nums">
              {u.most_failing_key.error_count} errors /{' '}
              {Math.max(u.most_failing_key.attempts, u.most_failing_key.requests)} attempts (
              {(u.most_failing_key.error_rate * 100).toFixed(1)}%)
            </span>
          </div>
          <a
            href={buildHref('usage')}
            onClick={(e) => {
              if (isModifiedEvent(e)) return;
              e.preventDefault();
              onNavigate('usage');
            }}
            className="text-xs font-medium text-red-700 dark:text-red-300 hover:underline"
          >
            View key analytics →
          </a>
        </div>
      )}

      {/* Charts Row */}
      <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4">
          <div className="flex items-center justify-between mb-3">
            <div>
              <h2 className="text-sm font-semibold text-slate-900 dark:text-white">
                24h LLM Token Traffic
              </h2>
              <p className="text-xs text-slate-500">Hourly token consumption from SQLite</p>
            </div>
            <a
              href={buildHref('usage')}
              onClick={(e) => {
                if (isModifiedEvent(e)) return;
                e.preventDefault();
                onNavigate('usage');
              }}
              className="text-xs text-[#1155CB] dark:text-blue-400 hover:underline font-medium"
            >
              View analytics →
            </a>
          </div>
          <BarSeries buckets={u?.timeseries || []} valueKey="tokens" height={110} />
        </div>

        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4">
          <div className="flex items-center justify-between mb-3">
            <div>
              <h2 className="text-sm font-semibold text-slate-900 dark:text-white">
                Gateway Live Throughput (req/s)
              </h2>
              <p className="text-xs text-slate-500">
                Total HTTP requests: {status.metrics.total_requests.toLocaleString()} · Error rate:{' '}
                {status.metrics.error_rate.toFixed(2)}%
              </p>
            </div>
            <Badge tone="blue">
              <Activity className="w-3 h-3" />
              {latestRps != null ? `${latestRps.toFixed(2)}/s` : 'live'}
            </Badge>
          </div>
          <SparklineArea values={rpsSeries} height={110} />
        </div>
      </div>

      {/* 24h Usage by Account Summary */}
      {u && u.by_account.length > 0 && (
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4">
          <div className="flex items-center justify-between mb-3">
            <div>
              <h2 className="text-sm font-semibold text-slate-900 dark:text-white">
                24h Usage by Account
              </h2>
              <p className="text-xs text-slate-500">
                Requests, errors, and embedding input tokens per consumer key
              </p>
            </div>
            <a
              href={buildHref('usage')}
              onClick={(e) => {
                if (isModifiedEvent(e)) return;
                e.preventDefault();
                onNavigate('usage');
              }}
              className="text-xs text-[#1155CB] dark:text-blue-400 hover:underline font-medium"
            >
              Account &amp; key charts →
            </a>
          </div>
          <HorizontalBarChart
            items={u.by_account.slice(0, 5).map((a) => ({
              id: a.account_id ?? '__master__',
              label: a.account_name,
              sublabel: a.embedding_tokens > 0 ? `${a.embedding_tokens.toLocaleString()} emb` : undefined,
              value: a.requests,
              secondaryErrorValue: a.errors,
              valueLabel: `${a.requests.toLocaleString()} req · ${a.total_tokens.toLocaleString()} tok`,
            }))}
            onSelect={() => onNavigate('usage')}
          />
        </div>
      )}

      {/* Circuit Breaker / Model Targets Health + Recent HTTP Requests */}
      <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
          <div className="px-4 py-3 border-b border-slate-200 dark:border-slate-800 flex items-center justify-between">
            <div>
              <h2 className="text-sm font-semibold">LLM Target Circuit Breakers</h2>
              <p className="text-xs text-slate-500">Live cooldown status across model tiers</p>
            </div>
            {status.llm.active_cooldowns > 0 && (
              <button
                onClick={onResetAllCooldowns}
                className="inline-flex items-center gap-1 px-2.5 py-1 rounded-lg text-xs font-medium bg-amber-50 text-amber-700 border border-amber-200 hover:bg-amber-100 dark:bg-amber-950/60 dark:text-amber-300 dark:border-amber-800"
              >
                <RefreshCw className="w-3 h-3" />
                Reset Cooldowns
              </button>
            )}
          </div>
          <div className="overflow-x-auto">
            {healthSnapshots.length ? (
              <table className="w-full text-xs">
                <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500">
                  <tr>
                    <th className="text-left px-4 py-2 font-medium">Virtual Model</th>
                    <th className="text-left px-4 py-2 font-medium">Target</th>
                    <th className="text-left px-4 py-2 font-medium">Status</th>
                    <th className="text-right px-4 py-2 font-medium">Req / Fail</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                  {healthSnapshots.slice(0, 8).map((h, i) => (
                    <tr key={`${h.model_id}-${h.provider}-${h.target_model}-${i}`}>
                      <td className="px-4 py-2.5 font-mono font-medium">{h.model_id}</td>
                      <td className="px-4 py-2.5 font-mono text-slate-600 dark:text-slate-300">
                        {h.provider}/{h.target_model}
                      </td>
                      <td className="px-4 py-2.5">
                        {h.healthy ? (
                          <Badge tone="emerald">
                            <CheckCircle2 className="w-3 h-3" /> healthy
                          </Badge>
                        ) : (
                          <Badge tone="amber">
                            <AlertTriangle className="w-3 h-3" /> cooldown {h.cooldown_remaining_secs}s
                          </Badge>
                        )}
                      </td>
                      <td className="px-4 py-2.5 text-right tabular-nums text-slate-500">
                        {h.total_requests} / {h.total_failures}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <div className="p-6 text-center text-xs text-slate-400">
                No LLM model targets configured yet.{' '}
                <a
                  href={buildGatewayHref(gatewaysList[0]?.id || 'llm', 'combos')}
                  onClick={(e) => {
                    if (isModifiedEvent(e)) return;
                    e.preventDefault();
                    onNavigate('gateway', undefined, {
                      gatewayId: gatewaysList[0]?.id || 'llm',
                      gatewayTab: 'combos',
                    });
                  }}
                  className="text-[#1155CB] hover:underline"
                >
                  Configure combos
                </a>
              </div>
            )}
          </div>
        </div>

        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
          <div className="px-4 py-3 border-b border-slate-200 dark:border-slate-800 flex items-center justify-between">
            <div>
              <h2 className="text-sm font-semibold">Recent Proxy Requests</h2>
              <p className="text-xs text-slate-500">In-memory gateway HTTP/MCP traffic</p>
            </div>
          </div>
          <div className="overflow-x-auto">
            {status.metrics.recent_requests.length ? (
              <table className="w-full text-xs">
                <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500">
                  <tr>
                    <th className="text-left px-4 py-2 font-medium">Time</th>
                    <th className="text-left px-4 py-2 font-medium">Method</th>
                    <th className="text-left px-4 py-2 font-medium">Path</th>
                    <th className="text-left px-4 py-2 font-medium">Status</th>
                    <th className="text-right px-4 py-2 font-medium">Latency</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                  {status.metrics.recent_requests.slice(0, 8).map((r, i) => (
                    <tr key={i}>
                      <td className="px-4 py-2 text-slate-400 whitespace-nowrap">
                        {new Date(r.timestamp).toLocaleTimeString()}
                      </td>
                      <td className="px-4 py-2 font-mono">{r.method}</td>
                      <td className="px-4 py-2 font-mono truncate max-w-[180px]">{r.path}</td>
                      <td className="px-4 py-2">
                        <StatusCodeBadge code={r.status} />
                      </td>
                      <td className="px-4 py-2 text-right tabular-nums">
                        {r.latency_ms.toFixed(1)} ms
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <div className="p-6 text-center text-xs text-slate-400">
                No HTTP proxy requests recorded since last reload.
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
