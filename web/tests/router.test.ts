import { describe, expect, test } from 'bun:test';
import { buildHref, isModifiedEvent, parseRoute } from '../src/lib/router';

describe('buildHref', () => {
  test('builds overview and subpath URLs with default /_gateway base', () => {
    expect(buildHref('overview', undefined, '/_gateway')).toBe('/_gateway/');
    expect(buildHref('models', undefined, '/_gateway')).toBe('/_gateway/models');
    expect(buildHref('playground', { combo: 'smart-combo', verify: null, empty: '' }, '/_gateway')).toBe(
      '/_gateway/playground?combo=smart-combo',
    );
  });

  test('supports custom base with trailing slash and root base', () => {
    expect(buildHref('overview', undefined, '/console/')).toBe('/console/');
    expect(buildHref('providers', undefined, '/console/')).toBe('/console/providers');
    expect(buildHref('overview', undefined, '')).toBe('/');
    expect(buildHref('models', { edit: 'gpt-4o' }, '')).toBe('/models?edit=gpt-4o');
  });
});

describe('parseRoute', () => {
  test('parses known paths and query params', () => {
    expect(parseRoute('/_gateway/', '', '/_gateway')).toEqual({
      tab: 'overview',
      query: {},
      canonical: true,
    });
    expect(parseRoute('/_gateway/models', '?edit=smart-combo', '/_gateway')).toEqual({
      tab: 'models',
      query: { edit: 'smart-combo' },
      canonical: true,
    });
    expect(parseRoute('/_gateway/playground', '?combo=fast&verify=1', '/_gateway')).toEqual({
      tab: 'playground',
      query: { combo: 'fast', verify: '1' },
      canonical: true,
    });
  });

  test('normalizes trailing slash on subpaths and bare base path', () => {
    expect(parseRoute('/_gateway/models/', '', '/_gateway')).toEqual({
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
    expect(parseRoute('/console/virtual-keys', '', '/console/')).toEqual({
      tab: 'virtual-keys',
      query: {},
      canonical: true,
    });
    expect(parseRoute('/providers', '?edit=openai', '')).toEqual({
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
