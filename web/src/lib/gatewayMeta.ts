import { ArrowUpDown, Cpu, Image, Layers, Mic, Radio, Split, Volume2 } from 'lucide-react';
import type { ComponentType } from 'react';
import type { GatewayConfig, GatewayGroupConfig, GatewayKind, GatewayProviderFormat, UiStatus } from '../types';
import type { GatewayTab } from './router';

export interface GatewayKindMeta {
  kind: GatewayKind;
  label: string;
  shortLabel: string;
  description: string;
  validFormats: GatewayProviderFormat[];
  endpoints: string[];
  icon: ComponentType<{ className?: string }>;
}

export const GATEWAY_KIND_META: Record<GatewayKind, GatewayKindMeta> = {
  llm: {
    kind: 'llm',
    label: 'LLM Chat & Messages',
    shortLabel: 'LLM',
    description: 'OpenAI /chat/completions, Anthropic /messages, Gemini generateContent',
    validFormats: ['openai', 'anthropic', 'gemini', 'gemini_cli', 'gemini_interactions'],
    endpoints: ['POST /chat/completions', 'POST /messages', 'POST /v1beta/interactions', 'GET /models'],
    icon: Cpu,
  },
  embedding: {
    kind: 'embedding',
    label: 'Embeddings',
    shortLabel: 'Embedding',
    description: 'Vector embedding endpoints (/embeddings)',
    validFormats: ['openai_embedding', 'gemini_embedding', 'openai', 'gemini', 'template'],
    endpoints: ['POST /embeddings', 'GET /models'],
    icon: Layers,
  },
  decision: {
    kind: 'decision',
    label: 'Decision & Classifier',
    shortLabel: 'Decision',
    description: 'Unified Decision endpoint (/decisions) across Cloudflare Clef, Gemini Decision, Jev, and LLM providers',
    validFormats: ['gemini_decision', 'cloudflare_clef', 'jev', 'jev_systemone', 'openai', 'anthropic', 'gemini', 'template'],
    endpoints: ['POST /decisions', 'GET /models'],
    icon: Split,
  },
  stt: {
    kind: 'stt',
    label: 'Speech-to-Text (STT)',
    shortLabel: 'STT',
    description: 'Audio transcription & WebSocket realtime stream',
    validFormats: [
      'openai_stt',
      'groq_stt',
      'deepgram_stt',
      'gemini_stt',
      'gcloud_stt',
      'gemini_live_stt',
      'gemini_live_transcribe_stt',
      'deepgram_live_stt',
      'openai',
      'gemini',
      'template',
    ],
    endpoints: ['POST /audio/transcriptions', 'WS /audio/stream', 'GET /models'],
    icon: Mic,
  },
  tts: {
    kind: 'tts',
    label: 'Text-to-Speech (TTS)',
    shortLabel: 'TTS',
    description: 'Speech synthesis (/audio/speech)',
    validFormats: ['openai_tts', 'elevenlabs_tts', 'gemini_tts', 'edge_tts', 'google_tts', 'openai', 'gemini', 'template'],
    endpoints: ['POST /audio/speech', 'GET /models'],
    icon: Volume2,
  },
  image: {
    kind: 'image',
    label: 'Image Generation',
    shortLabel: 'Image',
    description: 'Image generation (/images/generations)',
    validFormats: ['openai_image', 'gemini_image', 'openai', 'gemini', 'template'],
    endpoints: ['POST /images/generations', 'GET /models'],
    icon: Image,
  },
  rerank: {
    kind: 'rerank',
    label: 'Rerank',
    shortLabel: 'Rerank',
    description: 'Document relevance ranking (/rerank) via Cohere, Jina, or Decision models',
    validFormats: ['cohere_rerank', 'jina_rerank', 'decision', 'template'],
    endpoints: ['POST /rerank', 'GET /models'],
    icon: ArrowUpDown,
  },
  live: {
    kind: 'live',
    label: 'Live Realtime (WebSocket)',
    shortLabel: 'Live',
    description: 'OpenAI Realtime WebSocket for Gemini and OpenAI targets, plus Gemini native access',
    validFormats: ['gemini', 'openai'],
    endpoints: [
      'WS /realtime',
      'WS /ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent',
      'GET /models',
    ],
    icon: Radio,
  },
};

