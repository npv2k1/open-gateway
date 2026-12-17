import type { KeyPoolKeyStat, KeyPoolSeriesPoint, KeyPoolStats } from '../types';

export interface Timeline {
  /** UTC bucket keys, oldest first, with gaps filled */
  buckets: string[];
  success: number[];
  errors: number[];
  /** Neither success nor error (cancelled, client disconnected) */
  other: number[];
  errorRate: (number | null)[];
}

const pad = (n: number) => String(n).padStart(2, '0');

/** UTC bucket key in the backend's format (`YYYY-MM-DDTHH` or `YYYY-MM-DD`). */
export function bucketKey(d: Date, bucket: KeyPoolStats['bucket']): string {
  const day = `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())}`;
  return bucket === 'hour' ? `${day}T${pad(d.getUTCHours())}` : day;
}

/** Every bucket from `now - windowHours` to `now`, oldest first. */
export function bucketRange(windowHours: number, bucket: KeyPoolStats['bucket'], now = new Date()): string[] {
  const stepMs = bucket === 'hour' ? 3_600_000 : 86_400_000;
  const out: string[] = [];
  for (let t = now.getTime() - windowHours * 3_600_000; t <= now.getTime(); t += stepMs) {
    const key = bucketKey(new Date(t), bucket);
    if (out[out.length - 1] !== key) out.push(key);
  }
  const last = bucketKey(now, bucket);
  if (out[out.length - 1] !== last) out.push(last);
  return out;
}

/** Local-time label for a UTC bucket key. */
export function bucketLabel(key: string, bucket: KeyPoolStats['bucket']): string {
  const d = new Date(bucket === 'hour' ? `${key}:00:00Z` : `${key}T00:00:00Z`);
  if (Number.isNaN(d.getTime())) return key;
  return bucket === 'hour'
    ? `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:00`
    : `${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())}`;
}

/** Sum the series of `pool` (or every pool when null) into a gap-free timeline. */
export function buildTimeline(
  stats: KeyPoolStats,
  pool: string | null,
  now = new Date(),
): Timeline {
  const buckets = bucketRange(stats.window_hours, stats.bucket, now);
  const index = new Map(buckets.map((b, i) => [b, i]));
  const success = buckets.map(() => 0);
  const errors = buckets.map(() => 0);
  const requests = buckets.map(() => 0);
  for (const p of stats.series as KeyPoolSeriesPoint[]) {
    if (pool !== null && p.pool !== pool) continue;
    const i = index.get(p.bucket);
    if (i === undefined) continue;
    success[i] += p.success;
    errors[i] += p.errors;
    requests[i] += p.requests;
  }
  return {
    buckets,
    success,
    errors,
    other: requests.map((r, i) => Math.max(0, r - success[i] - errors[i])),
    errorRate: requests.map((r, i) => (r > 0 ? (errors[i] / r) * 100 : null)),
  };
}

export interface ErrorBreakdown {
  rateLimited: number;
  auth: number;
  server: number;
  other: number;
}

export function errorBreakdown(keys: KeyPoolKeyStat[]): ErrorBreakdown {
  const sum = (f: (k: KeyPoolKeyStat) => number) => keys.reduce((acc, k) => acc + f(k), 0);
  const errors = sum((k) => k.errors);
  const rateLimited = sum((k) => k.rate_limited);
  const auth = sum((k) => k.auth_errors);
  const server = sum((k) => k.server_errors);
  return { rateLimited, auth, server, other: Math.max(0, errors - rateLimited - auth - server) };
}

/** Stats for one key of a pool, if it saw traffic in the window. */
export function keyStat(
  stats: KeyPoolStats | null,
  pool: string,
  keyIndex: number,
): KeyPoolKeyStat | undefined {
  return stats?.keys.find((k) => k.pool === pool && k.key_index === keyIndex);
}

/** Label the gateway logs for a pool key (`pool:<name>/<n>`, 1-based). */
export function poolKeyLabel(pool: string, keyIndex: number): string {
  return `pool:${pool}/${keyIndex + 1}`;
}
