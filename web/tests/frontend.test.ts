import { expect, test } from 'bun:test';
import { createRateMeter } from '../src/lib/rates';
import { editDraft, mergeCapture, sameConfig } from '../src/features/configuration/draft';
import { poolSchema } from '../src/features/key-pools/CreatePoolDialog';
import { createQueryClient } from '../src/shared/Providers';
import { gatewayQueries } from '../src/features/overview/queries';
import type { GatewayConfig, CaptureConfig } from '../src/types';

test('metrics count bursts over 200 requests per second without truncation', () => {
  const meter = createRateMeter();
  for (let i = 0; i < 5000; i++) meter.record(100);
  meter.record(101);
  expect(meter.read(5099)).toBe(1000.2);
  expect(meter.read(5100)).toBe(0.2);
  meter.reset();
  expect(meter.read(5101)).toBe(0);
});

const capture = { enabled: false } as CaptureConfig;
const base = { api_key_pools: {}, capture } as GatewayConfig;

test('editing a draft shares unchanged sections and preserves the original', () => {
  const draft = editDraft(base, (d) => {
    d.capture!.enabled = true;
  });
  expect(base.capture?.enabled).toBe(false);
  expect(draft.api_key_pools).toBe(base.api_key_pools);
  expect(sameConfig(draft, base)).toBe(false);
  expect(
    sameConfig(
      editDraft(draft, (d) => {
        d.capture!.enabled = false;
      }),
      base,
    ),
  ).toBe(true);
  expect(sameConfig({ capture, api_key_pools: {} }, base)).toBe(true);
});

test('saving capture preserves unrelated local changes', () => {
  const draft = { ...base, gateways: {} };
  const saved = { ...capture, enabled: true };
  const result = mergeCapture(draft, base, saved);
  expect(result.gateways).toBe(draft.gateways);
  expect(result.capture).toBe(saved);
  expect(sameConfig(result, { ...base, capture: saved })).toBe(false);
});

test('capture edited during the save is kept for review', () => {
  const current = { ...base, capture: { ...capture, only_errors: true } };
  expect(mergeCapture(current, base, { ...capture, enabled: true })).toBe(current);
});

test('key pool form trims names, validates input and preserves key weights', () => {
  const pool = poolSchema.parse({ name: ' demo ', keys: 'one\ntwo,3\none' });
  expect(pool.name).toBe('demo');
  expect(pool.keys.map((k) => k.weight)).toEqual([1, 3]);
  expect(poolSchema.safeParse({ name: ' ', keys: 'one' }).success).toBe(false);
  expect(poolSchema.safeParse({ name: 'demo', keys: '# only comment' }).success).toBe(false);
});

test('status and health queries resolve independently and duplicate requests share work', async () => {
  const client = createQueryClient();
  let calls = 0;
  const status = { queryKey: gatewayQueries.status.queryKey, queryFn: async () => ++calls };
  const results = await Promise.allSettled([
    client.fetchQuery(status),
    client.fetchQuery(status),
    client.fetchQuery({
      queryKey: gatewayQueries.health.queryKey,
      retry: false,
      queryFn: async () => {
        throw new Error('offline');
      },
    }),
  ]);
  expect(results.map((r) => r.status)).toEqual(['fulfilled', 'fulfilled', 'rejected']);
  expect(calls).toBe(1);
  client.clear();
});
