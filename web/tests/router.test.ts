import { describe, expect, test } from 'bun:test';
import {
  buildCaptureDetailHref,
  buildGatewayHref,
  buildHref,
  buildOAuthPoolHref,
  isModifiedEvent,
  mergeQuery,
  parseRoute,
  playModeFromQuery,
  playModeToQuery,
  resolveCloseEditAction,
  TAB_PATHS,
} from '../src/lib/router';

describe('buildHref', () => {
  test('builds overview, gateway, and Phase 2 IA paths with default /_gateway base', () => {
    expect(buildHref('overview', undefined, '/_gateway')).toBe('/_gateway/');
    expect(buildHref('gateway', undefined, '/_gateway')).toBe('/_gateway/gateways');
    expect(buildGatewayHref('llm', 'combos', undefined, '/_gateway')).toBe(
      '/_gateway/gateways/llm/combos',
    );
    expect(buildGatewayHref('stt-team', 'providers', { edit: 'groq' }, '/_gateway')).toBe(
      '/_gateway/gateways/stt-team/providers?edit=groq',
    );
    expect(buildHref('virtual-keys', undefined, '/_gateway')).toBe('/_gateway/access/virtual-keys');
    expect(buildHref('key-pools', undefined, '/_gateway')).toBe('/_gateway/access/key-pools');
    expect(buildHref('usage', undefined, '/_gateway')).toBe('/_gateway/observe/usage');
    expect(buildHref('agents', undefined, '/_gateway')).toBe('/_gateway/observe/agents');
    expect(buildHref('captures', undefined, '/_gateway')).toBe('/_gateway/observe/captures');
    expect(buildCaptureDetailHref('cap_123', undefined, '/_gateway')).toBe(
      '/_gateway/observe/captures/cap_123',
    );
    expect(buildGatewayHref('llm', 'captures', undefined, '/_gateway')).toBe(
      '/_gateway/gateways/llm/captures',
    );
    expect(buildHref('combo-slo', undefined, '/_gateway')).toBe('/_gateway/observe/slo');
    expect(buildHref('flow-graph', undefined, '/_gateway')).toBe('/_gateway/observe/flow');
    expect(buildHref('alerts', undefined, '/_gateway')).toBe('/_gateway/observe/alerts');
    expect(buildHref('mcp', undefined, '/_gateway')).toBe('/_gateway/mcp');
    expect(buildHref('sandbox-providers', undefined, '/_gateway')).toBe('/_gateway/sandbox/providers');
    expect(buildHref('sandboxes', undefined, '/_gateway')).toBe('/_gateway/sandbox/instances');
    expect(buildHref('sandbox-playground', undefined, '/_gateway')).toBe('/_gateway/sandbox/playground');
    expect(buildHref('routes', undefined, '/_gateway')).toBe('/_gateway/api/routes');
    expect(buildHref('plugins', undefined, '/_gateway')).toBe('/_gateway/api/plugins');
    expect(buildHref('settings', undefined, '/_gateway')).toBe('/_gateway/config/settings');
    expect(buildHref('raw', undefined, '/_gateway')).toBe('/_gateway/config/raw');
    expect(buildHref('playground', { combo: 'smart-combo', verify: null, empty: '' }, '/_gateway')).toBe(
      '/_gateway/playground?combo=smart-combo',
    );
    expect(buildHref('playground', { tab: 'route-preview' }, '/_gateway')).toBe(
      '/_gateway/playground?tab=route-preview',
    );
  });

  test('supports custom base with trailing slash and root base', () => {
    expect(buildHref('overview', undefined, '/console/')).toBe('/console/');
    expect(buildGatewayHref('llm', 'providers', undefined, '/console/')).toBe(
      '/console/gateways/llm/providers',
    );
    expect(buildHref('overview', undefined, '')).toBe('/');
    expect(buildGatewayHref('llm', 'combos', { edit: 'gpt-4o' }, '')).toBe(
      '/gateways/llm/combos?edit=gpt-4o',
    );
  });

  test('all TAB_PATHS values are unique', () => {
    const values = Object.values(TAB_PATHS);
    expect(new Set(values).size).toBe(values.length);
  });
});