export const ALL_GATEWAY_KINDS: GatewayKind[] = [
  'llm',
  'embedding',
  'decision',
  'stt',
  'tts',
  'image',
  'rerank',
  'live',
];

export function sortGatewayGroups<T extends { id: string; kind: GatewayKind; default?: boolean }>(
  items: T[],
): T[] {
  return [...items].sort((a, b) => {
    const rankA = ALL_GATEWAY_KINDS.indexOf(a.kind);
    const rankB = ALL_GATEWAY_KINDS.indexOf(b.kind);
    const normA = rankA === -1 ? ALL_GATEWAY_KINDS.length : rankA;
    const normB = rankB === -1 ? ALL_GATEWAY_KINDS.length : rankB;
    if (normA !== normB) return normA - normB;
    const defA = a.default ? 1 : 0;
    const defB = b.default ? 1 : 0;
    if (defA !== defB) return defB - defA;
    return a.id.localeCompare(b.id);
  });
}

export function gatewayIcon(kind: GatewayKind): ComponentType<{ className?: string }> {
  return GATEWAY_KIND_META[kind]?.icon ?? Cpu;
}

export interface SidebarGatewayEntry {
  id: string;
  kind: GatewayKind;
  configured: boolean;
  enabled: boolean;
  default?: boolean;
  providersCount: number;
  combosCount: number;
  statusDot: 'ready' | 'empty' | 'unset';
}

export function isDefaultGatewayKindId(id: string): id is GatewayKind {
  return (ALL_GATEWAY_KINDS as string[]).includes(id);
}

export function defaultVirtualGroup(kind: GatewayKind, hasExistingDefault = false): GatewayGroupConfig {
  return {
    kind,
    path: `/${kind}/v1`,
    ingress:
      kind === 'llm'
        ? ['openai', 'anthropic']
        : kind === 'decision'
          ? ['openai', 'gemini_decision']
          : kind === 'live'
            ? ['gemini_live']
            : ['openai'],
    enabled: true,
    default: !hasExistingDefault,
    providers: {},
    combos: [],
  };
}

export function ensureDefaultGatewayGroup(
  draft: GatewayConfig,
  id: string,
  kind?: GatewayKind,
): GatewayGroupConfig {
  if (!draft.gateways) draft.gateways = {};
  if (draft.gateways[id]) return draft.gateways[id];
  const resolvedKind = kind || (isDefaultGatewayKindId(id) ? id : 'llm');
  const hasDefault = Object.values(draft.gateways).some((g) => g.kind === resolvedKind && g.default);
  const created = defaultVirtualGroup(resolvedKind, hasDefault);
  created.path = `/${id}/v1`;
  draft.gateways[id] = created;
  return created;
}

export function buildSidebarGatewayItems(
  draft: GatewayConfig | null,
  status: UiStatus | null,
): SidebarGatewayEntry[] {
  const configuredMap = new Map<string, SidebarGatewayEntry>();
  if (draft?.gateways && Object.keys(draft.gateways).length > 0) {
    for (const [id, g] of Object.entries(draft.gateways)) {
      const combosCount = g.combos?.length ?? 0;
      configuredMap.set(id, {
        id,
        kind: g.kind,
        configured: true,
        enabled: g.enabled,
        default: g.default,
        providersCount: Object.keys(g.providers || {}).length,
        combosCount,
        statusDot: combosCount > 0 ? 'ready' : 'empty',
      });
    }
  } else if (status?.gateways?.length) {
    for (const g of status.gateways) {
      configuredMap.set(g.id, {
        id: g.id,
        kind: g.kind,
        configured: true,
        enabled: g.enabled,
        default: g.default,
        providersCount: g.providers_count,
        combosCount: g.combos_count,
        statusDot: g.combos_count > 0 ? 'ready' : 'empty',
      });
    }
  }

  const configuredList = Array.from(configuredMap.values());
  const allItems: SidebarGatewayEntry[] = [...configuredList];
  for (const kind of ALL_GATEWAY_KINDS) {
    const hasKindConfigured = configuredList.some((g) => g.kind === kind);
    if (!hasKindConfigured && !configuredMap.has(kind)) {
      allItems.push({
        id: kind,
        kind,
        configured: false,
        enabled: true,
        default: true,
        providersCount: 0,
        combosCount: 0,
        statusDot: 'unset',
      });
    }
  }
  return sortGatewayGroups(allItems);
}

