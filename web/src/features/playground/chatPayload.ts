import { buildResponsesTurn } from '../../lib/responses';
import type { SplitReport } from '../../types';
export type ChatIngress = 'openai' | 'anthropic' | 'responses';

export interface SourceCitation {
  url: string;
  title: string;
}

export function readCitations(annotations: unknown): SourceCitation[] {
  if (!Array.isArray(annotations)) return [];
  return annotations.flatMap((annotation) => {
    const citation = annotation?.url_citation ?? annotation;
    if (
      annotation?.type !== 'url_citation' ||
      typeof citation?.url !== 'string' ||
      !/^https?:\/\//i.test(citation.url)
    ) {
      return [];
    }
    return [
      {
        url: citation.url,
        title: typeof citation.title === 'string' ? citation.title : citation.url,
      },
    ];
  });
}

export interface ChatMsg {
  citations?: SourceCitation[];
  split?: SplitReport;
  role: 'user' | 'assistant';
  content: string;
  imageDataUrl?: string;
  audioName?: string;
  audioDataB64?: string;
  audioFormat?: string;
}

export function createChatPayloadBuilder({
  format,
  systemPrompt,
  maxTokens,
  temperature,
  nativeTools,
  chainIds,
}: {
  format: ChatIngress;
  systemPrompt: string;
  maxTokens: number | null;
  temperature: number;
  nativeTools: string[];
  chainIds: string[];
}) {
  return (
    modelId: string,
    useStream: boolean,
    chatMessages: ChatMsg[],
    overrideMaxTokens?: number,
    overrideSystem?: string,
    storedTurn = false,
  ) => {
    const sys = overrideSystem !== undefined ? overrideSystem : systemPrompt.trim();
    const maxT = overrideMaxTokens ?? maxTokens;
    if (format === 'responses') {
      return buildResponsesTurn(modelId, chatMessages.at(-1) ?? { content: '' }, {
        stream: useStream,
        store: storedTurn,
        previous: storedTurn ? chainIds.at(-1) : undefined,
        instructions: sys,
        maxTokens: maxT,
        temperature,
        webSearch: nativeTools.includes('web_search') || nativeTools.includes('google_search'),
      });
    }
    const limit = maxT ? { max_tokens: maxT } : {};
    const serializeMsg = (m: ChatMsg) => {
      if (format === 'openai') {
        if (!m.imageDataUrl && !m.audioDataB64) {
          return { role: m.role, content: m.content };
        }
        const parts: unknown[] = [];
        if (m.content) parts.push({ type: 'text', text: m.content });
        if (m.imageDataUrl) {
          parts.push({ type: 'image_url', image_url: { url: m.imageDataUrl } });
        }
        if (m.audioDataB64) {
          parts.push({
            type: 'input_audio',
            input_audio: { data: m.audioDataB64, format: m.audioFormat || 'wav' },
          });
        }
        return { role: m.role, content: parts };
      }

      if (!m.imageDataUrl && !m.audioDataB64) {
        return { role: m.role, content: m.content };
      }
      const blocks: unknown[] = [];
      if (m.content) blocks.push({ type: 'text', text: m.content });
      if (m.imageDataUrl) {
        const comma = m.imageDataUrl.indexOf(',');
        const meta = m.imageDataUrl.slice(5, comma).split(';')[0] || 'image/png';
        const data = m.imageDataUrl.slice(comma + 1);
        blocks.push({
          type: 'image',
          source: { type: 'base64', media_type: meta, data },
        });
      }
      if (m.audioDataB64) {
        blocks.push({
          type: 'audio',
          source: {
            type: 'base64',
            media_type: `audio/${m.audioFormat || 'wav'}`,
            data: m.audioDataB64,
          },
        });
      }
      return { role: m.role, content: blocks };
    };

    const encodedMsgs = chatMessages.map(serializeMsg);
    return format === 'openai'
      ? {
          model: modelId,
          stream: useStream,
          temperature,
          ...limit,
          messages: [...(sys ? [{ role: 'system', content: sys }] : []), ...encodedMsgs],
          ...(nativeTools.length > 0 ? { tools: nativeTools.map((type) => ({ type })) } : {}),
        }
      : {
          model: modelId,
          stream: useStream,
          temperature,
          ...limit,
          ...(sys ? { system: sys } : {}),
          messages: encodedMsgs,
        };
  };
}
