import { describe, expect, test } from 'bun:test';
import {
  ALL_GATEWAY_KINDS,
  GATEWAY_KIND_META,
  buildSidebarGatewayItems,
  computeOnboardingSteps,
  defaultCapabilityFlags,
  normalizeTargetForKind,
  suggestModelsForKind,
  ensureDefaultGatewayGroup,
  filterCatalogForKind,
  getPresetsForKind,
  reorderTargetsWithPriority,
  resolvePlaygroundEndpoint,
  unitCostLabelForKind,
} from '../src/lib/gatewayMeta';
import type { GatewayConfig } from '../src/types';

function emptyConfig(): GatewayConfig {
  return {
    server: { name: null, host: '0.0.0.0', port: 8080, timeout: 30, max_body_mb: 32, routes: [] },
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
  test('buildSidebarGatewayItems shows all 8 kinds in fixed order even on empty config', () => {
    const items = buildSidebarGatewayItems(emptyConfig(), null);
    expect(items.map((i) => i.kind)).toEqual(ALL_GATEWAY_KINDS);
    expect(items.length).toBe(8);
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
    expect(items.length).toBe(9);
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
      'live',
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

describe('U3 presets, target reorder, and playground endpoints', () => {
  const sampleCatalog = [
    { id: 'openai', format: 'openai', models: [{ id: 'gpt-4o', modality: 'chat' }, { id: 'whisper-1', modality: 'audio' }, { id: 'text-embedding-3-small', modality: 'embedding' }, { id: 'gpt-image-1', modality: 'image' }] },
    { id: 'anthropic', format: 'anthropic', models: [{ id: 'claude-sonnet-4', modality: 'chat' }] },
    { id: 'gemini', format: 'gemini', models: [{ id: 'gemini-2.5-flash', modality: 'chat' }, { id: 'gemini-decision-1', modality: 'decision' }, { id: 'gemini-embedding-2-preview', modality: 'embedding' }] },
    { id: 'gcloud-stt', format: 'gemini', models: [{ id: 'chirp_3', modality: 'audio' }] },
    { id: 'groq-stt', format: 'openai', models: [{ id: 'whisper-large-v3-turbo', modality: 'audio' }] },
    { id: 'typesafe', format: 'jev', models: [{ id: 'jev-latest', modality: 'jev' }] },
    { id: 'cohere', format: 'openai', models: [{ id: 'command-a', modality: 'chat' }, { id: 'rerank-v3.5', modality: 'rerank' }] },
  ];

  test('filterCatalogForKind excludes Jev and Google Cloud STT from LLM presets', () => {
    const llmIds = filterCatalogForKind(sampleCatalog, 'llm').map((p) => p.id);
    expect(llmIds).toContain('openai');
    expect(llmIds).toContain('anthropic');
    expect(llmIds).toContain('gemini');
    expect(llmIds).not.toContain('gcloud-stt');
    expect(llmIds).not.toContain('typesafe');
    expect(llmIds).not.toContain('groq-stt');
  });

  test('getPresetsForKind returns STT and Decision specific presets cleanly', () => {
    const sttIds = getPresetsForKind(sampleCatalog, 'stt').map((p) => p.id);
    expect(sttIds).toEqual(['groq-stt', 'openai', 'gcloud-stt', 'gemini', 'deepgram']);

    const decIds = filterCatalogForKind(sampleCatalog, 'decision').map((p) => p.id);
    expect(decIds[0]).toBe('typesafe');
    expect(decIds[1]).toBe('gemini');
  });

  test('Gemini Live Transcribe is offered as a streaming STT preset', () => {
    const preset = {
      id: 'gemini-live-transcribe', format: 'gemini', base_url: 'https://generativelanguage.googleapis.com',
      models: [{ id: 'gemini-3.5-transcribe-live', modality: 'audio', supports_audio: true }],
    };
    const catalog = [...sampleCatalog, preset];
    expect(getPresetsForKind(catalog, 'llm').map((item) => item.id)).not.toContain(preset.id);
    expect(getPresetsForKind(catalog, 'live').map((item) => item.id)).not.toContain(preset.id);
    expect(getPresetsForKind(catalog, 'stt').find((item) => item.id === preset.id)?.format)
      .toBe('gemini_live_transcribe_stt');
    expect(suggestModelsForKind(
      catalog, 'stt', 'renamed-gemini-provider', preset.base_url, [], 'gemini_live_transcribe_stt',
    ).ids).toEqual(['gemini-3.5-transcribe-live']);
  });

  test('reorderTargetsWithPriority swaps items and renumbers priority sequentially', () => {
    const targets = [
      { model: 'a', priority: 5 },
      { model: 'b', priority: 10 },
      { model: 'c', priority: 20 },
    ];
    const moved = reorderTargetsWithPriority(targets, 2, 0);
    expect(moved.map((t) => t.model)).toEqual(['c', 'a', 'b']);
    expect(moved.map((t) => t.priority)).toEqual([1, 2, 3]);
  });

  test('resolvePlaygroundEndpoint builds group-scoped paths without hardcoded /v1/', () => {
    expect(resolvePlaygroundEndpoint('llm', '/team-b/v1', 'openai')).toBe('/team-b/v1/chat/completions');
    expect(resolvePlaygroundEndpoint('llm', '/llm/v1', 'anthropic')).toBe('/llm/v1/messages');
    expect(resolvePlaygroundEndpoint('stt', '/stt/v1')).toBe('/stt/v1/audio/transcriptions');
    expect(resolvePlaygroundEndpoint('decision', '/decision/v1')).toBe('/decision/v1/decisions');
    expect(resolvePlaygroundEndpoint('rerank', '/rerank/v1')).toBe('/rerank/v1/rerank');
    expect(resolvePlaygroundEndpoint('live', '/live/v1')).toBe('/live/v1/realtime');
    expect(unitCostLabelForKind('stt')).toBe('Cost $/minute');
    expect(unitCostLabelForKind('image')).toBe('Cost $/image');
  });
});

describe('kind-aware catalog, presets and capability flags', () => {
  // Shaped like `/api/llm/catalog`: groq and groq-stt share a base URL.
  const url = 'https://api.groq.com/openai/v1';
  const catalog = [
    { id: 'groq', format: 'openai', base_url: url, models: [{ id: 'llama-3.3-70b-versatile', model_type: 'chat' }] },
    { id: 'groq-stt', format: 'openai', base_url: url, models: [{ id: 'whisper-large-v3', model_type: 'audio' }] },
    { id: 'gcloud-stt', format: 'gemini', base_url: 'https://speech.googleapis.com', models: [{ id: 'chirp_3', model_type: 'audio' }] },
    { id: 'openai', format: 'openai', base_url: 'https://api.openai.com/v1', models: [{ id: 'gpt-4o-mini-tts', model_type: 'audio' }, { id: 'whisper-1', model_type: 'audio' }] },
  ];

  test('STT suggestions never include chat or TTS models', () => {
    const live = ['llama-3.3-70b-versatile', 'my-custom-asr'];
    expect(suggestModelsForKind(catalog, 'stt', 'groq-stt', url, live).ids).toEqual(['my-custom-asr', 'whisper-large-v3']);
    expect(suggestModelsForKind(catalog, 'stt', 'mine', url, []).ids).toEqual(['whisper-large-v3']);
    expect(suggestModelsForKind(catalog, 'tts', 'openai', undefined, []).ids).toEqual(['gpt-4o-mini-tts']);
  });

  test('presets use the adapter of the gateway kind', () => {
    const formats = (kind: 'stt' | 'tts') =>
      Object.fromEntries(getPresetsForKind(catalog, kind).map((p) => [p.id, p.format as string]));
    expect(formats('stt')).toMatchObject({ 'groq-stt': 'groq_stt', 'gcloud-stt': 'gcloud_stt', openai: 'openai_stt' });
    expect(formats('tts').openai).toBe('openai_tts');
  });

  test('capability flags are only kept for LLM targets', () => {
    expect(defaultCapabilityFlags('stt')).toEqual({ supports_audio: true });
    expect(defaultCapabilityFlags('rerank')).toEqual({});
    const target = { model: 'm', supports_vision: true, supports_tools: true, supports_audio: false };
    expect(normalizeTargetForKind(target, 'stt')).toEqual({ model: 'm', supports_audio: true } as typeof target);
    expect(normalizeTargetForKind(target, 'llm')).toBe(target);
  });

  test('cloudflare-clef appears in decision presets only and suggests clef models by format', () => {
    const decisionCatalog = [
      ...catalog,
      {
        id: 'cloudflare-clef',
        format: 'cloudflare_clef',
        base_url: 'https://api.cloudflare.com/client/v4',
        models: [
          { id: 'clef', model_type: 'decision' },
          { id: 'clef-flash', model_type: 'decision' },
        ],
      },
    ];
    expect(filterCatalogForKind(decisionCatalog, 'llm').some((p) => p.id === 'cloudflare-clef')).toBe(false);
    expect(filterCatalogForKind(decisionCatalog, 'decision').some((p) => p.id === 'cloudflare-clef')).toBe(true);
    expect(
      suggestModelsForKind(decisionCatalog, 'decision', 'cloudflare', '', [], 'cloudflare_clef').ids,
    ).toEqual(['clef', 'clef-flash']);
  });

  test('live kind presets, endpoint, and target normalization preserve live fields', () => {
    const liveCatalog = [
      ...catalog,
      {
        id: 'gemini',
        format: 'gemini',
        base_url: 'https://generativelanguage.googleapis.com',
        models: [
          { id: 'gemini-4-live', model_type: 'live' },
          { id: 'gemini-3.8-live', model_type: 'live' },
          { id: 'gemini-2.5-flash', model_type: 'chat' },
        ],
      },
    ];
    const presets = getPresetsForKind(liveCatalog, 'live');
    expect(presets.map((p) => p.id)).toEqual(['openai', 'gemini']);
    expect(suggestModelsForKind(liveCatalog, 'live', 'gemini', '', []).ids).toEqual([
      'gemini-4-live',
      'gemini-3.8-live',
    ]);
    const liveTarget = {
      model: 'gemini-4-live',
      supports_vision: true,
      supports_audio: true,
      supports_tools: true,
      max_concurrent_sessions: 16,
      default_voice: 'Aoede',
      context_compression: 'auto' as const,
      transparent_resume: true,
      audio_input_cost_per_million: 10.0,
      audio_output_cost_per_million: 20.0,
      video_input_cost_per_million: 5.0,
    };
    expect(normalizeTargetForKind(liveTarget, 'live')).toEqual(liveTarget);
  });

  test('decision format is valid for rerank kind', () => {
    expect(GATEWAY_KIND_META.rerank.validFormats).toContain('decision');
  });

  test('edge_tts and google_tts formats and presets are wired for tts kind', () => {
    expect(GATEWAY_KIND_META.tts.validFormats).toContain('edge_tts');
    expect(GATEWAY_KIND_META.tts.validFormats).toContain('google_tts');
    const ttsCatalog = [
      ...catalog,
      {
        id: 'edge-tts',
        format: 'openai',
        base_url: 'https://speech.platform.bing.com',
        models: [{ id: 'en-US-AriaNeural', model_type: 'audio' }],
      },
      {
        id: 'google-tts',
        format: 'gemini',
        base_url: 'https://texttospeech.googleapis.com',
        models: [{ id: 'vi-VN-Wavenet-A', model_type: 'audio' }],
      },
    ];
    expect(filterCatalogForKind(ttsCatalog, 'llm').some((p) => p.id === 'edge-tts' || p.id === 'google-tts')).toBe(false);
    const ttsPresets = getPresetsForKind(ttsCatalog, 'tts');
    expect(ttsPresets.find((p) => p.id === 'edge-tts')?.format).toBe('edge_tts');
    expect(ttsPresets.find((p) => p.id === 'google-tts')?.format).toBe('google_tts');
  });

  test('gemini_interactions format and preset are wired for llm kind only', () => {
    expect(GATEWAY_KIND_META.llm.validFormats).toContain('gemini_interactions');
    const agCatalog = [
      ...catalog,
      {
        id: 'gemini-antigravity',
        format: 'gemini_interactions',
        base_url: 'https://generativelanguage.googleapis.com/v1beta',
        models: [
          { id: 'antigravity-preview-09-2026', model_type: 'chat' },
          { id: 'gemini-4-hydrogen', model_type: 'chat' },
        ],
      },
    ];
    expect(filterCatalogForKind(agCatalog, 'llm').some((p) => p.id === 'gemini-antigravity')).toBe(true);
    expect(filterCatalogForKind(agCatalog, 'decision').some((p) => p.id === 'gemini-antigravity')).toBe(false);
  });

  test('openai and azure-openai with live models appear in live gateway presets', () => {
    const liveCatalog = [
      ...catalog,
      {
        id: 'gemini',
        format: 'gemini',
        base_url: 'https://generativelanguage.googleapis.com',
        models: [{ id: 'gemini-4-live', model_type: 'live' }],
      },
      {
        id: 'azure-openai',
        format: 'openai',
        base_url: 'https://{resource}.openai.azure.com/openai/deployments/{deployment}?api-version={api_version}',
        models: [
          { id: 'gpt-4.1', model_type: 'chat' },
          { id: 'gpt-realtime', model_type: 'live' },
        ],
      },
      {
        id: 'openai-rt',
        format: 'openai',
        base_url: 'https://api.openai.com/v1',
        models: [{ id: 'gpt-realtime-mini', model_type: 'live' }],
      },
    ];
    const liveIds = filterCatalogForKind(liveCatalog, 'live').map((p) => p.id);
    expect(liveIds).toContain('gemini');
    expect(liveIds).toContain('openai');
    expect(liveIds).toContain('azure-openai');
    expect(liveIds).toContain('openai-rt');
  });
});
