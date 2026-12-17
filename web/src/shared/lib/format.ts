const count = new Intl.NumberFormat('en-US', { maximumFractionDigits: 2 });
const percent = new Intl.NumberFormat('en-US', { style: 'percent', maximumFractionDigits: 1 });

type Metric = number | null | undefined;

export function formatNumber(value: Metric) {
  return value != null && Number.isFinite(value) ? count.format(value) : '—';
}

export function formatRate(part: Metric, total: Metric) {
  if (part == null || total == null || total <= 0 || !Number.isFinite(total)) return '—';
  const ratio = part / total;
  return Number.isFinite(ratio) ? percent.format(ratio) : '—';
}

export function formatDurationMs(ms: Metric) {
  if (ms == null || !Number.isFinite(ms) || ms < 0) return '—';
  return ms < 1000 ? formatNumber(ms) + ' ms' : formatNumber(ms / 1000) + ' s';
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

export const formatTokens = (value: number | null | undefined) => value?.toLocaleString() ?? '—';
