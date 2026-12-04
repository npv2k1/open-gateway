import { describe, expect, test } from 'bun:test';
import { buildHref, isModifiedEvent, parseRoute, TAB_PATHS } from '../src/lib/router';

describe('buildHref', () => {
  test('builds overview and Phase 2 IA paths with default /_gateway base', () => {
    expect(buildHref('overview', undefined, '/_gateway')).toBe('/_gateway/');
    expect(buildHref('providers', undefined, '/_gateway')).toBe('/_gateway/llm/providers');
    expect(buildHref('models', undefined, '/_gateway')).toBe('/_gateway/llm/models');
    expect(buildHref('auto-routing', undefined, '/_gateway')).toBe('/_gateway/llm/auto-routing');
    expect(buildHref('tasks', undefined, '/_gateway')).toBe('/_gateway/llm/tasks');
    expect(buildHref('virtual-keys', undefined, '/_gateway')).toBe('/_gateway/access/virtual-keys');
    expect(buildHref('key-pools', undefined, '/_gateway')).toBe('/_gateway/access/key-pools');
    expect(buildHref('usage', undefined, '/_gateway')).toBe('/_gateway/observe/usage');
    expect(buildHref('combo-slo', undefined, '/_gateway')).toBe('/_gateway/observe/slo');
    expect(buildHref('flow-graph', undefined, '/_gateway')).toBe('/_gateway/observe/flow');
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
    expect(buildHref('providers', undefined, '/console/')).toBe('/console/llm/providers');
    expect(buildHref('overview', undefined, '')).toBe('/');
    expect(buildHref('models', { edit: 'gpt-4o' }, '')).toBe('/llm/models?edit=gpt-4o');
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
    expect(parseRoute('/_gateway/llm/models', '?edit=smart-combo', '/_gateway')).toEqual({
      tab: 'models',
      query: { edit: 'smart-combo' },
      canonical: true,
    });
    expect(parseRoute('/_gateway/playground', '?combo=fast&verify=1', '/_gateway')).toEqual({
      tab: 'playground',
      query: { combo: 'fast', verify: '1' },
      canonical: true,
    });
    expect(parseRoute('/_gateway/playground', '?tab=simulate', '/_gateway')).toEqual({
      tab: 'playground',
      query: { tab: 'simulate' },
      canonical: true,
    });
    expect(parseRoute('/_gateway/observe/slo', '', '/_gateway')).toEqual({
      tab: 'combo-slo',
      query: {},
      canonical: true,
    });
  });

  test('redirects legacy Phase 1 paths with canonical=false', () => {
    expect(parseRoute('/_gateway/models', '?edit=gpt-4', '/_gateway')).toEqual({
      tab: 'models',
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
    expect(parseRoute('/_gateway/llm/models/', '', '/_gateway')).toEqual({
      tab: 'models',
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
    expect(parseRoute('/llm/providers', '?edit=openai', '')).toEqual({
      tab: 'providers',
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
