import { McpToolTrace } from '../components/McpToolTrace';
import { mcpRequestOverride, parseMcpTraceComment } from '../lib/mcpTrace';
import { NativeToolsPicker } from '../components/NativeToolsPicker';
import { SplitStages } from '../components/SplitStages';
import type { SplitReport } from '../types';
import { useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  ArrowRight,
  Bot,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  Cpu,
  ImagePlus,
  Layers,
  ListTree,
  Mic,
  Play,
  Plus,
  Send,
  ShieldCheck,
  Sparkles,
  Trash2,
  User,
  X,
  XCircle,
} from 'lucide-react';
import { Badge, FormatBadge, StrategyBadge } from '../components/Badges';
import { LivePlayground } from '../components/LivePlayground';
import { ModelComparePanel } from '../components/ModelComparePanel';
import { api, getAuthHeaders } from '../lib/api';
import { buildResponsesTurn, readResponsesResult, type ResponsesResult } from '../lib/responses';
import {
  DEFAULT_DECISION_QUESTIONS,
  buildDecisionQuestionsPayload,
  createDefaultDecisionQuestion,
  type DecisionQuestionDraft,
  type DecisionQuestionType,
} from '../lib/decisionQuestions';
import {
  buildSidebarGatewayItems,
  defaultVirtualGroup,
  GATEWAY_KIND_META,
  resolvePlaygroundEndpoint,
} from '../lib/gatewayMeta';
import {
  buildGatewayHref,
  isModifiedEvent,
  playModeFromQuery,
  playModeToQuery,
  type PlayMode,
} from '../lib/router';
import type {
  CatalogProvider,
  GatewayConfig,
  GatewayGroupConfig,
  McpStepTrace,
  McpToolLoopTrace,
  TtsVoiceItem,
  UiStatus,
} from '../types';

type ChatIngress = 'openai' | 'anthropic' | 'responses';

const GEMINI_DECISION_MODEL = 'gemini-decision-1';