describe('parseRoute', () => {
  test('parses Phase 2 paths and query params', () => {
    expect(parseRoute('/_gateway/', '', '/_gateway')).toEqual({
      tab: 'overview',
      query: {},
      canonical: true,
    });
    expect(parseRoute('/_gateway/gateways/llm/combos', '?edit=smart-combo', '/_gateway')).toEqual({
      tab: 'gateway',
      gatewayId: 'llm',
      gatewayTab: 'combos',
      query: { edit: 'smart-combo' },
      canonical: true,
    });
    expect(parseRoute('/_gateway/gateways/llm/captures', '', '/_gateway')).toEqual({
      tab: 'gateway',
      gatewayId: 'llm',
      gatewayTab: 'captures',
      query: {},
      canonical: true,
    });
    expect(parseRoute('/_gateway/observe/captures', '', '/_gateway')).toEqual({
      tab: 'captures',
      query: {},
      canonical: true,
    });
    expect(parseRoute('/_gateway/observe/captures/cap_123', '', '/_gateway')).toEqual({
      tab: 'captures',
      captureId: 'cap_123',
      query: {},
      canonical: true,
    });
    expect(parseRoute('/_gateway/observe/captures/cap_123/', '', '/_gateway')).toEqual({
      tab: 'captures',
      captureId: 'cap_123',
      query: {},
      canonical: false,
    });
    expect(parseRoute('/_gateway/gateways/stt', '', '/_gateway')).toEqual({
      tab: 'gateway',
      gatewayId: 'stt',
      gatewayTab: 'overview',
      query: {},
      canonical: false,
    });
    expect(parseRoute('/_gateway/playground', '?combo=fast&verify=1', '/_gateway')).toEqual({
      tab: 'playground',
      query: { combo: 'fast', verify: '1' },
      canonical: true,
    });
    expect(parseRoute('/_gateway/observe/doctor', '', '/_gateway')).toEqual({
      tab: 'doctor',
      query: {},
      canonical: true,
    });
    expect(parseRoute('/_gateway/doctor', '', '/_gateway')).toEqual({
      tab: 'doctor',
      query: {},
      canonical: false,
    });
    expect(parseRoute('/_gateway/playground', '?tab=simulate', '/_gateway')).toEqual({
      tab: 'playground',
      query: { tab: 'simulate' },
      canonical: true,
    });
    expect(parseRoute('/_gateway/observe/forecast', '', '/_gateway')).toEqual({
      tab: 'forecast',
      query: {},
      canonical: true,
    });
    expect(parseRoute('/_gateway/forecast', '', '/_gateway')).toEqual({
      tab: 'forecast',
      query: {},
      canonical: false,
    });
    expect(parseRoute('/_gateway/observe/slo', '', '/_gateway')).toEqual({
      tab: 'combo-slo',
      query: {},
      canonical: true,
    });
  });

  test('parses all /gateways/:id/:tab routes, invalid tabs, and encoded gateway IDs', () => {
    for (const gwTab of ['overview', 'providers', 'combos', 'playground', 'logs', 'captures'] as const) {
      expect(parseRoute(`/_gateway/gateways/llm/${gwTab}`, '', '/_gateway')).toEqual({
        tab: 'gateway',
        gatewayId: 'llm',
        gatewayTab: gwTab,
        query: {},
        canonical: true,
      });
    }
    expect(parseRoute('/_gateway/gateways/team%2Fstt/providers', '', '/_gateway')).toEqual({
      tab: 'gateway',
      gatewayId: 'team/stt',
      gatewayTab: 'providers',
      query: {},
      canonical: true,
    });
    expect(parseRoute('/_gateway/gateways/llm/unknown-tab', '', '/_gateway')).toEqual({
      tab: 'gateway',
      gatewayId: 'llm',
      gatewayTab: 'overview',
      query: {},
      canonical: false,
    });
  });

  test('redirects legacy Phase 1 and Phase 2 LLM paths with canonical=false', () => {
    expect(parseRoute('/_gateway/llm/providers', '', '/_gateway')).toEqual({
      tab: 'gateway',
      gatewayId: 'llm',
      gatewayTab: 'providers',
      query: {},
      canonical: false,
    });
    expect(parseRoute('/_gateway/llm/models', '?edit=gpt-4', '/_gateway')).toEqual({
      tab: 'gateway',
      gatewayId: 'llm',
      gatewayTab: 'combos',
      query: { edit: 'gpt-4' },
      canonical: false,
    });
    expect(parseRoute('/_gateway/llm/tasks', '', '/_gateway')).toEqual({
      tab: 'gateway',
      gatewayId: undefined,
      gatewayTab: undefined,
      query: {},
      canonical: false,
    });
    expect(parseRoute('/_gateway/llm/auto-routing', '', '/_gateway')).toEqual({
      tab: 'gateway',
      gatewayId: 'llm',
      gatewayTab: 'combos',
      query: { strategy: 'auto' },
      canonical: false,
    });
    expect(parseRoute('/_gateway/models', '?edit=gpt-4', '/_gateway')).toEqual({
      tab: 'gateway',
      gatewayId: 'llm',
      gatewayTab: 'combos',
      query: { edit: 'gpt-4' },
      canonical: false,
    });
    expect(parseRoute('/_gateway/simulator', '', '/_gateway')).toEqual({
      tab: 'playground',
      query: { tab: 'simulate' },
      canonical: false,
    });
    expect(parseRoute('/_gateway/route-preview', '', '/_gateway')).toEqual({
      tab: 'playground',
      query: { tab: 'route-preview' },
      canonical: false,
    });
    expect(parseRoute('/_gateway/combo-slo', '', '/_gateway')).toEqual({
      tab: 'combo-slo',
      query: {},
      canonical: false,
    });
  });

  test('normalizes trailing slash on subpaths and bare base path', () => {
    expect(parseRoute('/_gateway/gateways/llm/combos/', '', '/_gateway')).toEqual({
      tab: 'gateway',
      gatewayId: 'llm',
      gatewayTab: 'combos',
      query: {},
      canonical: false,
    });
    expect(parseRoute('/_gateway', '', '/_gateway')).toEqual({
      tab: 'overview',
      query: {},
      canonical: false,
    });
  });

  test('falls back unknown paths to overview with canonical=false', () => {
    expect(parseRoute('/_gateway/does-not-exist/nested', '?x=1', '/_gateway')).toEqual({
      tab: 'overview',
      query: {},
      canonical: false,
    });
  });

  test('works with custom base and root mount', () => {
    expect(parseRoute('/console/access/virtual-keys', '', '/console/')).toEqual({
      tab: 'virtual-keys',
      query: {},
      canonical: true,
    });
    expect(parseRoute('/gateways/llm/providers', '?edit=openai', '')).toEqual({
      tab: 'gateway',
      gatewayId: 'llm',
      gatewayTab: 'providers',
      query: { edit: 'openai' },
      canonical: true,
    });
  });
});

