import { ArrowUpDown, Cpu, Image, Layers, Mic, Split, Volume2 } from 'lucide-react';
import type { ComponentType } from 'react';
import type { GatewayKind, GatewayProviderFormat } from '../types';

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
