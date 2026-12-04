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