export interface OnboardingStep {
  id: 'provider' | 'combo' | 'test';
  title: string;
  description: string;
  done: boolean;
  gatewayId: string;
  gatewayTab: GatewayTab;
  cta: string;
}

export function computeOnboardingSteps(params: {
  totalProviders: number;
  totalCombos: number;
  totalRequests: number;
  defaultGatewayId?: string;
}): OnboardingStep[] {
  const gatewayId = params.defaultGatewayId || 'llm';
  return [
    {
      id: 'provider',
      title: '1. Add a provider',
      description: 'Connect at least one provider or pick a preset.',
      done: params.totalProviders > 0,
      gatewayId,
      gatewayTab: 'providers',
      cta: 'Add provider',
    },
    {
      id: 'combo',
      title: '2. Create a combo',
      description: 'Define the first combo / model route in a gateway group.',
      done: params.totalCombos > 0,
      gatewayId,
      gatewayTab: 'combos',
      cta: 'Create combo',
    },
    {
      id: 'test',
      title: '3. Send a test request',
      description: 'Try the endpoint in the Playground.',
      done: params.totalRequests > 0,
      gatewayId,
      gatewayTab: 'playground',
      cta: 'Open Playground',
    },
  ];
}

export function reorderTargetsWithPriority<T extends { priority: number }>(
  targets: T[],
  fromIdx: number,
  toIdx: number,
): T[] {
  if (
    fromIdx === toIdx ||
    fromIdx < 0 ||
    toIdx < 0 ||
    fromIdx >= targets.length ||
    toIdx >= targets.length
  ) {
    return targets;
  }
  const next = [...targets];
  const [moved] = next.splice(fromIdx, 1);
  next.splice(toIdx, 0, moved);
  return next.map((item, idx) => ({ ...item, priority: idx + 1 }));
}

export interface CatalogModelSuggestion {
  id: string;
  name?: string;
  source: 'cached' | 'catalog';
  inputCost?: number;
  outputCost?: number;
  contextWindow?: number;
}

export interface CatalogModelRef {
  id: string;
  /** Field name served by `/api/llm/catalog`. */
  model_type?: string;
  modality?: string;
  supports_audio?: boolean;
}

function catalogModality(m: CatalogModelRef): string {
  return (m.model_type || m.modality || 'chat').toLowerCase();
}

export function isCatalogModelForKind(m: CatalogModelRef, kind: GatewayKind, providerFormat?: string): boolean {
  const mod = catalogModality(m);
  const isTts = /tts/i.test(m.id);
  switch (kind) {
    case 'llm':
      return mod === 'chat';
    case 'embedding':
      return mod === 'embedding';
    case 'decision':
      return mod === 'chat' || mod === 'decision' || mod === 'jev';
    case 'stt':
      if (isTts) return false;
      // Gemini transcribes with its audio-capable chat models.
      return mod === 'audio' || (!!providerFormat?.startsWith('gemini') && !!m.supports_audio);
    case 'tts':
      return mod === 'audio' && isTts;
    case 'image':
      return mod === 'image';
    case 'rerank':
      return mod === 'rerank';
    case 'live':
      return mod === 'live';
  }
}

