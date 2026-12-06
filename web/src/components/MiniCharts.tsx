export function SparklineArea({
  values,
  height = 96,
  color = '#1155CB',
  emptyLabel = 'Collecting samples…',
}: {
  values: number[];
  height?: number;
  color?: string;
  emptyLabel?: string;
}) {
  if (values.length < 2) {
    return (
      <div
        className="flex items-center justify-center text-xs text-slate-400 dark:text-slate-500"
        style={{ height }}
      >
        {emptyLabel}
      </div>
    );
  }

  const w = 600;
  const h = height;
  const max = Math.max(1, ...values);
  const step = w / Math.max(1, values.length - 1);

  const pts = values.map((v, i) => {
    const x = i * step;
    const y = h - 6 - (v / max) * (h - 14);
    return `${x.toFixed(1)},${y.toFixed(1)}`;
  });

  const linePath = `M ${pts.join(' L ')}`;
  const areaPath = `${linePath} L ${w},${h} L 0,${h} Z`;

  return (
    <svg
      viewBox={`0 0 ${w} ${h}`}
      preserveAspectRatio="none"
      className="w-full overflow-visible"
      style={{ height }}
    >
      <defs>
        <linearGradient id="og-area-grad" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stopColor={color} stopOpacity="0.28" />
          <stop offset="100%" stopColor={color} stopOpacity="0.02" />
        </linearGradient>
      </defs>
      <line
        x1="0"
        y1={h - 1}
        x2={w}
        y2={h - 1}
        stroke="currentColor"
        className="text-slate-200 dark:text-slate-800"
      />
      <path d={areaPath} fill="url(#og-area-grad)" />
      <path d={linePath} fill="none" stroke={color} strokeWidth="2.5" strokeLinejoin="round" />
    </svg>
  );
}

import type { TimeSeriesBucket } from '../types';

export type BarSeriesKey =
  | 'requests'
  | 'tokens'
  | 'prompt_tokens'
  | 'embedding_tokens'
  | 'errors'
  | 'cost_usd';

export function BarSeries({
  buckets,
  valueKey,
  height = 110,
}: {
  buckets: TimeSeriesBucket[];
  valueKey: BarSeriesKey;
  height?: number;
}) {
  if (!buckets.length) {
    return (
      <div
        className="flex items-center justify-center text-xs text-slate-400 dark:text-slate-500"
        style={{ height }}
      >
        No activity recorded in this window.
      </div>
    );
  }

  const max = Math.max(1e-9, ...buckets.map((b) => Number(b[valueKey] || 0)));
  const formatPeak = (v: number) => {
    if (valueKey === 'cost_usd') return `$${v.toFixed(4)}`;
    return Math.round(v).toLocaleString();
  };

  return (
    <div className="space-y-1">
      <div className="flex items-center justify-between text-[10px] text-slate-400 tabular-nums">
        <span>Peak: {formatPeak(max)}</span>
        {valueKey === 'requests' && buckets.some((b) => b.errors > 0) && (
          <span className="inline-flex items-center gap-2">
            <span className="inline-flex items-center gap-1">
              <span className="w-2 h-2 rounded-xs bg-[#1155CB] dark:bg-blue-500 inline-block" />
              OK
            </span>
            <span className="inline-flex items-center gap-1">
              <span className="w-2 h-2 rounded-xs bg-red-500 inline-block" />
              Err
            </span>
          </span>
        )}
      </div>
      <div className="flex items-end gap-1.5 w-full" style={{ height }}>
        {buckets.map((b) => {
          const val = Number(b[valueKey] || 0);
          const pct = val > 0 ? Math.max(6, Math.round((val / max) * 100)) : 2;
          const label = b.bucket.length > 10 ? `${b.bucket.slice(11, 13)}:00` : b.bucket;
          const errPct =
            valueKey === 'requests' && b.requests > 0 && b.errors > 0
              ? Math.min(100, Math.round((b.errors / b.requests) * 100))
              : 0;
          const barColor =
            valueKey === 'errors'
              ? 'bg-red-500/85 group-hover:bg-red-500'
              : valueKey === 'embedding_tokens'
                ? 'bg-violet-600/80 group-hover:bg-violet-600 dark:bg-violet-500/80 dark:group-hover:bg-violet-400'
                : 'bg-[#1155CB]/80 group-hover:bg-[#1155CB] dark:bg-blue-500/75 dark:group-hover:bg-blue-400';

          const tip = [
            b.bucket,
            `Requests: ${b.requests.toLocaleString()} (${b.errors.toLocaleString()} err)`,
            `Tokens: ${b.tokens.toLocaleString()} (in: ${(b.prompt_tokens ?? 0).toLocaleString()}, out: ${(b.completion_tokens ?? 0).toLocaleString()})`,
            `Embed input: ${(b.embedding_tokens ?? 0).toLocaleString()}`,
            `Cost: $${b.cost_usd.toFixed(4)}`,
          ].join('\n');

          return (
            <div
              key={b.bucket}
              className="flex-1 flex flex-col items-center justify-end h-full group min-w-[10px]"
              title={tip}
            >
              <div className="w-full flex-1 flex items-end">
                {valueKey === 'requests' && errPct > 0 ? (
                  <div
                    className="w-full rounded-t overflow-hidden flex flex-col justify-end bg-[#1155CB]/80 group-hover:bg-[#1155CB] dark:bg-blue-500/75 dark:group-hover:bg-blue-400 transition-all"
                    style={{ height: `${pct}%` }}
                  >
                    <div
                      className="w-full bg-red-500/90 group-hover:bg-red-500 shrink-0"
                      style={{ height: `${errPct}%`, minHeight: '2px' }}
                    />
                    <div className="flex-1" />
                  </div>
                ) : (
                  <div
                    className={`w-full rounded-t transition-all ${barColor}`}
                    style={{ height: `${pct}%` }}
                  />
                )}
              </div>
              <span className="text-[10px] text-slate-400 mt-1 truncate max-w-full">{label}</span>
            </div>
          );
        })}
      </div>
    </div>
  );
}