describe('isModifiedEvent', () => {
  test('returns false for plain left click and true for modified or middle click', () => {
    expect(
      isModifiedEvent({ metaKey: false, ctrlKey: false, shiftKey: false, altKey: false, button: 0 }),
    ).toBe(false);
    expect(
      isModifiedEvent({ metaKey: false, ctrlKey: true, shiftKey: false, altKey: false, button: 0 }),
    ).toBe(true);
    expect(
      isModifiedEvent({ metaKey: true, ctrlKey: false, shiftKey: false, altKey: false, button: 0 }),
    ).toBe(true);
    expect(
      isModifiedEvent({ metaKey: false, ctrlKey: false, shiftKey: false, altKey: false, button: 1 }),
    ).toBe(true);
  });
});

describe('mergeQuery', () => {
  test('adds, updates, and deletes keys without mutating original object', () => {
    const initial = { tab: 'chat', edit: 'gpt-4o' };
    const next = mergeQuery(initial, { edit: null, mode: 'embeddings', empty: '' });
    expect(next).toEqual({ tab: 'chat', mode: 'embeddings' });
    expect(initial).toEqual({ tab: 'chat', edit: 'gpt-4o' });
  });
});

describe('edit drawer history helpers', () => {
  test('resolveCloseEditAction uses back only when editPushed is true', () => {
    expect(resolveCloseEditAction({ editPushed: true })).toBe('back');
    expect(resolveCloseEditAction({ editPushed: false })).toBe('replace');
    expect(resolveCloseEditAction({})).toBe('replace');
    expect(resolveCloseEditAction(null)).toBe('replace');
    expect(resolveCloseEditAction(undefined)).toBe('replace');
  });

  test('simulates in-session push+close vs direct ?edit deep link', () => {
    // 1. In-session flow: / -> /llm/models -> openEdit -> closeEdit -> Back
    const stack: { url: string; state: unknown }[] = [
      { url: '/_gateway/', state: null },
      { url: '/_gateway/llm/models', state: null },
    ];
    // openEdit pushes ?edit=smart-combo with editPushed: true
    stack.push({ url: '/_gateway/llm/models?edit=smart-combo', state: { editPushed: true } });
    // closeEdit sees 'back' and pops back to /llm/models
    expect(resolveCloseEditAction(stack[stack.length - 1].state)).toBe('back');
    stack.pop();
    expect(stack[stack.length - 1].url).toBe('/_gateway/llm/models');
    // Subsequent browser Back returns directly to /_gateway/ (no duplicate /llm/models)
    stack.pop();
    expect(stack[stack.length - 1].url).toBe('/_gateway/');

    // 2. Direct deep link: /llm/models?edit=smart-combo (state: null) -> closeEdit replaces
    const direct = [{ url: '/_gateway/llm/models?edit=smart-combo', state: null }];
    expect(resolveCloseEditAction(direct[0].state)).toBe('replace');
  });
});