/** Model IDs to suggest for a target: catalog and cached/live IDs, minus models of another kind. */
export function suggestModelsForKind<
  T extends { id: string; format: string; base_url?: string; models: CatalogModelRef[] },
>(
  catalog: T[],
  kind: GatewayKind,
  provider: string,
  baseUrl: string | undefined,
  knownIds: string[],
  providerFormat?: string,
): { ids: string[]; providers: T[] } {
  const norm = (u?: string) => (u || '').trim().replace(/\/+$/, '');
  const url = norm(baseUrl);
  const catalogId = providerFormat === 'gemini_live_transcribe_stt' ? 'gemini-live-transcribe' : provider;
  const byId = catalog.filter((c) => c.id === catalogId);
  const byUrl = url ? catalog.filter((c) => norm(c.base_url) === url) : [];
  const byFormat = providerFormat ? catalog.filter((c) => c.format === providerFormat) : [];
  const matched = byId.length ? byId : byUrl.length ? byUrl : byFormat;
  const providers = matched.length ? matched : getPresetsForKind(catalog, kind);
  const fromCatalog = providers.flatMap((p) =>
    p.models.filter((m) => isCatalogModelForKind(m, kind, p.format)).map((m) => m.id),
  );
  // IDs the catalog knows only as another kind are hidden; unknown live IDs are kept.
  const fits = new Map<string, boolean>();
  for (const p of catalog) {
    for (const m of p.models) {
      fits.set(m.id, !!fits.get(m.id) || isCatalogModelForKind(m, kind, p.format));
    }
  }
  const ids = [...knownIds.filter((id) => fits.get(id) !== false), ...fromCatalog];
  return { ids: Array.from(new Set(ids)), providers };
}

const ADAPTER_SUFFIX: Partial<Record<GatewayKind, string>> = {
  embedding: 'embedding',
  stt: 'stt',
  tts: 'tts',
  image: 'image',
};

/** Rewrite a catalog preset so it uses the adapter of the gateway kind. */
export function presetForKind<T extends { id: string; format: string; base_url?: string }>(
  preset: T,
  kind: GatewayKind,
): T {
  const { id, format } = preset;
  if (kind === 'rerank') {
    // Cohere's OpenAI-compatibility base has no rerank route.
    if (id === 'cohere') return { ...preset, format: 'cohere_rerank', base_url: 'https://api.cohere.com/v2' };
    return { ...preset, format: 'jina_rerank' };
  }
  if (kind === 'decision') {
    return format === 'gemini' ? { ...preset, format: 'gemini_decision' } : preset;
  }
  if (id === 'groq-stt') return { ...preset, format: 'groq_stt' };
  if (id === 'gemini-live-transcribe' && kind === 'stt') return { ...preset, format: 'gemini_live_transcribe_stt' };
  if (id === 'gcloud-stt') return { ...preset, format: 'gcloud_stt' };
  if (id === 'edge-tts') return { ...preset, format: 'edge_tts' };
  if (id === 'google-tts') return { ...preset, format: 'google_tts' };
  const suffix = ADAPTER_SUFFIX[kind];
  if (suffix && (format === 'openai' || format === 'gemini')) {
    return { ...preset, format: `${format}_${suffix}` };
  }
  return preset;
}

export type CapabilityFlags = {
  supports_vision?: boolean;
  supports_audio?: boolean;
  supports_tools?: boolean;
};

/** Capability flags only mean something for LLM/Live targets; STT/TTS are audio by definition. */
export function defaultCapabilityFlags(kind: GatewayKind): CapabilityFlags {
  if (kind === 'llm') return { supports_vision: true, supports_audio: false, supports_tools: true };
  if (kind === 'live') return { supports_vision: true, supports_audio: true, supports_tools: true };
  if (kind === 'stt' || kind === 'tts') return { supports_audio: true };
  return {};
}