export interface HorizontalBarItem {
  id: string;
  label: string;
  sublabel?: string;
  value: number;
  secondaryErrorValue?: number;
  valueLabel: string;
  badge?: string;
  badgeTone?: 'red' | 'amber' | 'violet' | 'blue' | 'emerald';
  highlightDanger?: boolean;
  tooltip?: string;
}

export function HorizontalBarChart({
  items,
  selectedId,
  onSelect,
  barColor = 'bg-[#1155CB] dark:bg-blue-500',
  emptyLabel = 'No data in this window.',
}: {
  items: HorizontalBarItem[];
  selectedId?: string | null;
  onSelect?: (id: string) => void;
  barColor?: string;
  emptyLabel?: string;
}) {
  if (!items.length) {
    return (
      <div className="py-6 text-center text-xs text-slate-400 dark:text-slate-500">
        {emptyLabel}
      </div>
    );
  }

  const max = Math.max(1e-9, ...items.map((item) => item.value));
  const badgeClasses: Record<NonNullable<HorizontalBarItem['badgeTone']>, string> = {
    red: 'bg-red-100 text-red-700 border-red-200 dark:bg-red-950/70 dark:text-red-300 dark:border-red-800',
    amber:
      'bg-amber-100 text-amber-700 border-amber-200 dark:bg-amber-950/70 dark:text-amber-300 dark:border-amber-800',
    violet:
      'bg-violet-100 text-violet-700 border-violet-200 dark:bg-violet-950/70 dark:text-violet-300 dark:border-violet-800',
    blue: 'bg-blue-100 text-[#1155CB] border-blue-200 dark:bg-blue-950/70 dark:text-blue-300 dark:border-blue-800',
    emerald:
      'bg-emerald-100 text-emerald-700 border-emerald-200 dark:bg-emerald-950/70 dark:text-emerald-300 dark:border-emerald-800',
  };

  return (
    <div className="space-y-2">
      {items.map((item) => {
        const pct = item.value > 0 ? Math.max(2, Math.round((item.value / max) * 100)) : 0;
        const errRatio =
          item.secondaryErrorValue && item.value > 0
            ? Math.min(100, Math.round((item.secondaryErrorValue / item.value) * 100))
            : 0;
        const isSelected = selectedId === item.id;
        return (
          <button
            key={item.id}
            type="button"
            onClick={() => onSelect?.(item.id)}
            title={item.tooltip}
            className={`w-full text-left p-2 rounded-lg border transition-colors ${
              item.highlightDanger
                ? isSelected
                  ? 'border-red-500 bg-red-50/70 dark:bg-red-950/40'
                  : 'border-red-200 bg-red-50/40 hover:border-red-400 dark:border-red-900/70 dark:bg-red-950/20'
                : isSelected
                  ? 'border-[#1155CB] bg-blue-50/50 dark:bg-blue-950/30'
                  : 'border-slate-100 hover:border-slate-300 dark:border-slate-800 dark:hover:border-slate-700'
            }`}
          >
            <div className="flex items-center justify-between gap-2 text-xs">
              <div className="flex items-center gap-1.5 min-w-0">
                <span className="font-mono font-medium truncate text-slate-900 dark:text-slate-100">
                  {item.label}
                </span>
                {item.sublabel && (
                  <span className="text-[11px] text-slate-400 truncate">{item.sublabel}</span>
                )}
                {item.badge && (
                  <span
                    className={`px-1.5 py-0.2 rounded-full text-[10px] font-semibold border whitespace-nowrap ${
                      badgeClasses[item.badgeTone ?? 'red']
                    }`}
                  >
                    {item.badge}
                  </span>
                )}
              </div>
              <span className="font-mono text-[11px] text-slate-600 dark:text-slate-300 tabular-nums shrink-0">
                {item.valueLabel}
              </span>
            </div>
            <div className="mt-1.5 h-2 w-full rounded-full bg-slate-100 dark:bg-slate-800 overflow-hidden">
              {pct > 0 && (
                <div
                  className={`h-full rounded-full flex overflow-hidden ${
                    item.highlightDanger ? 'bg-red-500' : barColor
                  }`}
                  style={{ width: `${pct}%` }}
                >
                  {errRatio > 0 && !item.highlightDanger && (
                    <div
                      className="h-full bg-red-500 shrink-0"
                      style={{ width: `${errRatio}%`, minWidth: '2px' }}
                    />
                  )}
                </div>
              )}
            </div>
          </button>
        );
      })}
    </div>
  );
}