describe('playMode query mapping', () => {
  test('maps URL mode values and Playground tabs symmetrically', () => {
    expect(playModeFromQuery(undefined)).toBe('chat');
    expect(playModeFromQuery('chat')).toBe('chat');
    expect(playModeFromQuery('unknown')).toBe('chat');
    expect(playModeFromQuery('embeddings')).toBe('embeddings');
    expect(playModeFromQuery('decision')).toBe('jev');
    expect(playModeFromQuery('jev')).toBe('jev');
    expect(playModeFromQuery('compare')).toBe('compare');

    expect(playModeToQuery('chat')).toBeNull();
    expect(playModeToQuery('embeddings')).toBe('embeddings');
    expect(playModeToQuery('jev')).toBe('decision');
    expect(playModeToQuery('compare')).toBe('compare');
  });
});

describe('Phase K OAuth pool routes', () => {
  test('builds and parses /access/oauth-pools and /access/oauth-pools/:id routes', () => {
    expect(buildHref('oauth-pools', undefined, '/_gateway')).toBe('/_gateway/access/oauth-pools');
    expect(buildOAuthPoolHref('notion-mcp', undefined, '/_gateway')).toBe(
      '/_gateway/access/oauth-pools/notion-mcp',
    );
    expect(parseRoute('/_gateway/access/oauth-pools', '', '/_gateway')).toEqual({
      tab: 'oauth-pools',
      query: {},
      canonical: true,
    });
    expect(parseRoute('/_gateway/access/oauth-pools/google-stt', '', '/_gateway')).toEqual({
      tab: 'oauth-pools',
      oauthPoolId: 'google-stt',
      query: {},
      canonical: true,
    });
    expect(parseRoute('/_gateway/oauth-pools', '', '/_gateway')).toEqual({
      tab: 'oauth-pools',
      query: {},
      canonical: false,
    });
  });
});