export function normalizeTargetForKind<T extends CapabilityFlags>(target: T, kind: GatewayKind): T {
  if (kind === 'llm' || kind === 'live') return target;
  const { supports_vision, supports_audio, supports_tools, ...rest } = target;
  return { ...rest, ...defaultCapabilityFlags(kind) } as T;
}

export function aliasPlaceholderForKind(kind: GatewayKind): string {
  const examples: Record<GatewayKind, string> = {
    llm: 'gpt-4o, default-chat',
    embedding: 'text-embedding-3-small, default-embedding',
    decision: 'router, default-decision',
    stt: 'whisper-1, default-stt',
    tts: 'tts-1, default-tts',
    image: 'gpt-image-1, default-image',
    rerank: 'rerank-v3.5, default-rerank',
    live: 'gemini-live, voice-assistant',
  };
  return examples[kind];
}

export function quickComboModelForKind(kind: GatewayKind): string {
  return kind === 'llm' ? 'gpt-4o-mini' : 'default';
}

export const ADMIN_DISABLED_MESSAGE = 'Enable [admin] enabled = true to configure gateway groups.';

/** Strict catalog preset filter per GatewayKind so e.g. LLM excludes Jev & Google Cloud STT. */
export function filterCatalogForKind<
  T extends {
    id: string;
    format: string;
    models: CatalogModelRef[];
  },
>(catalog: T[], kind: GatewayKind): T[] {
  const validFormats = GATEWAY_KIND_META[kind].validFormats as string[];
  const byKind = catalog.filter((p) => {
    const id = p.id.toLowerCase();
    const fmt = p.format.toLowerCase();
    const mods = new Set(p.models.map(catalogModality));
    switch (kind) {
      case 'llm':
        if (id === 'gcloud-stt' || id === 'groq-stt' || id === 'google-tts' || id === 'edge-tts' || id === 'typesafe' || id === 'cloudflare-clef' || fmt === 'cloudflare_clef') return false;
        if (id === 'jina' || id === 'voyage') return false;
        if (!validFormats.includes(fmt)) return false;
        return mods.has('chat') || p.models.length === 0;
      case 'embedding':
        return validFormats.includes(fmt) && mods.has('embedding');
      case 'decision':
        if (id === 'cloudflare-clef' || fmt === 'cloudflare_clef' || id === 'typesafe' || id === 'gemini') return true;
        if (id === 'gcloud-stt' || id === 'groq-stt' || id === 'google-tts' || id === 'edge-tts' || id === 'jina' || id === 'voyage' || fmt === 'gemini_interactions') return false;
        return validFormats.includes(fmt) && mods.has('chat');
      case 'stt':
        if (id === 'groq-stt' || id === 'gcloud-stt' || id === 'deepgram') return true;
        if (id === 'openai' || id === 'gemini' || id === 'gemini-live-transcribe') return true;
        return fmt === 'deepgram_stt' || fmt === 'groq_stt' || fmt === 'openai_stt' || fmt === 'gcloud_stt';
      case 'tts':
        return id === 'edge-tts' || id === 'google-tts' || id === 'openai' || id === 'gemini' || id.includes('tts') || id === 'elevenlabs';
      case 'image':
        return id === 'openai' || id === 'openrouter' || id === 'together' || id === 'xai' || id === 'gemini';
      case 'rerank':
        return id === 'cohere' || id === 'jina' || id === 'together' || mods.has('rerank');
      case 'live':
        return validFormats.includes(fmt) && (id === 'gemini' || id === 'openai' || mods.has('live'));
    }
  });
  if (kind === 'decision') {
    return [...byKind].sort((a, b) => {
      const score = (x: T) =>
        x.id === 'cloudflare-clef' ? 0 : x.id === 'typesafe' ? 1 : x.id === 'gemini' ? 2 : 3;
      return score(a) - score(b);
    });
  }
  if (kind === 'stt') {
    return [...byKind].sort((a, b) => {
      const score = (x: T) => (x.id === 'groq-stt' ? 0 : x.id === 'openai' ? 1 : x.id === 'gcloud-stt' ? 2 : 3);
      return score(a) - score(b);
    });
  }
  return byKind;
}