import type { ForecastDailyPoint } from '../types';

export function ForecastCumulativeChart({
  series,
  budgetUsd,
  height = 200,
}: {
  series: ForecastDailyPoint[];
  budgetUsd?: number | null;
  height?: number;
}) {
  if (!series.length) {
    return (
      <div
        className="flex items-center justify-center text-xs text-slate-400 dark:text-slate-500"
        style={{ height }}
      >
        No monthly forecast data available.
      </div>
    );
  }

  const w = 720;
  const h = height;
  const padL = 48;
  const padR = 14;
  const padT = 14;
  const padB = 22;
  const plotW = w - padL - padR;
  const plotH = h - padT - padB;

  const maxData = Math.max(
    1e-4,
    budgetUsd || 0,
    ...series.map((p) => p.band_high_usd ?? p.projected_cumulative_usd ?? p.actual_cumulative_usd ?? 0),
  );
  const yMax = maxData * 1.1;

  const xForIdx = (idx: number) =>
    series.length <= 1 ? padL : padL + (idx / (series.length - 1)) * plotW;
  const yForVal = (v: number) => padT + plotH - (Math.max(0, v) / yMax) * plotH;

  const actualPts = series
    .map((p, i) =>
      p.actual_cumulative_usd != null
        ? `${xForIdx(i).toFixed(1)},${yForVal(p.actual_cumulative_usd).toFixed(1)}`
        : null,
    )
    .filter((s): s is string => s !== null);

  const projIndices = series
    .map((p, i) => (p.projected_cumulative_usd != null ? i : -1))
    .filter((i) => i >= 0);

  const projPts = projIndices.map(
    (i) => `${xForIdx(i).toFixed(1)},${yForVal(series[i].projected_cumulative_usd!).toFixed(1)}`,
  );

  const bandTopPts = projIndices.map(
    (i) =>
      `${xForIdx(i).toFixed(1)},${yForVal(series[i].band_high_usd ?? series[i].projected_cumulative_usd!).toFixed(1)}`,
  );
  const bandBotPts = [...projIndices]
    .reverse()
    .map(
      (i) =>
        `${xForIdx(i).toFixed(1)},${yForVal(series[i].band_low_usd ?? series[i].projected_cumulative_usd!).toFixed(1)}`,
    );

  const bandPolygon =
    bandTopPts.length >= 2 ? `M ${bandTopPts.join(' L ')} L ${bandBotPts.join(' L ')} Z` : '';

  const budgetY = budgetUsd && budgetUsd > 0 ? yForVal(budgetUsd) : null;

  return (
    <div className="space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-2 text-[11px] text-slate-500 dark:text-slate-400">
        <div className="flex flex-wrap items-center gap-4">
          <span className="inline-flex items-center gap-1.5">
            <span className="w-4 h-0.5 bg-[#1155CB] inline-block" /> Actual cumulative
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="w-4 h-0.5 border-t-2 border-dashed border-amber-500 inline-block" /> Projected pace
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="w-3 h-2.5 rounded-xs bg-amber-400/25 border border-amber-400/40 inline-block" /> 14d σ band
          </span>
          {budgetY !== null && (
            <span className="inline-flex items-center gap-1.5">
              <span className="w-4 h-0.5 border-t-2 border-dashed border-red-500 inline-block" /> Budget (${budgetUsd!.toFixed(2)})
            </span>
          )}
        </div>
        <span className="font-mono text-[10px] text-slate-400">UTC calendar days</span>
      </div>
      <svg
        viewBox={`0 0 ${w} ${h}`}
        className="w-full overflow-visible"
        style={{ height }}
      >
        {[0, 0.5, 1].map((frac) => {
          const val = yMax * frac;
          const y = yForVal(val);
          return (
            <g key={frac}>
              <line
                x1={padL}
                y1={y}
                x2={w - padR}
                y2={y}
                stroke="currentColor"
                className="text-slate-200 dark:text-slate-800"
                strokeWidth="1"
              />
              <text
                x={padL - 6}
                y={y + 3}
                textAnchor="end"
                className="fill-slate-400 text-[10px] font-mono"
              >
                ${val >= 10 ? val.toFixed(0) : val.toFixed(2)}
              </text>
            </g>
          );
        })}

        {bandPolygon && (
          <path d={bandPolygon} fill="#f59e0b" fillOpacity="0.16" stroke="none" />
        )}

        {budgetY !== null && (
          <line
            x1={padL}
            y1={budgetY}
            x2={w - padR}
            y2={budgetY}
            stroke="#ef4444"
            strokeDasharray="5 4"
            strokeWidth="1.5"
          />
        )}

        {actualPts.length >= 2 ? (
          <path
            d={`M ${actualPts.join(' L ')}`}
            fill="none"
            stroke="#1155CB"
            strokeWidth="2.5"
            strokeLinejoin="round"
          />
        ) : actualPts.length === 1 ? (
          <circle
            cx={actualPts[0].split(',')[0]}
            cy={actualPts[0].split(',')[1]}
            r="3.5"
            fill="#1155CB"
          />
        ) : null}

        {projPts.length >= 2 && (
          <path
            d={`M ${projPts.join(' L ')}`}
            fill="none"
            stroke="#f59e0b"
            strokeDasharray="5 4"
            strokeWidth="2.2"
            strokeLinejoin="round"
          />
        )}

        {[0, Math.floor((series.length - 1) / 2), series.length - 1].map((idx) => (
          <text
            key={idx}
            x={xForIdx(idx)}
            y={h - 4}
            textAnchor={idx === 0 ? 'start' : idx === series.length - 1 ? 'end' : 'middle'}
            className="fill-slate-400 text-[10px] font-mono"
          >
            {series[idx].day.slice(5)}
          </text>
        ))}
      </svg>
    </div>
  );
}