function isGeminiDecisionTarget(
  model: string,
  group: GatewayGroupConfig,
): boolean {
  const isDecision = (id: string) => id.replace(/^models\//, '') === GEMINI_DECISION_MODEL;
  const combo = group.combos.find(
    (item) => item.enabled && (item.id === model || item.aliases?.includes(model)),
  );
  if (combo) {
    return combo.targets.some(
      (target) =>
        target.enabled &&
        group.providers[target.provider]?.format === 'gemini' &&
        isDecision(target.model),
    );
  }

  const separator = model.indexOf('/');
  if (separator < 0) return isDecision(model);
  const provider = model.slice(0, separator);
  const format = group.providers[provider]?.format;
  return (
    (format === 'gemini' || (!format && provider === 'gemini')) &&
    isDecision(model.slice(separator + 1))
  );
}

const PLAYGROUND_NATIVE_TOOLS = ['web_search', 'url_context', 'code_execution'];

interface SourceCitation {
  url: string;
  title: string;
}

function readCitations(annotations: unknown): SourceCitation[] {
  if (!Array.isArray(annotations)) return [];
  return annotations.flatMap((annotation) => {
    const citation = annotation?.url_citation ?? annotation;
    if (annotation?.type !== 'url_citation' || typeof citation?.url !== 'string' || !/^https?:\/\//i.test(citation.url)) {
      return [];
    }
    return [{ url: citation.url, title: typeof citation.title === 'string' ? citation.title : citation.url }];
  });
}

interface ChatMsg {
  citations?: SourceCitation[];
  split?: SplitReport;
  role: 'user' | 'assistant';
  content: string;
  imageDataUrl?: string;
  audioName?: string;
  audioDataB64?: string;
  audioFormat?: string;
}

interface Telemetry {
  provider?: string | null;
  model?: string | null;
  keyLabel?: string | null;
  fallbacks?: string | null;
  bridge?: string | null;
  autoRouting?: string | null;
  skippedNativeTools?: string | null;
  requestId?: string | null;
  jsonGuard?: string | null;
  jsonGuardErrors?: string[];
  latencyMs: number;
  ttftMs?: number;
  status: number;
  usage?: {
    prompt_tokens?: number;
    completion_tokens?: number;
    total_tokens?: number;
  };
}

interface VerifyResult {
  ok: boolean;
  targetLabel: string;
  ingress: ChatIngress | 'gemini_decision';
  status: number;
  provider: string | null;
  model: string | null;
  keyLabel: string | null;
  fallbacks: string | null;
  autoRouting?: string | null;
  requestId: string | null;
  latencyMs: number;
  usage?: {
    prompt_tokens: number;
    completion_tokens: number;
    total_tokens: number;
  };
  replyText: string;
  rawPayload: string;
}

export function PlaygroundPage({
  draft,
  status,
  dirty = false,
  query,
  lockedGatewayId,
  onUpdateQuery,
  onNavigateToCombos,
  onToast,
}: {
  draft: GatewayConfig | null;
  status: UiStatus | null;
  dirty?: boolean;
  query?: Record<string, string>;
  lockedGatewayId?: string;
  onUpdateQuery?: (
    patch: Record<string, string | null | undefined>,
    opts?: { replace?: boolean },
  ) => void;
  onNavigateToCombos?: (gatewayId: string) => void;
  onToast: (msg: string) => void;
}) {
  const sidebarItems = useMemo(() => buildSidebarGatewayItems(draft, status), [draft, status]);

  const defaultSelectedGw = useMemo(() => {
    if (lockedGatewayId) return lockedGatewayId;
    if (query?.gateway && sidebarItems.some((s) => s.id === query.gateway)) {
      return query.gateway;
    }
    const ready = sidebarItems.find((s) => s.combosCount > 0);
    return ready?.id || sidebarItems[0]?.id || 'llm';
  }, [lockedGatewayId, query?.gateway, sidebarItems]);

  const [selectedGatewayId, setSelectedGatewayId] = useState(defaultSelectedGw);
  useEffect(() => {
    if (lockedGatewayId) {
      setSelectedGatewayId(lockedGatewayId);
    } else if (query?.gateway && sidebarItems.some((s) => s.id === query.gateway)) {
      setSelectedGatewayId(query.gateway);
    } else if (!sidebarItems.some((s) => s.id === selectedGatewayId)) {
      setSelectedGatewayId(defaultSelectedGw);
    }
  }, [lockedGatewayId, query?.gateway, sidebarItems, defaultSelectedGw, selectedGatewayId]);

  const activeGatewayId = lockedGatewayId || selectedGatewayId;
  const activeSidebarItem = sidebarItems.find((s) => s.id === activeGatewayId);
  const activeGroup: GatewayGroupConfig = useMemo(() => {
    if (draft?.gateways?.[activeGatewayId]) return draft.gateways[activeGatewayId];
    return defaultVirtualGroup(activeSidebarItem?.kind || 'llm');
  }, [draft?.gateways, activeGatewayId, activeSidebarItem?.kind]);

  const groupKind = activeGroup.kind;
  const groupKindMeta = GATEWAY_KIND_META[groupKind];
  const basePath = (activeGroup.path || `/${activeGatewayId}/v1`).replace(/\/+$/, '');
  const groupEnabled = activeGroup.enabled;

  const combos = useMemo(
    () => (activeGroup.combos || []).filter((m) => m.enabled),
    [activeGroup.combos],
  );
  const providerEntries = useMemo(
    () => Object.entries(activeGroup.providers || {}).sort(([a], [b]) => a.localeCompare(b)),
    [activeGroup.providers],
  );

  const [catalog, setCatalog] = useState<CatalogProvider[]>([]);
  const [liveModels, setLiveModels] = useState<Record<string, string[]>>({});
  const [fetchingModels, setFetchingModels] = useState(false);

  const [targetMode, setTargetMode] = useState<'combo' | 'provider'>(() => {
    if (query?.provider) return 'provider';
    if (query?.combo) return 'combo';
    return 'combo';
  });
  const [selectedCombo, setSelectedCombo] = useState(
    () => query?.combo || combos[0]?.id || '',
  );
  const [selectedProvider, setSelectedProvider] = useState(
    () => query?.provider || providerEntries[0]?.[0] || '',
  );
  const [providerModel, setProviderModel] = useState(() => query?.model || '');
  const [customModel, setCustomModel] = useState('');
  const autoVerifyDoneRef = useRef(false);

  const [format, setFormat] = useState<ChatIngress>('openai');
  const [responsesChain, setResponsesChain] = useState<{ scope: string; ids: string[] }>({ scope: '', ids: [] });
  const [stream, setStream] = useState(true);
  const [virtualKey, setVirtualKey] = useState('');
  const [systemPrompt, setSystemPrompt] = useState('You are a helpful AI assistant.');
  const [temperature, setTemperature] = useState(0.7);
  const [structuredFormat, setStructuredFormat] = useState('text');
  const [schemaText, setSchemaText] = useState(() =>
    JSON.stringify({ type: 'object', properties: { answer: { type: 'string' } }, required: ['answer'], additionalProperties: false }, null, 2)
  );
  const [nativeTools, setNativeTools] = useState<string[]>([]);
  const [maxTokens, setMaxTokens] = useState<number | null>(null);
  const [mcpEnabledOverride, setMcpEnabledOverride] = useState<boolean>();
  const [mcpServerOverride, setMcpServerOverride] = useState<string[]>();
  const [mcpSteps, setMcpSteps] = useState<McpStepTrace[]>([]);
  const [mcpTrace, setMcpTrace] = useState<McpToolLoopTrace>();
  const [input, setInput] = useState('');
  const [messages, setMessages] = useState<ChatMsg[]>([]);
  const [sending, setSending] = useState(false);
  const [telemetry, setTelemetry] = useState<Telemetry | null>(null);

  const [playTab, setPlayTab] = useState<PlayMode>(() => playModeFromQuery(query?.mode));
  const [pendingImageUrl, setPendingImageUrl] = useState<string | null>(null);
  const [pendingAudio, setPendingAudio] = useState<{
    name: string;
    dataB64: string;
    format: string;
  } | null>(null);

  // Shared non-chat / embedding state
  const [embedLines, setEmbedLines] = useState(
    'Open Gateway supports multimodal vision and audio fallback.\nVector embeddings work across OpenAI and Gemini.',
  );
  const [embedDims, setEmbedDims] = useState('');
  const [embedResult, setEmbedResult] = useState<{
    ok: boolean;
    status: number;
    provider: string | null;
    model: string | null;
    latencyMs: number;
    vectors: number[][];
    raw: string;
  } | null>(null);

  // Non-LLM kind workspace state (decision / stt / tts / image / rerank)
  const [kindPrompt, setKindPrompt] = useState('Hello from Open Gateway playground!');
  const [rerankDocs, setRerankDocs] = useState(
    'Open Gateway is fast.\nRedis is an in-memory cache.',
  );
  const [rerankTopN, setRerankTopN] = useState<string>('');
  const [rerankResults, setRerankResults] = useState<{
    results: { index: number; relevance_score: number; document?: unknown }[];
    usage?: { prompt_tokens?: number; completion_tokens?: number; total_tokens?: number };
  } | null>(null);
  const [decisionQuestions, setDecisionQuestions] = useState<DecisionQuestionDraft[]>(
    DEFAULT_DECISION_QUESTIONS,
  );
  const [decisionImages, setDecisionImages] = useState<string[]>([]);
  const [decisionError, setDecisionError] = useState<string | null>(null);
  const [decisionAnswers, setDecisionAnswers] = useState<{
    provider?: string;
    provider_model?: string;
    emulated?: boolean;
    answers?: Record<string, Record<string, unknown>>;
    usage?: { input_tokens?: number; output_tokens?: number; total_tokens?: number };
  } | null>(null);
  const [audioFile, setAudioFile] = useState<File | null>(null);
  const [ttsVoices, setTtsVoices] = useState<TtsVoiceItem[]>([]);
  const [ttsVoicesLoading, setTtsVoicesLoading] = useState(false);
  const [ttsVoice, setTtsVoice] = useState('');
  const [ttsFormat, setTtsFormat] = useState('mp3');
  const [ttsSpeed, setTtsSpeed] = useState('1.0');
  const [kindRunning, setKindRunning] = useState(false);
  const [kindResultText, setKindResultText] = useState('');
  const [kindAudioUrl, setKindAudioUrl] = useState<string | null>(null);
  const [kindImageUrls, setKindImageUrls] = useState<string[]>([]);
  const [kindMetaHeaders, setKindMetaHeaders] = useState<Record<string, string>>({});

  const [verifying, setVerifying] = useState(false);
  const [verifyResult, setVerifyResult] = useState<VerifyResult | null>(null);
  const [showRawVerify, setShowRawVerify] = useState(false);

  useEffect(() => {
    setPlayTab(playModeFromQuery(query?.mode));
  }, [query?.mode]);

  useEffect(() => {
    api
      .getCatalog()
      .then(setCatalog)
      .catch(() => {});
  }, []);

  // Reset selected combo/provider when switching gateway group
  useEffect(() => {
    setSelectedCombo((prev) =>
      combos.some((c) => c.id === prev) ? prev : combos[0]?.id || '',
    );
    setSelectedProvider((prev) =>
      providerEntries.some(([id]) => id === prev) ? prev : providerEntries[0]?.[0] || '',
    );
    setVerifyResult(null);
    setEmbedResult(null);
    setKindResultText('');
    setRerankResults(null);
    setDecisionAnswers(null);
    setDecisionImages([]);
    setDecisionError(null);
    setTtsVoices([]);
  }, [activeGatewayId, combos, providerEntries]);

  const loadTtsVoices = (refresh = false) => {
    if (groupKind !== 'tts') return;
    setTtsVoicesLoading(true);
    api
      .getGatewayVoices(activeGatewayId, {
        combo: selectedCombo || undefined,
        refresh,
      })
      .then((res) => setTtsVoices(res.voices || []))
      .catch(() => setTtsVoices([]))
      .finally(() => setTtsVoicesLoading(false));
  };

  useEffect(() => {
    if (groupKind === 'tts') {
      loadTtsVoices(false);
    }
  }, [activeGatewayId, groupKind, selectedCombo]);

  useEffect(() => {
    try {
      const raw = sessionStorage.getItem('og_playground_handoff');
      if (!raw) return;
      const handoff = JSON.parse(raw) as {
        gateway?: string;
        combo?: string;
        body?: unknown;
      };
      if (handoff.gateway && handoff.gateway !== activeGatewayId && lockedGatewayId) return;
      if (!lockedGatewayId && handoff.gateway && sidebarItems.some((s) => s.id === handoff.gateway)) {
        setSelectedGatewayId(handoff.gateway);
      }
      if (handoff.combo) {
        setTargetMode('combo');
        setSelectedCombo(handoff.combo);
      }
      const b = handoff.body as Record<string, unknown> | null;
      if (b && typeof b === 'object') {
        if (Array.isArray(b.messages)) {
          const lastUser = [...b.messages]
            .reverse()
            .find((m) => (m as Record<string, unknown>)?.role === 'user') as
            | Record<string, unknown>
            | undefined;
          if (lastUser && typeof lastUser.content === 'string') {
            setInput(lastUser.content);
            setKindPrompt(lastUser.content);
          }
        } else if (typeof b.prompt === 'string') {
          setKindPrompt(b.prompt);
        } else if (typeof b.text === 'string') {
          setKindPrompt(b.text);
        } else if (typeof b.query === 'string') {
          setKindPrompt(b.query);
        } else if (typeof b.input === 'string') {
          setEmbedLines(b.input);
          setKindPrompt(b.input);
        } else if (Array.isArray(b.input)) {
          setEmbedLines(b.input.map(String).join('\n'));
        }
      }
      sessionStorage.removeItem('og_playground_handoff');
      onToast('Loaded captured payload into Playground.');
    } catch {
      // Ignore malformed handoff
    }
  }, [activeGatewayId, lockedGatewayId, onToast, sidebarItems]);

  const findCatalogForProvider = (providerKey: string): CatalogProvider | undefined => {
    const cfg = activeGroup.providers[providerKey];
    const normUrl = cfg?.base_url.trim().replace(/\/+$/, '');
    return catalog.find(
      (c) => c.id === providerKey || (normUrl && c.base_url.replace(/\/+$/, '') === normUrl),
    );
  };

  // Auto-fill default model when provider changes
  useEffect(() => {
    if (targetMode === 'provider' && selectedProvider && !providerModel) {
      const cat = findCatalogForProvider(selectedProvider);
      if (cat?.models[0]?.id) {
        setProviderModel(cat.models[0].id);
      }
    }
  }, [selectedProvider, catalog.length, targetMode]);

  useEffect(() => {
    const qCombo = query?.combo;
    const qProvider = query?.provider;
    const qModel = query?.model;
    if (qProvider) {
      setVerifyResult(null);
      setCustomModel('');
      setTargetMode('provider');
      setSelectedProvider(qProvider);
      const fallbackModel =
        qModel || findCatalogForProvider(qProvider)?.models[0]?.id || '';
      if (fallbackModel) setProviderModel(fallbackModel);
    } else if (qCombo) {
      setVerifyResult(null);
      setCustomModel('');
      setTargetMode('combo');
      setSelectedCombo(qCombo);
    }

    if (query?.verify === '1' && !autoVerifyDoneRef.current) {
      const verifyModel = qCombo
        ? qCombo
        : qProvider
          ? `${qProvider}/${qModel || findCatalogForProvider(qProvider)?.models[0]?.id || ''}`
          : '';
      if (verifyModel && !verifyModel.endsWith('/')) {
        autoVerifyDoneRef.current = true;
        onUpdateQuery?.({ verify: null }, { replace: true });
        void runVerifyConnection(verifyModel);
      }
    } else if (query?.verify !== '1') {
      autoVerifyDoneRef.current = false;
    }
  }, [query?.combo, query?.provider, query?.model, query?.verify, catalog.length]);

  const effectiveModel = (() => {
    if (customModel.trim()) return customModel.trim();
    if (targetMode === 'combo') {
      return selectedCombo || combos[0]?.id || '';
    }
    const p = selectedProvider || providerEntries[0]?.[0] || '';
    const m = providerModel.trim();
    return p && m ? `${p}/${m}` : '';
  })();

  const mcpCombo = activeGroup.combos.find((combo) => combo.id === effectiveModel || combo.aliases?.includes(effectiveModel));
  const mcpServers = Object.entries(draft?.mcp?.servers ?? {}).filter(([, server]) => server.enabled !== false).map(([name]) => name);
  const enabledMcp = mcpEnabledOverride ?? Boolean(mcpCombo?.mcp_tools?.servers.length);
  const selectedMcpServers = mcpServerOverride ?? mcpCombo?.mcp_tools?.servers ?? [];
  useEffect(() => {
    setMcpEnabledOverride(undefined);
    setMcpServerOverride(undefined);
    setMcpSteps([]);
    setMcpTrace(undefined);
  }, [activeGatewayId, effectiveModel]);
  const isGeminiDecision =
    groupKind === 'llm' && isGeminiDecisionTarget(effectiveModel, activeGroup);
  const activeTab = isGeminiDecision && playTab !== 'compare' ? 'jev' : playTab;

  const compareTargetOptions = Array.from(
    new Set([
      ...combos.flatMap((c) => [c.id, ...(c.aliases || [])]),
      ...combos.flatMap((c) => c.targets.map((t) => `${t.provider}/${t.model}`)),
    ]),
  );

  const activeComboObj = combos.find((c) => c.id === (selectedCombo || combos[0]?.id));
  const activeProviderCfg = selectedProvider ? activeGroup.providers[selectedProvider] : undefined;
  const activeCatalogProvider = selectedProvider ? findCatalogForProvider(selectedProvider) : undefined;
  const presetModels = activeCatalogProvider?.models.map((m) => m.id) || [];
  const discoveredModels = selectedProvider ? liveModels[`${activeGatewayId}:${selectedProvider}`] || [] : [];
  const combinedProviderModels = Array.from(new Set([...presetModels, ...discoveredModels]));

  const fetchProviderModels = async (providerKey: string) => {
    if (!providerKey) return;
    setFetchingModels(true);
    try {
      const res = await api.discoverGatewayModels(
        activeGatewayId,
        providerKey,
        activeGroup.providers[providerKey],
      );
      setLiveModels((prev) => ({ ...prev, [`${activeGatewayId}:${providerKey}`]: res.models }));
      if (!providerModel && res.models[0]) {
        setProviderModel(res.models[0]);
      }
      if (res.error && res.source === 'catalog') {
        onToast(`Live fetch failed (${res.error}); showing ${res.models.length} catalog model(s).`);
      } else {
        onToast(`Fetched ${res.models.length} ${res.source} model(s) from ${providerKey}.`);
      }
    } catch (e) {
      onToast('Failed to fetch models: ' + (e as Error).message);
    } finally {
      setFetchingModels(false);
    }
  };

  const buildRequestHeaders = () => ({
    'Content-Type': 'application/json',
    ...(virtualKey.trim()
      ? { Authorization: `Bearer ${virtualKey.trim()}` }
      : getAuthHeaders()),
  });

  const buildAuthOnlyHeaders = () =>
    virtualKey.trim()
      ? { Authorization: `Bearer ${virtualKey.trim()}` }
      : getAuthHeaders();

  const responseScope = JSON.stringify([basePath, Object.values(buildAuthOnlyHeaders())]);
  const chainIds = responsesChain.scope === responseScope ? responsesChain.ids : [];
  const addResponseId = (response: ResponsesResult) => {
    if (!response.id || !readResponsesResult(response).continuable) return;
    const id = response.id;
    setResponsesChain((current) => ({
      scope: responseScope,
      ids: current.scope === responseScope ? [...current.ids, id] : [id],
    }));
  };

  const buildChatPayload = (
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
        stream: useStream, store: storedTurn, previous: storedTurn ? chainIds.at(-1) : undefined,
        instructions: sys, maxTokens: maxT, temperature,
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

  const runVerifyConnection = async (modelOverride?: string) => {
    const targetModel = modelOverride || effectiveModel;
    if (!targetModel) {
      onToast(
        targetMode === 'provider'
          ? 'Select a provider and enter an upstream model ID first.'
          : 'Select a combo/model first.',
      );
      return;
    }

    const verifyDecision = isGeminiDecisionTarget(targetModel, activeGroup);
    const ingress = verifyDecision ? 'gemini_decision' : format;
    setVerifying(true);
    setVerifyResult(null);
    setShowRawVerify(false);
    const t0 = performance.now();

    try {
      const url = verifyDecision
        ? `${basePath}/decisions`
        : resolvePlaygroundEndpoint('llm', basePath, format);
      const payload = verifyDecision
        ? {
            model: targetModel,
            input: 'The customer received a mug with a cracked handle.',
            questions: { connectivity: { type: 'noul', instructions: 'Did the mug arrive damaged?' } },
          }
        : buildChatPayload(
            targetModel,
            false,
            [{ role: 'user', content: 'Reply with exactly: OK' }],
            32,
            'You are verifying gateway connectivity. Reply briefly.',
          );

      const res = await fetch(url, {
        method: 'POST',
        headers: buildRequestHeaders(),
        body: JSON.stringify(verifyDecision ? payload : { ...payload, mcp: { servers: [] } }),
      });

      const latencyMs = performance.now() - t0;
      const rawText = await res.text();
      let parsed: Record<string, unknown> | null = null;
      try {
        parsed = JSON.parse(rawText) as Record<string, unknown>;
      } catch {
        parsed = null;
      }

      let replyText = '';
      let usage: VerifyResult['usage'];

      if (res.ok && parsed) {
        if (verifyDecision) {
          const answers = parsed.answers as Record<string, unknown> | undefined;
          replyText = answers ? JSON.stringify(answers, null, 2) : rawText;
          const u = parsed.usage as
            | { total_input_tokens?: number; total_output_tokens?: number; total_tokens?: number }
            | undefined;
          if (u) {
            const inputTok = u.total_input_tokens ?? 0;
            const outputTok = u.total_output_tokens ?? 0;
            usage = {
              prompt_tokens: inputTok,
              completion_tokens: outputTok,
              total_tokens: u.total_tokens ?? inputTok + outputTok,
            };
          }
        } else if (format === 'responses') {
          const result = readResponsesResult(parsed as ResponsesResult);
          replyText = result.text;
          usage = result.usage;
        } else if (format === 'openai') {
          const choices = parsed.choices as { message?: { content?: string } }[] | undefined;
          replyText = choices?.[0]?.message?.content || '';
          const u = parsed.usage as
            | { prompt_tokens?: number; completion_tokens?: number; total_tokens?: number }
            | undefined;
          if (u) {
            usage = {
              prompt_tokens: u.prompt_tokens || 0,
              completion_tokens: u.completion_tokens || 0,
              total_tokens: u.total_tokens || 0,
            };
          }
        } else {
          const blocks = parsed.content as { type?: string; text?: string }[] | undefined;
          replyText = (blocks || [])
            .filter((b) => b.type === 'text')
            .map((b) => b.text || '')
            .join('');
          const u = parsed.usage as { input_tokens?: number; output_tokens?: number } | undefined;
          if (u) {
            const pt = u.input_tokens || 0;
            const ct = u.output_tokens || 0;
            usage = { prompt_tokens: pt, completion_tokens: ct, total_tokens: pt + ct };
          }
        }
      } else {
        replyText = rawText;
      }

      setVerifyResult({
        ok:
          res.ok &&
          (!verifyDecision || Boolean((parsed?.answers as Record<string, unknown> | undefined)?.connectivity)),
        targetLabel: targetModel,
        ingress,
        status: res.status,
        provider: res.headers.get('x-open-gateway-provider'),
        model: res.headers.get('x-open-gateway-model'),
        keyLabel: res.headers.get('x-open-gateway-key-label'),
        fallbacks: res.headers.get('x-open-gateway-fallbacks'),
        autoRouting: res.headers.get('x-open-gateway-auto-routing'),
        requestId: res.headers.get('x-open-gateway-request-id'),
        latencyMs,
        usage,
        replyText,
        rawPayload: parsed ? JSON.stringify(parsed, null, 2) : rawText,
      });
    } catch (e) {
      setVerifyResult({
        ok: false,
        targetLabel: targetModel,
        ingress,
        status: 0,
        provider: null,
        model: null,
        keyLabel: null,
        fallbacks: null,
        requestId: null,
        latencyMs: performance.now() - t0,
        replyText: (e as Error).message,
        rawPayload: (e as Error).message,
      });
    } finally {
      setVerifying(false);
    }
  };

  const onPickImage = (file?: File | null) => {
    if (!file) return;
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === 'string') setPendingImageUrl(reader.result);
    };
    reader.readAsDataURL(file);
  };

  const onPickAudio = (file?: File | null) => {
    if (!file) return;
    const ext = (file.name.split('.').pop() || 'wav').toLowerCase();
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === 'string') {
        const comma = reader.result.indexOf(',');
        const dataB64 = comma >= 0 ? reader.result.slice(comma + 1) : reader.result;
        setPendingAudio({ name: file.name, dataB64, format: ext });
      }
    };
    reader.readAsDataURL(file);
  };

  const runEmbeddingsTest = async () => {
    if (!effectiveModel) return onToast('Select or enter an embedding model first.');
    const inputs = embedLines
      .split('\n')
      .map((s) => s.trim())
      .filter(Boolean);
    if (!inputs.length) return onToast('Enter at least one line of text.');
    setSending(true);
    setEmbedResult(null);
    const t0 = performance.now();
    try {
      const payload: Record<string, unknown> = {
        model: effectiveModel,
        input: inputs.length === 1 ? inputs[0] : inputs,
      };
      if (embedDims.trim()) payload.dimensions = Number(embedDims.trim());
      const res = await fetch(`${basePath}/embeddings`, {
        method: 'POST',
        headers: buildRequestHeaders(),
        body: JSON.stringify(payload),
      });
      const raw = await res.text();
      let vectors: number[][] = [];
      try {
        const j = JSON.parse(raw) as { data?: { embedding?: number[] }[] };
        vectors = (j.data || [])
          .map((d) => (Array.isArray(d.embedding) ? d.embedding : []))
          .filter((a) => a.length > 0);
      } catch {
        vectors = [];
      }
      setEmbedResult({
        ok: res.ok,
        status: res.status,
        provider: res.headers.get('x-open-gateway-provider'),
        model: res.headers.get('x-open-gateway-model'),
        latencyMs: performance.now() - t0,
        vectors,
        raw,
      });
    } catch (e) {
      setEmbedResult({
        ok: false,
        status: 0,
        provider: null,
        model: null,
        latencyMs: performance.now() - t0,
        vectors: [],
        raw: (e as Error).message,
      });
    } finally {
      setSending(false);
    }
  };

  const sendMessage = async () => {
    const prompt = input.trim();
    if ((!prompt && !pendingImageUrl && !pendingAudio) || sending) return;
    if (format === 'responses' && pendingAudio) {
      onToast('Remove the audio attachment or choose Chat Completions.');
      return;
    }
    if (!effectiveModel) {
      onToast(
        targetMode === 'provider'
          ? 'Select a provider and enter an upstream model ID first.'
          : 'Select or create a combo first.',
      );
      return;
    }

    if (enabledMcp && !selectedMcpServers.length) {
      onToast('Select an MCP server first.');
      return;
    }
    setMcpSteps([]);
    setMcpTrace(undefined);
    let responseFormat: Record<string, unknown> | undefined;
    if (format !== 'anthropic' && structuredFormat === 'json_object') {
      responseFormat = { type: 'json_object' };
    } else if (format !== 'anthropic' && structuredFormat === 'json_schema') {
      try {
        const schema: unknown = JSON.parse(schemaText);
        if (typeof schema !== 'boolean' && (!schema || typeof schema !== 'object' || Array.isArray(schema))) {
          throw new Error('A JSON Schema must be an object or boolean.');
        }
        responseFormat = format === 'responses'
          ? { type: 'json_schema', name: 'playground', schema }
          : { type: 'json_schema', json_schema: { name: 'playground', schema } };
      } catch (error) {
        onToast(`Invalid JSON Schema: ${(error as Error).message}`);
        return;
      }
    }

    const userMsg: ChatMsg = {
      role: 'user',
      content:
        prompt ||
        (pendingImageUrl && pendingAudio
          ? 'Analyze image and audio.'
          : pendingImageUrl
            ? 'Describe this image.'
            : 'Transcribe and respond to this audio.'),
      ...(pendingImageUrl ? { imageDataUrl: pendingImageUrl } : {}),
      ...(pendingAudio
        ? {
            audioName: pendingAudio.name,
            audioDataB64: pendingAudio.dataB64,
            audioFormat: pendingAudio.format,
          }
        : {}),
    };
    const nextHistory: ChatMsg[] = [...messages, userMsg];
    setMessages([...nextHistory, { role: 'assistant', content: '' }]);
    setInput('');
    setPendingImageUrl(null);
    setPendingAudio(null);
    setSending(true);
    setTelemetry(null);

    const t0 = performance.now();
    let ttftMs: number | undefined;

    try {
      const url = resolvePlaygroundEndpoint('llm', basePath, format);
      const body = buildChatPayload(effectiveModel, stream, nextHistory, undefined, undefined, true);
      const override = mcpRequestOverride(enabledMcp, mcpServerOverride);
      if (override) Object.assign(body, { mcp: override });
      if (responseFormat) {
        Object.assign(body, format === 'responses'
          ? { text: { format: responseFormat } }
          : { response_format: responseFormat });
      }

      const res = await fetch(url, {
        method: 'POST',
        headers: buildRequestHeaders(),
        body: JSON.stringify(body),
      });

      const meta: Telemetry = {
        provider: res.headers.get('x-open-gateway-provider'),
        model: res.headers.get('x-open-gateway-model'),
        keyLabel: res.headers.get('x-open-gateway-key-label'),
        fallbacks: res.headers.get('x-open-gateway-fallbacks'),
        bridge: res.headers.get('x-open-gateway-modality-bridge'),
        autoRouting: res.headers.get('x-open-gateway-auto-routing'),
        skippedNativeTools: res.headers.get('x-og-native-tools-skipped'),
        jsonGuard: res.headers.get('x-og-json-guard'),
        requestId: res.headers.get('x-open-gateway-request-id'),
        latencyMs: 0,
        status: res.status,
      };

      if (!res.ok) {
        const errText = await res.text();
        try {
          const trace = JSON.parse(errText)?.og_trace;
          if (Array.isArray(trace?.steps)) setMcpTrace(trace);
        } catch { /* A gateway can return plain-text errors. */ }
        let failure: { split?: SplitReport; error?: { message?: string } } | undefined;
        try { failure = JSON.parse(errText); } catch { /* Plain-text gateway errors. */ }
        setMessages((prev) => {
          const copy = [...prev];
          copy[copy.length - 1] = {
            role: 'assistant',
            content: `Error HTTP ${res.status}: ${failure?.error?.message ?? errText}`,
            split: failure?.split,
          };
          return copy;
        });
        meta.latencyMs = performance.now() - t0;
        setTelemetry(meta);
        return;
      }

      if (stream && res.body) {
        const reader = res.body.getReader();
        const decoder = new TextDecoder();
        let buffer = '';
        let acc = '';
        const sources = new Map<string, SourceCitation>();
        let split: SplitReport | undefined;

        while (true) {
          const { done, value } = await reader.read();
          if (done) break;
          buffer += decoder.decode(value, { stream: true });
          const lines = buffer.split('\n');
          buffer = lines.pop() || '';
          for (const rawLine of lines) {
            const line = rawLine.trim();
            const mcpEvent = parseMcpTraceComment(line);
            if (mcpEvent) {
              if ('step' in mcpEvent) setMcpSteps((current) => [...current, mcpEvent.step]);
              else setMcpTrace(mcpEvent.trace);
              continue;
            }
            if (!line.startsWith('data:')) continue;
            const payload = line.slice(5).trim();
            if (!payload || payload === '[DONE]') continue;
            try {
              const parsed = JSON.parse(payload);
              if (parsed.split) split = parsed.split;
              const guard = parsed.response?.og_json_guard ?? parsed.og_json_guard;
              if (typeof guard?.status === 'string') meta.jsonGuard = guard.status;
              if (Array.isArray(guard?.errors)) meta.jsonGuardErrors = guard.errors;
              let piece = '';
              let citations: SourceCitation[] = [];
              if (format === 'responses') {
                if (['response.output_text.delta', 'response.refusal.delta'].includes(parsed.type)) piece = parsed.delta;
                if (parsed.type === 'response.output_text.annotation.added') citations = readCitations([parsed.annotation]);
                if (parsed.response && ['response.completed', 'response.incomplete', 'response.failed', 'response.cancelled'].includes(parsed.type)) {
                  const result = readResponsesResult(parsed.response);
                  meta.usage = result.usage;
                  if (!acc) piece = result.text;
                  citations = [...citations, ...readCitations(result.annotations)];
                  addResponseId(parsed.response);
                  if (parsed.response.error) {
                    parsed.error = parsed.response.error;
                    meta.status = 502;
                  }
                }
                for (const citation of citations) sources.set(citation.url, citation);
              } else if (format === 'openai') {
                const delta = parsed?.choices?.[0]?.delta;
                piece = delta?.content || '';
                citations = readCitations(delta?.annotations);
                for (const citation of citations) sources.set(citation.url, citation);
                if (parsed?.usage) {
                  meta.usage = {
                    prompt_tokens: parsed.usage.prompt_tokens,
                    completion_tokens: parsed.usage.completion_tokens,
                    total_tokens: parsed.usage.total_tokens,
                  };
                }
              } else {
                if (parsed?.type === 'content_block_delta') {
                  piece = parsed?.delta?.text || '';
                } else if (parsed?.type === 'message_start' && parsed?.message?.usage) {
                  meta.usage = {
                    ...(meta.usage || {}),
                    prompt_tokens: parsed.message.usage.input_tokens,
                  };
                } else if (parsed?.type === 'message_delta' && parsed?.usage) {
                  const pt = meta.usage?.prompt_tokens || 0;
                  const ct = parsed.usage.output_tokens || 0;
                  meta.usage = {
                    prompt_tokens: pt,
                    completion_tokens: ct,
                    total_tokens: pt + ct,
                  };
                }
              }
              if (piece || citations.length || parsed.split || parsed.error) {
                if (piece && ttftMs === undefined) ttftMs = performance.now() - t0;
                acc += piece || (parsed.error ? `
${parsed.error.message ?? 'Request failed'}` : '');
                if (typeof parsed.error?.code === 'number') meta.status = parsed.error.code;
                const current: ChatMsg = { role: 'assistant', content: acc, citations: [...sources.values()], split };
                setMessages((prev) => {
                  const copy = [...prev];
                  copy[copy.length - 1] = current;
                  return copy;
                });
              }
            } catch {
              // ignore non-json comments
            }
          }
        }
        meta.ttftMs = ttftMs;
        meta.latencyMs = performance.now() - t0;
        setTelemetry(meta);
      } else {
        const json = await res.json();
        const responses = format === 'responses' ? readResponsesResult(json) : undefined;
        if (responses) {
          meta.usage = responses.usage;
          addResponseId(json);
        }
        if (Array.isArray(json?.og_trace?.steps)) setMcpTrace(json.og_trace);
        if (typeof json.og_json_guard?.status === 'string') meta.jsonGuard = json.og_json_guard.status;
        if (Array.isArray(json.og_json_guard?.errors)) meta.jsonGuardErrors = json.og_json_guard.errors;
        const reply =
          responses
            ? responses.text || JSON.stringify(json, null, 2)
            : format === 'openai'
            ? json?.choices?.[0]?.message?.content || JSON.stringify(json, null, 2)
            : (json?.content || [])
                .filter((b: { type: string }) => b.type === 'text')
                .map((b: { text: string }) => b.text)
                .join('') || JSON.stringify(json, null, 2);

        if (format === 'openai' && json?.usage) {
          meta.usage = {
            prompt_tokens: json.usage.prompt_tokens,
            completion_tokens: json.usage.completion_tokens,
            total_tokens: json.usage.total_tokens,
          };
        } else if (format === 'anthropic' && json?.usage) {
          const pt = json.usage.input_tokens || 0;
          const ct = json.usage.output_tokens || 0;
          meta.usage = { prompt_tokens: pt, completion_tokens: ct, total_tokens: pt + ct };
        }

        setMessages((prev) => {
          const copy = [...prev];
          copy[copy.length - 1] = {
            role: 'assistant',
            content: reply,
            split: json.split,
            citations: responses ? readCitations(responses.annotations) : readCitations(json?.choices?.[0]?.message?.annotations),
          };
          return copy;
        });
        meta.latencyMs = performance.now() - t0;
        setTelemetry(meta);
      }
    } catch (e) {
      setMessages((prev) => {
        const copy = [...prev];
        copy[copy.length - 1] = {
          role: 'assistant',
          content: `Request error: ${(e as Error).message}`,
        };
        return copy;
      });
    } finally {
      setSending(false);
    }
  };

  const runNonLlmRequest = async () => {
    const modelToUse = selectedCombo || combos[0]?.id || '';
    if (!modelToUse) return onToast('No combo yet, create one first.');
    setKindRunning(true);
    setKindResultText('');
    setKindImageUrls([]);
    setDecisionAnswers(null);
    setDecisionError(null);
    if (kindAudioUrl) {
      URL.revokeObjectURL(kindAudioUrl);
      setKindAudioUrl(null);
    }
    setKindMetaHeaders({});
    try {
      const origin = window.location.origin;
      const endpoint = `${origin}${resolvePlaygroundEndpoint(groupKind, basePath)}`;
      let res: Response;
      if (groupKind === 'stt') {
        const fd = new FormData();
        fd.append('model', modelToUse);
        if (!audioFile) throw new Error('Select an audio file first.');
        fd.append('file', audioFile);
        res = await fetch(endpoint, {
          method: 'POST',
          headers: buildAuthOnlyHeaders(),
          body: fd,
        });
      } else if (groupKind === 'tts') {
        const parsedSpeed = ttsSpeed.trim() ? Number(ttsSpeed.trim()) : NaN;
        const bodyObj: Record<string, unknown> = {
          model: modelToUse,
          input: kindPrompt,
          response_format: ttsFormat || 'mp3',
        };
        if (ttsVoice.trim()) bodyObj.voice = ttsVoice.trim();
        if (Number.isFinite(parsedSpeed) && parsedSpeed > 0) bodyObj.speed = parsedSpeed;
        res = await fetch(endpoint, {
          method: 'POST',
          headers: buildRequestHeaders(),
          body: JSON.stringify(bodyObj),
        });
      } else if (groupKind === 'image') {
        res = await fetch(endpoint, {
          method: 'POST',
          headers: buildRequestHeaders(),
          body: JSON.stringify({ model: modelToUse, prompt: kindPrompt, n: 1 }),
        });
      } else if (groupKind === 'rerank') {
        const documents = rerankDocs.split('\n').map((s) => s.trim()).filter(Boolean);
        const topNNum = rerankTopN.trim() ? Number(rerankTopN.trim()) : undefined;
        res = await fetch(endpoint, {
          method: 'POST',
          headers: buildRequestHeaders(),
          body: JSON.stringify({
            model: modelToUse,
            query: kindPrompt,
            documents,
            return_documents: true,
            ...(topNNum && Number.isFinite(topNNum) ? { top_n: topNNum } : {}),
          }),
        });
      } else if (groupKind === 'decision') {
        let parsedInput: unknown = kindPrompt;
        try {
          parsedInput = JSON.parse(kindPrompt);
        } catch {
          parsedInput = kindPrompt;
        }
        let questionsObj: Record<string, Record<string, unknown>>;
        try {
          questionsObj = buildDecisionQuestionsPayload(decisionQuestions);
        } catch (err) {
          const msg = (err as Error).message;
          setDecisionError(msg);
          throw err;
        }
        res = await fetch(endpoint, {
          method: 'POST',
          headers: buildRequestHeaders(),
          body: JSON.stringify({
            model: modelToUse,
            input: parsedInput,
            questions: questionsObj,
            ...(decisionImages.length > 0 ? { images: decisionImages } : {}),
          }),
        });
      } else {
        throw new Error(`Unsupported kind: ${groupKind}`);
      }

      const headersObj: Record<string, string> = {};
      res.headers.forEach((v, k) => {
        if (k.startsWith('x-open-gateway-')) headersObj[k] = v;
      });
      setKindMetaHeaders(headersObj);

      const contentType = res.headers.get('content-type') || '';
      if (!res.ok) {
        const errTxt = await res.text();
        setKindResultText(`HTTP ${res.status}\n${errTxt}`);
        return;
      }

      if (contentType.startsWith('audio/')) {
        const blob = await res.blob();
        setKindAudioUrl(URL.createObjectURL(blob));
        setKindResultText(`Received audio (${blob.size} bytes, ${contentType})`);
        return;
      }

      const text = await res.text();
      setKindResultText(text);
      try {
        const json = JSON.parse(text) as {
          data?: { b64_json?: string; url?: string }[];
          provider?: string;
          provider_model?: string;
          emulated?: boolean;
          answers?: Record<string, Record<string, unknown>>;
          usage?: { input_tokens?: number; output_tokens?: number; total_tokens?: number };
        };
        if (groupKind === 'image' && Array.isArray(json.data)) {
          const urls = json.data
            .map((d) => (d.b64_json ? `data:image/png;base64,${d.b64_json}` : d.url || ''))
            .filter(Boolean);
          setKindImageUrls(urls);
        } else if (groupKind === 'rerank' && Array.isArray((json as { results?: unknown[] }).results)) {
          const rJson = json as {
            results: { index: number; relevance_score: number; document?: unknown }[];
            usage?: { prompt_tokens?: number; completion_tokens?: number; total_tokens?: number };
          };
          setRerankResults({ results: rJson.results, usage: rJson.usage });
        } else if (groupKind === 'decision' && json.answers) {
          setDecisionAnswers(json);
        }
      } catch {
        // non-JSON response
      }
    } catch (e) {
      setKindResultText((e as Error).message);
      onToast((e as Error).message);
    } finally {
      setKindRunning(false);
    }
  };

  const renderMissingComboBanner = () => {
    const combosHref = buildGatewayHref(activeGatewayId, 'combos');
    return (
      <div className="mt-1 p-2.5 rounded-lg border border-amber-200 dark:border-amber-900/60 bg-amber-50/70 dark:bg-amber-950/30 flex items-center justify-between gap-2 text-xs text-amber-800 dark:text-amber-200">
        <span>No combo yet, create one first</span>
        <a
          href={combosHref}
          onClick={(e) => {
            if (isModifiedEvent(e)) return;
            if (onNavigateToCombos) {
              e.preventDefault();
              onNavigateToCombos(activeGatewayId);
            } else {
              e.preventDefault();
              window.history.pushState(null, '', combosHref);
              window.dispatchEvent(new PopStateEvent('popstate'));
            }
          }}
          className="font-semibold text-[#1155CB] dark:text-blue-400 hover:underline shrink-0"
        >
          Create combo →
        </a>
      </div>
    );
  };

  const renderGroupSelector = () => {
    if (lockedGatewayId) return null;
    return (
      <label className="block">
        <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
          Gateway Group
        </span>
        <select
          value={activeGatewayId}
          onChange={(e) => {
            const nextId = e.target.value;
            setSelectedGatewayId(nextId);
            onUpdateQuery?.(
              { gateway: nextId, combo: null, provider: null, model: null },
              { replace: true },
            );
          }}
          className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
        >
          {sidebarItems.map((item) => (
            <option key={item.id} value={item.id}>
              {item.id} — {GATEWAY_KIND_META[item.kind].shortLabel} ({item.combosCount} combo
              {item.combosCount === 1 ? '' : 's'})
            </option>
          ))}
        </select>
      </label>
    );
  };

  if (groupKind === 'live') {
    const origin = typeof window !== 'undefined' ? window.location.origin : 'http://localhost:8080';
    const wsBase = `${origin}${basePath}`.replace(/^https:/, 'wss:').replace(/^http:/, 'ws:');
    return (
      <div className="p-5 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3 text-xs">
        {renderGroupSelector()}
        {combos.length === 0 ? renderMissingComboBanner() : (
          <LivePlayground
            key={`${activeGatewayId}:${wsBase}`}
            wsBase={wsBase}
            combos={combos}
            virtualKey={virtualKey}
            onVirtualKeyChange={setVirtualKey}
          />
        )}
      </div>
    );
  }

  // Non-LLM & non-Embedding kinds (or Embedding dedicated UI vs LLM Playground Embedding tab)
  if (groupKind !== 'llm' && groupKind !== 'embedding') {
    const kindEndpoint = resolvePlaygroundEndpoint(groupKind, basePath);
    return (
      <div className="grid grid-cols-1 lg:grid-cols-2 gap-4 text-xs">
        <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3 h-fit">
          {renderGroupSelector()}
          <div className="flex items-center justify-between gap-2">
            <div>
              <h3 className="font-semibold text-sm">{groupKindMeta.label} Playground</h3>
              <p className="text-slate-500">
                Sending live request to <span className="font-mono font-semibold">{activeGatewayId}</span>
              </p>
            </div>
            <span className="font-mono text-[11px] text-slate-500">POST {kindEndpoint}</span>
          </div>

          {dirty && (
            <div className="p-2.5 rounded-lg bg-amber-50 dark:bg-amber-950/40 border border-amber-200 dark:border-amber-800 text-[11px] text-amber-800 dark:text-amber-200 flex items-start gap-2">
              <AlertTriangle className="w-3.5 h-3.5 shrink-0 mt-0.5" />
              <span>
                You have unsaved draft changes. Apply changes before testing newly added combos.
              </span>
            </div>
          )}

          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">Combo / Model</span>
            {combos.length === 0 ? (
              renderMissingComboBanner()
            ) : (
              <select
                value={selectedCombo}
                onChange={(e) => setSelectedCombo(e.target.value)}
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                {combos.map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.id}
                  </option>
                ))}
              </select>
            )}
          </label>

          {groupKind === 'stt' ? (
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300 flex items-center gap-1.5">
                <Mic className="w-3.5 h-3.5" /> Audio File (.wav, .mp3, .webm)
              </span>
              <input
                type="file"
                accept="audio/*"
                onChange={(e) => setAudioFile(e.target.files?.[0] || null)}
                className="mt-1 w-full text-xs"
              />
            </label>
          ) : (
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">
                {groupKind === 'rerank'
                  ? 'Query'
                  : groupKind === 'image'
                    ? 'Image Prompt'
                    : 'Input / Prompt'}
              </span>
              <textarea
                rows={4}
                value={kindPrompt}
                onChange={(e) => setKindPrompt(e.target.value)}
                className="mt-1 w-full px-3 py-2 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          )}

          {groupKind === 'tts' && (
            <div className="grid sm:grid-cols-3 gap-2">
              <label className="block sm:col-span-2">
                <span className="flex items-center justify-between font-medium text-slate-600 dark:text-slate-300">
                  <span>Voice {ttsVoices.length > 0 ? `(${ttsVoices.length})` : ''}</span>
                  <button
                    type="button"
                    onClick={() => loadTtsVoices(true)}
                    disabled={ttsVoicesLoading}
                    className="text-[11px] font-normal text-[#1155CB] dark:text-sky-400 hover:underline disabled:opacity-50"
                  >
                    {ttsVoicesLoading ? 'Refreshing…' : 'Refresh voices'}
                  </button>
                </span>
                <input
                  list="tts-voices-list"
                  value={ttsVoice}
                  onChange={(e) => setTtsVoice(e.target.value)}
                  placeholder="alloy, vi-VN-HoaiMyNeural, en-US-Neural2-C…"
                  className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
                <datalist id="tts-voices-list">
                  {ttsVoices.map((v) => (
                    <option
                      key={`${v.provider}:${v.id}`}
                      value={v.id}
                    >
                      {`${v.language} · ${v.name}${v.gender ? ` (${v.gender})` : ''} [${v.provider}]`}
                    </option>
                  ))}
                </datalist>
              </label>
              <div className="grid grid-cols-2 gap-2">
                <label className="block">
                  <span className="font-medium text-slate-600 dark:text-slate-300">Format</span>
                  <select
                    value={ttsFormat}
                    onChange={(e) => setTtsFormat(e.target.value)}
                    className="mt-1 w-full px-2 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  >
                    <option value="mp3">mp3</option>
                    <option value="opus">opus</option>
                    <option value="wav">wav</option>
                  </select>
                </label>
                <label className="block">
                  <span className="font-medium text-slate-600 dark:text-slate-300">Speed</span>
                  <input
                    type="number"
                    min={0.25}
                    max={4.0}
                    step={0.05}
                    value={ttsSpeed}
                    onChange={(e) => setTtsSpeed(e.target.value)}
                    className="mt-1 w-full px-2 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </label>
              </div>
            </div>
          )}

          {groupKind === 'rerank' && (
            <div className="space-y-2">
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Documents (one per line)
                </span>
                <textarea
                  rows={4}
                  value={rerankDocs}
                  onChange={(e) => setRerankDocs(e.target.value)}
                  className="mt-1 w-full px-3 py-2 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Top N (optional)
                </span>
                <input
                  type="number"
                  min={1}
                  placeholder="all documents"
                  value={rerankTopN}
                  onChange={(e) => setRerankTopN(e.target.value)}
                  className="mt-1 w-32 px-2.5 py-1 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>
          )}

          {groupKind === 'decision' && (
            <div className="space-y-2">
              <div className="flex items-center justify-between">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Questions ({decisionQuestions.length})
                </span>
                <button
                  type="button"
                  onClick={() => {
                    setDecisionError(null);
                    setDecisionQuestions((qs) => [...qs, createDefaultDecisionQuestion(qs.length + 1)]);
                  }}
                  className="inline-flex items-center gap-1 px-2 py-0.5 rounded border border-slate-300 dark:border-slate-700"
                >
                  <Plus className="w-3 h-3" /> Add Question
                </button>
              </div>
              {decisionQuestions.map((q, qi) => (
                <div
                  key={qi}
                  className="p-2 rounded-lg border border-slate-200 dark:border-slate-700 space-y-1.5"
                >
                  <div className="grid grid-cols-[1fr_100px_28px] gap-1.5 items-center">
                    <input
                      value={q.key}
                      placeholder="question key"
                      onChange={(e) => {
                        setDecisionError(null);
                        setDecisionQuestions((qs) =>
                          qs.map((item, idx) => (idx === qi ? { ...item, key: e.target.value } : item)),
                        );
                      }}
                      className="px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                    <select
                      value={q.type}
                      onChange={(e) => {
                        setDecisionError(null);
                        setDecisionQuestions((qs) =>
                          qs.map((item, idx) =>
                            idx === qi
                              ? { ...item, type: e.target.value as DecisionQuestionType }
                              : item,
                          ),
                        );
                      }}
                      className="px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    >
                      <option value="choice">choice</option>
                      <option value="score">score</option>
                      <option value="noul">noul</option>
                    </select>
                    <button
                      type="button"
                      onClick={() => {
                        setDecisionError(null);
                        setDecisionQuestions((qs) => qs.filter((_, idx) => idx !== qi));
                      }}
                      className="p-1 text-red-500"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </button>
                  </div>
                  <label className="block space-y-1">
                    <span className="block text-[11px] font-medium text-slate-500 dark:text-slate-400">
                      instructions (required)
                    </span>
                    <input
                      value={q.instructions}
                      placeholder="What should the model evaluate?"
                      onChange={(e) => {
                        setDecisionError(null);
                        const val = e.target.value;
                        setDecisionQuestions((qs) =>
                          qs.map((item, idx) =>
                            idx === qi ? { ...item, instructions: val } : item,
                          ),
                        );
                      }}
                      className="w-full px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                  </label>
                  {q.type === 'choice' && (
                    <label className="block space-y-1">
                      <span className="block text-[11px] font-medium text-slate-500 dark:text-slate-400">
                        criteria JSON (2..255 options)
                      </span>
                      <input
                        value={q.criteria}
                        placeholder='{"billing":"Payments","tech":"Technical"}'
                        onChange={(e) => {
                          setDecisionError(null);
                          const val = e.target.value;
                          setDecisionQuestions((qs) =>
                            qs.map((item, idx) =>
                              idx === qi ? { ...item, criteria: val } : item,
                            ),
                          );
                        }}
                        className="w-full px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                  )}
                  {q.type === 'score' && (
                    <label className="block space-y-1">
                      <span className="block text-[11px] font-medium text-slate-500 dark:text-slate-400">
                        levels (one per line, lowest first, min 2)
                      </span>
                      <textarea
                        rows={3}
                        value={q.levels}
                        placeholder={'low\nmedium\nhigh'}
                        onChange={(e) => {
                          setDecisionError(null);
                          const val = e.target.value;
                          setDecisionQuestions((qs) =>
                            qs.map((item, idx) =>
                              idx === qi ? { ...item, levels: val } : item,
                            ),
                          );
                        }}
                        className="w-full px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                  )}
                </div>
              ))}
              {decisionError && (
                <p className="text-xs text-red-600 dark:text-red-400">{decisionError}</p>
              )}
              {(() => {
                const modelForCheck = selectedCombo || combos[0]?.id || '';
                const comboObj = combos.find(
                  (c) => c.id === modelForCheck || c.aliases?.includes(modelForCheck),
                );
                const supportsClefImages = comboObj?.targets.some(
                  (t) => t.enabled && activeGroup.providers[t.provider]?.format === 'cloudflare_clef',
                );
                if (!supportsClefImages) return null;
                return (
                  <div className="pt-1 space-y-1.5">
                    <div className="flex items-center justify-between">
                      <span className="font-medium text-slate-600 dark:text-slate-300">
                        Images for Clef (optional, max 4)
                      </span>
                      <span className="text-[11px] text-slate-400">{decisionImages.length}/4</span>
                    </div>
                    <input
                      type="file"
                      accept="image/png,image/jpeg,image/webp"
                      multiple
                      disabled={decisionImages.length >= 4}
                      onChange={async (e) => {
                        const files = Array.from(e.target.files || []).slice(
                          0,
                          4 - decisionImages.length,
                        );
                        e.target.value = '';
                        const readDataUrl = (file: File) =>
                          new Promise<string>((resolve, reject) => {
                            const reader = new FileReader();
                            reader.onload = () => resolve(String(reader.result || ''));
                            reader.onerror = () => reject(new Error('Failed to read image'));
                            reader.readAsDataURL(file);
                          });
                        const urls = await Promise.all(files.map(readDataUrl));
                        setDecisionImages((prev) => [...prev, ...urls.filter(Boolean)].slice(0, 4));
                      }}
                      className="w-full text-xs"
                    />
                    {decisionImages.length > 0 && (
                      <div className="flex flex-wrap gap-2">
                        {decisionImages.map((src, idx) => (
                          <div key={idx} className="relative">
                            <img
                              src={src}
                              alt={`Decision attachment ${idx + 1}`}
                              className="w-14 h-14 object-cover rounded border border-slate-300 dark:border-slate-700"
                            />
                            <button
                              type="button"
                              aria-label={`Remove image ${idx + 1}`}
                              onClick={() =>
                                setDecisionImages((prev) => prev.filter((_, i) => i !== idx))
                              }
                              className="absolute -top-1.5 -right-1.5 p-0.5 rounded-full bg-red-600 text-white"
                            >
                              <X className="w-3 h-3" />
                            </button>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                );
              })()}
            </div>
          )}

          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">
              Virtual Key Override (optional)
            </span>
            <input
              type="password"
              value={virtualKey}
              onChange={(e) => setVirtualKey(e.target.value)}
              placeholder="sk-og-… (uses Master Token if blank)"
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>

          <button
            onClick={runNonLlmRequest}
            disabled={kindRunning || combos.length === 0}
            className="inline-flex items-center gap-1.5 px-4 py-2 rounded-lg font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white disabled:opacity-50"
          >
            <Play className="w-3.5 h-3.5" />
            {kindRunning ? 'Running…' : 'Send Request'}
          </button>
        </div>

        <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3">
          <div className="font-semibold text-sm">Response</div>
          {Object.keys(kindMetaHeaders).length > 0 && (
            <div className="flex flex-wrap gap-1.5">
              {Object.entries(kindMetaHeaders).map(([k, v]) => (
                <Badge key={k} tone="cyan">
                  {k.replace('x-open-gateway-', '')}: {v}
                </Badge>
              ))}
            </div>
          )}
          {kindAudioUrl && <audio controls src={kindAudioUrl} className="w-full" />}
          {kindImageUrls.length > 0 && (
            <div className="grid grid-cols-2 gap-2">
              {kindImageUrls.map((u, i) => (
                <img
                  key={i}
                  src={u}
                  alt={`Generated ${i + 1}`}
                  className="rounded-lg border border-slate-200 dark:border-slate-700"
                />
              ))}
            </div>
          )}
          {decisionAnswers?.answers && (
            <div className="space-y-2">
              <div className="flex flex-wrap items-center gap-2">
                {decisionAnswers.provider && (
                  <Badge tone="emerald">
                    answered by: {decisionAnswers.provider}
                    {decisionAnswers.provider_model ? `/${decisionAnswers.provider_model}` : ''}
                  </Badge>
                )}
                {decisionAnswers.emulated && <Badge tone="amber">LLM emulated</Badge>}
                {decisionAnswers.usage?.total_tokens != null && (
                  <Badge tone="neutral">{decisionAnswers.usage.total_tokens} tok</Badge>
                )}
              </div>
              <div className="border border-slate-200 dark:border-slate-700 rounded-lg overflow-hidden">
                <table className="w-full text-left">
                  <thead className="bg-slate-50 dark:bg-slate-900/60 text-slate-500">
                    <tr>
                      <th className="px-2.5 py-1.5 font-medium">Question</th>
                      <th className="px-2.5 py-1.5 font-medium">Type</th>
                      <th className="px-2.5 py-1.5 font-medium">Answer / Probabilities</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-slate-200 dark:divide-slate-800">
                    {Object.entries(decisionAnswers.answers).map(([qKey, ans]) => {
                      const probs = ans.probabilities as Record<string, number> | number[] | undefined;
                      return (
                        <tr key={qKey}>
                          <td className="px-2.5 py-1.5 font-mono font-semibold">{qKey}</td>
                          <td className="px-2.5 py-1.5 font-mono text-slate-500">
                            {String(ans.type || '—')}
                          </td>
                          <td className="px-2.5 py-1.5 space-y-1">
                            <div className="font-mono">
                              {ans.choice != null && <Badge tone="blue">{String(ans.choice)}</Badge>}
                              {ans.score != null && <Badge tone="purple">score: {String(ans.score)}</Badge>}
                              {ans.noul != null && (
                                <span>
                                  noul:{' '}
                                  {typeof ans.noul === 'number'
                                    ? (ans.noul * 100).toFixed(1) + '%'
                                    : String(ans.noul)}
                                </span>
                              )}
                            </div>
                            {probs && !Array.isArray(probs) && typeof probs === 'object' && (
                              <div className="space-y-1 pt-0.5">
                                {Object.entries(probs).map(([lbl, p]) => (
                                  <div key={lbl} className="flex items-center gap-2">
                                    <span className="w-20 truncate font-mono text-[11px]">{lbl}</span>
                                    <div className="flex-1 h-1.5 rounded bg-slate-200 dark:bg-slate-800 overflow-hidden">
                                      <div
                                        className="h-full bg-[#1155CB]"
                                        style={{
                                          width: `${Math.max(0, Math.min(100, Number(p) * 100))}%`,
                                        }}
                                      />
                                    </div>
                                    <span className="w-10 text-right font-mono text-[11px] tabular-nums">
                                      {(Number(p) * 100).toFixed(0)}%
                                    </span>
                                  </div>
                                ))}
                              </div>
                            )}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            </div>
          )}
          {groupKind === 'rerank' && rerankResults?.results && (
            <div className="space-y-2">
              <div className="flex flex-wrap items-center gap-2">
                {kindMetaHeaders['x-open-gateway-decision-calls'] && (
                  <Badge tone="purple">
                    decision calls: {kindMetaHeaders['x-open-gateway-decision-calls']}
                  </Badge>
                )}
                {rerankResults.usage?.total_tokens != null && (
                  <Badge tone="neutral">{rerankResults.usage.total_tokens} tok</Badge>
                )}
              </div>
              <div className="border border-slate-200 dark:border-slate-700 rounded-lg overflow-hidden">
                <table className="w-full text-left">
                  <thead className="bg-slate-50 dark:bg-slate-900/60 text-slate-500">
                    <tr>
                      <th className="px-2.5 py-1.5 font-medium">Rank</th>
                      <th className="px-2.5 py-1.5 font-medium">Doc #</th>
                      <th className="px-2.5 py-1.5 font-medium">Score</th>
                      <th className="px-2.5 py-1.5 font-medium">Document</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-slate-200 dark:divide-slate-800">
                    {rerankResults.results.map((r, rankIdx) => {
                      const limit = rerankTopN.trim() ? Number(rerankTopN.trim()) : null;
                      const isTop = limit == null || rankIdx < limit;
                      const docTxt =
                        typeof r.document === 'string'
                          ? r.document
                          : r.document != null
                            ? JSON.stringify(r.document)
                            : '—';
                      return (
                        <tr
                          key={`${r.index}-${rankIdx}`}
                          className={isTop ? 'bg-emerald-50/40 dark:bg-emerald-950/20' : ''}
                        >
                          <td className="px-2.5 py-1.5 font-mono">#{rankIdx + 1}</td>
                          <td className="px-2.5 py-1.5 font-mono">{r.index}</td>
                          <td className="px-2.5 py-1.5 font-mono font-semibold tabular-nums">
                            {Number(r.relevance_score).toFixed(4)}
                          </td>
                          <td className="px-2.5 py-1.5 truncate max-w-xs">{docTxt}</td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            </div>
          )}
          <pre className="p-3 rounded-lg bg-slate-950 text-slate-100 font-mono text-[11px] overflow-auto max-h-96 whitespace-pre-wrap">
            {kindResultText || 'Run a test request to inspect the response.'}
          </pre>
        </div>
      </div>
    );
  }

  // LLM and Embedding groups render the full interactive Playground
  const effectivePlayTab = groupKind === 'embedding' ? 'embeddings' : activeTab;

  return (
    <div className="grid grid-cols-1 lg:grid-cols-12 gap-4">
      {/* Left Configuration Panel */}
      <div className="lg:col-span-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3.5 h-fit">
        <div className="flex items-center justify-between">
          <h2 className="text-sm font-semibold flex items-center gap-1.5">
            <Sparkles className="w-4 h-4 text-[#1155CB]" />
            Target &amp; Connection Test
          </h2>
          {!groupEnabled && <Badge tone="amber">Group disabled</Badge>}
        </div>

        {renderGroupSelector()}

        <div className="text-[11px] font-mono text-slate-500 flex items-center justify-between px-2.5 py-1 rounded bg-slate-50 dark:bg-slate-900/50 border border-slate-200 dark:border-slate-800">
          <span>
            {activeGatewayId} ({groupKindMeta.shortLabel})
          </span>
          <span>{basePath}</span>
        </div>

        {dirty && (
          <div className="p-2.5 rounded-lg bg-amber-50 dark:bg-amber-950/40 border border-amber-200 dark:border-amber-800 text-[11px] text-amber-800 dark:text-amber-200 flex items-start gap-2">
            <AlertTriangle className="w-3.5 h-3.5 shrink-0 mt-0.5" />
            <span>
              You have unsaved config edits. Click <b>Review changes</b> so live requests use your
              latest provider/combo changes.
            </span>
          </div>
        )}

        {/* Mode Switcher: Combo vs Direct Provider */}
        <div className="grid grid-cols-2 rounded-lg border border-slate-200 dark:border-slate-700 overflow-hidden text-xs">
          <button
            type="button"
            onClick={() => {
              setTargetMode('combo');
              setVerifyResult(null);
              const nextCombo = selectedCombo || combos[0]?.id || '';
              if (nextCombo) setSelectedCombo(nextCombo);
              onUpdateQuery?.(
                { combo: nextCombo || null, provider: null, model: null },
                { replace: true },
              );
            }}
            className={`flex items-center justify-center gap-1.5 py-2 font-medium ${
              targetMode === 'combo'
                ? 'bg-[#1155CB] text-white'
                : 'bg-white dark:bg-slate-900 text-slate-600 dark:text-slate-300'
            }`}
          >
            <Layers className="w-3.5 h-3.5" />
            Combo / Model
          </button>
          <button
            type="button"
            onClick={() => {
              setTargetMode('provider');
              setVerifyResult(null);
              const nextP = selectedProvider || providerEntries[0]?.[0] || '';
              const nextM =
                providerModel ||
                (nextP
                  ? findCatalogForProvider(nextP)?.models[0]?.id ||
                    liveModels[`${activeGatewayId}:${nextP}`]?.[0] ||
                    ''
                  : '');
              if (nextP) setSelectedProvider(nextP);
              if (nextM && !providerModel) setProviderModel(nextM);
              onUpdateQuery?.(
                { combo: null, provider: nextP || null, model: nextM || null },
                { replace: true },
              );
            }}
            className={`flex items-center justify-center gap-1.5 py-2 font-medium ${
              targetMode === 'provider'
                ? 'bg-[#1155CB] text-white'
                : 'bg-white dark:bg-slate-900 text-slate-600 dark:text-slate-300'
            }`}
          >
            <Cpu className="w-3.5 h-3.5" />
            Direct Provider
          </button>
        </div>

        {targetMode === 'combo' ? (
          <div className="space-y-2.5">
            <label className="block">
              <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                Virtual Model / Fallback Combo
              </span>
              {combos.length === 0 ? (
                renderMissingComboBanner()
              ) : (
                <select
                  value={selectedCombo}
                  onChange={(e) => {
                    setSelectedCombo(e.target.value);
                    setVerifyResult(null);
                    onUpdateQuery?.(
                      { combo: e.target.value || null, provider: null, model: null },
                      { replace: true },
                    );
                  }}
                  className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                >
                  {combos.map((m) => (
                    <option key={m.id} value={m.id}>
                      {m.id} ({m.targets.length} tier{m.targets.length === 1 ? '' : 's'})
                    </option>
                  ))}
                </select>
              )}
            </label>

            {activeComboObj && (
              <div className="p-2.5 rounded-lg bg-slate-50 dark:bg-slate-900/60 border border-slate-200 dark:border-slate-800 space-y-1.5 text-[11px]">
                <div className="flex items-center justify-between">
                  <span className="text-slate-500">Routing strategy</span>
                  <StrategyBadge strategy={activeComboObj.strategy} />
                </div>
                <div className="space-y-1">
                  {[...activeComboObj.targets]
                    .sort((a, b) => a.priority - b.priority)
                    .map((t, i) => (
                      <div
                        key={i}
                        className="flex items-center gap-1.5 font-mono text-slate-700 dark:text-slate-300"
                      >
                        <span className="text-[10px] px-1 rounded bg-slate-200 dark:bg-slate-800">
                          T{t.priority}
                        </span>
                        <ArrowRight className="w-3 h-3 text-slate-400 shrink-0" />
                        <span className="truncate">
                          {t.provider}/{t.model}
                        </span>
                      </div>
                    ))}
                </div>
              </div>
            )}
          </div>
        ) : (
          <div className="space-y-2.5">
            <label className="block">
              <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                Provider
              </span>
              <select
                value={selectedProvider}
                onChange={(e) => {
                  const nextP = e.target.value;
                  setSelectedProvider(nextP);
                  setVerifyResult(null);
                  const cat = findCatalogForProvider(nextP);
                  const nextM =
                    cat?.models[0]?.id ||
                    liveModels[`${activeGatewayId}:${nextP}`]?.[0] ||
                    '';
                  setProviderModel(nextM);
                  onUpdateQuery?.(
                    { combo: null, provider: nextP || null, model: nextM || null },
                    { replace: true },
                  );
                }}
                className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                {providerEntries.length === 0 && (
                  <option value="">(no configured providers in {activeGatewayId})</option>
                )}
                {providerEntries.map(([id, p]) => (
                  <option key={id} value={id}>
                    {id} ({p.format}){!p.enabled ? ' [disabled]' : ''}
                  </option>
                ))}
              </select>
            </label>

            {activeProviderCfg && (
              <div className="flex items-center justify-between text-[11px] px-2.5 py-1.5 rounded-lg bg-slate-50 dark:bg-slate-900/60 border border-slate-200 dark:border-slate-800">
                <div className="flex items-center gap-1.5 truncate">
                  <FormatBadge format={activeProviderCfg.format} />
                  {(activeProviderCfg.api_keys?.length ?? 0) > 0 && (
                    <Badge tone="blue">{activeProviderCfg.api_keys?.length} keys LB</Badge>
                  )}
                </div>
                <Badge tone={activeProviderCfg.enabled ? 'emerald' : 'red'}>
                  {activeProviderCfg.enabled ? 'enabled' : 'disabled'}
                </Badge>
              </div>
            )}

            {activeProviderCfg && !activeProviderCfg.enabled && (
              <div className="p-2 rounded-lg bg-amber-50 dark:bg-amber-950/40 border border-amber-200 dark:border-amber-800 text-[11px] text-amber-800 dark:text-amber-200">
                Provider <b>{selectedProvider}</b> is disabled in config — enable &amp; save it
                before verifying.
              </div>
            )}

            <div className="space-y-1.5">
              <div className="flex items-center justify-between">
                <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                  Upstream Model
                </span>
                {selectedProvider && (
                  <button
                    type="button"
                    onClick={() => fetchProviderModels(selectedProvider)}
                    disabled={fetchingModels}
                    className="inline-flex items-center gap-1 text-[11px] text-[#1155CB] hover:underline"
                  >
                    <ListTree className="w-3 h-3" />
                    {fetchingModels ? 'Fetching…' : 'Fetch Live Models'}
                  </button>
                )}
              </div>

              {combinedProviderModels.length > 0 && (
                <select
                  value={combinedProviderModels.includes(providerModel) ? providerModel : ''}
                  onChange={(e) => {
                    if (e.target.value) {
                      setProviderModel(e.target.value);
                      onUpdateQuery?.(
                        { combo: null, provider: selectedProvider || null, model: e.target.value },
                        { replace: true },
                      );
                    }
                  }}
                  className="w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                >
                  <option value="">-- Pick preset / live model --</option>
                  {combinedProviderModels.map((m) => (
                    <option key={m} value={m}>
                      {m}
                    </option>
                  ))}
                </select>
              )}

              <input
                value={providerModel}
                onChange={(e) => {
                  setProviderModel(e.target.value);
                  onUpdateQuery?.(
                    {
                      combo: null,
                      provider: selectedProvider || null,
                      model: e.target.value.trim() || null,
                    },
                    { replace: true },
                  );
                }}
                placeholder="gpt-4o / claude-sonnet-4-20250514 / gemini-2.5-flash"
                className="w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </div>
          </div>
        )}

        <label className="block">
          <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
            Custom Model String Override (optional)
          </span>
          <input
            value={customModel}
            onChange={(e) => setCustomModel(e.target.value)}
            placeholder="e.g. openai/gpt-4o-mini or alias"
            className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>

        {groupKind === 'llm' && !isGeminiDecision && (
          <div className="grid grid-cols-2 gap-2.5">
            <label className="block">
              <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                Ingress API
              </span>
              <select
                value={format}
                onChange={(e) => { setFormat(e.target.value as ChatIngress); setResponsesChain({ scope: '', ids: [] }); }}
                disabled={sending}
                className="mt-1 w-full px-2.5 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                <option value="openai">OpenAI (/chat/completions)</option>
                <option value="responses">OpenAI Responses (stateful)</option>
                <option value="anthropic">Anthropic (/messages)</option>
              </select>
            </label>
            <label className="flex items-end pb-2 gap-2 text-xs">
              <input
                type="checkbox"
                checked={stream}
                onChange={(e) => setStream(e.target.checked)}
              />
              <span>SSE Streaming</span>
            </label>
          </div>
        )}

        {groupKind === 'llm' && !isGeminiDecision && mcpCombo?.strategy !== 'split' && (mcpServers.length > 0 || enabledMcp) && (
          <div className="space-y-1.5 text-xs">
            <label className="flex items-center gap-2">
              <input type="checkbox" checked={enabledMcp} disabled={sending}
                onChange={(event) => setMcpEnabledOverride(event.target.checked)} />
              Use MCP tools
            </label>
            {enabledMcp && (
              <select aria-label="MCP servers" multiple value={selectedMcpServers} disabled={sending}
                onChange={(event) => setMcpServerOverride(Array.from(event.target.selectedOptions, (option) => option.value))}
                className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 dark:border-slate-700 dark:bg-slate-900">
                {[...new Set([...mcpServers, ...selectedMcpServers])].sort().map((server) => <option key={server}>{server}</option>)}
              </select>
            )}
          </div>
        )}

        {groupKind === 'llm' && (
          <button
            type="button"
            onClick={() => runVerifyConnection()}
            disabled={verifying || !effectiveModel}
            className="w-full inline-flex items-center justify-center gap-2 px-3.5 py-2 rounded-lg text-xs font-semibold bg-[#00B887] hover:bg-[#009E73] text-white shadow-xs disabled:opacity-50 transition-colors"
          >
            <ShieldCheck className="w-4 h-4" />
            {verifying
              ? 'Verifying Connection…'
              : `Verify Connection (${effectiveModel || 'select target'})`}
          </button>
        )}

        <label className="block">
          <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
            Virtual Key Override (optional)
          </span>
          <input
            type="password"
            value={virtualKey}
            onChange={(e) => setVirtualKey(e.target.value)}
            placeholder="sk-og-… (uses Master Token if blank)"
            className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>

        {groupKind === 'llm' && !isGeminiDecision && (
          <>
            {format !== 'anthropic' && (
              <NativeToolsPicker
                options={format === 'responses' ? PLAYGROUND_NATIVE_TOOLS.filter((tool) => tool === 'web_search') : PLAYGROUND_NATIVE_TOOLS}
                selected={nativeTools}
                onChange={setNativeTools}
              />
            )}
            {format !== 'anthropic' && (
              <>
                <label className="block text-xs font-medium">
                  Response format
                  <select
                    value={structuredFormat}
                    onChange={(e) => setStructuredFormat(e.target.value)}
                    className="mt-1 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 dark:border-slate-700 dark:bg-slate-900"
                  >
                    <option value="text">Text</option>
                    <option value="json_object">JSON object</option>
                    <option value="json_schema">JSON Schema</option>
                  </select>
                </label>
                {structuredFormat === 'json_schema' && (
                  <label className="block text-xs font-medium">
                    JSON Schema
                    <textarea
                      value={schemaText}
                      onChange={(e) => setSchemaText(e.target.value)}
                      rows={6}
                      className="mt-1 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono dark:border-slate-700 dark:bg-slate-900"
                    />
                  </label>
                )}
              </>
            )}
            <div className="grid grid-cols-2 gap-2.5">
              <label className="block">
                <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                  Temperature ({temperature})
                </span>
                <input
                  type="range"
                  min={0}
                  max={2}
                  step={0.1}
                  value={temperature}
                  onChange={(e) => setTemperature(Number(e.target.value))}
                  className="mt-2 w-full"
                />
              </label>
              <label className="block">
                <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                  Max Tokens
                </span>
                <input
                  type="number"
                  min={1}
                  placeholder="No limit"
                  value={maxTokens ?? ''}
                  onChange={(e) => setMaxTokens(Number(e.target.value) > 0 ? Number(e.target.value) : null)}
                  className="mt-1 w-full px-2.5 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>

            <label className="block">
              <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                System Prompt
              </span>
              <textarea
                rows={2}
                value={systemPrompt}
                onChange={(e) => setSystemPrompt(e.target.value)}
                className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          </>
        )}
      </div>

      {/* Right Interactive Workspace Column */}
      <div className="lg:col-span-8 space-y-4">
        {groupKind === 'llm' && (
          <div className="inline-flex rounded-xl border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] p-1 gap-1 text-xs">
            {(
              [
                ['chat', 'Chat & Multimodal (Image/Audio)'],
                ['embeddings', 'Embeddings'],
                ['compare', 'Compare Models'],
              ] as const
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                onClick={() => {
                  setPlayTab(id);
                  onUpdateQuery?.({ mode: playModeToQuery(id) }, { replace: false });
                }}
                className={`px-3 py-1.5 rounded-lg font-medium transition-colors ${
                  effectivePlayTab === id
                    ? 'bg-[#1155CB] text-white shadow-xs'
                    : 'text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-slate-800'
                }`}
              >
                {label}
              </button>
            ))}
          </div>
        )}

        {verifyResult && (
          <div
            className={`rounded-xl border p-4 space-y-2.5 ${
              verifyResult.ok
                ? 'bg-emerald-50/70 border-emerald-200 dark:bg-emerald-950/30 dark:border-emerald-800/80'
                : 'bg-red-50/70 border-red-200 dark:bg-red-950/30 dark:border-red-800/80'
            }`}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                {verifyResult.ok ? (
                  <CheckCircle2 className="w-4 h-4 text-emerald-600 dark:text-emerald-400" />
                ) : (
                  <XCircle className="w-4 h-4 text-red-600 dark:text-red-400" />
                )}
                <span className="text-xs font-semibold">
                  {verifyResult.ok ? 'Connection Verified' : 'Connection Verification Failed'}
                </span>
                <span className="font-mono text-xs text-slate-500">{verifyResult.targetLabel}</span>
              </div>
              <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
                <Badge tone={verifyResult.ok ? 'emerald' : 'red'}>
                  HTTP {verifyResult.status || 'ERR'}
                </Badge>
                {verifyResult.provider && (
                  <Badge tone="blue">
                    {verifyResult.provider}/{verifyResult.model}
                  </Badge>
                )}
                {verifyResult.keyLabel && (
                  <Badge tone="purple">key: {verifyResult.keyLabel}</Badge>
                )}
                {verifyResult.fallbacks && Number(verifyResult.fallbacks) > 0 && (
                  <Badge tone="amber">fallbacks: {verifyResult.fallbacks}</Badge>
                )}
                {verifyResult.autoRouting && <Badge tone="cyan">Routing: {verifyResult.autoRouting}</Badge>}
                <Badge tone="neutral">{verifyResult.latencyMs.toFixed(0)} ms</Badge>
                {verifyResult.usage && (
                  <Badge tone="cyan">{verifyResult.usage.total_tokens} tok</Badge>
                )}
              </div>
            </div>

            <div className="text-xs bg-white/80 dark:bg-slate-900/80 rounded-lg p-2.5 border border-slate-200/70 dark:border-slate-800 font-mono whitespace-pre-wrap break-words max-h-28 overflow-auto">
              {verifyResult.replyText || '(empty response)'}
            </div>

            <div className="flex items-center justify-between text-[11px] text-slate-500">
              <span>
                {verifyResult.requestId ? `req: ${verifyResult.requestId}` : ''}
                {verifyResult.usage
                  ? ` · in ${verifyResult.usage.prompt_tokens} / out ${verifyResult.usage.completion_tokens}`
                  : ''}
              </span>
              <button
                type="button"
                onClick={() => setShowRawVerify((v) => !v)}
                className="inline-flex items-center gap-1 text-[#1155CB] dark:text-blue-400 hover:underline"
              >
                {showRawVerify ? (
                  <>
                    Hide Raw JSON <ChevronUp className="w-3 h-3" />
                  </>
                ) : (
                  <>
                    Show Raw JSON <ChevronDown className="w-3 h-3" />
                  </>
                )}
              </button>
            </div>

            {showRawVerify && (
              <pre className="p-2.5 rounded-lg bg-slate-950 text-slate-100 text-[11px] font-mono overflow-x-auto max-h-56">
                {verifyResult.rawPayload}
              </pre>
            )}
          </div>
        )}

        {effectivePlayTab === 'compare' && (
          <ModelComparePanel
            llmPrefix={basePath}
            format={format}
            temperature={temperature}
            maxTokens={maxTokens}
            systemPrompt={systemPrompt}
            targetOptions={compareTargetOptions}
            currentTarget={effectiveModel}
            buildHeaders={buildRequestHeaders}
            onToast={onToast}
          />
        )}

        {effectivePlayTab === 'embeddings' && (
          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3 text-xs">
            <div className="flex items-center justify-between">
              <span className="font-semibold">
                POST {basePath}/embeddings — Batch Vectors &amp; Dimensions
              </span>
              {effectiveModel && <Badge tone="blue">{effectiveModel}</Badge>}
            </div>
            <textarea
              rows={4}
              value={embedLines}
              onChange={(e) => setEmbedLines(e.target.value)}
              placeholder="One text input per line…"
              className="w-full px-3 py-2 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
            <div className="flex items-center gap-3">
              <input
                type="number"
                value={embedDims}
                onChange={(e) => setEmbedDims(e.target.value)}
                placeholder="Optional dimensions (e.g. 512)"
                className="w-56 px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
              <button
                type="button"
                onClick={runEmbeddingsTest}
                disabled={sending || !effectiveModel}
                className="px-4 py-1.5 rounded-lg bg-[#1155CB] text-white font-medium disabled:opacity-50"
              >
                {sending ? 'Embedding…' : 'Generate Embeddings'}
              </button>
            </div>
            {embedResult && (
              <div className="p-3 rounded-lg border border-slate-200 dark:border-slate-700 space-y-2">
                <div className="flex items-center gap-2 flex-wrap">
                  <Badge tone={embedResult.ok ? 'emerald' : 'red'}>HTTP {embedResult.status}</Badge>
                  {embedResult.provider && (
                    <Badge tone="blue">
                      {embedResult.provider}/{embedResult.model}
                    </Badge>
                  )}
                  <Badge tone="neutral">{embedResult.vectors.length} vector(s)</Badge>
                  {embedResult.vectors[0] && (
                    <Badge tone="purple">{embedResult.vectors[0].length} dims</Badge>
                  )}
                  <Badge tone="neutral">{embedResult.latencyMs.toFixed(0)} ms</Badge>
                </div>
                {embedResult.vectors.length >= 2 &&
                  embedResult.vectors[0].length === embedResult.vectors[1].length && (
                    <div className="text-[11px] text-slate-500">
                      Cosine similarity (line 1 vs line 2):{' '}
                      <span className="font-mono font-semibold text-slate-800 dark:text-slate-200">
                        {cosineSim(embedResult.vectors[0], embedResult.vectors[1]).toFixed(4)}
                      </span>
                    </div>
                  )}
                <pre className="p-2.5 rounded bg-slate-950 text-slate-100 text-[11px] font-mono overflow-x-auto max-h-56">
                  {embedResult.raw.slice(0, 4000)}
                </pre>
              </div>
            )}
          </div>
        )}

        {effectivePlayTab === 'chat' && (
          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 flex flex-col min-h-[500px] max-h-[72vh]">
            <div className="px-4 py-3 border-b border-slate-200 dark:border-slate-800 flex flex-wrap items-center justify-between gap-2">
              <div className="text-xs text-slate-500 flex items-center gap-2 flex-wrap">
                <span>
                  Endpoint:{' '}
                  <code className="font-mono text-slate-800 dark:text-slate-200">
                    POST {resolvePlaygroundEndpoint('llm', basePath, format)}
                  </code>
                </span>
                {effectiveModel && <Badge tone="blue">model: {effectiveModel}</Badge>}
              </div>
              <button
                disabled={sending}
                onClick={() => {
                  setMessages([]);
                  setResponsesChain({ scope: '', ids: [] });
                  setMcpSteps([]);
                  setMcpTrace(undefined);
                  setTelemetry(null);
                  setVerifyResult(null);
                }}
                className="inline-flex items-center gap-1 px-2 py-1 rounded text-xs text-slate-500 hover:text-red-600"
              >
                <Trash2 className="w-3.5 h-3.5" /> Clear
              </button>
            </div>

            {format === 'responses' && chainIds.length > 0 && (
              <details className="px-4 py-2 border-b border-slate-200 dark:border-slate-800 text-xs">
                <summary className="cursor-pointer">Response IDs ({chainIds.length})</summary>
                <ol className="mt-2 ml-4 list-decimal break-all font-mono">
                  {chainIds.map((id) => <li key={id}>{id}</li>)}
                </ol>
              </details>
            )}
            <div className="flex-1 overflow-y-auto p-4 space-y-3">
              <McpToolTrace trace={mcpTrace} steps={mcpTrace?.steps ?? mcpSteps} />
              {messages.length === 0 ? (
                <div className="h-full flex items-center justify-center text-xs text-slate-400 text-center px-6">
                  Click <b>Verify Connection</b> to run a quick health prompt against the selected{' '}
                  {targetMode === 'provider' ? 'provider/model' : 'combo'}, or send a message below to
                  test streaming &amp; multi-turn chat.
                </div>
              ) : (
                messages.map((m, i) => (
                  <div
                    key={i}
                    className={`flex gap-3 ${m.role === 'user' ? 'justify-end' : 'justify-start'}`}
                  >
                    {m.role === 'assistant' && (
                      <div className="w-7 h-7 rounded-lg bg-[#1155CB]/10 text-[#1155CB] dark:text-blue-400 flex items-center justify-center shrink-0">
                        <Bot className="w-4 h-4" />
                      </div>
                    )}
                    <div
                      className={`max-w-[82%] px-3.5 py-2.5 rounded-xl text-xs whitespace-pre-wrap leading-relaxed ${
                        m.role === 'user'
                          ? 'bg-[#1155CB] text-white'
                          : 'bg-slate-100 dark:bg-slate-800/80 text-slate-900 dark:text-slate-100'
                      }`}
                    >
                      {m.imageDataUrl && (
                        <img
                          src={m.imageDataUrl}
                          alt="Attached"
                          className="mb-2 max-h-40 rounded-lg border border-white/20 object-contain"
                        />
                      )}
                      {m.audioName && (
                        <div className="mb-1.5 text-[11px] opacity-90 flex items-center gap-1 font-mono">
                          <Mic className="w-3 h-3" /> {m.audioName} ({m.audioFormat})
                        </div>
                      )}
                      {m.content || (sending && i === messages.length - 1 ? 'Thinking…' : '')}
                      {!!m.citations?.length && (
                        <ul className="mt-2 space-y-1 text-xs">
                          {m.citations.map((citation) => (
                            <li key={citation.url}>
                              <a
                                href={citation.url}
                                target="_blank"
                                rel="noreferrer"
                                className="text-blue-700 underline dark:text-blue-300"
                              >
                                {citation.title}
                              </a>
                            </li>
                          ))}
                        </ul>
                      )}
                      {m.split && <SplitStages report={m.split} />}
                    </div>
                    {m.role === 'user' && (
                      <div className="w-7 h-7 rounded-lg bg-slate-200 dark:bg-slate-700 flex items-center justify-center shrink-0">
                        <User className="w-4 h-4" />
                      </div>
                    )}
                  </div>
                ))
              )}
            </div>

            {telemetry && (
              <div className="px-4 py-2 border-t border-slate-100 dark:border-slate-800 bg-slate-50 dark:bg-slate-900/50 flex flex-wrap items-center gap-2 text-[11px] text-slate-500">
                <Badge tone={telemetry.status < 400 ? 'emerald' : 'red'}>
                  HTTP {telemetry.status}
                </Badge>
                {telemetry.jsonGuard && (
                  <Badge tone={telemetry.jsonGuard === 'failed' ? 'red' : telemetry.jsonGuard === 'repaired' ? 'amber' : 'emerald'}>
                    JSON Guard: {telemetry.jsonGuard}
                  </Badge>
                )}
                {!!telemetry.jsonGuardErrors?.length && (
                  <ul className="w-full list-disc pl-4 text-red-700 dark:text-red-300">
                    {telemetry.jsonGuardErrors.map((error, index) => <li key={index}>{error}</li>)}
                  </ul>
                )}
                {telemetry.provider && (
                  <Badge tone="blue">
                    {telemetry.provider}/{telemetry.model}
                  </Badge>
                )}
                {telemetry.keyLabel && <Badge tone="purple">key: {telemetry.keyLabel}</Badge>}
                {telemetry.fallbacks && Number(telemetry.fallbacks) > 0 && (
                  <Badge tone="amber">fallbacks: {telemetry.fallbacks}</Badge>
                )}
                {telemetry.bridge && <Badge tone="cyan">bridge: {telemetry.bridge}</Badge>}
                {telemetry.autoRouting && <Badge tone="cyan">Routing: {telemetry.autoRouting}</Badge>}
                {telemetry.skippedNativeTools && (
                  <Badge tone="amber">Native tools skipped: {telemetry.skippedNativeTools}</Badge>
                )}
                <span>Latency: {telemetry.latencyMs.toFixed(0)} ms</span>
                {telemetry.ttftMs !== undefined && <span>TTFT: {telemetry.ttftMs.toFixed(0)} ms</span>}
                {telemetry.usage?.total_tokens !== undefined && (
                  <span>
                    Tokens: {telemetry.usage.total_tokens} ({telemetry.usage.prompt_tokens || 0} in /{' '}
                    {telemetry.usage.completion_tokens || 0} out)
                  </span>
                )}
              </div>
            )}

            {(pendingImageUrl || pendingAudio) && (
              <div className="px-3 pt-2 border-t border-slate-100 dark:border-slate-800 flex items-center gap-3 flex-wrap text-xs">
                {pendingImageUrl && (
                  <div className="relative inline-flex items-center gap-1.5 p-1 rounded border border-slate-200 dark:border-slate-700">
                    <img src={pendingImageUrl} alt="Preview" className="h-10 w-10 object-cover rounded" />
                    <button
                      type="button"
                      onClick={() => setPendingImageUrl(null)}
                      className="text-slate-400 hover:text-red-500"
                    >
                      <X className="w-3.5 h-3.5" />
                    </button>
                  </div>
                )}
                {pendingAudio && (
                  <div className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-cyan-50 dark:bg-cyan-950/40 border border-cyan-200 dark:border-cyan-800 text-cyan-800 dark:text-cyan-200">
                    <Mic className="w-3.5 h-3.5" />
                    <span className="font-mono text-[11px]">{pendingAudio.name}</span>
                    <button
                      type="button"
                      onClick={() => setPendingAudio(null)}
                      className="hover:text-red-500"
                    >
                      <X className="w-3.5 h-3.5" />
                    </button>
                  </div>
                )}
              </div>
            )}

            <div className="p-3 border-t border-slate-200 dark:border-slate-800 flex gap-2 items-center">
              <label
                title="Attach image"
                className="p-2 rounded-lg border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] cursor-pointer text-slate-500"
              >
                <ImagePlus className="w-4 h-4" />
                <input
                  type="file"
                  accept="image/*"
                  className="hidden"
                  onChange={(e) => onPickImage(e.target.files?.[0])}
                />
              </label>
              <label
                title="Attach audio"
                className="p-2 rounded-lg border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] cursor-pointer text-slate-500"
              >
                <Mic className="w-4 h-4" />
                <input
                  type="file"
                  accept="audio/*"
                  className="hidden"
                  onChange={(e) => onPickAudio(e.target.files?.[0])}
                />
              </label>
              <input
                value={input}
                onChange={(e) => setInput(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !e.shiftKey) {
                    e.preventDefault();
                    sendMessage();
                  }
                }}
                placeholder={`Send text, image, or audio to ${effectiveModel || 'selected target'}…`}
                className="flex-1 px-3 py-2 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
              <button
                onClick={sendMessage}
                disabled={sending}
                className="inline-flex items-center gap-1.5 px-4 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white disabled:opacity-50"
              >
                <Send className="w-3.5 h-3.5" />
                {sending ? 'Sending…' : 'Send'}
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}

function cosineSim(a: number[], b: number[]): number {
  let dot = 0;
  let na = 0;
  let nb = 0;
  for (let i = 0; i < a.length; i++) {
    dot += a[i] * b[i];
    na += a[i] * a[i];
    nb += b[i] * b[i];
  }
  const denom = Math.sqrt(na) * Math.sqrt(nb);
  return denom > 0 ? dot / denom : 0;
}