const EXTRA_KIND_PRESETS: Record<GatewayKind, {
  id: string;
  name: string;
  category: 'frontier' | 'coding_budget' | 'aggregator_fast' | 'local';
  format: GatewayProviderFormat;
  base_url: string;
  description: string;
  requires_api_key: boolean;
  api_key_hint: string;
  env_var: string | null;
  docs_url: string;
  default_headers: { name: string; value: string }[];
  models: {
    id: string;
    name: string;
    context_window: number;
    input_cost_per_million: number;
    output_cost_per_million: number;
    modality: string;
    supports_tools: boolean;
    supports_vision: boolean;
    supports_audio: boolean;
  }[];
}[]> = {
  llm: [],
  embedding: [],
  decision: [],
  stt: [
    {
      id: 'deepgram',
      name: 'Deepgram Nova STT',
      category: 'aggregator_fast',
      format: 'deepgram_stt',
      base_url: 'https://api.deepgram.com/v1',
      description: 'Deepgram Nova-2 / Nova-3 low-latency Speech-to-Text',
      requires_api_key: true,
      api_key_hint: 'dg_...',
      env_var: 'DEEPGRAM_API_KEY',
      docs_url: 'https://developers.deepgram.com/docs',
      default_headers: [],
      models: [
        {
          id: 'nova-3',
          name: 'Deepgram Nova 3',
          context_window: 0,
          input_cost_per_million: 0.0043,
          output_cost_per_million: 0,
          modality: 'audio',
          supports_tools: false,
          supports_vision: false,
          supports_audio: true,
        },
        {
          id: 'nova-2',
          name: 'Deepgram Nova 2',
          context_window: 0,
          input_cost_per_million: 0.0043,
          output_cost_per_million: 0,
          modality: 'audio',
          supports_tools: false,
          supports_vision: false,
          supports_audio: true,
        },
      ],
    },
  ],
  tts: [],
  image: [],
  rerank: [],
  live: [],
};

export function getPresetsForKind<
  T extends {
    id: string;
    format: string;
    models: CatalogModelRef[];
  },
>(catalog: T[], kind: GatewayKind): T[] {
  const filtered = filterCatalogForKind(catalog, kind);
  const existingIds = new Set(filtered.map((p) => p.id));
  const extras = (EXTRA_KIND_PRESETS[kind] || []).filter((p) => !existingIds.has(p.id)) as unknown as T[];
  return [...filtered, ...extras].map((p) => presetForKind(p, kind));
}

export function unitCostLabelForKind(kind: GatewayKind): string {
  switch (kind) {
    case 'stt':
      return 'Cost $/minute';
    case 'tts':
      return 'Cost $/1M chars';
    case 'image':
      return 'Cost $/image';
    case 'rerank':
      return 'Cost $/1K searches';
    default:
      return 'Cost $/unit';
  }
}

export function resolvePlaygroundEndpoint(
  kind: GatewayKind,
  basePath: string,
  chatFormat: 'openai' | 'anthropic' | 'responses' = 'openai',
): string {
  const clean = (basePath || `/${kind}/v1`).replace(/\/+$/, '');
  switch (kind) {
    case 'stt':
      return `${clean}/audio/transcriptions`;
    case 'tts':
      return `${clean}/audio/speech`;
    case 'embedding':
      return `${clean}/embeddings`;
    case 'image':
      return `${clean}/images/generations`;
    case 'rerank':
      return `${clean}/rerank`;
    case 'decision':
      return `${clean}/decisions`;
    case 'live':
      return `${clean}/realtime`;
    case 'llm':
    default:
      return `${clean}${chatFormat === 'responses' ? '/responses' : chatFormat === 'anthropic' ? '/messages' : '/chat/completions'}`;
  }
}
