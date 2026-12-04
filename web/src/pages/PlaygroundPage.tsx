import { useEffect, useRef, useState } from 'react';
import {
  AlertTriangle,
  ArrowRight,
  Bot,
  Braces,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  Cpu,
  ImagePlus,
  Layers,
  ListTree,
  Mic,
  Send,
  ShieldCheck,
  Sparkles,
  Trash2,
  User,
  X,
  XCircle,
} from 'lucide-react';
import { Badge, FormatBadge, StrategyBadge } from '../components/Badges';
import { ModelComparePanel } from '../components/ModelComparePanel';
import { api, getAuthHeaders } from '../lib/api';
import { playModeFromQuery, playModeToQuery, type PlayMode } from '../lib/router';
import type {
  CatalogProvider,
  GatewayConfig,
  UiStatus,
} from '../types';

const GEMINI_DECISION_MODEL = 'gemini-decision-1';

function isGeminiDecisionTarget(model: string, config: GatewayConfig | null): boolean {
  const isDecision = (id: string) => id.replace(/^models\//, '') === GEMINI_DECISION_MODEL;
  const combo = config?.llm.models.find((item) =>
    item.enabled && (item.id === model || item.aliases?.includes(model)),
  );
  if (combo) {
    return combo.targets.some((target) =>
      target.enabled && config?.llm.providers[target.provider]?.format === 'gemini'
      && isDecision(target.model),
    );
  }

  const separator = model.indexOf('/');
  if (separator < 0) return isDecision(model);
  const provider = model.slice(0, separator);
  const format = config?.llm.providers[provider]?.format;
  return (format === 'gemini' || (!format && provider === 'gemini'))
    && isDecision(model.slice(separator + 1));
}

function geminiDecisionInput(input: unknown): unknown {
  const isContent = (value: unknown) =>
    value !== null && typeof value === 'object' && 'type' in value
    && ['text', 'image', 'audio', 'video', 'document'].some((type) => value.type === type);
  if (typeof input === 'string' || isContent(input)
    || (Array.isArray(input) && input.length > 0 && input.every(isContent))) {
    return input;
  }
  return JSON.stringify(input);
}

interface ChatMsg {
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
  requestId?: string | null;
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
  ingress: 'openai' | 'anthropic' | 'gemini_decision';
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
  onUpdateQuery,
  onToast,
}: {
  draft: GatewayConfig | null;
  status: UiStatus | null;
  dirty?: boolean;
  query?: Record<string, string>;
  onUpdateQuery?: (
    patch: Record<string, string | null | undefined>,
    opts?: { replace?: boolean },
  ) => void;
  onToast: (msg: string) => void;
}) {
  const [catalog, setCatalog] = useState<CatalogProvider[]>([]);
  const [liveModels, setLiveModels] = useState<Record<string, string[]>>({});
  const [fetchingModels, setFetchingModels] = useState(false);

  const combos = draft?.llm.models.filter((m) => m.enabled) || [];
  const providerEntries = Object.entries(draft?.llm.providers || {}).sort(([a], [b]) =>
    a.localeCompare(b),
  );

  const [targetMode, setTargetMode] = useState<'combo' | 'provider'>(() => {
    if (query?.provider) return 'provider';
    if (query?.combo) return 'combo';
    return combos.length > 0 ? 'combo' : 'provider';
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

  const [format, setFormat] = useState<'openai' | 'anthropic'>('openai');
  const [stream, setStream] = useState(true);
  const [virtualKey, setVirtualKey] = useState('');
  const [systemPrompt, setSystemPrompt] = useState('You are a helpful AI assistant.');
  const [temperature, setTemperature] = useState(0.7);
  const [maxTokens, setMaxTokens] = useState(1024);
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

  // Embeddings tester state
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

  // Jev System One decision tester state
  const [jevState, setJevState] = useState(
    '{\n  "message": "I was charged twice on my card and need help urgently!",\n  "account_tier": "pro"\n}',
  );
  const [jevQuestions, setJevQuestions] = useState(
    JSON.stringify(
      {
        topic: {
          type: 'choice',
          instructions: 'Primary support category',
          criteria: {
            billing: 'Double charge, refund, invoice',
            technical: 'Bug, crash, API failure',
          },
        },
        urgency: {
          type: 'score',
          instructions: 'Customer frustration level',
          criteria: ['calm', 'annoyed', 'furious'],
        },
        escalate_human: {
          type: 'noul',
          instructions: 'Should this ticket escalate to a human immediately?',
        },
      },
      null,
      2,
    ),
  );
  const [jevResult, setJevResult] = useState<{
    ok: boolean;
    status: number;
    provider: string | null;
    model: string | null;
    latencyMs: number;
    parsed: Record<string, unknown> | null;
    raw: string;
  } | null>(null);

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

  const findCatalogForProvider = (providerKey: string): CatalogProvider | undefined => {
    const cfg = draft?.llm.providers[providerKey];
    const normUrl = cfg?.base_url.trim().replace(/\/+$/, '');
    return catalog.find(
      (c) => c.id === providerKey || (normUrl && c.base_url.replace(/\/+$/, '') === normUrl),
    );
  };

  // Keep defaults aligned when config loads (without overriding deep-linked query params)
  useEffect(() => {
    if (!query?.combo && !selectedCombo && combos.length > 0) {
      setSelectedCombo(combos[0].id);
    }
    if (!query?.provider && !selectedProvider && providerEntries.length > 0) {
      const enabledFirst = providerEntries.find(([, p]) => p.enabled)?.[0] || providerEntries[0][0];
      setSelectedProvider(enabledFirst);
    }
    if (!query?.combo && !query?.provider && combos.length === 0 && providerEntries.length > 0) {
      setTargetMode('provider');
    }
  }, [combos.length, providerEntries.length, query?.combo, query?.provider]);

  // Auto-fill default model when provider changes (unless explicitly set)
  useEffect(() => {
    if (targetMode === 'provider' && selectedProvider && !providerModel) {
      const cat = findCatalogForProvider(selectedProvider);
      if (cat?.models[0]?.id) {
        setProviderModel(cat.models[0].id);
      }
    }
  }, [selectedProvider, catalog.length, targetMode]);

  // Sync state from URL query params (deep links & Back/Forward)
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

  const isGeminiDecision = isGeminiDecisionTarget(effectiveModel, draft);
  // The compare tab picks its own targets, so the left-panel target must not force 'jev'.
  const activeTab = isGeminiDecision && playTab !== 'compare' ? 'jev' : playTab;

  const compareTargetOptions = Array.from(
    new Set([
      ...combos.flatMap((c) => [c.id, ...(c.aliases || [])]),
      ...combos.flatMap((c) => c.targets.map((t) => `${t.provider}/${t.model}`)),
    ]),
  );

  const activeComboObj = combos.find((c) => c.id === (selectedCombo || combos[0]?.id));
  const activeProviderCfg = selectedProvider ? draft?.llm.providers[selectedProvider] : undefined;
  const activeCatalogProvider = selectedProvider ? findCatalogForProvider(selectedProvider) : undefined;
  const presetModels = activeCatalogProvider?.models.map((m) => m.id) || [];
  const discoveredModels = selectedProvider ? liveModels[selectedProvider] || [] : [];
  const combinedProviderModels = Array.from(new Set([...presetModels, ...discoveredModels]));

  const llmPrefix = (draft?.llm.path_prefix || status?.llm.path_prefix || '/v1').replace(
    /\/+$/,
    '',
  );
  const llmEnabled = draft?.llm.enabled ?? status?.llm.enabled ?? false;

  const fetchProviderModels = async (providerKey: string) => {
    if (!providerKey) return;
    setFetchingModels(true);
    try {
      const res = await api.discoverModels(providerKey);
      setLiveModels((prev) => ({ ...prev, [providerKey]: res.models }));
      if (!providerModel && res.models[0]) {
        setProviderModel(res.models[0]);
      }
      onToast(
        res.source === 'live'
          ? `Fetched ${res.models.length} live model(s) from ${providerKey}.`
          : `Loaded ${res.models.length} catalog model(s) for ${providerKey}.`,
      );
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

  const buildChatPayload = (
    modelId: string,
    useStream: boolean,
    chatMessages: ChatMsg[],
    overrideMaxTokens?: number,
    overrideSystem?: string,
  ) => {
    const sys = overrideSystem !== undefined ? overrideSystem : systemPrompt.trim();
    const maxT = overrideMaxTokens ?? maxTokens;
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
          max_tokens: maxT,
          messages: [...(sys ? [{ role: 'system', content: sys }] : []), ...encodedMsgs],
        }
      : {
          model: modelId,
          stream: useStream,
          temperature,
          max_tokens: maxT,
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

    const verifyDecision = isGeminiDecisionTarget(targetModel, draft);
    const ingress = verifyDecision ? 'gemini_decision' : format;
    setVerifying(true);
    setVerifyResult(null);
    setShowRawVerify(false);
    const t0 = performance.now();

    try {
      const url = verifyDecision
        ? `${llmPrefix}/decisions`
        : `${llmPrefix}${format === 'openai' ? '/chat/completions' : '/messages'}`;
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
        body: JSON.stringify(payload),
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
            const input = u.total_input_tokens ?? 0;
            const output = u.total_output_tokens ?? 0;
            usage = {
              prompt_tokens: input, completion_tokens: output,
              total_tokens: u.total_tokens ?? input + output,
            };
          }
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
        ok: res.ok && (!verifyDecision || Boolean((parsed?.answers as Record<string, unknown> | undefined)?.connectivity)),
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
      const res = await fetch(`${llmPrefix}/embeddings`, {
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

  const runJevTest = async () => {
    if (!effectiveModel) return onToast('Select a decision model first.');
    setSending(true);
    setJevResult(null);
    const t0 = performance.now();
    try {
      let stateVal: unknown = jevState;
      try {
        stateVal = JSON.parse(jevState);
      } catch {
        stateVal = jevState;
      }
      const questionsVal = JSON.parse(jevQuestions);
      const path = isGeminiDecision ? '/decisions' : '/jev/decide';
      const res = await fetch(`${llmPrefix}${path}`, {
        method: 'POST',
        headers: buildRequestHeaders(),
        body: JSON.stringify({
          model: effectiveModel,
          ...(isGeminiDecision ? { input: geminiDecisionInput(stateVal) } : { state: stateVal }),
          questions: questionsVal,
        }),
      });
      const raw = await res.text();
      let parsed: Record<string, unknown> | null = null;
      try {
        parsed = JSON.parse(raw) as Record<string, unknown>;
      } catch {
        parsed = null;
      }
      setJevResult({
        ok: res.ok,
        status: res.status,
        provider: res.headers.get('x-open-gateway-provider'),
        model: res.headers.get('x-open-gateway-model'),
        latencyMs: performance.now() - t0,
        parsed,
        raw,
      });
    } catch (e) {
      setJevResult({
        ok: false,
        status: 0,
        provider: null,
        model: null,
        latencyMs: performance.now() - t0,
        parsed: null,
        raw: (e as Error).message,
      });
    } finally {
      setSending(false);
    }
  };

  const sendMessage = async () => {
    const prompt = input.trim();
    if ((!prompt && !pendingImageUrl && !pendingAudio) || sending) return;
    if (!effectiveModel) {
      onToast(
        targetMode === 'provider'
          ? 'Select a provider and enter an upstream model ID first.'
          : 'Select or enter a model ID first.',
      );
      return;
    }

    const userMsg: ChatMsg = {
      role: 'user',
      content: prompt || (pendingImageUrl && pendingAudio ? 'Analyze image and audio.' : pendingImageUrl ? 'Describe this image.' : 'Transcribe and respond to this audio.'),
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
      const url =
        format === 'openai' ? `${llmPrefix}/chat/completions` : `${llmPrefix}/messages`;
      const body = buildChatPayload(effectiveModel, stream, nextHistory);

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
        requestId: res.headers.get('x-open-gateway-request-id'),
        latencyMs: 0,
        status: res.status,
      };

      if (!res.ok) {
        const errText = await res.text();
        setMessages((prev) => {
          const copy = [...prev];
          copy[copy.length - 1] = {
            role: 'assistant',
            content: `Error HTTP ${res.status}: ${errText}`,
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

        while (true) {
          const { done, value } = await reader.read();
          if (done) break;
          buffer += decoder.decode(value, { stream: true });
          const lines = buffer.split('\n');
          buffer = lines.pop() || '';
          for (const rawLine of lines) {
            const line = rawLine.trim();
            if (!line.startsWith('data:')) continue;
            const payload = line.slice(5).trim();
            if (!payload || payload === '[DONE]') continue;
            try {
              const parsed = JSON.parse(payload);
              let piece = '';
              if (format === 'openai') {
                piece = parsed?.choices?.[0]?.delta?.content || '';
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
              if (piece) {
                if (ttftMs === undefined) ttftMs = performance.now() - t0;
                acc += piece;
                setMessages((prev) => {
                  const copy = [...prev];
                  copy[copy.length - 1] = { role: 'assistant', content: acc };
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
        const reply =
          format === 'openai'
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
          copy[copy.length - 1] = { role: 'assistant', content: reply };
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

  return (
    <div className="grid grid-cols-1 lg:grid-cols-12 gap-4">
      {/* Left Configuration Panel */}
      <div className="lg:col-span-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3.5 h-fit">
        <div className="flex items-center justify-between">
          <h2 className="text-sm font-semibold flex items-center gap-1.5">
            <Sparkles className="w-4 h-4 text-[#1155CB]" />
            Target &amp; Connection Test
          </h2>
          {!llmEnabled && <Badge tone="amber">LLM disabled</Badge>}
        </div>

        {dirty && (
          <div className="p-2.5 rounded-lg bg-amber-50 dark:bg-amber-950/40 border border-amber-200 dark:border-amber-800 text-[11px] text-amber-800 dark:text-amber-200 flex items-start gap-2">
            <AlertTriangle className="w-3.5 h-3.5 shrink-0 mt-0.5" />
            <span>
              You have unsaved config edits. Click <b>Review changes</b> below so live
              requests use your latest provider/combo changes.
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
                (nextP ? findCatalogForProvider(nextP)?.models[0]?.id || liveModels[nextP]?.[0] || '' : '');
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
                {combos.length === 0 && <option value="">(no configured combos)</option>}
                {combos.map((m) => (
                  <option key={m.id} value={m.id}>
                    {m.id} ({m.targets.length} tier{m.targets.length === 1 ? '' : 's'})
                  </option>
                ))}
              </select>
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
                      <div key={i} className="flex items-center gap-1.5 font-mono text-slate-700 dark:text-slate-300">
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
                  const nextM = cat?.models[0]?.id || liveModels[nextP]?.[0] || '';
                  setProviderModel(nextM);
                  onUpdateQuery?.(
                    { combo: null, provider: nextP || null, model: nextM || null },
                    { replace: true },
                  );
                }}
                className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                {providerEntries.length === 0 && <option value="">(no configured providers)</option>}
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
                  {activeProviderCfg.api_keys?.length > 0 && (
                    <Badge tone="blue">{activeProviderCfg.api_keys.length} keys LB</Badge>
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
                placeholder="gpt-4o / claude-sonnet-4-20250514 / qwen2.5-coder:7b"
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

        {!isGeminiDecision && <div className="grid grid-cols-2 gap-2.5">
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
              Ingress API
            </span>
            <select
              value={format}
              onChange={(e) => setFormat(e.target.value as 'openai' | 'anthropic')}
              className="mt-1 w-full px-2.5 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="openai">OpenAI (/chat/completions)</option>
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
        </div>}

        {/* 1-Click Connection Verification Button */}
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

        {!isGeminiDecision && <>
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
              value={maxTokens}
              onChange={(e) => setMaxTokens(Number(e.target.value) || 256)}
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
        </>}
      </div>

      {/* Right Interactive Workspace Column */}
      <div className="lg:col-span-8 space-y-4">
        {/* Mode Switcher: Chat Multimodal / Embeddings / Jev */}
        <div className="inline-flex rounded-xl border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] p-1 gap-1 text-xs">
          {(
            [
              ['chat', 'Chat & Multimodal (Image/Audio)'],
              ['embeddings', 'Embeddings'],
              ['jev', isGeminiDecision ? 'Gemini Decisions' : 'Structured Decision'],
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
              disabled={isGeminiDecision && id !== 'jev' && id !== 'compare'}
              className={`px-3 py-1.5 rounded-lg font-medium transition-colors disabled:cursor-not-allowed disabled:opacity-50 ${
                activeTab === id
                  ? 'bg-[#1155CB] text-white shadow-xs'
                  : 'text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-slate-800'
              }`}
            >
              {label}
            </button>
          ))}
        </div>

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

        {activeTab === 'compare' && (
          <ModelComparePanel
            llmPrefix={llmPrefix}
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

        {activeTab === 'embeddings' && (
          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3 text-xs">
            <div className="flex items-center justify-between">
              <span className="font-semibold">
                POST {llmPrefix}/embeddings — Batch Vectors &amp; Dimensions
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
                disabled={sending}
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

        {activeTab === 'jev' && (
          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3 text-xs">
            <div className="flex items-center justify-between">
              <span className="font-semibold flex items-center gap-1.5">
                <Braces className="w-4 h-4 text-[#1155CB]" />
                POST {llmPrefix}{isGeminiDecision ? '/decisions — Gemini Decisions' : '/jev/decide — Jev System One'}
              </span>
              {effectiveModel && <Badge tone="cyan">{effectiveModel}</Badge>}
            </div>
            <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
              <label className="block">
                <span className="font-medium text-slate-500">
                  {isGeminiDecision ? 'Input (Text or JSON)' : 'State (Text or JSON)'}
                </span>
                <textarea
                  rows={8}
                  value={jevState}
                  onChange={(e) => setJevState(e.target.value)}
                  className="mt-1 w-full px-2.5 py-2 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="font-medium text-slate-500">Questions (choice / score / noul)</span>
                <textarea
                  rows={8}
                  value={jevQuestions}
                  onChange={(e) => setJevQuestions(e.target.value)}
                  className="mt-1 w-full px-2.5 py-2 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>
            <button
              type="button"
              onClick={runJevTest}
              disabled={sending}
              className="px-4 py-1.5 rounded-lg bg-[#1155CB] text-white font-medium disabled:opacity-50"
            >
              {sending ? 'Deciding…' : isGeminiDecision ? 'Evaluate Gemini Decision' : 'Evaluate Jev Decision'}
            </button>
            {jevResult && (
              <div className="p-3 rounded-lg border border-slate-200 dark:border-slate-700 space-y-2">
                <div className="flex items-center gap-2 flex-wrap">
                  <Badge tone={jevResult.ok ? 'emerald' : 'red'}>HTTP {jevResult.status}</Badge>
                  {jevResult.provider && (
                    <Badge tone="blue">
                      {jevResult.provider}/{jevResult.model}
                    </Badge>
                  )}
                  {Boolean(jevResult.parsed?.emulated) && (
                    <Badge tone="amber">LLM fallback emulated</Badge>
                  )}
                  <Badge tone="neutral">{jevResult.latencyMs.toFixed(0)} ms</Badge>
                </div>
                <pre className="p-2.5 rounded bg-slate-950 text-slate-100 text-[11px] font-mono overflow-x-auto max-h-64">
                  {jevResult.parsed ? JSON.stringify(jevResult.parsed, null, 2) : jevResult.raw}
                </pre>
              </div>
            )}
          </div>
        )}

        {activeTab === 'chat' && (
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 flex flex-col min-h-[500px] max-h-[72vh]">
          <div className="px-4 py-3 border-b border-slate-200 dark:border-slate-800 flex flex-wrap items-center justify-between gap-2">
            <div className="text-xs text-slate-500 flex items-center gap-2 flex-wrap">
              <span>
                Endpoint:{' '}
                <code className="font-mono text-slate-800 dark:text-slate-200">
                  POST {llmPrefix}
                  {format === 'openai' ? '/chat/completions' : '/messages'}
                </code>
              </span>
              {effectiveModel && (
                <Badge tone="blue">model: {effectiveModel}</Badge>
              )}
            </div>
            <button
              onClick={() => {
                setMessages([]);
                setTelemetry(null);
                setVerifyResult(null);
              }}
              className="inline-flex items-center gap-1 px-2 py-1 rounded text-xs text-slate-500 hover:text-red-600"
            >
              <Trash2 className="w-3.5 h-3.5" /> Clear
            </button>
          </div>

          <div className="flex-1 overflow-y-auto p-4 space-y-3">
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
              {telemetry.provider && (
                <Badge tone="blue">
                  {telemetry.provider}/{telemetry.model}
                </Badge>
              )}
              {telemetry.keyLabel && <Badge tone="purple">key: {telemetry.keyLabel}</Badge>}
              {telemetry.fallbacks && Number(telemetry.fallbacks) > 0 && (
                <Badge tone="amber">fallbacks: {telemetry.fallbacks}</Badge>
              )}
              {telemetry.bridge && (
                <Badge tone="cyan">bridge: {telemetry.bridge}</Badge>
              )}
              {telemetry.autoRouting && <Badge tone="cyan">Routing: {telemetry.autoRouting}</Badge>}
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
