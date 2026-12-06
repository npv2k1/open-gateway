import { useCallback, useEffect, useState } from 'react';
import {
  AlertTriangle,
  Plus,
  RefreshCw,
  Trash2,
  TrendingDown,
  TrendingUp,
} from 'lucide-react';
import { Badge } from '../components/Badges';
import { ForecastCumulativeChart } from '../components/MiniCharts';
import { api } from '../lib/api';
import type {
  BudgetConfig,
  BudgetScopeConfig,
  BudgetScopeKind,
  BudgetState,
  ForecastBreakdownRow,
  ForecastResponse,
  GatewayConfig,
} from '../types';

type BreakdownTab = 'combos' | 'gateways' | 'providers' | 'virtual_keys';

function currentUtcMonth(): string {
  const now = new Date();
  return `${now.getUTCFullYear()}-${String(now.getUTCMonth() + 1).padStart(2, '0')}`;
}

function budgetTone(state: BudgetState): 'emerald' | 'amber' | 'red' {
  if (state === 'ok') return 'emerald';
  if (state === 'warn') return 'amber';
  return 'red';
}

function budgetLabel(state: BudgetState): string {
  switch (state) {
    case 'ok':
      return 'On track';
    case 'warn':
      return 'Approaching warn limit';
    case 'over':
      return 'Projected over budget';
    case 'exceeded':
      return 'Budget exceeded';
  }
}

