import { ArrowUpDown, Cpu, Image, Layers, Mic, Split, Volume2 } from 'lucide-react';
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
    validFormats: ['openai', 'anthropic', 'gemini'],
    endpoints: ['POST /chat/completions', 'POST /messages', 'GET /models'],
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
    description: 'Unified Decision endpoint (/decisions) across Gemini Decision, Jev, and LLM providers',
    validFormats: ['gemini_decision', 'jev', 'jev_systemone', 'openai', 'anthropic', 'gemini', 'template'],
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
    validFormats: ['openai_tts', 'elevenlabs_tts', 'gemini_tts', 'openai', 'gemini', 'template'],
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
    description: 'Document relevance ranking (/rerank)',
    validFormats: ['cohere_rerank', 'jina_rerank', 'template'],
    endpoints: ['POST /rerank', 'GET /models'],
    icon: ArrowUpDown,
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
      title: '1. Thêm provider',
      description: 'Kết nối ít nhất một provider hoặc chọn preset có sẵn.',
      done: params.totalProviders > 0,
      gatewayId,
      gatewayTab: 'providers',
      cta: 'Thêm provider',
    },
    {
      id: 'combo',
      title: '2. Tạo combo',
      description: 'Định nghĩa combo/model routing đầu tiên trong gateway group.',
      done: params.totalCombos > 0,
      gatewayId,
      gatewayTab: 'combos',
      cta: 'Tạo combo',
    },
    {
      id: 'test',
      title: '3. Gửi request thử',
      description: 'Thử nghiệm endpoint ngay trong Playground.',
      done: params.totalRequests > 0,
      gatewayId,
      gatewayTab: 'playground',
      cta: 'Mở Playground',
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

/** Strict catalog preset filter per GatewayKind so e.g. LLM excludes Jev & Google Cloud STT. */
export function filterCatalogForKind<
  T extends {
    id: string;
    format: string;
    models: { id: string; modality?: string }[];
  },
>(catalog: T[], kind: GatewayKind): T[] {
  const validFormats = GATEWAY_KIND_META[kind].validFormats as string[];
  const byKind = catalog.filter((p) => {
    const id = p.id.toLowerCase();
    const fmt = p.format.toLowerCase();
    const mods = new Set(p.models.map((m) => (m.modality || 'chat').toLowerCase()));
    switch (kind) {
      case 'llm':
        if (id === 'gcloud-stt' || id === 'groq-stt' || id === 'typesafe') return false;
        if (id === 'jina' || id === 'voyage') return false;
        if (!validFormats.includes(fmt)) return false;
        return mods.has('chat') || p.models.length === 0;
      case 'embedding':
        return validFormats.includes(fmt) && mods.has('embedding');
      case 'decision':
        if (id === 'typesafe' || id === 'gemini') return true;
        if (id === 'gcloud-stt' || id === 'groq-stt' || id === 'jina' || id === 'voyage') return false;
        return validFormats.includes(fmt) && mods.has('chat');
      case 'stt':
        if (id === 'groq-stt' || id === 'gcloud-stt' || id === 'deepgram') return true;
        if (id === 'openai' || id === 'gemini') return true;
        return fmt === 'deepgram_stt' || fmt === 'groq_stt' || fmt === 'openai_stt' || fmt === 'gcloud_stt';
      case 'tts':
        return id === 'openai' || id === 'gemini' || id.includes('tts') || id === 'elevenlabs';
      case 'image':
        return id === 'openai' || id === 'openrouter' || id === 'together' || id === 'xai' || id === 'gemini';
      case 'rerank':
        return id === 'cohere' || id === 'jina' || id === 'together' || mods.has('rerank');
    }
  });
  if (kind === 'decision') {
    return [...byKind].sort((a, b) => {
      const score = (x: T) => (x.id === 'typesafe' ? 0 : x.id === 'gemini' ? 1 : 2);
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
};

export function getPresetsForKind<
  T extends {
    id: string;
    format: string;
    models: { id: string; modality?: string }[];
  },
>(catalog: T[], kind: GatewayKind): T[] {
  const filtered = filterCatalogForKind(catalog, kind);
  const existingIds = new Set(filtered.map((p) => p.id));
  const extras = (EXTRA_KIND_PRESETS[kind] || []).filter((p) => !existingIds.has(p.id)) as unknown as T[];
  return [...filtered, ...extras];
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
  chatFormat: 'openai' | 'anthropic' = 'openai',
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
    case 'llm':
    default:
      return `${clean}${chatFormat === 'anthropic' ? '/messages' : '/chat/completions'}`;
  }
}
