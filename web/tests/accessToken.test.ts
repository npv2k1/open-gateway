import { beforeEach, describe, expect, test } from 'bun:test';
import type { GatewayConfig } from '../src/types';
import { adoptRotatedMasterToken, generateAccessToken, getAuthHeaders, LS_HEADER, LS_TOKEN } from '../src/lib/api';

const store = new Map<string, string>();
(globalThis as unknown as { localStorage: Storage }).localStorage = {
  getItem: (k: string) => store.get(k) ?? null,
  setItem: (k: string, v: string) => void store.set(k, v),
  removeItem: (k: string) => void store.delete(k),
  clear: () => store.clear(),
  key: () => null,
  length: 0,
};

const cfg = (tokens: string[], enabled = true, header_name = 'Authorization') =>
  ({ master_access_token: { enabled, header_name, tokens } }) as unknown as GatewayConfig;

describe('master access token rotation', () => {
  beforeEach(() => store.clear());

  test('generates distinct url-safe tokens', () => {
    const a = generateAccessToken();
    expect(a).toMatch(/^og_[A-Za-z0-9_-]{43}$/);
    expect(generateAccessToken()).not.toBe(a);
  });

  test('switches this browser to the new token when its token was removed', () => {
    store.set(LS_TOKEN, 'old');
    adoptRotatedMasterToken(cfg(['old']), cfg(['new']));
    expect(store.get(LS_TOKEN)).toBe('new');
    expect(store.get(LS_HEADER)).toBe('Authorization');
  });

  test('replaces a PIN session when the tokens change', () => {
    store.set(LS_TOKEN, 'ogs1.123.sig');
    adoptRotatedMasterToken(cfg(['old']), cfg(['new', 'old']));
    expect(store.get(LS_TOKEN)).toBe('new');
  });

  test('uses the new auth header when the existing master token still works', () => {
    store.set(LS_TOKEN, 'old');
    store.set(LS_HEADER, 'Authorization');
    adoptRotatedMasterToken(cfg(['old']), cfg(['old'], true, 'X-Gateway-Key'));
    expect(getAuthHeaders()).toEqual({ 'X-Gateway-Key': 'old' });
  });

  test('uses the new auth header for an unchanged PIN session', () => {
    store.set(LS_TOKEN, 'ogs1.123.sig');
    store.set(LS_HEADER, 'X-Old-Key');
    adoptRotatedMasterToken(cfg([], true, 'X-Old-Key'), cfg([], true, 'Authorization'));
    expect(getAuthHeaders()).toEqual({ Authorization: 'ogs1.123.sig' });
  });

  test('updates the header even if a token was added without removing the current one', () => {
    store.set(LS_TOKEN, 'old');
    store.set(LS_HEADER, 'Authorization');
    adoptRotatedMasterToken(cfg(['old']), cfg(['new', 'old'], true, 'X-Gateway-Key'));
    expect(getAuthHeaders()).toEqual({ 'X-Gateway-Key': 'old' });
  });

  test('keeps the current credential when it still works', () => {
    store.set(LS_TOKEN, 'old');
    adoptRotatedMasterToken(cfg(['old']), cfg(['new', 'old']));
    expect(store.get(LS_TOKEN)).toBe('old');
    store.set(LS_TOKEN, 'ogs1.123.sig');
    adoptRotatedMasterToken(cfg(['old']), cfg(['old']));
    expect(store.get(LS_TOKEN)).toBe('ogs1.123.sig');
  });
});
