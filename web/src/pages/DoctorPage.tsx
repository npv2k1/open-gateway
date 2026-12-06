import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  AlertCircle,
  AlertTriangle,
  ArrowRight,
  CheckCircle2,
  Play,
  RefreshCw,
  Stethoscope,
} from 'lucide-react';
import { Badge } from '../components/Badges';
import { api, getBasePath } from '../lib/api';
import { isModifiedEvent, normalizeBase, parseRoute, type GatewayTab, type NavTab } from '../lib/router';
import type { DoctorFinding, DoctorReport, DoctorSeverity, GatewayConfig } from '../types';

const AREA_LABELS: Record<string, string> = {
  providers: 'Providers & API Keys',
  combos: 'Combos & Failover',
  oauth: 'OAuth Pools & Secrets',
  routing: 'Auto-Routing & Bridges',
  pricing: 'Pricing & Cost Tracking',
  env: 'Environment Variables',
  gateways: 'Gateway Groups',
};

function severityBadge(sev: DoctorSeverity) {
  if (sev === 'error') {
    return <Badge tone="red">Error</Badge>;
  }
  if (sev === 'warn') {
    return <Badge tone="amber">Warn</Badge>;
  }
  return <Badge tone="emerald">OK</Badge>;
}

function severityIcon(sev: DoctorSeverity) {
  if (sev === 'error') {
    return <AlertCircle className="w-4 h-4 text-red-600 dark:text-red-400 shrink-0 mt-0.5" />;
  }
  if (sev === 'warn') {
    return <AlertTriangle className="w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5" />;
  }
  return <CheckCircle2 className="w-4 h-4 text-emerald-600 dark:text-emerald-400 shrink-0 mt-0.5" />;
}

function scoreTone(score: number) {
  if (score >= 90) return 'text-emerald-600 dark:text-emerald-400 border-emerald-200 dark:border-emerald-900/60 bg-emerald-50/70 dark:bg-emerald-950/30';
  if (score >= 70) return 'text-amber-600 dark:text-amber-400 border-amber-200 dark:border-amber-900/60 bg-amber-50/70 dark:bg-amber-950/30';
  return 'text-red-600 dark:text-red-400 border-red-200 dark:border-red-900/60 bg-red-50/70 dark:bg-red-950/30';
}

