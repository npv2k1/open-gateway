import { describe, expect, test } from 'bun:test';
import { act, type ReactElement } from 'react';
import { setupDom } from './dom';
import { diffJson } from '../src/features/config-history/diffJson';
import { changeCount, maskFingerprint } from '../src/features/config-history/format';
import type { ConfigSourceStatus, RevisionDetail, SecretInfo } from '../src/lib/api';

describe('diffJson', () => {
  test('reports nested changes with dotted paths', () => {
    expect(diffJson({ a: { b: 1, c: 2 } }, { a: { b: 1, c: 3 } })).toEqual([
      { path: 'a.c', kind: 'changed', before: 2, after: 3 },
    ]);
  });

  test('reports added and removed keys in sorted order', () => {
    expect(diffJson({ z: 1, a: 1 }, { z: 1, m: 2 })).toEqual([
      { path: 'a', kind: 'removed', before: 1 },
      { path: 'm', kind: 'added', after: 2 },
    ]);
  });

  test('reports a new subtree once at its own path', () => {
    expect(diffJson({}, { gw: { x: 1 } })).toEqual([
      { path: 'gw', kind: 'added', after: { x: 1 } },
    ]);
  });

  test('compares arrays by index', () => {
    expect(diffJson({ l: [1, 2, 3] }, { l: [1, 5] })).toEqual([
      { path: 'l[1]', kind: 'changed', before: 2, after: 5 },
      { path: 'l[2]', kind: 'removed', before: 3 },
    ]);
    expect(diffJson([1], [1, { a: 1 }])).toEqual([
      { path: '[1]', kind: 'added', after: { a: 1 } },
    ]);
  });

  test('a type change is a single changed entry', () => {
    expect(diffJson({ a: [1] }, { a: { 0: 1 } })).toEqual([
      { path: 'a', kind: 'changed', before: [1], after: { 0: 1 } },
    ]);
  });

  test('secret refs are opaque scalars', () => {
    const same = { k: 'secret://abc' };
    expect(diffJson(same, { k: 'secret://abc' })).toEqual([]);
    expect(diffJson(same, { k: 'secret://def' })).toEqual([
      { path: 'k', kind: 'changed', before: 'secret://abc', after: 'secret://def' },
    ]);
    expect(diffJson({ k: 'secret://abc' }, { k: 'plain' })).toHaveLength(1);
  });

  test('identical values produce no entries', () => {
    expect(diffJson({ a: [1, { b: null }] }, { a: [1, { b: null }] })).toEqual([]);
  });
});

describe('format helpers', () => {
  test('masks fingerprints and counts changes defensively', () => {
    expect(maskFingerprint('a91f')).toBe('••••a91f');
    expect(changeCount({ changes: null })).toBe(0);
    expect(changeCount({ changes: [{ kind: 'k', name: 'n', op: 'update' }] })).toBe(1);
  });
});

const browser = setupDom();
const { createRoot } = await import('react-dom/client');
const { ConfigHistoryPage } = await import('../src/pages/ConfigHistoryPage');
const { SecretsPage } = await import('../src/pages/SecretsPage');
const { ConfigConflictError } = await import('../src/lib/api');

async function mount(node: ReactElement) {
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  await act(async () => {
    root.render(node);
    await browser.happyDOM.waitUntilComplete();
  });
  return { host, unmount: () => act(async () => root.unmount()) };
}

const summary = (rev: number) => ({
  rev,
  created_at: '2026-12-01T00:00:00Z',
  actor: 'ui',
  reason: null,
  changes: [],
  checksum: 'x',
});

describe('ConfigHistoryPage', () => {
  test('file mode explains that history needs the postgres config source', async () => {
    const status: ConfigSourceStatus = {
      source: 'file',
      revision: 0,
      healthy: true,
      from_lkg: false,
      detail: null,
    };
    let listed = false;
    const { host, unmount } = await mount(
      <ConfigHistoryPage
        client={{
          getConfigSource: async () => status,
          listConfigRevisions: async () => {
            listed = true;
            return [];
          },
          getConfigRevision: async () => {
            throw new Error('unused');
          },
          rollbackConfigRevision: async () => {
            throw new Error('unused');
          },
        }}
      />,
    );
    expect(host.textContent).toContain('OG_CONFIG_SOURCE=postgres');
    expect(host.textContent).toContain('file');
    expect(listed).toBe(false);
    await unmount();
  });

  test('postgres mode lists revisions and diffs against the previous one', async () => {
    const snapshots: Record<number, unknown> = { 1: { a: 1 }, 2: { a: 2 } };
    const { host, unmount } = await mount(
      <ConfigHistoryPage
        client={{
          getConfigSource: async () => ({
            source: 'postgres',
            revision: 2,
            healthy: false,
            from_lkg: true,
            detail: null,
          }),
          listConfigRevisions: async () => [summary(2), summary(1)],
          getConfigRevision: async (rev) =>
            ({ ...summary(rev), snapshot: snapshots[rev] }) as RevisionDetail,
          rollbackConfigRevision: async () => ({ ok: true, revision: 3 }),
        }}
      />,
    );
    expect(host.textContent).toContain('running from last-known-good');
    expect(host.textContent).toContain('#2');
    expect(host.textContent).toContain('~ a');
    await unmount();
  });
});

describe('SecretsPage', () => {
  const secret: SecretInfo = {
    id: 's1',
    secret_ref: 'secret://s1',
    label: 'openai key',
    fingerprint: 'a91f',
    created_at: '2026-12-01T00:00:00Z',
    rotated_at: null,
    used_by: ['gateways.chat.providers.x.api_key'],
  };

  test('renders only the masked fingerprint and usage', async () => {
    const { host, unmount } = await mount(
      <SecretsPage
        client={{ listSecrets: async () => [secret], rotateSecret: async () => ({ ok: true, fingerprint: 'beef' }) }}
      />,
    );
    expect(host.textContent).toContain('••••a91f');
    expect(host.textContent).toContain('openai key');
    expect(host.textContent).toContain('gateways.chat.providers.x.api_key');
    expect(host.textContent).toContain('Rotate');
    await unmount();
  });

  test('409 shows the requires-postgres empty state', async () => {
    const { host, unmount } = await mount(
      <SecretsPage
        client={{
          listSecrets: async () => {
            throw new ConfigConflictError('{"error":"file mode"}');
          },
          rotateSecret: async () => ({ ok: true, fingerprint: '' }),
        }}
      />,
    );
    expect(host.textContent).toContain('Postgres config source');
    await unmount();
  });
});
