import { describe, expect, test } from 'bun:test';
import {
  ALL_GATEWAY_KINDS,
  buildSidebarGatewayItems,
  computeOnboardingSteps,
  ensureDefaultGatewayGroup,
} from '../src/lib/gatewayMeta';
import type { GatewayConfig } from '../src/types';

function emptyConfig(): GatewayConfig {
  return {
    server: { name: null, host: '0.0.0.0', port: 8080, timeout: 30, routes: [] },
    metrics: { enabled: true, path: '/metrics' },
    health: { enabled: true, path: '/health' },
    admin: { enabled: true, path: '/admin/config' },
    master_access_token: { enabled: true, header_name: 'Authorization', tokens: [] },
    ui: { enabled: true, path: '/_gateway' },
    static_files: [],
    routes: [],
    api_key_pools: {},
    gateways: {},
    llm: {
      enabled: true,
      db_path: './open-gateway.db',
      default_timeout_seconds: 60,
      default_cooldown_seconds: 60,
      default_max_retries: 3,
      providers: {},
      models: [],
    },
    mcp: { enabled: false, path: '/mcp', servers: {} },
    tasks: {
      enabled: false,
      path_prefix: '/v1/tasks',
      default_timeout_seconds: 60,
      default_cooldown_seconds: 60,
      default_max_retries: 2,
      pipelines: [],
    },
  };
}

describe('U1 gateway sidebar and lazy auto-create', () => {
  test('buildSidebarGatewayItems shows all 7 kinds in fixed order even on empty config', () => {
    const items = buildSidebarGatewayItems(emptyConfig(), null);
    expect(items.map((i) => i.kind)).toEqual(ALL_GATEWAY_KINDS);
    expect(items.every((i) => !i.configured && i.statusDot === 'unset')).toBe(true);
  });

  test('buildSidebarGatewayItems mixes configured groups with unconfigured defaults and status dots', () => {
    const cfg = emptyConfig();
    cfg.gateways = {
      llm: {
        kind: 'llm',
        path: '/llm/v1',
        enabled: true,
        default: true,
        providers: { oa: { format: 'openai', base_url: 'https://api.openai.com/v1', enabled: true } },
        combos: [{ id: 'fast', strategy: 'priority', targets: [{ provider: 'oa', model: 'gpt-4o-mini', priority: 1, weight: 1, input_cost_per_million: 0, output_cost_per_million: 0, supports_vision: true, supports_audio: false, supports_tools: true, enabled: true }], enabled: true }],
      },
      'llm-team-b': {
        kind: 'llm',
        path: '/team-b/v1',
        enabled: true,
        default: false,
        providers: {},
        combos: [],
      },
    };
    const items = buildSidebarGatewayItems(cfg, null);
    expect(items.length).toBe(8);
    expect(items[0].id).toBe('llm');
    expect(items[0].statusDot).toBe('ready');
    expect(items[0].combosCount).toBe(1);
    expect(items[1].id).toBe('llm-team-b');
    expect(items[1].statusDot).toBe('empty');
    expect(items.slice(2).map((i) => i.kind)).toEqual([
      'embedding',
      'decision',
      'stt',
      'tts',
      'image',
      'rerank',
    ]);
    expect(items.slice(2).every((i) => !i.configured && i.statusDot === 'unset')).toBe(true);
  });

  test('ensureDefaultGatewayGroup creates group automatically on first edit without modal', () => {
    const cfg = emptyConfig();
    const stt = ensureDefaultGatewayGroup(cfg, 'stt', 'stt');
    expect(stt.kind).toBe('stt');
    expect(stt.path).toBe('/stt/v1');
    expect(stt.enabled).toBe(true);
    expect(stt.default).toBe(true);
    expect(cfg.gateways?.stt).toBeDefined();

    // Subsequent edit on another id of same kind respects existing default
    const stt2 = ensureDefaultGatewayGroup(cfg, 'stt-eu', 'stt');
    expect(stt2.default).toBe(false);
    expect(stt2.path).toBe('/stt-eu/v1');
  });
});

describe('U2 onboarding steps helper', () => {
  test('computeOnboardingSteps marks each step done based on counts and links to group tabs', () => {
    const empty = computeOnboardingSteps({
      totalProviders: 0,
      totalCombos: 0,
      totalRequests: 0,
      defaultGatewayId: 'llm',
    });
    expect(empty.map((s) => s.done)).toEqual([false, false, false]);
    expect(empty.map((s) => `${s.gatewayId}:${s.gatewayTab}`)).toEqual([
      'llm:providers',
      'llm:combos',
      'llm:playground',
    ]);

    const partial = computeOnboardingSteps({
      totalProviders: 2,
      totalCombos: 1,
      totalRequests: 5,
      defaultGatewayId: 'llm-main',
    });
    expect(partial.map((s) => s.done)).toEqual([true, true, true]);
    expect(partial[0].gatewayId).toBe('llm-main');
  });
});
