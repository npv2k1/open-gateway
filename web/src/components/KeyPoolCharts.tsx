import { useMemo } from 'react';
import { EChart, chartTheme, useDarkMode, type EChartOption } from './EChart';
import { bucketLabel, buildTimeline, errorBreakdown } from '../lib/keyPoolStats';
import type { KeyPoolKeyStat, KeyPoolStats } from '../types';

export const KEY_POOL_COLORS = {
  success: '#16a34a',
  errors: '#dc2626',
  other: '#94a3b8',
  rateLimited: '#f59e0b',
  auth: '#a855f7',
  server: '#dc2626',
  latency: '#1155CB',
};

function Card({ title, subtitle, children }: { title: string; subtitle?: string; children: React.ReactNode }) {
  return (
    <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4">
      <div className="mb-2">
        <h3 className="text-sm font-semibold">{title}</h3>
        {subtitle && <p className="text-[11px] text-slate-400">{subtitle}</p>}
      </div>
      {children}
    </div>
  );
}

function Empty({ height }: { height: number }) {
  return (
    <div className="flex items-center justify-center text-xs text-slate-400" style={{ height }}>
      No pool traffic in this window.
    </div>
  );
}

/**
 * Traffic, per-key, error and latency charts for one pool (or every pool when `pool` is null).
 * `keyName` renders a key for axis labels; `onOpenKey` opens the logs of a clicked key.
 */