export function CostForecastPage({
  draft,
  onChangeDraft,
  onToast,
}: {
  draft: GatewayConfig | null;
  onChangeDraft: (updater: (next: GatewayConfig) => void) => void;
  onToast: (msg: string) => void;
}) {
  const [month, setMonth] = useState<string>(currentUtcMonth);
  const [data, setData] = useState<ForecastResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [dimTab, setDimTab] = useState<BreakdownTab>('combos');

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const res = await api.getCostForecast(month);
      setData(res);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }, [month]);

  useEffect(() => {
    void load();
  }, [load]);

  const budgetDraft: BudgetConfig = draft?.budget || {
    monthly_usd: null,
    warn_pct: 80,
    scopes: [],
  };

  const patchBudget = (updater: (b: BudgetConfig) => BudgetConfig) => {
    onChangeDraft((next) => {
      const cur: BudgetConfig = {
        monthly_usd: next.budget?.monthly_usd ?? null,
        warn_pct: next.budget?.warn_pct ?? 80,
        scopes: [...(next.budget?.scopes || [])],
      };
      next.budget = updater(cur);
    });
  };

  const updateScope = (idx: number, patch: Partial<BudgetScopeConfig>) => {
    patchBudget((b) => ({
      ...b,
      scopes: (b.scopes || []).map((sc, i) => (i === idx ? { ...sc, ...patch } : sc)),
    }));
  };

  const addScope = () => {
    patchBudget((b) => ({
      ...b,
      scopes: [
        ...(b.scopes || []),
        { kind: 'combo', id: '', monthly_usd: 10 },
      ],
    }));
  };

  const removeScope = (idx: number) => {
    patchBudget((b) => ({
      ...b,
      scopes: (b.scopes || []).filter((_, i) => i !== idx),
    }));
  };

  const rows: ForecastBreakdownRow[] = data ? data.breakdowns[dimTab] : [];
  const globalBudget = data?.budgets.global ?? null;

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-lg font-bold text-slate-900 dark:text-white flex items-center gap-2">
            <TrendingUp className="w-5 h-5 text-[#1155CB]" /> Cost Forecast &amp; Monthly Budget
          </h1>
          <p className="text-xs text-slate-500 dark:text-slate-400">
            Projected monthly spend (70% trailing-7d + 30% MTD UTC daily blend), top movers, cache savings, and informational budget gauges.
          </p>
        </div>

        <div className="flex items-center gap-2">
          <input
            type="month"
            value={month}
            onChange={(e) => setMonth(e.target.value || currentUtcMonth())}
            className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] text-xs font-mono"
            aria-label="Forecast month"
          />
          <button
            type="button"
            onClick={() => {
              void load();
              onToast('Refreshed cost forecast');
            }}
            disabled={loading}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 text-xs font-medium hover:bg-slate-50 dark:hover:bg-slate-800"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loading ? 'animate-spin' : ''}`} />
            Refresh
          </button>
        </div>
      </div>

      {error && (
        <div className="p-3 rounded-lg border border-red-200 dark:border-red-900 bg-red-50 dark:bg-red-950/30 text-xs text-red-700 dark:text-red-300">
          {error}
        </div>
      )}

      {data && (
        <>
          {/* Headline projection + Budget gauge */}
          <div className="grid grid-cols-1 lg:grid-cols-3 gap-4">
            <div className="lg:col-span-2 p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-2.5 shadow-xs">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="text-xs font-semibold uppercase tracking-wider text-slate-500">
                  Headline Pace ({data.month} · {data.timezone})
                </div>
                <div className="flex items-center gap-2">
                  {data.totals.low_confidence && (
                    <Badge tone="amber">Low confidence</Badge>
                  )}
                  {data.totals.used_prev_month_fallback && (
                    <Badge tone="blue">Prev-month 7d fallback</Badge>
                  )}
                </div>
              </div>

              <div className="text-sm sm:text-base text-slate-900 dark:text-white">
                At this pace you will spend{' '}
                <span className="text-xl font-bold text-[#1155CB] dark:text-blue-400 tabular-nums">
                  ${data.totals.projected_usd.toFixed(2)}
                </span>{' '}
                this month
                {globalBudget && (
                  <>
                    {' '}
                    <span className="text-slate-500">
                      (budget ${globalBudget.monthly_usd.toFixed(2)} →{' '}
                      {globalBudget.estimated_cross_date ? (
                        <span className="font-semibold text-red-600 dark:text-red-400">
                          {globalBudget.state === 'exceeded' ? 'exceeded' : 'over'} by{' '}
                          {globalBudget.estimated_cross_date}
                        </span>
                      ) : (
                        <span className="font-semibold text-emerald-600 dark:text-emerald-400">
                          {budgetLabel(globalBudget.state).toLowerCase()}
                        </span>
                      )}
                      )
                    </span>
                  </>
                )}
              </div>

              <div className="grid grid-cols-2 sm:grid-cols-4 gap-3 pt-1 text-xs">
                <div>
                  <div className="text-slate-400">MTD Actual</div>
                  <div className="font-bold text-slate-900 dark:text-white tabular-nums">
                    ${data.totals.mtd_usd.toFixed(2)}
                  </div>
                </div>
                <div>
                  <div className="text-slate-400">14d Confidence Band</div>
                  <div className="font-semibold text-slate-700 dark:text-slate-200 tabular-nums">
                    ${data.totals.band_low_usd.toFixed(2)} – ${data.totals.band_high_usd.toFixed(2)}
                  </div>
                </div>
                <div>
                  <div className="text-slate-400">Blended Rate / Day</div>
                  <div className="font-semibold text-slate-700 dark:text-slate-200 tabular-nums">
                    ${data.totals.blended_daily_rate_usd.toFixed(2)}/d
                  </div>
                </div>
                <div>
                  <div className="text-slate-400">Cache Savings MTD</div>
                  <div className="font-semibold text-emerald-600 dark:text-emerald-400 tabular-nums">
                    ${data.totals.saved_cost_mtd_usd.toFixed(2)}
                  </div>
                </div>
              </div>
            </div>

            {/* Budget Gauge Card */}
            <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-2.5 shadow-xs">
              <div className="flex items-center justify-between">
                <span className="text-xs font-semibold text-slate-700 dark:text-slate-200">
                  Global Budget Gauge
                </span>
                {globalBudget && (
                  <Badge tone={budgetTone(globalBudget.state)}>
                    {budgetLabel(globalBudget.state)}
                  </Badge>
                )}
              </div>
              {globalBudget ? (
                <>
                  <div className="h-3 w-full rounded-full bg-slate-100 dark:bg-slate-800 overflow-hidden relative">
                    <div
                      className="h-full bg-[#1155CB]"
                      style={{ width: `${Math.min(100, globalBudget.mtd_pct)}%` }}
                      title={`MTD ${globalBudget.mtd_pct.toFixed(1)}%`}
                    />
                  </div>
                  <div className="flex justify-between text-[11px] text-slate-500 tabular-nums">
                    <span>MTD: {globalBudget.mtd_pct.toFixed(1)}%</span>
                    <span>Projected: {globalBudget.projected_pct.toFixed(1)}%</span>
                  </div>
                  {data.budgets.scopes.length > 0 && (
                    <div className="pt-2 border-t border-slate-100 dark:border-slate-800 space-y-1.5 max-h-24 overflow-y-auto">
                      {data.budgets.scopes.map((sc) => (
                        <div
                          key={`${sc.scope}:${sc.id}`}
                          className="flex items-center justify-between text-[11px]"
                        >
                          <span className="truncate text-slate-600 dark:text-slate-300">
                            {sc.scope}: <code>{sc.label}</code>
                          </span>
                          <span className="flex items-center gap-1.5 shrink-0 tabular-nums">
                            <span>
                              ${sc.projected_usd.toFixed(2)}/${sc.monthly_usd.toFixed(0)}
                            </span>
                            <Badge tone={budgetTone(sc.state)}>{sc.state}</Badge>
                          </span>
                        </div>
                      ))}
                    </div>
                  )}
                </>
              ) : (
                <div className="text-xs text-slate-500 py-4">
                  No `[budget]` configured yet. Set a monthly USD target below to track warn/over dates.
                </div>
              )}
            </div>
          </div>

          {/* Cumulative Chart */}
          <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 shadow-xs">
            <h2 className="text-xs font-semibold text-slate-800 dark:text-slate-100 mb-3">
              Daily Cumulative Spend &amp; End-of-Month Projection
            </h2>
            <ForecastCumulativeChart
              series={data.series}
              budgetUsd={globalBudget?.monthly_usd}
            />
          </div>

          {/* Top Movers Breakdown */}
          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden shadow-xs">
            <div className="px-4 py-2.5 border-b border-slate-100 dark:border-slate-800 flex flex-wrap items-center justify-between gap-2">
              <span className="text-xs font-semibold text-slate-800 dark:text-slate-100">
                Top Spend &amp; Growth Drivers
              </span>
              <div className="inline-flex rounded-lg border border-slate-200 dark:border-slate-700 overflow-hidden text-xs">
                {(
                  [
                    ['combos', 'Combos'],
                    ['gateways', 'Gateways'],
                    ['providers', 'Providers'],
                    ['virtual_keys', 'Virtual Keys'],
                  ] as [BreakdownTab, string][]
                ).map(([key, label]) => (
                  <button
                    key={key}
                    type="button"
                    onClick={() => setDimTab(key)}
                    className={`px-3 py-1 font-medium ${
                      dimTab === key
                        ? 'bg-[#1155CB] text-white'
                        : 'text-slate-600 dark:text-slate-300 hover:bg-slate-50 dark:hover:bg-slate-800'
                    }`}
                  >
                    {label}
                  </button>
                ))}
              </div>
            </div>

            {rows.length ? (
              <div className="overflow-x-auto">
                <table className="w-full text-xs text-left">
                  <thead className="bg-slate-50/70 dark:bg-slate-900/40 text-slate-500">
                    <tr>
                      <th className="px-4 py-2 font-medium">Name</th>
                      <th className="px-4 py-2 font-medium text-right">MTD</th>
                      <th className="px-4 py-2 font-medium text-right">Projected</th>
                      <th className="px-4 py-2 font-medium text-right">Last 7d</th>
                      <th className="px-4 py-2 font-medium text-right">Prev 7d</th>
                      <th className="px-4 py-2 font-medium text-right">7d Change</th>
                      <th className="px-4 py-2 font-medium text-right">Saved</th>
                      <th className="px-4 py-2 font-medium text-right">Requests</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                    {rows.map((r) => (
                      <tr key={r.id}>
                        <td className="px-4 py-2 font-mono text-slate-900 dark:text-slate-100">
                          {r.label}
                        </td>
                        <td className="px-4 py-2 text-right tabular-nums">${r.mtd_usd.toFixed(2)}</td>
                        <td className="px-4 py-2 text-right font-semibold tabular-nums">
                          ${r.projected_usd.toFixed(2)}
                        </td>
                        <td className="px-4 py-2 text-right tabular-nums">${r.last_7d_usd.toFixed(2)}</td>
                        <td className="px-4 py-2 text-right tabular-nums text-slate-500">
                          ${r.prev_7d_usd.toFixed(2)}
                        </td>
                        <td className="px-4 py-2 text-right tabular-nums">
                          {r.change_pct == null ? (
                            <span className="text-slate-400">—</span>
                          ) : r.change_pct > 0 ? (
                            <span className="inline-flex items-center gap-0.5 text-red-600 dark:text-red-400 font-semibold">
                              <TrendingUp className="w-3 h-3" /> ▲ {r.change_pct.toFixed(1)}%
                            </span>
                          ) : r.change_pct < 0 ? (
                            <span className="inline-flex items-center gap-0.5 text-emerald-600 dark:text-emerald-400 font-semibold">
                              <TrendingDown className="w-3 h-3" /> ▼ {Math.abs(r.change_pct).toFixed(1)}%
                            </span>
                          ) : (
                            <span className="text-slate-400">0.0%</span>
                          )}
                        </td>
                        <td className="px-4 py-2 text-right tabular-nums text-emerald-600 dark:text-emerald-400">
                          ${r.saved_cost_usd.toFixed(2)}
                        </td>
                        <td className="px-4 py-2 text-right tabular-nums text-slate-500">
                          {r.requests.toLocaleString()}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : (
              <div className="p-6 text-center text-xs text-slate-400">
                No spend recorded for this breakdown in {data.month}.
              </div>
            )}
          </div>
        </>
      )}

      {/* Draft Budget Config Editor */}
      <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-4 shadow-xs">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h2 className="text-xs font-semibold text-slate-800 dark:text-slate-100">
              Monthly Budget Targets (`[budget]` draft)
            </h2>
            <p className="text-[11px] text-slate-500 flex items-center gap-1 mt-0.5">
              <AlertTriangle className="w-3 h-3 text-amber-500" />
              Informational thresholds only — does not block traffic. Save &amp; Reload top bar to apply.
            </p>
          </div>
          <button
            type="button"
            onClick={addScope}
            className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 text-xs font-medium hover:bg-slate-50 dark:hover:bg-slate-800"
          >
            <Plus className="w-3.5 h-3.5" /> Add scope budget
          </button>
        </div>

        <div className="grid grid-cols-1 sm:grid-cols-2 gap-3 text-xs">
          <label className="space-y-1">
            <span className="text-slate-500 font-medium">Global Monthly USD Target</span>
            <input
              type="number"
              min="0"
              step="1"
              placeholder="Unset (no global limit)"
              value={budgetDraft.monthly_usd ?? ''}
              onChange={(e) => {
                const raw = e.target.value.trim();
                const parsed = raw === '' ? null : Number(raw);
                patchBudget((b) => ({
                  ...b,
                  monthly_usd: parsed && Number.isFinite(parsed) && parsed > 0 ? parsed : null,
                }));
              }}
              className="w-full px-3 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#0B1220]"
            />
          </label>
          <label className="space-y-1">
            <span className="text-slate-500 font-medium">Warn Percentage (%)</span>
            <input
              type="number"
              min="1"
              max="100"
              step="1"
              value={budgetDraft.warn_pct ?? 80}
              onChange={(e) => {
                const val = Number(e.target.value);
                if (Number.isFinite(val)) {
                  patchBudget((b) => ({ ...b, warn_pct: val }));
                }
              }}
              className="w-full px-3 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#0B1220]"
            />
          </label>
        </div>

        {(budgetDraft.scopes || []).length > 0 && (
          <div className="space-y-2">
            {(budgetDraft.scopes || []).map((sc, idx) => (
              <div
                key={idx}
                className="flex flex-wrap items-center gap-2 p-2.5 rounded-lg border border-slate-100 dark:border-slate-800 bg-slate-50/50 dark:bg-slate-900/30 text-xs"
              >
                <select
                  value={sc.kind}
                  onChange={(e) => updateScope(idx, { kind: e.target.value as BudgetScopeKind })}
                  className="px-2 py-1 rounded border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#0B1220]"
                >
                  <option value="virtual_key">virtual_key</option>
                  <option value="combo">combo</option>
                  <option value="gateway">gateway</option>
                </select>
                <input
                  type="text"
                  placeholder="Scope ID (e.g. team-a, smart)"
                  value={sc.id}
                  onChange={(e) => updateScope(idx, { id: e.target.value })}
                  className="flex-1 min-w-[140px] px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#0B1220]"
                />
                <input
                  type="number"
                  min="0.01"
                  step="1"
                  placeholder="Monthly USD"
                  value={sc.monthly_usd}
                  onChange={(e) =>
                    updateScope(idx, { monthly_usd: Math.max(0.01, Number(e.target.value) || 0) })
                  }
                  className="w-28 px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#0B1220]"
                />
                <button
                  type="button"
                  onClick={() => removeScope(idx)}
                  className="p-1.5 rounded text-red-500 hover:bg-red-50 dark:hover:bg-red-950/30"
                  aria-label="Remove scope budget"
                >
                  <Trash2 className="w-3.5 h-3.5" />
                </button>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