export function DoctorPage({
  draft,
  onNavigate,
  onReportChange,
  onToast,
}: {
  draft: GatewayConfig | null;
  onNavigate: (
    tab: NavTab,
    query?: Record<string, string>,
    opts?: { gatewayId?: string; gatewayTab?: GatewayTab; captureId?: string; oauthPoolId?: string },
  ) => void;
  onReportChange?: (report: DoctorReport | null) => void;
  onToast: (msg: string) => void;
}) {
  const [report, setReport] = useState<DoctorReport | null>(null);
  const [loadingLast, setLoadingLast] = useState(true);
  const [running, setRunning] = useState(false);
  const [live, setLive] = useState(true);
  const [gatewayFilter, setGatewayFilter] = useState<string>('');
  const [severityFilter, setSeverityFilter] = useState<'all' | DoctorSeverity>('all');
  const [error, setError] = useState<string | null>(null);

  const gatewayIds = useMemo(() => Object.keys(draft?.gateways || {}), [draft]);

  const loadLast = useCallback(async () => {
    setLoadingLast(true);
    setError(null);
    try {
      const last = await api.getLastDoctorReport();
      setReport(last);
      onReportChange?.(last);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoadingLast(false);
    }
  }, [onReportChange]);

  useEffect(() => {
    void loadLast();
  }, [loadLast]);

  const runCheckup = async () => {
    setRunning(true);
    setError(null);
    try {
      const next = await api.runDoctor({
        live,
        gateway: gatewayFilter || undefined,
      });
      setReport(next);
      onReportChange?.(next);
      onToast(
        `Checkup completed (${next.score}/100 · ${next.summary.error} error, ${next.summary.warn} warn)`,
      );
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      setError(msg);
      onToast(`Doctor checkup failed: ${msg}`);
    } finally {
      setRunning(false);
    }
  };

  const navigateUiPath = (uiPath: string) => {
    const base = normalizeBase(getBasePath());
    const full = uiPath.startsWith('/') ? `${base}${uiPath}` : `${base}/${uiPath}`;
    const parsed = parseRoute(full, '', base);
    onNavigate(parsed.tab, parsed.query, {
      gatewayId: parsed.gatewayId,
      gatewayTab: parsed.gatewayTab,
      captureId: parsed.captureId,
      oauthPoolId: parsed.oauthPoolId,
    });
  };

  const filteredFindings = useMemo(() => {
    if (!report) return [];
    if (severityFilter === 'all') return report.findings;
    return report.findings.filter((f) => f.severity === severityFilter);
  }, [report, severityFilter]);

  const grouped = useMemo(() => {
    const groups = new Map<string, DoctorFinding[]>();
    for (const f of filteredFindings) {
      const list = groups.get(f.area) || [];
      list.push(f);
      groups.set(f.area, list);
    }
    return Array.from(groups.entries());
  }, [filteredFindings]);

  const basePath = normalizeBase(getBasePath());

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-lg font-bold text-slate-900 dark:text-white flex items-center gap-2">
            <Stethoscope className="w-5 h-5 text-[#1155CB]" /> Gateway Doctor
          </h1>
          <p className="text-xs text-slate-500 dark:text-slate-400">
            One-click diagnostic checkup across config, credentials, OAuth pools, combos, and upstream routes with concrete fix actions.
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <label className="inline-flex items-center gap-2 px-3 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] text-xs cursor-pointer">
            <input
              type="checkbox"
              checked={live}
              onChange={(e) => setLive(e.target.checked)}
              className="rounded border-slate-300"
            />
            <span className="font-medium text-slate-700 dark:text-slate-200">Live probes</span>
          </label>

          <select
            value={gatewayFilter}
            onChange={(e) => setGatewayFilter(e.target.value)}
            className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] text-xs text-slate-700 dark:text-slate-200"
            aria-label="Filter gateway scope"
          >
            <option value="">All gateways</option>
            {gatewayIds.map((gid) => (
              <option key={gid} value={gid}>
                Gateway: {gid}
              </option>
            ))}
          </select>

          <button
            type="button"
            onClick={() => void runCheckup()}
            disabled={running}
            className="inline-flex items-center gap-1.5 px-4 py-1.5 rounded-lg text-xs font-semibold bg-[#1155CB] hover:bg-[#0D44A5] text-white disabled:opacity-50"
          >
            {running ? <RefreshCw className="w-3.5 h-3.5 animate-spin" /> : <Play className="w-3.5 h-3.5" />}
            {running ? 'Running checkup…' : 'Run checkup'}
          </button>
        </div>
      </div>

      {error && (
        <div className="p-3 rounded-lg border border-red-200 dark:border-red-900 bg-red-50 dark:bg-red-950/30 text-xs text-red-700 dark:text-red-300">
          {error}
        </div>
      )}

      {report ? (
        <>
          {/* Health Score & Summary Strip */}
          <div className="grid grid-cols-1 md:grid-cols-4 gap-3.5">
            <div className={`p-4 rounded-xl border ${scoreTone(report.score)}`}>
              <div className="text-[11px] font-semibold uppercase tracking-wider opacity-80">
                Health Score
              </div>
              <div className="mt-1 flex items-baseline gap-1.5">
                <span className="text-3xl font-bold tabular-nums">{report.score}</span>
                <span className="text-xs opacity-75">/ 100</span>
              </div>
              <div className="mt-1 text-[11px] opacity-80">
                Checked in {report.duration_ms}ms · {new Date(report.started_at).toLocaleTimeString()}
              </div>
            </div>

            <button
              type="button"
              onClick={() => setSeverityFilter(severityFilter === 'error' ? 'all' : 'error')}
              className={`text-left p-4 rounded-xl border transition-colors ${
                severityFilter === 'error'
                  ? 'border-red-400 bg-red-50/70 dark:bg-red-950/30'
                  : 'border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] hover:border-red-300'
              }`}
            >
              <div className="text-xs text-slate-500 dark:text-slate-400">Errors</div>
              <div className="mt-1 text-2xl font-bold text-red-600 dark:text-red-400 tabular-nums">
                {report.summary.error}
              </div>
              <div className="mt-1 text-[11px] text-slate-500">Critical configuration or upstream failures</div>
            </button>

            <button
              type="button"
              onClick={() => setSeverityFilter(severityFilter === 'warn' ? 'all' : 'warn')}
              className={`text-left p-4 rounded-xl border transition-colors ${
                severityFilter === 'warn'
                  ? 'border-amber-400 bg-amber-50/70 dark:bg-amber-950/30'
                  : 'border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] hover:border-amber-300'
              }`}
            >
              <div className="text-xs text-slate-500 dark:text-slate-400">Warnings</div>
              <div className="mt-1 text-2xl font-bold text-amber-600 dark:text-amber-400 tabular-nums">
                {report.summary.warn}
              </div>
              <div className="mt-1 text-[11px] text-slate-500">Missing fallbacks, pricing blind spots, quotas</div>
            </button>

            <button
              type="button"
              onClick={() => setSeverityFilter(severityFilter === 'ok' ? 'all' : 'ok')}
              className={`text-left p-4 rounded-xl border transition-colors ${
                severityFilter === 'ok'
                  ? 'border-emerald-400 bg-emerald-50/70 dark:bg-emerald-950/30'
                  : 'border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] hover:border-emerald-300'
              }`}
            >
              <div className="text-xs text-slate-500 dark:text-slate-400">Passed</div>
              <div className="mt-1 text-2xl font-bold text-emerald-600 dark:text-emerald-400 tabular-nums">
                {report.summary.ok}
              </div>
              <div className="mt-1 text-[11px] text-slate-500">Healthy keys, pools, routes, and combos</div>
            </button>
          </div>

          {/* Filter indicator */}
          {severityFilter !== 'all' && (
            <div className="flex items-center justify-between px-3 py-2 rounded-lg bg-slate-100 dark:bg-slate-800/60 text-xs">
              <span>
                Showing <b>{filteredFindings.length}</b> finding(s) filtered by{' '}
                <b className="uppercase">{severityFilter}</b>
              </span>
              <button
                type="button"
                onClick={() => setSeverityFilter('all')}
                className="text-[#1155CB] dark:text-blue-400 font-medium hover:underline"
              >
                Show all
              </button>
            </div>
          )}

          {/* Findings grouped by area */}
          <div className="space-y-4">
            {grouped.map(([area, items]) => (
              <div
                key={area}
                className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden shadow-xs"
              >
                <div className="px-4 py-2.5 border-b border-slate-100 dark:border-slate-800 bg-slate-50/70 dark:bg-slate-900/40 flex items-center justify-between">
                  <span className="text-xs font-semibold text-slate-800 dark:text-slate-100">
                    {AREA_LABELS[area] || area}
                  </span>
                  <span className="text-[11px] text-slate-500 tabular-nums">
                    {items.length} item(s)
                  </span>
                </div>
                <div className="divide-y divide-slate-100 dark:divide-slate-800">
                  {items.map((f) => {
                    const href = `${basePath}${f.ui_path.startsWith('/') ? f.ui_path : `/${f.ui_path}`}`;
                    return (
                      <div key={f.id} className="p-4 flex flex-col sm:flex-row sm:items-start justify-between gap-3">
                        <div className="flex items-start gap-2.5 min-w-0 flex-1">
                          {severityIcon(f.severity)}
                          <div className="min-w-0 flex-1 space-y-1">
                            <div className="flex flex-wrap items-center gap-2">
                              {severityBadge(f.severity)}
                              <span className="text-sm font-semibold text-slate-900 dark:text-white">
                                {f.title}
                              </span>
                              <code className="text-[11px] px-1.5 py-0.5 rounded bg-slate-100 dark:bg-slate-800 text-slate-600 dark:text-slate-300">
                                {f.subject}
                              </code>
                            </div>
                            <p className="text-xs text-slate-600 dark:text-slate-300 break-words">
                              {f.detail}
                            </p>
                            {f.fix && (
                              <div className="mt-1.5 text-xs px-2.5 py-1.5 rounded-md bg-blue-50/70 dark:bg-blue-950/30 border border-blue-200/70 dark:border-blue-900/50 text-blue-900 dark:text-blue-200">
                                <span className="font-semibold">Fix:</span> {f.fix}
                              </div>
                            )}
                          </div>
                        </div>
                        {f.ui_path && (
                          <a
                            href={href}
                            onClick={(e) => {
                              if (isModifiedEvent(e)) return;
                              e.preventDefault();
                              navigateUiPath(f.ui_path);
                            }}
                            className="shrink-0 inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 text-xs font-medium text-[#1155CB] dark:text-blue-400 hover:bg-blue-50 dark:hover:bg-blue-950/30"
                          >
                            {f.severity === 'ok' ? 'Inspect' : 'Go fix'}
                            <ArrowRight className="w-3.5 h-3.5" />
                          </a>
                        )}
                      </div>
                    );
                  })}
                </div>
              </div>
            ))}
          </div>
        </>
      ) : (
        <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center space-y-3">
          <Stethoscope className="w-8 h-8 text-[#1155CB] mx-auto" />
          <div className="text-sm font-semibold text-slate-900 dark:text-white">
            {loadingLast ? 'Loading last checkup…' : 'No diagnostic checkup has been run yet'}
          </div>
          <p className="text-xs text-slate-500 max-w-md mx-auto">
            Click <b>Run checkup</b> to inspect config integrity, $ENV variables, OAuth connections, provider keys, and live combo routing.
          </p>
          {!loadingLast && (
            <div>
              <button
                type="button"
                onClick={() => void runCheckup()}
                disabled={running}
                className="inline-flex items-center gap-1.5 px-4 py-2 rounded-lg text-xs font-semibold bg-[#1155CB] hover:bg-[#0D44A5] text-white"
              >
                <Play className="w-3.5 h-3.5" /> Run checkup
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