export function KeyPoolCharts({
  stats,
  pool,
  keyName,
  onOpenKey,
}: {
  stats: KeyPoolStats;
  pool: string | null;
  keyName: (k: KeyPoolKeyStat) => string;
  onOpenKey: (k: KeyPoolKeyStat) => void;
}) {
  const dark = useDarkMode();
  const t = chartTheme(dark);
  const keys = useMemo(
    () => stats.keys.filter((k) => pool === null || k.pool === pool),
    [stats, pool],
  );

  const base = useMemo(
    () => ({
      textStyle: { color: t.text, fontSize: 11 },
      tooltip: {
        backgroundColor: t.tooltipBg,
        borderColor: t.tooltipBorder,
        textStyle: { color: t.tooltipText, fontSize: 12 },
      },
      legend: { top: 0, textStyle: { color: t.text, fontSize: 11 }, itemWidth: 12, itemHeight: 8 },
    }),
    [t.text, t.tooltipBg, t.tooltipBorder, t.tooltipText],
  );
  const axis = {
    axisLine: { lineStyle: { color: t.grid } },
    axisLabel: { color: t.text, fontSize: 11 },
    splitLine: { lineStyle: { color: t.grid } },
  };

  const timelineOption = useMemo<EChartOption>(() => {
    const tl = buildTimeline(stats, pool);
    return {
      ...base,
      tooltip: { ...base.tooltip, trigger: 'axis', axisPointer: { type: 'shadow' } },
      grid: { left: 44, right: 44, top: 32, bottom: 28 },
      xAxis: { type: 'category', data: tl.buckets.map((b) => bucketLabel(b, stats.bucket)), ...axis, splitLine: { show: false } },
      yAxis: [
        { type: 'value', minInterval: 1, ...axis },
        { type: 'value', max: 100, axisLabel: { ...axis.axisLabel, formatter: '{value}%' }, splitLine: { show: false } },
      ],
      series: [
        { name: 'Success', type: 'bar', stack: 'req', data: tl.success, itemStyle: { color: KEY_POOL_COLORS.success } },
        { name: 'Errors', type: 'bar', stack: 'req', data: tl.errors, itemStyle: { color: KEY_POOL_COLORS.errors } },
        { name: 'Cancelled', type: 'bar', stack: 'req', data: tl.other, itemStyle: { color: KEY_POOL_COLORS.other } },
        {
          name: 'Error rate',
          type: 'line',
          yAxisIndex: 1,
          data: tl.errorRate.map((v) => (v === null ? null : Number(v.toFixed(1)))),
          // Gaps mean no traffic, not a trend: do not draw across them
          connectNulls: false,
          smooth: true,
          symbolSize: 4,
          lineStyle: { width: 1.5, type: 'dashed' },
          itemStyle: { color: KEY_POOL_COLORS.rateLimited },
          tooltip: { valueFormatter: (v: number | null) => (v === null ? '—' : `${v}%`) },
        },
      ],
    };
  }, [stats, pool, base, t.grid, t.text]);

  const names = keys.map(keyName);
  const namesKey = names.join('\u0000');
  const perKeyOption = useMemo<EChartOption>(
    () => ({
      ...base,
      tooltip: { ...base.tooltip, trigger: 'axis', axisPointer: { type: 'shadow' } },
      grid: { left: 8, right: 24, top: 32, bottom: 8, containLabel: true },
      xAxis: { type: 'value', minInterval: 1, ...axis },
      yAxis: { type: 'category', data: names, inverse: true, ...axis, splitLine: { show: false } },
      series: [
        { name: 'Success', type: 'bar', stack: 'k', data: keys.map((k) => k.success), itemStyle: { color: KEY_POOL_COLORS.success }, cursor: 'pointer' },
        { name: 'Errors', type: 'bar', stack: 'k', data: keys.map((k) => k.errors), itemStyle: { color: KEY_POOL_COLORS.errors }, cursor: 'pointer' },
        {
          name: 'Cancelled',
          type: 'bar',
          stack: 'k',
          data: keys.map((k) => Math.max(0, k.requests - k.success - k.errors)),
          itemStyle: { color: KEY_POOL_COLORS.other },
          cursor: 'pointer',
        },
      ],
    }),
    [keys, base, t.grid, t.text, namesKey],
  );

  const breakdown = errorBreakdown(keys);
  const errorOption = useMemo<EChartOption>(
    () => ({
      ...base,
      tooltip: { ...base.tooltip, trigger: 'item', formatter: '{b}: {c} ({d}%)' },
      legend: { ...base.legend, top: 'bottom' },
      series: [
        {
          name: 'Errors',
          type: 'pie',
          radius: ['45%', '70%'],
          center: ['50%', '45%'],
          label: { color: t.text, formatter: '{b}\n{c}' },
          data: [
            { name: '429 rate limit', value: breakdown.rateLimited, itemStyle: { color: KEY_POOL_COLORS.rateLimited } },
            { name: '401/403 auth', value: breakdown.auth, itemStyle: { color: KEY_POOL_COLORS.auth } },
            { name: '5xx upstream', value: breakdown.server, itemStyle: { color: KEY_POOL_COLORS.server } },
            { name: 'Other', value: breakdown.other, itemStyle: { color: KEY_POOL_COLORS.other } },
          ].filter((d) => d.value > 0),
        },
      ],
    }),
    [base, t.text, breakdown.rateLimited, breakdown.auth, breakdown.server, breakdown.other],
  );

  const latencyOption = useMemo<EChartOption>(
    () => ({
      ...base,
      tooltip: { ...base.tooltip, trigger: 'axis', valueFormatter: (v: number) => `${Math.round(v)} ms` },
      grid: { left: 8, right: 24, top: 16, bottom: 8, containLabel: true },
      xAxis: { type: 'value', ...axis, axisLabel: { ...axis.axisLabel, formatter: '{value} ms' } },
      yAxis: { type: 'category', data: names, inverse: true, ...axis, splitLine: { show: false } },
      series: [
        {
          name: 'Avg latency',
          type: 'bar',
          data: keys.map((k) => Math.round(k.avg_latency_ms)),
          itemStyle: { color: KEY_POOL_COLORS.latency, borderRadius: [0, 3, 3, 0] },
        },
      ],
    }),
    [keys, base, t.grid, t.text, namesKey],
  );

  const keyHeight = Math.max(160, keys.length * 28 + 48);
  const totalErrors = breakdown.rateLimited + breakdown.auth + breakdown.server + breakdown.other;
  const totalRequests = keys.reduce((a, k) => a + k.requests, 0);
  const totalSuccess = keys.reduce((a, k) => a + k.success, 0);
  const avgLatency = totalRequests
    ? keys.reduce((a, k) => a + k.avg_latency_ms * k.requests, 0) / totalRequests
    : 0;
  const pct = (n: number) => (totalRequests ? `${((n / totalRequests) * 100).toFixed(1)}%` : '—');
  const tiles = [
    { label: 'Requests', value: totalRequests.toLocaleString(), hint: `${keys.length} active key${keys.length === 1 ? '' : 's'}` },
    { label: 'Success', value: totalSuccess.toLocaleString(), hint: pct(totalSuccess), tone: 'text-green-600 dark:text-green-400' },
    { label: 'Errors', value: totalErrors.toLocaleString(), hint: `${pct(totalErrors)} · ${breakdown.rateLimited.toLocaleString()} × 429`, tone: totalErrors ? 'text-red-600 dark:text-red-400' : '' },
    { label: 'Avg latency', value: totalRequests ? `${Math.round(avgLatency).toLocaleString()} ms` : '—', hint: 'per upstream attempt' },
  ];

  return (
    <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
      <div className="lg:col-span-2 grid grid-cols-2 md:grid-cols-4 gap-3">
        {tiles.map((tile) => (
          <div key={tile.label} className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 px-4 py-3">
            <div className="text-[11px] uppercase tracking-wide text-slate-400">{tile.label}</div>
            <div className={`text-xl font-semibold tabular-nums ${tile.tone ?? ''}`}>{tile.value}</div>
            <div className="text-[11px] text-slate-400 tabular-nums">{tile.hint}</div>
          </div>
        ))}
      </div>
      <div className="lg:col-span-2">
        <Card
          title="Traffic over time"
          subtitle={`Upstream attempts per ${stats.bucket} (local time), stacked by outcome; dashed line is the error rate`}
        >
          {keys.length ? <EChart option={timelineOption} height={260} /> : <Empty height={260} />}
        </Card>
      </div>
      <Card title="Requests by key" subtitle="Click a bar to open that key's logs">
        {keys.length ? (
          <EChart
            option={perKeyOption}
            height={keyHeight}
            onClick={(p) => keys[p.dataIndex] && onOpenKey(keys[p.dataIndex])}
          />
        ) : (
          <Empty height={160} />
        )}
      </Card>
      <Card title="Error breakdown" subtitle="Failed upstream attempts by cause">
        {totalErrors ? <EChart option={errorOption} height={Math.min(keyHeight, 320)} /> : (
          <div className="flex items-center justify-center text-xs text-slate-400" style={{ height: 160 }}>
            No errors in this window.
          </div>
        )}
      </Card>
      <div className="lg:col-span-2">
        <Card title="Average latency by key" subtitle="Mean upstream attempt latency">
          {keys.length ? <EChart option={latencyOption} height={keyHeight} /> : <Empty height={160} />}
        </Card>
      </div>
    </div>
  );
}
