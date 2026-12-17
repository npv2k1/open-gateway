import { describe, expect, test } from 'bun:test';
import {
  bucketKey,
  bucketRange,
  buildTimeline,
  errorBreakdown,
  keyStat,
  poolKeyLabel,
} from '../src/lib/keyPoolStats';
import type { KeyPoolKeyStat, KeyPoolStats } from '../src/types';

const now = new Date('2026-12-17T10:30:00Z');

function key(partial: Partial<KeyPoolKeyStat>): KeyPoolKeyStat {
  return {
    pool: 'main',
    key_index: 0,
    key_label: 'pool:main/1',
    requests: 0,
    success: 0,
    errors: 0,
    rate_limited: 0,
    auth_errors: 0,
    server_errors: 0,
    avg_latency_ms: 0,
    last_used_at: null,
    last_error_status: null,
    last_error_at: null,
    ...partial,
  };
}

describe('key pool stats', () => {
  test('bucket keys match the backend UTC format', () => {
    expect(bucketKey(now, 'hour')).toBe('2026-12-17T10');
    expect(bucketKey(now, 'day')).toBe('2026-12-17');
  });

  test('bucket range covers the window without gaps', () => {
    const hours = bucketRange(24, 'hour', now);
    expect(hours[0]).toBe('2026-12-16T10');
    expect(hours[hours.length - 1]).toBe('2026-12-17T10');
    expect(hours).toHaveLength(25);
    const days = bucketRange(24 * 7, 'day', now);
    expect(days).toEqual([
      '2026-12-10', '2026-12-11', '2026-12-12', '2026-12-13',
      '2026-12-14', '2026-12-15', '2026-12-16', '2026-12-17',
    ]);
  });

  test('timeline sums one pool or every pool and fills empty buckets', () => {
    const stats: KeyPoolStats = {
      window_hours: 24,
      bucket: 'hour',
      keys: [],
      series: [
        { bucket: '2026-12-17T09', pool: 'main', key_index: 0, requests: 4, success: 3, errors: 1 },
        { bucket: '2026-12-17T09', pool: 'main', key_index: 1, requests: 2, success: 1, errors: 0 },
        { bucket: '2026-12-17T10', pool: 'other', key_index: 0, requests: 5, success: 5, errors: 0 },
        { bucket: '2026-12-01T00', pool: 'main', key_index: 0, requests: 9, success: 9, errors: 0 },
      ],
    };
    const main = buildTimeline(stats, 'main', now);
    const i = main.buckets.indexOf('2026-12-17T09');
    expect([main.success[i], main.errors[i], main.other[i]]).toEqual([4, 1, 1]);
    expect(main.errorRate[i]).toBeCloseTo(100 / 6);
    expect(main.errorRate[0]).toBeNull();
    expect(main.success.reduce((a, b) => a + b, 0)).toBe(4);

    const all = buildTimeline(stats, null, now);
    expect(all.success[all.buckets.length - 1]).toBe(5);
  });

  test('error breakdown keeps unclassified errors as other', () => {
    expect(
      errorBreakdown([
        key({ errors: 5, rate_limited: 2, auth_errors: 1 }),
        key({ errors: 3, server_errors: 2 }),
      ]),
    ).toEqual({ rateLimited: 2, auth: 1, server: 2, other: 3 });
  });

  test('finds key stats and builds 1-based log labels', () => {
    const stats: KeyPoolStats = {
      window_hours: 24,
      bucket: 'hour',
      keys: [key({ pool: 'main', key_index: 1, requests: 7 })],
      series: [],
    };
    expect(keyStat(stats, 'main', 1)?.requests).toBe(7);
    expect(keyStat(stats, 'main', 0)).toBeUndefined();
    expect(keyStat(null, 'main', 1)).toBeUndefined();
    expect(poolKeyLabel('main', 1)).toBe('pool:main/2');
  });
});
