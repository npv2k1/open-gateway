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

export function BarSeries({
  buckets,
  valueKey,
  height = 110,
}: {
  buckets: { bucket: string; requests: number; errors: number; tokens: number; cost_usd: number }[];
  valueKey: 'requests' | 'tokens' | 'cost_usd';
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

  return (
    <div className="flex items-end gap-1.5 w-full" style={{ height }}>
      {buckets.map((b) => {
        const val = Number(b[valueKey] || 0);
        const pct = Math.max(4, Math.round((val / max) * 100));
        const label = b.bucket.length > 10 ? `${b.bucket.slice(11, 13)}:00` : b.bucket;
        return (
          <div
            key={b.bucket}
            className="flex-1 flex flex-col items-center justify-end h-full group min-w-[10px]"
            title={`${b.bucket}\nRequests: ${b.requests} (${b.errors} err)\nTokens: ${b.tokens.toLocaleString()}\nCost: $${b.cost_usd.toFixed(4)}`}
          >
            <div className="w-full flex-1 flex items-end">
              <div
                className="w-full rounded-t bg-[#1155CB]/80 group-hover:bg-[#1155CB] dark:bg-blue-500/75 dark:group-hover:bg-blue-400 transition-all"
                style={{ height: `${pct}%` }}
              />
            </div>
            <span className="text-[10px] text-slate-400 mt-1 truncate max-w-full">{label}</span>
          </div>
        );
      })}
    </div>
  );
}
