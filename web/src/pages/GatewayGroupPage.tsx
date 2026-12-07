import { McpComboFields } from '../components/McpComboFields';
import { McpUsageTrace } from '../components/McpToolTrace';
import { NativeToolsPicker } from '../components/NativeToolsPicker';
import { SplitConfigFields, SplitUsageGroup } from '../components/SplitStages';
import { groupSplitRows } from '../lib/splitLogs';
import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  ArrowDown,
  ArrowUp,
  Camera,
  Check,
  Copy,
  Edit2,
  Eye,
  EyeOff,
  GripVertical,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  Sparkles,
  Trash2,
  Wifi,
} from 'lucide-react';
import { Badge, FormatBadge, StatusCodeBadge, StrategyBadge } from '../components/Badges';
import { Drawer } from '../components/Drawer';
import { LiveLogsPanel } from '../components/LiveLogsPanel';
import { ProviderKeyDiagnostics } from '../components/ProviderKeyDiagnostics';
import { ProviderSetupWizardModal } from '../components/ProviderSetupWizardModal';
import { formatCachedAgo, useProviderModels } from '../hooks/useProviderModels';
import { api } from '../lib/api';
import {
  effectiveUrlFields,
  getMissingUrlFields,
  pickPrimaryTestModel,
  resolveTemplatedBaseUrl,
} from '../lib/providerWizard';
import {
  defaultVirtualGroup,
  ensureDefaultGatewayGroup,
  ADMIN_DISABLED_MESSAGE,
  aliasPlaceholderForKind,
  defaultCapabilityFlags,
  GATEWAY_KIND_META,
  normalizeTargetForKind,
  quickComboModelForKind,
  suggestModelsForKind,
  gatewayIcon,
  getPresetsForKind,
  isDefaultGatewayKindId,
  reorderTargetsWithPriority,
  unitCostLabelForKind,
} from '../lib/gatewayMeta';
import { parseBulkKeys } from '../lib/parseBulkKeys';
import { buildCaptureDetailHref, buildGatewayHref, buildHref, GATEWAY_TABS, isModifiedEvent, type GatewayTab } from '../lib/router';
import { CapturesPage } from './CapturesPage';
import { PlaygroundPage } from './PlaygroundPage';
import type {
  ApiKeyStrategy,
  CatalogProvider,
  ComboAutoConfig,
  ComboAutoMode,
  DecisionRerankConfig,
  GatewayComboConfig,
  ResponseCacheConfig,
  GatewayConfig,
  GatewayGroupConfig,
  GatewayKind,
  GatewayProviderConfig,
  GatewayProviderFormat,
  GatewayTargetConfig,
  LlmRoutingStrategy,
  NativeToolCapabilities,
  ComboSplitConfig,
  ProviderAttempt,
  ProviderKeyHealthSnapshot,
  ProviderTestResult,
  TargetHealthSnapshot,
  UiStatus,
  UsageLogRow,
} from '../types';

const DEFAULT_DECISION_RERANK: DecisionRerankConfig = {
  mode: 'binary',
  isolation: 'per_document',
  concurrency: 8,
  max_documents: 1000,
  max_doc_chars: 8000,
  batch_max_questions: 32,
  batch_max_chars: 48000,
  instructions: 'Is this document relevant and useful for answering the query?',
  levels: ['Irrelevant', 'Related but does not answer', 'Partially answers', 'Fully answers'],
};

type CredMode = 'single' | 'multi' | 'pool' | 'oauth';

function effectiveGroupPath(id: string, group: GatewayGroupConfig): string {
  const raw = (group.path || `/${id}/v1`).trim();
  return raw === '/' ? '' : raw.replace(/\/+$/, '');
}

function defaultFormatForKind(kind: GatewayKind): GatewayProviderFormat {
  return GATEWAY_KIND_META[kind].validFormats[0];
}

function emptyProvider(kind: GatewayKind): GatewayProviderConfig {
  return {
    format: defaultFormatForKind(kind),
    base_url: '',
    api_key: null,
    api_keys: [],
    key_strategy: 'round_robin',
    api_key_pool: null,
    auth_header: null,
    auth_prefix: null,
    headers: {},
    timeout_seconds: null,
    description: null,
    enabled: true,
  };
}

function emptyTarget(provider: string, kind: GatewayKind, priority = 1): GatewayTargetConfig {
  return {
    provider,
    model: '',
    priority,
    weight: 1,
    input_cost_per_million: 0,
    output_cost_per_million: 0,
    unit_cost: null,
    ...defaultCapabilityFlags(kind),
    enabled: true,
  };
}

const DEFAULT_RESPONSE_CACHE: ResponseCacheConfig = {
  enabled: false, ttl_secs: 3600, semantic: false, similarity_threshold: 0.95,
  max_entries: 5000, allow_nonzero_temperature: false,
};

function emptyCombo(defaultProvider: string, kind: GatewayKind): GatewayComboConfig {
  return {
    id: '',
    aliases: [],
    strategy: 'priority',
    targets: defaultProvider ? [emptyTarget(defaultProvider, kind, 1)] : [],
    cooldown_seconds: null,
    max_retries: null,
    description: null,
    enabled: true,
  };
}

const GEMINI_CLI_BASE_URL = 'https://cloudcode-pa.googleapis.com/v1internal';
export function GatewayGroupPage({
  gatewayId,
  activeTab,
  draft,
  status,
  dirty = false,
  query,
  healthSnapshots,
  onSelectGateway,
  onSelectTab,
  onEditIdChange,
  onChangeDraft,
  onOpenAutoLogs,
  onOpenCapture,
  onToast,
}: {
  gatewayId?: string;
  activeTab: GatewayTab;
  draft: GatewayConfig | null;
  status: UiStatus | null;
  dirty?: boolean;
  query: Record<string, string>;
  healthSnapshots: TargetHealthSnapshot[];
  onSelectGateway: (id: string, tab?: GatewayTab) => void;
  onSelectTab: (tab: GatewayTab) => void;
  onEditIdChange: (id: string | null) => void;
  onChangeDraft: (updater: (d: GatewayConfig) => void) => void;
  onOpenAutoLogs?: () => void;
  onOpenCapture?: (id: string) => void;
  onToast: (msg: string) => void;
}) {
  const gatewayIds = useMemo(() => Object.keys(draft?.gateways || {}), [draft?.gateways]);
  const [nativeTools, setNativeTools] = useState<NativeToolCapabilities>();
  useEffect(() => {
    api.getNativeToolCapabilities().then(setNativeTools).catch(() => undefined);
  }, []);

  useEffect(() => {
    if (!gatewayId && gatewayIds.length > 0) {
      onSelectGateway(gatewayIds[0], activeTab);
    }
  }, [gatewayId, gatewayIds, activeTab, onSelectGateway]);

  if (!draft) {
    return (
      <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-sm text-slate-500">
        {ADMIN_DISABLED_MESSAGE}
      </div>
    );
  }

  const activeGatewayId = gatewayId || gatewayIds[0] || 'llm';
  const storedGroup = draft.gateways?.[activeGatewayId];
  const virtualKind = isDefaultGatewayKindId(activeGatewayId) ? activeGatewayId : null;
  const hasExistingDefaultForVirtual = virtualKind
    ? Object.values(draft.gateways || {}).some((g) => g.kind === virtualKind && g.default)
    : false;
  const group: GatewayGroupConfig | undefined =
    storedGroup || (virtualKind ? defaultVirtualGroup(virtualKind, hasExistingDefaultForVirtual) : undefined);
  const isVirtualUnconfigured = !storedGroup && !!group;

  if (!group) {
    return (
      <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center space-y-2">
        <div className="text-sm font-semibold">
          {gatewayId ? `Gateway group "${gatewayId}" not found` : 'No gateway groups configured'}
        </div>
        {gatewayIds.length > 0 && (
          <div className="flex flex-wrap justify-center gap-2 pt-2">
            {gatewayIds.map((id) => (
              <button
                key={id}
                onClick={() => onSelectGateway(id, 'overview')}
                className="px-3 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
              >
                Open {id}
              </button>
            ))}
          </div>
        )}
      </div>
    );
  }

  const resolvedGatewayId = activeGatewayId;
  const meta = GATEWAY_KIND_META[group.kind];
  const Icon = gatewayIcon(group.kind);
  const gwStatus = status?.gateways?.find((g) => g.id === resolvedGatewayId);
  const basePath = effectiveGroupPath(resolvedGatewayId, group);

  const updateGroup = (fn: (g: GatewayGroupConfig) => void) => {
    onChangeDraft((d) => {
      const g = ensureDefaultGatewayGroup(d, resolvedGatewayId, group.kind);
      fn(g);
    });
  };

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <div className="w-10 h-10 rounded-xl bg-[#1155CB]/10 text-[#1155CB] dark:text-blue-400 flex items-center justify-center shrink-0">
            <Icon className="w-5 h-5" />
          </div>
          <div>
            <div className="flex flex-wrap items-center gap-2">
              <h2 className="text-lg font-bold tracking-tight">{resolvedGatewayId}</h2>
              <Badge tone="blue">{meta.shortLabel}</Badge>
              {isVirtualUnconfigured ? (
                <Badge tone="neutral">not set up yet</Badge>
              ) : (
                <Badge tone={group.enabled ? 'emerald' : 'neutral'}>
                  {group.enabled ? 'enabled' : 'disabled'}
                </Badge>
              )}
              {group.default && <Badge tone="purple">default /v1</Badge>}
            </div>
            <p className="text-xs text-slate-500 font-mono">
              {basePath || '/'} · {Object.keys(group.providers).length} provider(s) ·{' '}
              {group.combos.length} combo(s)
            </p>
          </div>
        </div>

        <div className="inline-flex flex-wrap rounded-xl border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] p-1 gap-1 text-xs">
          {GATEWAY_TABS.map((t) => {
            const active = activeTab === t;
            const href = buildGatewayHref(resolvedGatewayId, t);
            return (
              <a
                key={t}
                href={href}
                aria-current={active ? 'page' : undefined}
                onMouseDown={(e) => e.preventDefault()}
                onClick={(e) => {
                  if (isModifiedEvent(e)) return;
                  e.preventDefault();
                  e.currentTarget.blur();
                  onSelectTab(t);
                }}
                className={`px-3 py-1.5 rounded-lg font-medium capitalize focus:outline-none focus-visible:ring-2 focus-visible:ring-[#1155CB]/40 ${
                  active
                    ? 'bg-[#1155CB] text-white shadow-xs'
                    : 'text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-slate-800'
                }`}
              >
                {t}
              </a>
            );
          })}
        </div>
      </div>

      {activeTab === 'overview' && (
        <GroupOverviewTab
          gatewayId={resolvedGatewayId}
          group={group}
          draft={draft}
          basePath={basePath}
          isVirtualUnconfigured={isVirtualUnconfigured}
          requests24h={gwStatus?.requests_24h ?? 0}
          errors24h={gwStatus?.errors_24h ?? 0}
          onSelectTab={onSelectTab}
          onUpdateGroup={updateGroup}
          onDeleteGroup={
            isVirtualUnconfigured
              ? undefined
              : () => {
                  onChangeDraft((d) => {
                    if (d.gateways) delete d.gateways[resolvedGatewayId];
                  });
                  const remaining = gatewayIds.filter((x) => x !== resolvedGatewayId);
                  if (remaining.length > 0) onSelectGateway(remaining[0], 'overview');
                  onToast(`Removed gateway group "${resolvedGatewayId}" from draft.`);
                }
          }
        />
      )}

      {activeTab === 'providers' && (
        <GroupProvidersTab
          nativeTools={nativeTools}
          gatewayId={resolvedGatewayId}
          group={group}
          draft={draft}
          editId={query.edit || null}
          onEditIdChange={onEditIdChange}
          onUpdateGroup={updateGroup}
          onChangeDraft={onChangeDraft}
          onToast={onToast}
        />
      )}

      {activeTab === 'combos' && (
        <GroupCombosTab
          nativeTools={nativeTools}
          gatewayId={resolvedGatewayId}
          group={group}
          draft={draft}
          editId={query.edit || null}
          strategyFilterInit={query.strategy || 'all'}
          healthSnapshots={healthSnapshots}
          onEditIdChange={onEditIdChange}
          onUpdateGroup={updateGroup}
          onTestCombo={() => onSelectGateway(resolvedGatewayId, 'playground')}
          onOpenAutoLogs={onOpenAutoLogs}
          onToast={onToast}
        />
      )}

      {activeTab === 'playground' && (
        <PlaygroundPage
          draft={draft}
          status={status}
          dirty={dirty}
          lockedGatewayId={resolvedGatewayId}
          onNavigateToCombos={() => onSelectGateway(resolvedGatewayId, 'combos')}
          onToast={onToast}
        />
      )}

      {activeTab === 'logs' && (
        <GroupLogsTab gatewayId={resolvedGatewayId} onToast={onToast} />
      )}

      {activeTab === 'captures' && (
        <CapturesPage
          draft={draft}
          gatewayFilter={resolvedGatewayId}
          onOpenCapture={(id) => {
            if (onOpenCapture) {
              onOpenCapture(id);
            } else {
              window.history.pushState(null, '', buildCaptureDetailHref(id));
              window.dispatchEvent(new PopStateEvent('popstate'));
            }
          }}
          onToast={onToast}
        />
      )}
    </div>
  );
}

function ProviderModelCountBadge({
  gatewayId,
  provider,
}: {
  gatewayId: string;
  provider: string;
}) {
  const { models, fetchedAt, stale, loading, refresh } = useProviderModels(gatewayId, provider);
  if (!loading && fetchedAt === 0 && models.length === 0) {
    return (
      <span className="inline-flex items-center gap-1.5">
        <Badge tone="neutral">Not fetched</Badge>
        <button
          type="button"
          onClick={() => refresh()}
          title="Fetch models from provider"
          className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded border border-slate-200 dark:border-slate-700 text-[11px] font-medium text-slate-600 dark:text-slate-300 hover:border-[#1155CB] hover:text-[#1155CB]"
        >
          <RefreshCw className="w-2.5 h-2.5" />
          Fetch
        </button>
      </span>
    );
  }
  return (
    <span className="inline-flex items-center gap-1">
      <Badge tone={stale ? 'amber' : 'cyan'}>
        {models.length} models · {formatCachedAgo(fetchedAt)}
      </Badge>
      <button
        type="button"
        onClick={() => refresh()}
        title="Refresh cached model list"
        className="p-0.5 text-slate-400 hover:text-[#1155CB]"
      >
        <RefreshCw className={`w-3 h-3 ${loading ? 'animate-spin' : ''}`} />
      </button>
    </span>
  );
}

function TargetModelInput({
  gatewayId,
  kind,
  provider,
  providerConfig,
  catalog,
  datalistId,
  value,
  onChange,
  onApplyCost,
  decisionCombos,
}: {
  gatewayId: string;
  kind: GatewayKind;
  provider: string;
  providerConfig?: GatewayProviderConfig;
  catalog: CatalogProvider[];
  datalistId: string;
  value: string;
  onChange: (model: string) => void;
  onApplyCost?: (inputPerM: number, outputPerM: number) => void;
  decisionCombos?: string[];
}) {
  const { models: cachedModels, metadata, fetchedAt, stale } = useProviderModels(
    gatewayId,
    provider,
  );
  const [catalogOpen, setCatalogOpen] = useState(false);
  const [fetching, setFetching] = useState(false);
  const [fetchErr, setFetchErr] = useState<string | null>(null);
  const [discoveredModels, setDiscoveredModels] = useState<string[]>([]);

  const suggestions = useMemo(
    () =>
      suggestModelsForKind(
        catalog,
        kind,
        provider,
        providerConfig?.base_url,
        [...discoveredModels, ...cachedModels],
        providerConfig?.format,
      ),
    [
      catalog,
      kind,
      provider,
      providerConfig?.base_url,
      providerConfig?.format,
      discoveredModels,
      cachedModels,
    ],
  );

  const rootRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!catalogOpen) return;
    const closeOutside = (e: Event) => {
      if (!rootRef.current?.contains(e.target as Node)) setCatalogOpen(false);
    };
    const closeOnEscape = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setCatalogOpen(false);
    };
    document.addEventListener('mousedown', closeOutside);
    document.addEventListener('focusin', closeOutside);
    document.addEventListener('keydown', closeOnEscape);
    return () => {
      document.removeEventListener('mousedown', closeOutside);
      document.removeEventListener('focusin', closeOutside);
      document.removeEventListener('keydown', closeOnEscape);
    };
  }, [catalogOpen]);

  const catalogModelMap = useMemo(() => {
    const map = new Map<string, { name: string; inCost: number; outCost: number; ctx: number }>();
    for (const catProv of suggestions.providers) {
      for (const m of catProv.models) {
        if (!map.has(m.id)) {
          map.set(m.id, {
            name: m.name,
            inCost: m.input_cost_per_million,
            outCost: m.output_cost_per_million,
            ctx: m.context_window,
          });
        }
      }
    }
    return map;
  }, [suggestions]);

  const combinedModels =
    providerConfig?.format === 'decision' && decisionCombos && decisionCombos.length > 0
      ? decisionCombos
      : suggestions.ids;

  const pickModel = (nextId: string) => {
    onChange(nextId);
    const cachedMeta = metadata[nextId];
    const catMeta = catalogModelMap.get(nextId);
    if (onApplyCost) {
      if (cachedMeta?.input_cost_per_million != null) {
        onApplyCost(cachedMeta.input_cost_per_million, cachedMeta.output_cost_per_million || 0);
      } else if (catMeta && (catMeta.inCost > 0 || catMeta.outCost > 0)) {
        onApplyCost(catMeta.inCost, catMeta.outCost);
      }
    }
  };

  const runFetch = async () => {
    if (!provider) return;
    setFetching(true);
    setFetchErr(null);
    try {
      const res = await api.discoverGatewayModels(gatewayId, provider, providerConfig);
      if (res.models.length > 0) {
        setDiscoveredModels(res.models);
      }
      if (res.error && res.source === 'catalog') {
        setFetchErr(res.error);
      }
    } catch (e) {
      setFetchErr((e as Error).message);
    } finally {
      setFetching(false);
    }
  };

  const meta = metadata[value];
  const catMeta = catalogModelMap.get(value);
  const effectiveInCost = meta?.input_cost_per_million ?? catMeta?.inCost;
  const effectiveOutCost = meta?.output_cost_per_million ?? catMeta?.outCost;

  return (
    <div ref={rootRef} className="space-y-1 min-w-0">
      <div className="flex gap-1 relative">
        <input
          list={datalistId}
          value={value}
          onChange={(e) => pickModel(e.target.value)}
          placeholder="upstream model ID"
          className="flex-1 min-w-0 px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
        />
        <datalist id={datalistId}>
          {combinedModels.map((m) => (
            <option key={m} value={m} />
          ))}
        </datalist>
        <button
          type="button"
          onClick={() => setCatalogOpen((o) => !o)}
          title="Pick model from catalog & cached list"
          className="px-2 py-1 rounded border border-slate-200 dark:border-slate-700 text-[10px] text-slate-600 dark:text-slate-300 hover:border-[#1155CB] shrink-0"
        >
          Catalog ({combinedModels.length})
        </button>
        <button
          type="button"
          title={`Refresh from upstream (${formatCachedAgo(fetchedAt)})`}
          onClick={runFetch}
          disabled={fetching || !provider}
          className="inline-flex items-center gap-1 px-2 py-1 rounded border border-slate-200 dark:border-slate-700 text-[10px] text-slate-500 hover:border-[#1155CB] shrink-0 disabled:opacity-40"
        >
          <RefreshCw className={`w-3 h-3 ${fetching ? 'animate-spin' : ''}`} />
          <span>Fetch</span>
        </button>
        {catalogOpen && (
          <div className="absolute left-0 right-0 top-full mt-1 z-20 max-h-48 overflow-y-auto rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-900 shadow-lg divide-y divide-slate-100 dark:divide-slate-800">
            {combinedModels.length === 0 ? (
              <div className="p-2.5 text-[11px] text-slate-500">
                No catalog models for this provider. Click <b>Fetch</b> or type a model ID.
              </div>
            ) : (
              combinedModels.map((mId) => {
                const info = catalogModelMap.get(mId);
                const cm = metadata[mId];
                const inC = cm?.input_cost_per_million ?? info?.inCost;
                const outC = cm?.output_cost_per_million ?? info?.outCost;
                return (
                  <button
                    key={mId}
                    type="button"
                    onClick={() => {
                      pickModel(mId);
                      setCatalogOpen(false);
                    }}
                    className="w-full text-left px-2.5 py-1.5 hover:bg-blue-50 dark:hover:bg-blue-950/30 flex items-center justify-between gap-2 text-[11px]"
                  >
                    <div className="min-w-0">
                      <div className="font-mono font-medium truncate">{mId}</div>
                      {info?.name && <div className="text-[10px] text-slate-400 truncate">{info.name}</div>}
                    </div>
                    {(inC != null || outC != null) && (
                      <span className="font-mono text-[10px] text-slate-500 shrink-0">
                        ${(inC || 0).toFixed(2)}/${(outC || 0).toFixed(2)}
                      </span>
                    )}
                  </button>
                );
              })
            )}
          </div>
        )}
      </div>

      <div className="flex flex-wrap items-center gap-2 text-[10px] text-slate-400">
        {stale && <span className="text-amber-600">stale</span>}
        {fetchErr && <span className="text-red-500 truncate max-w-[240px]">{fetchErr}</span>}
        {(meta?.context_window || catMeta?.ctx) && (
          <span>ctx {(((meta?.context_window || catMeta?.ctx) || 0) / 1000).toFixed(0)}k</span>
        )}
        {effectiveInCost != null && onApplyCost && (
          <button
            type="button"
            onClick={() => onApplyCost(effectiveInCost || 0, effectiveOutCost || 0)}
            className="text-[#1155CB] hover:underline"
          >
            Fill ${effectiveInCost.toFixed(2)}/${(effectiveOutCost || 0).toFixed(2)}/M
          </button>
        )}
      </div>
    </div>
  );
}

function GroupOverviewTab({
  gatewayId,
  group,
  draft,
  basePath,
  isVirtualUnconfigured = false,
  requests24h,
  errors24h,
  onSelectTab,
  onUpdateGroup,
  onDeleteGroup,
}: {
  gatewayId: string;
  group: GatewayGroupConfig;
  draft: GatewayConfig;
  basePath: string;
  isVirtualUnconfigured?: boolean;
  requests24h: number;
  errors24h: number;
  onSelectTab: (tab: GatewayTab) => void;
  onUpdateGroup: (fn: (g: GatewayGroupConfig) => void) => void;
  onDeleteGroup?: () => void;
}) {
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);

  const meta = GATEWAY_KIND_META[group.kind];
  const origin = typeof window !== 'undefined' ? window.location.origin : 'http://localhost:8080';
  const fullBase = `${origin}${basePath}`;
  const wsBase = fullBase.replace(/^https:/, 'wss:').replace(/^http:/, 'ws:');
  const displayBase = group.kind === 'live' ? `${wsBase}/realtime` : fullBase;
  const realCombo = group.combos.find((c) => c.enabled)?.id || group.combos[0]?.id || null;
  const sampleCombo = realCombo || '';
  const hasProvider = Object.keys(group.providers || {}).length > 0;
  const hasCombo = group.combos.length > 0;
  const errRate = requests24h > 0 ? ((errors24h / requests24h) * 100).toFixed(1) : '0.0';

  const copy = async (id: string, text: string) => {
    await navigator.clipboard.writeText(text);
    setCopiedKey(id);
    setTimeout(() => setCopiedKey((cur) => (cur === id ? null : cur)), 1600);
  };

  const quickStartSnippet = useMemo(() => {
    switch (group.kind) {
      case 'llm':
        return `curl ${fullBase}/chat/completions \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","messages":[{"role":"user","content":"Hello"}]}'`;
      case 'embedding':
        return `curl ${fullBase}/embeddings \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","input":"Hello Open Gateway"}'`;
      case 'decision':
        return `curl ${fullBase}/decisions \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","input":"Customer asks for a refund on order #42","questions":{"route":{"type":"choice","instructions":"Which team?","criteria":{"billing":"Payments","tech":"Technical"}},"risk":{"type":"score","instructions":"Rate churn risk","criteria":["low","medium","high"]},"urgent":{"type":"noul","instructions":"Needs immediate attention?"}}}'`;
      case 'stt':
        return `curl ${fullBase}/audio/transcriptions \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -F "model=${sampleCombo}" -F "file=@sample.wav"`;
      case 'tts':
        return `curl ${fullBase}/audio/speech \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","input":"Hello world"}' --output speech.mp3`;
      case 'image':
        return `curl ${fullBase}/images/generations \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","prompt":"A serene lake at dawn","n":1}'`;
      case 'rerank':
        return `curl ${fullBase}/rerank \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","query":"fast gateway","documents":["doc A","doc B"]}'`;
      case 'live':
        return `const ws = new WebSocket(${JSON.stringify(`${wsBase}/realtime?model=${encodeURIComponent(sampleCombo)}`)}, [
  'realtime', 'openai-insecure-api-key.YOUR_VIRTUAL_KEY',
]);
ws.onopen = () => ws.send(JSON.stringify({
  type: 'session.update',
  session: { type: 'realtime', output_modalities: ['audio'] },
}));
ws.onmessage = ({ data }) => console.log(JSON.parse(data).type);`;
    }
  }, [group.kind, fullBase, wsBase, sampleCombo]);

  return (
    <div className="space-y-4">
      <div className="grid grid-cols-1 md:grid-cols-4 gap-3.5">
        <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 md:col-span-2">
          <div className="text-xs text-slate-500">
            {group.kind === 'live' ? 'Group WebSocket Base URL' : 'Group Base URL'}
          </div>
          <div className="mt-1.5 flex items-center justify-between gap-2">
            <code className="text-xs font-mono font-semibold text-slate-900 dark:text-white truncate">
              {displayBase}
            </code>
            <button
              onClick={() => copy('base', displayBase)}
              className="inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-slate-200 dark:border-slate-700 text-xs hover:border-[#1155CB]"
            >
              {copiedKey === 'base' ? <Check className="w-3 h-3" /> : <Copy className="w-3 h-3" />}
              Copy
            </button>
          </div>
          {group.kind === 'live' && (
            <div className="mt-1 text-[11px] font-mono text-slate-500 truncate">
              BidiGenerateContent: {wsBase}/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent
            </div>
          )}
          <div className="mt-2 flex flex-wrap gap-1.5">
            {meta.endpoints.map((ep) => (
              <Badge key={ep} tone="neutral">
                <span className="font-mono text-[11px]">{ep}</span>
              </Badge>
            ))}
          </div>
        </div>

        <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800">
          <div className="text-xs text-slate-500">24h Requests</div>
          <div className="mt-1 text-2xl font-bold tabular-nums">{requests24h.toLocaleString()}</div>
          <div className="text-[11px] text-slate-400">Scoped to {gatewayId}</div>
        </div>

        <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800">
          <div className="text-xs text-slate-500">24h Error Rate</div>
          <div className="mt-1 text-2xl font-bold tabular-nums">{errRate}%</div>
          <div className="text-[11px] text-slate-400">{errors24h} failed request(s)</div>
        </div>
      </div>

      {/* Setup Checklist or Quick Start Snippets */}
      {isVirtualUnconfigured || !realCombo ? (
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3">
          <div>
            <div className="text-sm font-semibold">
              {isVirtualUnconfigured
                ? `Set up ${gatewayId} (${meta.shortLabel})`
                : `Finish setting up ${gatewayId}`}
            </div>
            <p className="text-xs text-slate-500 mt-0.5">
              {isVirtualUnconfigured
                ? `This group is not in the config yet — adding the first provider creates [${gatewayId}] in the draft.`
                : 'Create at least one combo to use the endpoint and snippets of this group.'}
            </p>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-3 gap-2.5 text-xs">
            <div className="p-3 rounded-lg border border-slate-200 dark:border-slate-800 flex items-center justify-between gap-2">
              <div>
                <div className="font-medium">
                  {hasProvider ? '✓ ' : '1. '}Add a provider
                </div>
                <div className="text-[11px] text-slate-500">
                  {hasProvider ? `${Object.keys(group.providers).length} provider(s)` : 'Connect an upstream API'}
                </div>
              </div>
              <button
                type="button"
                onClick={() => onSelectTab('providers')}
                className="px-2.5 py-1 rounded bg-[#1155CB] text-white font-medium shrink-0"
              >
                {hasProvider ? 'Providers' : 'Add'}
              </button>
            </div>
            <div className="p-3 rounded-lg border border-slate-200 dark:border-slate-800 flex items-center justify-between gap-2">
              <div>
                <div className="font-medium">
                  {hasCombo ? '✓ ' : '2. '}Create a combo
                </div>
                <div className="text-[11px] text-slate-500">Pick models and fallback order</div>
              </div>
              <button
                type="button"
                onClick={() => onSelectTab('combos')}
                className="px-2.5 py-1 rounded border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] font-medium shrink-0"
              >
                Combos
              </button>
            </div>
            <div className="p-3 rounded-lg border border-slate-200 dark:border-slate-800 flex items-center justify-between gap-2">
              <div>
                <div className="font-medium">3. Send a test request</div>
                <div className="text-[11px] text-slate-500">Verify in the Playground</div>
              </div>
              <button
                type="button"
                onClick={() => onSelectTab('playground')}
                className="px-2.5 py-1 rounded border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] font-medium shrink-0"
              >
                Playground
              </button>
            </div>
          </div>
        </div>
      ) : (
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3">
          <div className="text-sm font-semibold">Quick Start Snippets</div>
          <div className={`grid grid-cols-1 ${group.kind === 'llm' ? 'lg:grid-cols-2' : ''} gap-3 text-xs`}>
            <div>
              <div className="flex items-center justify-between mb-1">
                <span className="text-slate-500 font-medium">{group.kind === 'live' ? 'JavaScript WebSocket' : 'cURL'}</span>
                <button
                  onClick={() => copy('curl', quickStartSnippet)}
                  className="text-[#1155CB] hover:underline"
                >
                  {copiedKey === 'curl' ? 'Copied' : 'Copy'}
                </button>
              </div>
              <pre className="p-3 rounded-lg bg-slate-950 text-slate-100 font-mono overflow-x-auto">
                {quickStartSnippet}
              </pre>
            </div>
            {group.kind === 'llm' && (
              <div className="space-y-3">
                <div>
                  <div className="text-slate-500 font-medium mb-1">OpenAI SDK</div>
                  <pre className="p-3 rounded-lg bg-slate-950 text-slate-100 font-mono overflow-x-auto">
{`import OpenAI from "openai";
const client = new OpenAI({
  baseURL: "${fullBase}",
  apiKey: "sk-og-YOUR_KEY",
});
await client.chat.completions.create({
  model: "${sampleCombo}",
  messages: [{ role: "user", content: "Hello" }],
});`}
                  </pre>
                </div>
                <div>
                  <div className="text-slate-500 font-medium mb-1">Anthropic SDK</div>
                  <pre className="p-3 rounded-lg bg-slate-950 text-slate-100 font-mono overflow-x-auto">
{`export ANTHROPIC_BASE_URL="${fullBase.replace(/\/v1$/, '')}"
export ANTHROPIC_AUTH_TOKEN="sk-og-YOUR_KEY"
export ANTHROPIC_MODEL="${sampleCombo}"`}
                  </pre>
                </div>
              </div>
            )}
          </div>
        </div>
      )}

      {/* Group Settings */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3 text-xs">
        <div className="flex items-center justify-between">
          <div className="text-sm font-semibold">Group Configuration</div>
          {onDeleteGroup && Object.keys(draft.gateways || {}).length > 1 && (
            confirmDelete ? (
              <div className="flex items-center gap-2">
                <button
                  onClick={onDeleteGroup}
                  className="px-2.5 py-1 rounded bg-red-600 text-white font-medium"
                >
                  Confirm Delete
                </button>
                <button
                  onClick={() => setConfirmDelete(false)}
                  className="px-2.5 py-1 rounded border border-slate-300 dark:border-slate-700"
                >
                  Cancel
                </button>
              </div>
            ) : (
              <button
                onClick={() => setConfirmDelete(true)}
                className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 text-red-600 hover:bg-red-50 dark:hover:bg-red-950/30"
              >
                <Trash2 className="w-3 h-3" /> Delete Group
              </button>
            )
          )}
        </div>
        <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">Mount Path</span>
            <input
              value={group.path || `/${gatewayId}/v1`}
              onChange={(e) => onUpdateGroup((g) => { g.path = e.target.value; })}
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">Description</span>
            <input
              value={group.description || ''}
              onChange={(e) => onUpdateGroup((g) => { g.description = e.target.value || null; })}
              placeholder="Optional description"
              className="mt-1 w-full px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>
        <div className="flex flex-wrap gap-5 pt-1">
          <label className="inline-flex items-center gap-2">
            <input
              type="checkbox"
              checked={group.enabled}
              onChange={(e) => onUpdateGroup((g) => { g.enabled = e.target.checked; })}
            />
            <span>Gateway group enabled</span>
          </label>
          <label className="inline-flex items-center gap-2">
            <input
              type="checkbox"
              checked={!!group.default}
              onChange={(e) => onUpdateGroup((g) => { g.default = e.target.checked; })}
            />
            <span>Default group for legacy /v1/... aliases ({group.kind})</span>
          </label>
        </div>
      </div>
    </div>
  );
}

function GroupProvidersTab({
  nativeTools,
  gatewayId,
  group,
  draft,
  editId,
  onEditIdChange,
  onUpdateGroup,
  onChangeDraft,
  onToast,
}: {
  nativeTools?: NativeToolCapabilities;
  gatewayId: string;
  group: GatewayGroupConfig;
  draft: GatewayConfig;
  editId: string | null;
  onEditIdChange: (id: string | null) => void;
  onUpdateGroup: (fn: (g: GatewayGroupConfig) => void) => void;
  onChangeDraft: (fn: (d: GatewayConfig) => void) => void;
  onToast: (msg: string) => void;
}) {
  const [catalog, setCatalog] = useState<CatalogProvider[]>([]);
  const [keyHealth, setKeyHealth] = useState<ProviderKeyHealthSnapshot[]>([]);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [wizardOpen, setWizardOpen] = useState(false);
  const [editingKey, setEditingKey] = useState<string | null>(null);
  const [selectedPreset, setSelectedPreset] = useState<CatalogProvider | null>(null);
  const [urlValues, setUrlValues] = useState<Record<string, string>>({});
  const [nameInput, setNameInput] = useState('');
  const [credMode, setCredMode] = useState<CredMode>('single');
  const [form, setForm] = useState<GatewayProviderConfig>(() => emptyProvider(group.kind));
  const [bulkText, setBulkText] = useState('');
  const [formErr, setFormErr] = useState<string | null>(null);
  const [diagProvider, setDiagProvider] = useState<string | null>(null);
  const [showSingleKey, setShowSingleKey] = useState(false);
  const [showMultiKeys, setShowMultiKeys] = useState<Record<number, boolean>>({});
  const [testingConn, setTestingConn] = useState(false);
  const [testConnResult, setTestConnResult] = useState<ProviderTestResult | null>(null);
  const [discovering, setDiscovering] = useState(false);
  const [discoverResult, setDiscoverResult] = useState<{
    source: string;
    models: string[];
    error?: string | null;
  } | null>(null);
  const appliedRef = useRef<string | null>(null);

  const validFormats = GATEWAY_KIND_META[group.kind].validFormats;
  const kindPresets = useMemo(
    () => getPresetsForKind(catalog, group.kind),
    [catalog, group.kind],
  );
  const decisionGateways = useMemo(
    () => Object.entries(draft.gateways || {}).filter(([, g]) => g.kind === 'decision'),
    [draft.gateways],
  );

  useEffect(() => {
    api.getCatalog().then(setCatalog).catch(() => {});
    api.getGatewayProviderKeysHealth(gatewayId).then(setKeyHealth).catch(() => {});
  }, [gatewayId]);

  useEffect(() => {
    if (editId && appliedRef.current !== editId && group.providers[editId]) {
      openEdit(editId);
      appliedRef.current = editId;
    } else if (!editId && appliedRef.current) {
      appliedRef.current = null;
      setDrawerOpen(false);
    }
  }, [editId, group.providers]);

  const applyPresetToForm = (preset: CatalogProvider) => {
    const fmt = preset.format as GatewayProviderFormat;
    if (!editingKey && !nameInput.trim()) {
      setNameInput(preset.id === 'cloudflare-clef' ? 'cloudflare' : preset.id);
    }
    const initUrlValues: Record<string, string> = {};
    for (const f of preset.url_fields ?? []) {
      if (f.default_value) initUrlValues[f.name] = f.default_value;
    }
    setSelectedPreset(preset);
    setUrlValues(initUrlValues);
    const presetHeaders: Record<string, string> = {};
    for (const h of preset.default_headers ?? []) {
      presetHeaders[h.name] = h.value;
    }
    setCredMode('single');
    setForm((f) => ({
      ...f,
      base_url: resolveTemplatedBaseUrl(preset.base_url, initUrlValues, preset.url_fields),
      format: validFormats.includes(fmt) ? fmt : validFormats[0],
      account_id:
        fmt === 'cloudflare_clef' ? f.account_id || '${CLOUDFLARE_ACCOUNT_ID}' : f.account_id || null,
      description: f.description || preset.description,
      api_key: f.api_key || (preset.env_var ? `\${${preset.env_var}}` : f.api_key || null),
      auth_header: preset.auth_header ?? null,
      auth_prefix: preset.auth_prefix ?? null,
      api_key_limits: preset.default_key_limits ?? f.api_key_limits,
      headers: Object.keys(presetHeaders).length > 0 ? { ...presetHeaders, ...f.headers } : f.headers,
    }));
    setTestConnResult(null);
    setDiscoverResult(null);
  };

  const openNew = (preset?: CatalogProvider) => {
    setEditingKey(null);
    const p = emptyProvider(group.kind);
    const initUrlValues: Record<string, string> = {};
    if (preset) {
      for (const f of preset.url_fields ?? []) {
        if (f.default_value) initUrlValues[f.name] = f.default_value;
      }
      setSelectedPreset(preset);
      setUrlValues(initUrlValues);
      setNameInput(preset.id === 'cloudflare-clef' ? 'cloudflare' : preset.id);
      p.base_url = resolveTemplatedBaseUrl(preset.base_url, initUrlValues, preset.url_fields);
      const fmt = preset.format as GatewayProviderFormat;
      p.format = validFormats.includes(fmt) ? fmt : validFormats[0];
      p.description = preset.description;
      p.auth_header = preset.auth_header ?? null;
      p.auth_prefix = preset.auth_prefix ?? null;
      if (preset.default_key_limits) p.api_key_limits = { ...preset.default_key_limits };
      if (preset.default_headers?.length) {
        p.headers = Object.fromEntries(preset.default_headers.map((h) => [h.name, h.value]));
      }
      if (fmt === 'cloudflare_clef') p.account_id = '${CLOUDFLARE_ACCOUNT_ID}';
      if (preset.env_var) p.api_key = `\${${preset.env_var}}`;
    } else {
      setSelectedPreset(null);
      setUrlValues({});
      setNameInput('');
    }
    setCredMode('single');
    setForm(p);
    setBulkText('');
    setFormErr(null);
    setShowSingleKey(false);
    setShowMultiKeys({});
    setTestConnResult(null);
    setDiscoverResult(null);
    setDrawerOpen(true);
  };

  const openEdit = (name: string) => {
    const p = JSON.parse(JSON.stringify(group.providers[name])) as GatewayProviderConfig;
    setEditingKey(name);
    setNameInput(name);
    setSelectedPreset(catalog.find((c) => c.id === name) || null);
    setUrlValues({});
    setCredMode(
      p.oauth_pool
        ? 'oauth'
        : p.api_keys && p.api_keys.length > 0
          ? 'multi'
          : p.api_key_pool
            ? 'pool'
            : 'single',
    );
    setForm(p);
    setBulkText('');
    setFormErr(null);
    setShowSingleKey(false);
    setShowMultiKeys({});
    setTestConnResult(null);
    setDiscoverResult(null);
    setDrawerOpen(true);
  };

  const buildDraftPayload = (): GatewayProviderConfig => {
    if (form.format === 'decision') {
      const dr = form.decision_rerank ?? DEFAULT_DECISION_RERANK;
      return {
        ...form,
        base_url: '',
        account_id: null,
        api_key: null,
        api_keys: [],
        api_key_pool: null,
        oauth_pool: null,
        decision_gateway: form.decision_gateway?.trim() || null,
        decision_rerank: {
          mode: dr.mode || 'binary',
          isolation: dr.isolation || 'per_document',
          concurrency: Math.max(1, Number(dr.concurrency) || 8),
          max_documents: Math.max(1, Number(dr.max_documents) || 1000),
          max_doc_chars: Math.max(1, Number(dr.max_doc_chars) || 8000),
          batch_max_questions: Math.max(1, Math.min(1000, Number(dr.batch_max_questions) || 32)),
          batch_max_chars: Math.max(1, Number(dr.batch_max_chars) || 48000),
          instructions:
            dr.instructions?.trim() || DEFAULT_DECISION_RERANK.instructions,
          levels:
            dr.levels && dr.levels.length >= 2
              ? dr.levels.map((l) => l.trim()).filter(Boolean)
              : DEFAULT_DECISION_RERANK.levels,
        },
      };
    }
    const cleanAccountId = form.account_id?.trim() || null;
    const cleanApiKeys =
      credMode === 'multi'
        ? (form.api_keys || []).map((entry) => {
            const acct = entry.account_id?.trim();
            return acct ? { ...entry, account_id: acct } : { ...entry, account_id: undefined };
          })
        : [];
    return {
      ...form,
      base_url:
        form.base_url.trim() ||
        (form.format === 'cloudflare_clef'
          ? 'https://api.cloudflare.com/client/v4'
          : form.format === 'gemini_cli'
            ? GEMINI_CLI_BASE_URL
            : form.format === 'edge_tts'
              ? 'https://speech.platform.bing.com'
              : form.format === 'google_tts'
                ? 'https://texttospeech.googleapis.com'
                : form.format === 'gemini_interactions'
                  ? 'https://generativelanguage.googleapis.com/v1beta'
                  : ''),
      account_id: cleanAccountId,
      chromium_version:
        form.format === 'edge_tts' ? form.chromium_version?.trim() || null : null,
      api_revision:
        form.format === 'gemini_interactions' ? form.api_revision?.trim() || null : null,
      poll_interval_ms:
        form.format === 'gemini_interactions' && form.poll_interval_ms
          ? Number(form.poll_interval_ms)
          : null,
      max_poll_timeout_seconds:
        form.format === 'gemini_interactions' && form.max_poll_timeout_seconds
          ? Number(form.max_poll_timeout_seconds)
          : null,
      api_key: credMode === 'single' ? form.api_key || null : null,
      api_keys: cleanApiKeys,
      api_key_pool: credMode === 'pool' ? form.api_key_pool || null : null,
      oauth_pool: credMode === 'oauth' ? form.oauth_pool || null : null,
      decision_gateway: null,
      decision_rerank: null,
    };
  };

  const hasValidEndpoint = () =>
    !!form.base_url.trim() ||
    form.format === 'cloudflare_clef' ||
    form.format === 'gemini_cli' ||
    form.format === 'edge_tts' ||
    form.format === 'google_tts' ||
    form.format === 'gemini_interactions' ||
    form.format === 'decision';

  const runDraftTest = async () => {
    if (!hasValidEndpoint()) {
      setFormErr('Enter a Base URL before testing.');
      return;
    }
    setTestingConn(true);
    setFormErr(null);
    setTestConnResult(null);
    try {
      const testModel = selectedPreset ? pickPrimaryTestModel(selectedPreset, group.kind) : undefined;
      const res = await api.testGatewayProvider(
        gatewayId,
        nameInput.trim() || 'draft-provider',
        buildDraftPayload(),
        testModel,
      );
      setTestConnResult(res);
    } catch (e) {
      setTestConnResult({
        provider: nameInput.trim() || 'draft-provider',
        ok: false,
        status_code: null,
        latency_ms: 0,
        message: (e as Error).message,
      });
    } finally {
      setTestingConn(false);
    }
  };

  const runDraftDiscover = async () => {
    if (!hasValidEndpoint()) {
      setFormErr('Enter a Base URL before fetching models.');
      return;
    }
    setDiscovering(true);
    setFormErr(null);
    setDiscoverResult(null);
    try {
      const res = await api.discoverGatewayModels(
        gatewayId,
        nameInput.trim() || 'draft-provider',
        buildDraftPayload(),
      );
      setDiscoverResult({
        source: res.source,
        models: res.models,
        error: res.error,
      });
    } catch (e) {
      setDiscoverResult({
        source: 'error',
        models: [],
        error: (e as Error).message,
      });
    } finally {
      setDiscovering(false);
    }
  };

  const saveProvider = () => {
    const cleanName = nameInput.trim();
    if (!cleanName) return setFormErr('Provider name is required.');
    if (!hasValidEndpoint()) return setFormErr('Base URL is required.');
    const missingUrlFields = getMissingUrlFields(
      form.base_url,
      urlValues,
      selectedPreset?.url_fields,
    );
    if (missingUrlFields.length > 0) {
      return setFormErr(
        `Fill templated URL field(s): ${missingUrlFields.map((f) => f.label).join(', ')}`,
      );
    }
    if (!editingKey && group.providers[cleanName]) {
      return setFormErr(`Provider "${cleanName}" already exists in "${gatewayId}".`);
    }
    const next = buildDraftPayload();
    onUpdateGroup((g) => {
      if (editingKey && editingKey !== cleanName) {
        delete g.providers[editingKey];
        for (const c of g.combos) {
          for (const t of c.targets) {
            if (t.provider === editingKey) t.provider = cleanName;
          }
        }
      }
      g.providers[cleanName] = next;
    });
    setDrawerOpen(false);
    onEditIdChange(null);
    onToast('Added to draft. Review changes to apply.');
  };

  const providers = Object.entries(group.providers);
  const pools = Object.keys(draft.api_key_pools || {}).sort();
  const oauthPools = Object.entries(draft.oauth_pools || {})
    .filter(([, op]) => op.grant !== 'mcp_discovery')
    .map(([id]) => id)
    .sort();

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="text-xs text-slate-500">
          Providers scoped to <b>{gatewayId}</b> ({group.kind}). Combos inside this group can only target these providers.
        </p>
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => setWizardOpen(true)}
            className="inline-flex items-center gap-1.5 px-3 py-2 rounded-lg text-xs font-medium border border-[#1155CB] text-[#1155CB] dark:text-blue-400 hover:bg-blue-50/50 dark:hover:bg-blue-950/30"
          >
            <Sparkles className="w-3.5 h-3.5" /> Add common providers
          </button>
          <button
            onClick={() => openNew()}
            className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
          >
            <Plus className="w-4 h-4" /> Add Provider
          </button>
        </div>
      </div>

      {providers.length === 0 ? (
        <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3">
          <div className="text-sm font-medium text-center text-slate-500">
            No providers in "{gatewayId}" ({group.kind}) yet.
          </div>
          <div className="flex justify-center">
            <button
              type="button"
              onClick={() => setWizardOpen(true)}
              className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
            >
              <Sparkles className="w-3.5 h-3.5" /> Setup Wizard: Add common providers
            </button>
          </div>
          {kindPresets.length > 0 && (
            <div className="flex flex-wrap justify-center gap-2">
              {kindPresets.map((c) => (
                <button
                  key={c.id}
                  onClick={() => openNew(c)}
                  className="px-2.5 py-1.5 rounded-lg text-xs border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                >
                  + {c.name}
                </button>
              ))}
            </div>
          )}
        </div>
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-3.5">
          {providers.map(([name, p]) => {
            const pHealth = keyHealth.filter((h) => h.provider === name);
            const cooling = pHealth.filter((h) => !h.healthy).length;
            const clefAccountCount = (() => {
              if (p.format !== 'cloudflare_clef') return 0;
              const fallback = p.account_id?.trim() || '';
              if (p.api_keys?.length) {
                const distinct = new Set(
                  p.api_keys
                    .filter((k) => k.enabled)
                    .map((k) => k.account_id?.trim() || fallback)
                    .filter(Boolean),
                );
                return distinct.size;
              }
              if (p.api_key_pool && draft.api_key_pools?.[p.api_key_pool]) {
                const distinct = new Set(
                  draft.api_key_pools[p.api_key_pool].keys
                    .filter((k) => k.enabled)
                    .map((k) => k.account_id?.trim() || fallback)
                    .filter(Boolean),
                );
                return distinct.size;
              }
              return fallback ? 1 : 0;
            })();
            const credDesc =
              p.format === 'decision'
                ? `decision:${p.decision_gateway || 'default'} (${p.decision_rerank?.mode || 'binary'}, ${p.decision_rerank?.isolation || 'per_document'})`
                : p.oauth_pool
                  ? `oauth:${p.oauth_pool}`
                  : p.api_key_pool
                    ? p.format === 'cloudflare_clef'
                      ? `${clefAccountCount} account${clefAccountCount === 1 ? '' : 's'}, pool:${p.api_key_pool}`
                      : `pool:${p.api_key_pool}`
                    : p.api_keys?.length
                      ? p.format === 'cloudflare_clef'
                        ? `${clefAccountCount} account${clefAccountCount === 1 ? '' : 's'}, ${p.api_keys.filter((k) => k.enabled).length}/${p.api_keys.length} keys enabled`
                        : `${p.api_keys.filter((k) => k.enabled).length}/${p.api_keys.length} keys (${p.key_strategy || 'round_robin'})`
                      : p.api_key
                        ? p.format === 'cloudflare_clef'
                          ? `${clefAccountCount || 1} account, 1 inline key`
                          : '1 inline key'
                        : 'no key';
            return (
              <div
                key={name}
                className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-2.5"
              >
                <div className="flex items-start justify-between gap-2">
                  <div>
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-mono font-semibold text-sm">{name}</span>
                      <FormatBadge format={p.format} />
                      <Badge tone={p.enabled ? 'emerald' : 'neutral'}>
                        {p.enabled ? 'enabled' : 'disabled'}
                      </Badge>
                      {cooling > 0 && <Badge tone="amber">{cooling} cooling</Badge>}
                      <ProviderModelCountBadge gatewayId={gatewayId} provider={name} />
                    </div>
                    <div className="mt-1 text-xs font-mono text-slate-500 break-all">{p.base_url}</div>
                  </div>
                  <div className="flex items-center gap-1 shrink-0">
                    <button
                      onClick={async () => {
                        try {
                          const res = await api.discoverGatewayModels(gatewayId, name, p);
                          if (res.error && res.source === 'catalog') {
                            onToast(
                              `Fetched catalog (${res.models.length}) for "${name}" — upstream note: ${res.error}`,
                            );
                          } else {
                            onToast(`Discovered ${res.models.length} model(s) from "${name}" (${res.source}).`);
                          }
                        } catch (e) {
                          onToast('Discover failed: ' + (e as Error).message);
                        }
                      }}
                      aria-label="Discover models"
                      title="Discover models"
                      className="inline-flex items-center gap-1 px-2 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-xs"
                    >
                      <Sparkles className="w-3.5 h-3.5" />
                      <span className="hidden sm:inline">Discover</span>
                    </button>
                    <button
                      onClick={() => setDiagProvider(name)}
                      aria-label="Test connection"
                      title="Test connection"
                      className="inline-flex items-center gap-1 px-2 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-xs"
                    >
                      <Wifi className="w-3.5 h-3.5" />
                      <span className="hidden sm:inline">Test</span>
                    </button>
                    <button
                      onClick={() => onEditIdChange(name)}
                      className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-xs"
                    >
                      <Edit2 className="w-3 h-3" /> Edit
                    </button>
                    <button
                      onClick={() => {
                        onUpdateGroup((g) => {
                          delete g.providers[name];
                        });
                        onToast(`Deleted provider "${name}" from draft.`);
                      }}
                      className="p-1.5 rounded border border-slate-200 dark:border-slate-700 text-red-600 hover:bg-red-50 dark:hover:bg-red-950/30"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </button>
                  </div>
                </div>
                <div className="flex items-center justify-between text-[11px] text-slate-500">
                  <span className="font-mono">{credDesc}</span>
                  {p.description && <span className="truncate max-w-[220px]">{p.description}</span>}
                </div>
              </div>
            );
          })}
        </div>
      )}

      {diagProvider && (
        <ProviderKeyDiagnostics
          provider={diagProvider}
          gateway={gatewayId}
          onClose={() => setDiagProvider(null)}
        />
      )}

      <Drawer
        open={drawerOpen}
        title={editingKey ? `Edit Provider: ${editingKey}` : `Add Provider to ${gatewayId}`}
        subtitle={`Valid formats for ${group.kind}: ${validFormats.join(', ')}`}
        onClose={() => {
          setDrawerOpen(false);
          onEditIdChange(null);
        }}
        footer={
          <>
            <button
              onClick={() => {
                setDrawerOpen(false);
                onEditIdChange(null);
              }}
              className="px-3.5 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              onClick={saveProvider}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
            >
              Save Provider
            </button>
          </>
        }
      >
        <div className="space-y-3 text-xs">
          {kindPresets.length > 0 && (
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">
                Preset ({GATEWAY_KIND_META[group.kind].shortLabel})
              </span>
              <select
                value=""
                onChange={(e) => {
                  const chosen = kindPresets.find((p) => p.id === e.target.value);
                  if (chosen) applyPresetToForm(chosen);
                }}
                className="mt-1 w-full px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                <option value="">-- Choose a {group.kind} preset to prefill --</option>
                {kindPresets.map((preset) => (
                  <option key={preset.id} value={preset.id}>
                    {preset.name} ({preset.format})
                  </option>
                ))}
              </select>
            </label>
          )}
          <div className="grid grid-cols-2 gap-3">
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Provider ID</span>
              <input
                value={nameInput}
                onChange={(e) => setNameInput(e.target.value)}
                placeholder="openrouter"
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Format / Adapter</span>
              <select
                value={form.format}
                onChange={(e) => {
                  const nextFmt = e.target.value as GatewayProviderFormat;
                  // Gemini CLI only works with a Google OAuth pool.
                  if (nextFmt === 'gemini_cli') setCredMode('oauth');
                  setForm((f) => ({
                    ...f,
                    format: nextFmt,
                    base_url:
                      nextFmt === 'cloudflare_clef' && !f.base_url.trim()
                        ? 'https://api.cloudflare.com/client/v4'
                        : nextFmt === 'gemini_cli' && !f.base_url.trim()
                          ? GEMINI_CLI_BASE_URL
                          : nextFmt === 'edge_tts' && !f.base_url.trim()
                            ? 'https://speech.platform.bing.com'
                            : nextFmt === 'google_tts' && !f.base_url.trim()
                              ? 'https://texttospeech.googleapis.com'
                              : f.base_url,
                    decision_gateway:
                      nextFmt === 'decision'
                        ? f.decision_gateway ?? decisionGateways[0]?.[0] ?? null
                        : f.decision_gateway,
                    decision_rerank:
                      nextFmt === 'decision'
                        ? f.decision_rerank ?? { ...DEFAULT_DECISION_RERANK }
                        : f.decision_rerank,
                  }));
                }}
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                {validFormats.map((fmt) => (
                  <option key={fmt} value={fmt}>
                    {fmt === 'decision'
                      ? 'decision (Decision model)'
                      : fmt === 'gemini_cli'
                        ? 'gemini_cli (Gemini CLI / Code Assist, OAuth)'
                        : fmt}
                  </option>
                ))}
              </select>
            </label>
          </div>

          {group.kind === 'llm' && (
            <NativeToolsPicker
              options={nativeTools?.formats[form.format] ?? []}
              selected={form.native_tools ?? []}
              onChange={(tools) => setForm((current) => ({ ...current, native_tools: tools }))}
            />
          )}

          {form.format === 'decision' ? (
            <div className="p-3 rounded-lg border border-purple-200 dark:border-purple-900/60 bg-purple-50/40 dark:bg-purple-950/20 space-y-2.5">
              <div className="font-semibold text-slate-700 dark:text-slate-200">
                Decision Rerank Settings
              </div>
              <p className="text-[11px] text-slate-500">
                Uses a combo from a Decision gateway (no API key or base URL required here).
              </p>
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Decision Gateway
                </span>
                <select
                  value={form.decision_gateway || ''}
                  onChange={(e) =>
                    setForm((f) => ({ ...f, decision_gateway: e.target.value || null }))
                  }
                  className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                >
                  <option value="">Default decision gateway</option>
                  {decisionGateways.map(([gid]) => (
                    <option key={gid} value={gid}>
                      {gid}
                    </option>
                  ))}
                </select>
              </label>

              {(() => {
                const dr = form.decision_rerank ?? DEFAULT_DECISION_RERANK;
                const patchDr = (patch: Partial<DecisionRerankConfig>) =>
                  setForm((f) => ({
                    ...f,
                    decision_rerank: { ...(f.decision_rerank ?? DEFAULT_DECISION_RERANK), ...patch },
                  }));
                return (
                  <div className="space-y-2">
                    <div className="grid grid-cols-2 gap-2.5">
                      <label
                        className="block"
                        title="binary uses noul (fast, 1 probability); graded uses score expected value over levels (finer ties)"
                      >
                        <span className="text-[11px] font-medium text-slate-600 dark:text-slate-300">
                          Scoring Mode ⓘ
                        </span>
                        <select
                          value={dr.mode}
                          onChange={(e) =>
                            patchDr({ mode: e.target.value as 'binary' | 'graded' })
                          }
                          className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        >
                          <option value="binary">binary (noul, default)</option>
                          <option value="graded">graded (multi-level score)</option>
                        </select>
                      </label>
                      <label
                        className="block"
                        title="per_document eliminates cross-doc position bias; batch sends fewer requests for lower RPM usage"
                      >
                        <span className="text-[11px] font-medium text-slate-600 dark:text-slate-300">
                          Isolation ⓘ
                        </span>
                        <select
                          value={dr.isolation}
                          onChange={(e) =>
                            patchDr({ isolation: e.target.value as 'per_document' | 'batch' })
                          }
                          className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        >
                          <option value="per_document">per_document (default)</option>
                          <option value="batch">batch (lower RPM)</option>
                        </select>
                      </label>
                    </div>
                    <div className="grid grid-cols-3 gap-2">
                      <label className="block">
                        <span className="text-[11px] text-slate-500">Concurrency</span>
                        <input
                          type="number"
                          min={1}
                          value={dr.concurrency}
                          onChange={(e) =>
                            patchDr({ concurrency: Number(e.target.value) || 8 })
                          }
                          className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                      <label className="block">
                        <span className="text-[11px] text-slate-500">Max Docs</span>
                        <input
                          type="number"
                          min={1}
                          value={dr.max_documents}
                          onChange={(e) =>
                            patchDr({ max_documents: Number(e.target.value) || 1000 })
                          }
                          className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                      <label className="block">
                        <span className="text-[11px] text-slate-500">Max Doc Chars</span>
                        <input
                          type="number"
                          min={1}
                          value={dr.max_doc_chars}
                          onChange={(e) =>
                            patchDr({ max_doc_chars: Number(e.target.value) || 8000 })
                          }
                          className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                    </div>
                    {dr.isolation === 'batch' && (
                      <div className="grid grid-cols-2 gap-2">
                        <label className="block">
                          <span className="text-[11px] text-slate-500">
                            Batch Max Questions
                          </span>
                          <input
                            type="number"
                            min={1}
                            max={1000}
                            value={dr.batch_max_questions}
                            onChange={(e) =>
                              patchDr({ batch_max_questions: Number(e.target.value) || 32 })
                            }
                            className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                          />
                        </label>
                        <label className="block">
                          <span className="text-[11px] text-slate-500">Batch Max Chars</span>
                          <input
                            type="number"
                            min={1}
                            value={dr.batch_max_chars}
                            onChange={(e) =>
                              patchDr({ batch_max_chars: Number(e.target.value) || 48000 })
                            }
                            className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                          />
                        </label>
                      </div>
                    )}
                    <label className="block">
                      <span className="text-[11px] text-slate-500">Instructions</span>
                      <textarea
                        rows={2}
                        value={dr.instructions}
                        onChange={(e) => patchDr({ instructions: e.target.value })}
                        className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                    {dr.mode === 'graded' && (
                      <label className="block">
                        <span className="text-[11px] text-slate-500">
                          Graded Levels (one per line, lowest to highest)
                        </span>
                        <textarea
                          rows={3}
                          value={dr.levels.join('\n')}
                          onChange={(e) =>
                            patchDr({
                              levels: e.target.value.split('\n'),
                            })
                          }
                          className="mt-0.5 w-full px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                    )}
                  </div>
                );
              })()}
            </div>
          ) : (
            <>
          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">Base URL</span>
            <input
              value={form.base_url}
              onChange={(e) => setForm((f) => ({ ...f, base_url: e.target.value }))}
              placeholder={
                form.format === 'cloudflare_clef'
                  ? 'https://api.cloudflare.com/client/v4'
                  : form.format === 'edge_tts'
                    ? 'https://speech.platform.bing.com'
                    : form.format === 'google_tts'
                      ? 'https://texttospeech.googleapis.com'
                      : form.format === 'gemini_interactions'
                        ? 'https://generativelanguage.googleapis.com/v1beta'
                        : 'https://api.openai.com/v1'
              }
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>

          {(() => {
            const tplBase = selectedPreset?.base_url?.includes('{')
              ? selectedPreset.base_url
              : form.base_url;
            const urlFields = effectiveUrlFields(tplBase, selectedPreset?.url_fields);
            if (urlFields.length === 0) return null;
            return (
              <div className="p-2.5 rounded-lg border border-amber-200 dark:border-amber-900/60 bg-amber-50/40 dark:bg-amber-950/20 space-y-2">
                <div className="text-[11px] font-medium text-slate-700 dark:text-slate-200">
                  Templated Base URL Parameters
                </div>
                <div className="grid sm:grid-cols-2 gap-2">
                  {urlFields.map((field) => (
                    <label key={field.name} className="block">
                      <span className="text-[11px] text-slate-600 dark:text-slate-300">
                        {field.label}
                        {field.env_var ? ` (${field.env_var})` : ''}
                      </span>
                      <input
                        value={urlValues[field.name] ?? ''}
                        onChange={(e) => {
                          const nextVals = { ...urlValues, [field.name]: e.target.value };
                          setUrlValues(nextVals);
                          setForm((f) => ({
                            ...f,
                            base_url: resolveTemplatedBaseUrl(
                              tplBase,
                              nextVals,
                              selectedPreset?.url_fields,
                            ),
                          }));
                        }}
                        placeholder={field.placeholder}
                        className="mt-0.5 w-full px-2.5 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                  ))}
                </div>
              </div>
            );
          })()}

          {(form.format === 'openai' || !!form.auth_header) && (
            <div className="grid grid-cols-2 gap-2.5">
              <label className="block">
                <span className="text-[11px] font-medium text-slate-600 dark:text-slate-300">
                  Auth Header Override
                </span>
                <input
                  value={form.auth_header || ''}
                  onChange={(e) =>
                    setForm((f) => ({ ...f, auth_header: e.target.value || null }))
                  }
                  placeholder="Authorization (or api-key for Azure)"
                  className="mt-0.5 w-full px-2.5 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="text-[11px] font-medium text-slate-600 dark:text-slate-300">
                  Auth Prefix Override
                </span>
                <input
                  value={form.auth_prefix ?? ''}
                  onChange={(e) =>
                    setForm((f) => ({
                      ...f,
                      auth_prefix: e.target.value === '' && !f.auth_header ? null : e.target.value,
                    }))
                  }
                  placeholder="Bearer  (empty string for raw key)"
                  className="mt-0.5 w-full px-2.5 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>
          )}

          {form.format === 'edge_tts' && (
            <div className="p-2.5 rounded-lg border border-sky-200 dark:border-sky-900/60 bg-sky-50/40 dark:bg-sky-950/20 space-y-2">
              <div className="text-[11px] text-slate-600 dark:text-slate-300">
                Microsoft Edge Read Aloud WebSocket — no API key required (unofficial / no SLA, MP3 output).
              </div>
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Chromium Version (Sec-MS-GEC-Version, optional)
                </span>
                <input
                  value={form.chromium_version || ''}
                  onChange={(e) =>
                    setForm((f) => ({ ...f, chromium_version: e.target.value || null }))
                  }
                  placeholder="130.0.2849.68"
                  className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>
          )}

          {form.format === 'gemini_interactions' && (
            <div className="p-2.5 rounded-lg border border-indigo-200 dark:border-indigo-900/60 bg-indigo-50/40 dark:bg-indigo-950/20 grid sm:grid-cols-3 gap-2">
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Api-Revision
                </span>
                <input
                  value={form.api_revision || ''}
                  onChange={(e) =>
                    setForm((f) => ({ ...f, api_revision: e.target.value || null }))
                  }
                  placeholder="2026-05-20"
                  className="mt-1 w-full px-2.5 py-1 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Poll Interval (ms)
                </span>
                <input
                  type="number"
                  min={50}
                  value={form.poll_interval_ms ?? ''}
                  onChange={(e) =>
                    setForm((f) => ({
                      ...f,
                      poll_interval_ms: e.target.value ? Number(e.target.value) : null,
                    }))
                  }
                  placeholder="3000"
                  className="mt-1 w-full px-2.5 py-1 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Max Poll Timeout (s)
                </span>
                <input
                  type="number"
                  min={1}
                  value={form.max_poll_timeout_seconds ?? ''}
                  onChange={(e) =>
                    setForm((f) => ({
                      ...f,
                      max_poll_timeout_seconds: e.target.value ? Number(e.target.value) : null,
                    }))
                  }
                  placeholder="900"
                  className="mt-1 w-full px-2.5 py-1 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>
          )}

          {form.format === 'cloudflare_clef' && (
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">
                Default Account ID (fallback when key has no account_id)
              </span>
              <input
                value={form.account_id || ''}
                onChange={(e) =>
                  setForm((f) => ({ ...f, account_id: e.target.value || null }))
                }
                placeholder="${CLOUDFLARE_ACCOUNT_ID}"
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          )}

          <div>
            <span className="block font-medium text-slate-600 dark:text-slate-300 mb-1">
              Authentication
            </span>
            <div className="flex flex-wrap gap-1.5 mb-2">
              {(['single', 'multi', 'pool', 'oauth'] as CredMode[]).map((m) => (
                <button
                  key={m}
                  type="button"
                  onClick={() => setCredMode(m)}
                  className={`px-2.5 py-1 rounded border text-[11px] font-medium ${
                    credMode === m
                      ? 'bg-[#1155CB] text-white border-[#1155CB]'
                      : 'border-slate-200 dark:border-slate-700'
                  }`}
                >
                  {m === 'single'
                    ? 'API Key'
                    : m === 'multi'
                      ? 'Multiple Keys'
                      : m === 'pool'
                        ? 'Key Pool'
                        : 'OAuth Pool'}
                </button>
              ))}
            </div>

            {credMode === 'single' && (
              <div className="flex items-center gap-1.5">
                <input
                  type={showSingleKey ? 'text' : 'password'}
                  value={form.api_key || ''}
                  onChange={(e) => setForm((f) => ({ ...f, api_key: e.target.value || null }))}
                  placeholder="${OPENAI_API_KEY} or literal key"
                  className="flex-1 px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
                <button
                  type="button"
                  onClick={() => setShowSingleKey((v) => !v)}
                  aria-label={showSingleKey ? 'Hide API key' : 'Show API key'}
                  title={showSingleKey ? 'Hide API key' : 'Show API key'}
                  className="p-1.5 rounded-lg border border-slate-300 dark:border-slate-700 text-slate-500 hover:text-slate-800 dark:hover:text-slate-200"
                >
                  {showSingleKey ? <EyeOff className="w-3.5 h-3.5" /> : <Eye className="w-3.5 h-3.5" />}
                </button>
              </div>
            )}

            {credMode === 'pool' && (
              <select
                value={form.api_key_pool || ''}
                onChange={(e) =>
                  setForm((f) => ({ ...f, api_key_pool: e.target.value || null }))
                }
                className="w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                <option value="">-- select API key pool --</option>
                {pools.map((p) => (
                  <option key={p} value={p}>
                    {p}
                  </option>
                ))}
              </select>
            )}

            {credMode === 'oauth' && (
              <select
                value={form.oauth_pool || ''}
                onChange={(e) =>
                  setForm((f) => ({ ...f, oauth_pool: e.target.value || null }))
                }
                className="w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                <option value="">-- select OAuth pool --</option>
                {oauthPools.map((p) => (
                  <option key={p} value={p}>
                    {p}
                  </option>
                ))}
              </select>
            )}

            {credMode === 'multi' && (
              <div className="space-y-2">
                {(form.api_keys || []).map((k, idx) => (
                  <div key={idx} className="flex items-center gap-1.5">
                    <input
                      value={k.label || ''}
                      onChange={(e) => {
                        const arr = [...(form.api_keys || [])];
                        arr[idx] = { ...k, label: e.target.value || null };
                        setForm((f) => ({ ...f, api_keys: arr }));
                      }}
                      placeholder="label"
                      className="w-24 px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                    {form.format === 'cloudflare_clef' && (
                      <input
                        value={k.account_id || ''}
                        onChange={(e) => {
                          const arr = [...(form.api_keys || [])];
                          arr[idx] = { ...k, account_id: e.target.value || undefined };
                          setForm((f) => ({ ...f, api_keys: arr }));
                        }}
                        placeholder="account_id (or default)"
                        className="w-36 px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    )}
                    <input
                      type={showMultiKeys[idx] ? 'text' : 'password'}
                      value={k.key}
                      onChange={(e) => {
                        const arr = [...(form.api_keys || [])];
                        arr[idx] = { ...k, key: e.target.value };
                        setForm((f) => ({ ...f, api_keys: arr }));
                      }}
                      placeholder="${KEY_VAR}"
                      className="flex-1 px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                    <button
                      type="button"
                      onClick={() => setShowMultiKeys((m) => ({ ...m, [idx]: !m[idx] }))}
                      aria-label={showMultiKeys[idx] ? 'Hide key' : 'Show key'}
                      className="p-1 text-slate-500"
                    >
                      {showMultiKeys[idx] ? <EyeOff className="w-3.5 h-3.5" /> : <Eye className="w-3.5 h-3.5" />}
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        setForm((f) => ({
                          ...f,
                          api_keys: (f.api_keys || []).filter((_, j) => j !== idx),
                        }))
                      }
                      className="p-1 text-red-500"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </button>
                  </div>
                ))}
                <div className="flex gap-2">
                  <button
                    type="button"
                    onClick={() =>
                      setForm((f) => ({
                        ...f,
                        api_keys: [
                          ...(f.api_keys || []),
                          { label: null, key: '', weight: 1, enabled: true },
                        ],
                      }))
                    }
                    className="px-2 py-1 rounded border border-slate-200 dark:border-slate-700"
                  >
                    {form.format === 'cloudflare_clef' ? '+ Add account' : '+ Add Key'}
                  </button>
                  <select
                    value={form.key_strategy || 'round_robin'}
                    onChange={(e) =>
                      setForm((f) => ({ ...f, key_strategy: e.target.value as ApiKeyStrategy }))
                    }
                    className="px-2 py-1 rounded border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-900"
                  >
                    <option value="round_robin">round_robin</option>
                    <option value="random">random</option>
                    <option value="weight">weight</option>
                  </select>
                </div>
                <textarea
                  rows={2}
                  value={bulkText}
                  onChange={(e) => setBulkText(e.target.value)}
                  placeholder="Paste keys (one per line) and click Import"
                  className="w-full px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
                {bulkText.trim() && (
                  <button
                    type="button"
                    onClick={() => {
                      const parsed = parseBulkKeys(bulkText).map((entry) => ({
                        label: entry.label,
                        key: entry.key,
                        weight: 1,
                        enabled: true,
                      }));
                      setForm((f) => ({ ...f, api_keys: [...(f.api_keys || []), ...parsed] }));
                      setBulkText('');
                    }}
                    className="px-2.5 py-1 rounded bg-slate-800 text-white"
                  >
                    Import Keys
                  </button>
                )}
              </div>
            )}
          </div>
            </>
          )}

          <div className="grid grid-cols-2 gap-3">
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Timeout (sec)</span>
              <input
                type="number"
                min={1}
                value={form.timeout_seconds ?? ''}
                onChange={(e) =>
                  setForm((f) => ({
                    ...f,
                    timeout_seconds: e.target.value ? Number(e.target.value) : null,
                  }))
                }
                className="mt-1 w-full px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Description</span>
              <input
                value={form.description || ''}
                onChange={(e) => setForm((f) => ({ ...f, description: e.target.value || null }))}
                className="mt-1 w-full px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          </div>

          <label className="inline-flex items-center gap-2">
            <input
              type="checkbox"
              checked={form.enabled}
              onChange={(e) => setForm((f) => ({ ...f, enabled: e.target.checked }))}
            />
            <span>Provider enabled</span>
          </label>

          {form.format !== 'decision' && (
          <div className="pt-2 border-t border-slate-200 dark:border-slate-800 space-y-2">
            <div className="flex flex-wrap items-center gap-2">
              <button
                type="button"
                onClick={runDraftTest}
                disabled={testingConn}
                className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] font-medium disabled:opacity-50"
              >
                <Wifi className="w-3.5 h-3.5" />
                {testingConn ? 'Testing…' : 'Test connection'}
              </button>
              <button
                type="button"
                onClick={runDraftDiscover}
                disabled={discovering}
                className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] font-medium disabled:opacity-50"
              >
                <Sparkles className="w-3.5 h-3.5" />
                {discovering ? 'Fetching…' : 'Fetch models'}
              </button>
            </div>
            {testConnResult && (
              <div
                className={`p-2 rounded-lg border text-[11px] ${
                  testConnResult.ok
                    ? 'bg-emerald-50 border-emerald-200 text-emerald-800 dark:bg-emerald-950/30 dark:border-emerald-800 dark:text-emerald-200'
                    : 'bg-red-50 border-red-200 text-red-800 dark:bg-red-950/30 dark:border-red-800 dark:text-red-200'
                }`}
              >
                <b>{testConnResult.ok ? 'Connected' : 'Failed'}</b>
                {testConnResult.status_code ? ` (HTTP ${testConnResult.status_code})` : ''} ·{' '}
                {testConnResult.latency_ms.toFixed(0)} ms — {testConnResult.message}
              </div>
            )}
            {discoverResult && (
              <div className="p-2 rounded-lg border border-slate-200 dark:border-slate-700 bg-slate-50 dark:bg-slate-900/50 text-[11px] space-y-1">
                <div className="flex items-center justify-between">
                  <span className="font-medium">
                    Models ({discoverResult.source}): {discoverResult.models.length}
                  </span>
                  {discoverResult.error && (
                    <span className="text-red-500 truncate max-w-[240px]">
                      {discoverResult.error}
                    </span>
                  )}
                </div>
                {discoverResult.models.length > 0 && (
                  <div className="font-mono text-[10px] text-slate-600 dark:text-slate-300 max-h-20 overflow-y-auto">
                    {discoverResult.models.slice(0, 25).join(', ')}
                    {discoverResult.models.length > 25
                      ? ` … (+${discoverResult.models.length - 25} more)`
                      : ''}
                  </div>
                )}
              </div>
            )}
          </div>
          )}

          {formErr && <p className="text-red-600 dark:text-red-400">{formErr}</p>}
        </div>
      </Drawer>

      <ProviderSetupWizardModal
        open={wizardOpen}
        gatewayId={gatewayId}
        gatewayKind={group.kind}
        draft={draft}
        onClose={() => setWizardOpen(false)}
        onChangeDraft={onChangeDraft}
        onToast={onToast}
      />
    </div>
  );
}

function defaultAutoConfig(
  decisionGateways: [string, GatewayGroupConfig][],
  nonAutoCombos: GatewayComboConfig[],
): ComboAutoConfig {
  const firstDec = decisionGateways[0];
  return {
    decision_gateway: firstDec?.[0] || '',
    decision_combo: firstDec?.[1]?.combos[0]?.id || '',
    mode: 'difficulty',
    fast_combo: nonAutoCombos[0]?.id || null,
    strong_combo: nonAutoCombos[Math.min(1, Math.max(0, nonAutoCombos.length - 1))]?.id || null,
    fast_threshold: 0.85,
    timeout_ms: 750,
    shadow: false,
    rules: [],
  };
}

function isAntigravityTarget(model: string, format?: GatewayProviderFormat) {
  return format === 'gemini_interactions' || model.trim().replace(/^models\//, '').startsWith('antigravity-');
}

function TargetNativeTools({
  capabilities,
  target,
  provider,
  onChange,
}: {
  capabilities: NativeToolCapabilities;
  target: GatewayTargetConfig;
  provider?: GatewayProviderConfig;
  onChange: (tools: string[] | undefined) => void;
}) {
  if (!provider || isAntigravityTarget(target.model, provider.format)) return null;
  if (provider.format === 'openai' && !capabilities.openai_search_models.includes(target.model.trim())) {
    return null;
  }
  const options = capabilities.formats[provider.format] ?? [];
  if (!options.length) return null;
  return (
    <div className="w-full space-y-1">
      <label className="inline-flex items-center gap-1.5 text-xs">
        <input
          type="checkbox"
          checked={target.native_tools != null}
          onChange={(event) =>
            onChange(event.target.checked ? (provider.native_tools ?? []).filter((name) => options.includes(name)) : undefined)
          }
        />
        Override provider native tools
      </label>
      {target.native_tools != null && (
        <NativeToolsPicker options={options} selected={target.native_tools} onChange={onChange} />
      )}
    </div>
  );
}

function defaultSplitConfig(combos: GatewayComboConfig[]): ComboSplitConfig {
  const first = combos[0]?.id ?? '';
  return {
    planner: first, worker: combos[1]?.id ?? first, merge: 'aggregate', aggregator: first,
    max_subtasks: 8, max_parallel: 4, timeout_secs: 300,
  };
}

function GroupCombosTab({
  nativeTools,
  gatewayId,
  group,
  draft,
  editId,
  strategyFilterInit,
  healthSnapshots,
  onEditIdChange,
  onUpdateGroup,
  onTestCombo,
  onOpenAutoLogs,
  onToast,
}: {
  nativeTools?: NativeToolCapabilities;
  gatewayId: string;
  group: GatewayGroupConfig;
  draft: GatewayConfig;
  editId: string | null;
  strategyFilterInit: string;
  healthSnapshots: TargetHealthSnapshot[];
  onEditIdChange: (id: string | null) => void;
  onUpdateGroup: (fn: (g: GatewayGroupConfig) => void) => void;
  onTestCombo: (comboId: string) => void;
  onOpenAutoLogs?: () => void;
  onToast: (msg: string) => void;
}) {
  const [kindFilter, setKindFilter] = useState<'all' | 'combo' | 'single'>('all');
  const [strategyFilter, setStrategyFilter] = useState(strategyFilterInit);
  const [search, setSearch] = useState('');
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editIdx, setEditIdx] = useState<number | null>(null);
  const [form, setForm] = useState<GatewayComboConfig>(() => emptyCombo('', group.kind));
  const cache = { ...DEFAULT_RESPONSE_CACHE, ...form.cache };
  const embeddingGateways = Object.entries(draft.gateways ?? {}).filter(([, gateway]) =>
    gateway.kind === 'embedding' && gateway.enabled,
  );
  const embeddingCombos = embeddingGateways
    .find(([id]) => id === cache.embedding_gateway)?.[1].combos.filter((combo) => combo.enabled) ?? [];
  const updateCache = (patch: Partial<ResponseCacheConfig>) =>
    setForm((current) => ({ ...current, cache: { ...DEFAULT_RESPONSE_CACHE, ...current.cache, ...patch } }));
  const [aliasesInput, setAliasesInput] = useState('');
  const [formErr, setFormErr] = useState<string | null>(null);
  const [catalog, setCatalog] = useState<CatalogProvider[]>([]);
  const [dragIdx, setDragIdx] = useState<number | null>(null);
  const appliedRef = useRef<string | null>(null);

  useEffect(() => {
    api.getCatalog().then(setCatalog).catch(() => {});
  }, []);

  const providerNames = useMemo(() => Object.keys(group.providers).sort(), [group.providers]);
  const isUnitCostKind = ['stt', 'tts', 'image', 'rerank'].includes(group.kind);
  const decisionGateways = useMemo(
    () => Object.entries(draft.gateways || {}).filter(([, g]) => g.kind === 'decision'),
    [draft.gateways],
  );
  const nonAutoCombos = useMemo(
    () => group.combos.filter((c) => c.id !== form.id && c.strategy !== 'auto' && c.strategy !== 'split'),
    [group.combos, form.id],
  );
  const splitCombos = nonAutoCombos.filter((combo) => combo.enabled && !combo.targets.some((target) => {
    const provider = group.providers[target.provider];
    return target.enabled && provider?.enabled && isAntigravityTarget(target.model, provider.format);
  }));

  useEffect(() => {
    setStrategyFilter(strategyFilterInit);
  }, [strategyFilterInit]);

  useEffect(() => {
    if (editId && appliedRef.current !== editId) {
      const idx = group.combos.findIndex((c) => c.id === editId);
      if (idx >= 0) {
        openEdit(idx);
        appliedRef.current = editId;
      }
    } else if (!editId && appliedRef.current) {
      appliedRef.current = null;
      setDrawerOpen(false);
    }
  }, [editId, group.combos]);

  const openNew = () => {
    setEditIdx(null);
    setForm(emptyCombo(providerNames[0] || '', group.kind));
    setAliasesInput('');
    setFormErr(null);
    setDrawerOpen(true);
  };

  const openEdit = (idx: number) => {
    const c = JSON.parse(JSON.stringify(group.combos[idx])) as GatewayComboConfig;
    c.targets = [...c.targets].sort((a, b) => a.priority - b.priority);
    setEditIdx(idx);
    setForm(c);
    setAliasesInput((c.aliases || []).join(', '));
    setFormErr(null);
    setDrawerOpen(true);
  };

  const saveCombo = () => {
    const cleanId = form.id.trim();
    if (!cleanId) return setFormErr('Combo ID is required.');
    const duplicate = group.combos.some((c, i) => i !== editIdx && c.id === cleanId);
    if (duplicate) return setFormErr(`Combo "${cleanId}" already exists.`);
    if (form.strategy === 'auto') {
      if (group.kind !== 'llm') {
        return setFormErr('Strategy "auto" is only allowed inside LLM gateways.');
      }
      const autoCfg = form.auto;
      if (!autoCfg || !autoCfg.decision_gateway || !draft.gateways?.[autoCfg.decision_gateway]) {
        return setFormErr('Select a valid Decision Gateway.');
      }
      const decGw = draft.gateways[autoCfg.decision_gateway];
      if (!autoCfg.decision_combo || !decGw.combos.some((c) => c.id === autoCfg.decision_combo)) {
        return setFormErr(`Select a decision combo inside "${autoCfg.decision_gateway}".`);
      }
      if (autoCfg.fast_threshold < 0.5 || autoCfg.fast_threshold > 1.0) {
        return setFormErr('fast_threshold must be between 0.5 and 1.0.');
      }
      if (autoCfg.timeout_ms < 1 || autoCfg.timeout_ms > 10000) {
        return setFormErr('timeout_ms must be between 1 and 10000.');
      }
    } else if (form.strategy === 'split') {
      const split = form.split;
      if (group.kind !== 'llm' || !split) return setFormErr('Split requires an LLM gateway and stage settings.');
      const stages = [split.planner, split.worker, ...(split.merge === 'aggregate' ? [split.aggregator] : [])];
      if (stages.some((id) => !splitCombos.some((combo) => combo.id === id))) {
        return setFormErr('Choose an enabled ordinary chat combo for each Split stage.');
      }
      const limits = [[split.max_subtasks, 32], [split.max_parallel, 32], [split.timeout_secs, 3600]];
      if (split.subtask_max_tokens != null) limits.push([split.subtask_max_tokens, 1_000_000]);
      if (limits.some(([value, max]) => !Number.isInteger(value) || value < 1 || value > max)) {
        return setFormErr('Enter a whole number within the range for every Split limit.');
      }
    } else {
      if (form.targets.length === 0) {
        return setFormErr('Add at least one upstream target.');
      }
      for (const t of form.targets) {
        if (!t.provider || !group.providers[t.provider]) {
          return setFormErr(`Unknown provider "${t.provider}" in group "${gatewayId}".`);
        }
        if (!t.model.trim()) return setFormErr('Each target needs a model ID.');
      }
    }
    if (group.kind === 'llm' && form.cache) {
      if (!Number.isSafeInteger(cache.ttl_secs) || cache.ttl_secs < 1) {
        return setFormErr('Cache TTL must be a positive number of seconds.');
      }
      if (!Number.isInteger(cache.max_entries) || cache.max_entries < 1 || cache.max_entries > 4_294_967_295) {
        return setFormErr('Cache entry limit is out of range.');
      }
      if (!Number.isFinite(cache.similarity_threshold) || cache.similarity_threshold < 0 || cache.similarity_threshold > 1) {
        return setFormErr('Cache similarity threshold must be between 0 and 1.');
      }
      if (cache.semantic && !embeddingCombos.some((combo) => combo.id === cache.embedding_combo)) {
        return setFormErr('Select an enabled embedding gateway and combo for semantic caching.');
      }
    }
    const aliases = aliasesInput
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    const saved: GatewayComboConfig = {
      ...form,
      id: cleanId,
      aliases,
      cooldown_seconds:
        form.cooldown_seconds != null && Number.isFinite(form.cooldown_seconds)
          ? form.cooldown_seconds
          : null,
      max_retries:
        form.max_retries != null && Number.isFinite(form.max_retries) ? form.max_retries : null,
      description: form.description?.trim() ? form.description.trim() : null,
      vision_fallback_model: form.vision_fallback_model?.trim()
        ? form.vision_fallback_model.trim()
        : null,
      audio_fallback_model: form.audio_fallback_model?.trim()
        ? form.audio_fallback_model.trim()
        : null,
      vision_bridge_prompt: form.vision_bridge_prompt?.trim()
        ? form.vision_bridge_prompt.trim()
        : null,
      audio_bridge_prompt: form.audio_bridge_prompt?.trim()
        ? form.audio_bridge_prompt.trim()
        : null,
      targets:
        form.strategy === 'auto' || form.strategy === 'split' ? [] : form.targets.map((t) => normalizeTargetForKind(t, group.kind)),
      auto: form.strategy === 'auto' ? form.auto : null,
      split: form.strategy === 'split' ? form.split : null,
      mcp_tools: form.strategy === 'split' ? null : form.mcp_tools,
    };
    onUpdateGroup((g) => {
      if (editIdx !== null) {
        g.combos[editIdx] = saved;
      } else {
        g.combos.push(saved);
      }
    });
    setDrawerOpen(false);
    onEditIdChange(null);
    onToast('Added to draft. Review changes to apply.');
  };

  const filtered = group.combos.filter((c) => {
    const isMulti = c.targets.length > 1 || c.strategy === 'auto' || c.strategy === 'split';
    if (kindFilter === 'combo' && !isMulti) return false;
    if (kindFilter === 'single' && isMulti) return false;
    if (strategyFilter !== 'all' && c.strategy !== strategyFilter) return false;
    if (search.trim()) {
      const q = search.trim().toLowerCase();
      const hay = [c.id, ...(c.aliases || []), ...c.targets.map((t) => `${t.provider}/${t.model}`)]
        .join(' ')
        .toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  });

  const healthMap = new Map<string, TargetHealthSnapshot>();
  for (const h of healthSnapshots) {
    healthMap.set(`${h.model_id}|${h.provider}|${h.target_model}`, h);
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2.5">
        <div className="flex flex-wrap items-center gap-2 text-xs">
          <div className="inline-flex rounded-lg border border-slate-200 dark:border-slate-700 overflow-hidden">
            {(['all', 'combo', 'single'] as const).map((k) => (
              <button
                key={k}
                onClick={() => setKindFilter(k)}
                className={`px-2.5 py-1.5 font-medium ${
                  kindFilter === k
                    ? 'bg-[#1155CB] text-white'
                    : 'bg-white dark:bg-[#111827] text-slate-600 dark:text-slate-300'
                }`}
              >
                {k === 'all' ? 'All' : k === 'combo' ? 'Combos' : 'Single models'}
              </button>
            ))}
          </div>
          <select
            value={strategyFilter}
            onChange={(e) => setStrategyFilter(e.target.value)}
            className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827]"
          >
            <option value="all">All strategies</option>
            <option value="priority">priority</option>
            <option value="round_robin">round_robin</option>
            <option value="weighted">weighted</option>
            <option value="random">random</option>
            <option value="auto">auto</option>
            {group.kind === 'llm' && <option value="split">split</option>}
          </select>
          <div className="relative">
            <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-2" />
            <input
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="Search combos..."
              className="pl-8 pr-3 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827]"
            />
          </div>
        </div>

        <div className="flex items-center gap-2">
          <button
            onClick={async () => {
              await api.resetGatewayCooldown(gatewayId);
              onToast(`Cooldowns reset for "${gatewayId}".`);
            }}
            className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 text-xs hover:border-[#1155CB]"
          >
            <RotateCcw className="w-3.5 h-3.5" /> Reset Cooldowns
          </button>
          <button
            onClick={openNew}
            className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
          >
            <Plus className="w-4 h-4" /> Add Combo
          </button>
        </div>
      </div>

      {group.combos.length === 0 ? (
        <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center space-y-3">
          <div className="text-sm font-medium text-slate-700 dark:text-slate-200">
            No combos yet
          </div>
          <p className="text-xs text-slate-500">
            Create a combo to map a requested model name to one or more provider targets in group{' '}
            <span className="font-mono">{gatewayId}</span>.
          </p>
          <div className="flex flex-wrap items-center justify-center gap-2 pt-1">
            <button
              onClick={openNew}
              className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
            >
              <Plus className="w-4 h-4" /> Create combo
            </button>
            {providerNames.length > 0 && (
              <button
                onClick={() => {
                  const firstProvider = providerNames[0];
                  const firstModel = quickComboModelForKind(group.kind);
                  const candidateBase = `${group.kind}-default`;
                  let newId = candidateBase;
                  let idx = 2;
                  while (group.combos.some((c) => c.id === newId)) {
                    newId = `${candidateBase}-${idx++}`;
                  }
                  const newCombo: GatewayComboConfig = {
                    ...emptyCombo(firstProvider, group.kind),
                    id: newId,
                    targets: [{ ...emptyTarget(firstProvider, group.kind, 1), model: firstModel }],
                  };
                  onUpdateGroup((g) => {
                    g.combos.push(newCombo);
                  });
                  onToast('Added to draft. Review changes to apply.');
                }}
                className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] text-slate-700 dark:text-slate-200"
              >
                Quick single-model combo from provider {providerNames[0]}
              </button>
            )}
          </div>
        </div>
      ) : filtered.length === 0 ? (
        <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center space-y-2 text-xs text-slate-500">
          <div>No combos match the current filter.</div>
          <button
            onClick={() => {
              setKindFilter('all');
              setStrategyFilter('all');
              setSearch('');
            }}
            className="inline-flex items-center gap-1 px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] text-slate-700 dark:text-slate-200"
          >
            Clear filters
          </button>
        </div>
      ) : (
        <div className="space-y-3">
          {filtered.map((c) => {
            const realIdx = group.combos.indexOf(c);
            return (
              <div
                key={c.id}
                className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-2.5"
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-mono font-semibold text-sm">{c.id}</span>
                    <StrategyBadge strategy={c.strategy} />
                    <Badge tone={c.enabled ? 'emerald' : 'neutral'}>
                      {c.enabled ? 'enabled' : 'disabled'}
                    </Badge>
                    {(c.aliases || []).map((al) => (
                      <Badge key={al} tone="neutral">
                        alias: {al}
                      </Badge>
                    ))}
                  </div>
                  <div className="flex items-center gap-1">
                    <button
                      onClick={() => onTestCombo(c.id)}
                      className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-xs"
                    >
                      <Play className="w-3 h-3" /> Test
                    </button>
                    <button
                      onClick={() => onEditIdChange(c.id)}
                      className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-xs"
                    >
                      <Edit2 className="w-3 h-3" /> Edit
                    </button>
                    <button
                      onClick={() => {
                        onUpdateGroup((g) => {
                          g.combos.splice(realIdx, 1);
                        });
                        onToast(`Deleted combo "${c.id}" from draft.`);
                      }}
                      className="p-1.5 rounded border border-slate-200 dark:border-slate-700 text-red-600 hover:bg-red-50 dark:hover:bg-red-950/30"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </button>
                  </div>
                </div>

                {c.strategy === 'split' && c.split && (
                  <p className="text-[11px] text-slate-500">
                    {c.split.planner} → {c.split.worker} ({c.split.max_parallel} parallel) → {c.split.merge === 'join' ? 'join' : c.split.aggregator}
                  </p>
                )}
                {c.strategy === 'auto' && c.auto && (
                  <div className="flex flex-wrap items-center gap-2 text-xs">
                    <Badge tone="neutral">
                      decision: {c.auto.decision_gateway}/{c.auto.decision_combo}
                    </Badge>
                    <Badge tone="neutral">mode: {c.auto.mode}</Badge>
                    {c.auto.fast_combo && <Badge tone="emerald">fast: {c.auto.fast_combo}</Badge>}
                    {c.auto.strong_combo && (
                      <Badge tone="blue">strong: {c.auto.strong_combo}</Badge>
                    )}
                    {c.auto.rules && c.auto.rules.length > 0 && (
                      <Badge tone="neutral">{c.auto.rules.length} rule(s)</Badge>
                    )}
                    {c.auto.shadow && <Badge tone="amber">shadow</Badge>}
                  </div>
                )}

                {c.targets.length > 0 && (
                  <div className="flex flex-wrap gap-2 text-xs">
                    {[...c.targets]
                      .sort((a, b) => a.priority - b.priority)
                      .map((t, i) => {
                        const h = healthMap.get(`${c.id}|${t.provider}|${t.model}`);
                        return (
                          <div
                            key={`${t.provider}:${t.model}:${i}`}
                            className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg border font-mono ${
                              !t.enabled
                                ? 'opacity-50 border-slate-200 dark:border-slate-800'
                                : h && !h.healthy
                                  ? 'border-amber-300 bg-amber-50/60 dark:border-amber-800 dark:bg-amber-950/30'
                                  : 'border-slate-200 dark:border-slate-700 bg-slate-50 dark:bg-slate-900'
                            }`}
                          >
                            <span className="text-slate-400">#{t.priority}</span>
                            <span>
                              {t.provider}/{t.model}
                            </span>
                            {!t.enabled && <span className="text-[10px] text-amber-600">off</span>}
                            {t.unit_cost != null && (
                              <span className="text-[10px] text-slate-400">${t.unit_cost}/u</span>
                            )}
                          </div>
                        );
                      })}
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}

      <Drawer
        open={drawerOpen}
        title={editIdx !== null ? `Edit Combo: ${form.id}` : `New Combo in ${gatewayId}`}
        subtitle={`Targets must reference providers in "${gatewayId}"`}
        onClose={() => {
          setDrawerOpen(false);
          onEditIdChange(null);
        }}
        footer={
          <>
            <button
              onClick={() => {
                setDrawerOpen(false);
                onEditIdChange(null);
              }}
              className="px-3.5 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              onClick={saveCombo}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
            >
              Save Combo
            </button>
          </>
        }
      >
        <div className="space-y-3 text-xs">
          <div className="grid grid-cols-2 gap-3">
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Combo ID</span>
              <input
                value={form.id}
                onChange={(e) => setForm((f) => ({ ...f, id: e.target.value }))}
                placeholder="my-combo"
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Strategy</span>
              <select
                value={form.strategy}
                onChange={(e) => {
                  const next = e.target.value as LlmRoutingStrategy;
                  setForm((f) => ({
                    ...f,
                    strategy: next,
                    split: next === 'split' ? (f.split ?? defaultSplitConfig(splitCombos)) : null,
                    auto:
                      next === 'auto'
                        ? (f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos))
                        : null,
                  }));
                }}
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                <option value="priority">priority</option>
                <option value="round_robin">round_robin</option>
                <option value="weighted">weighted</option>
                <option value="random">random</option>
                {group.kind === 'llm' && <option value="auto">auto (classifier)</option>}
                {group.kind === 'llm' && <option value="split">Split (plan → parallel → merge)</option>}
              </select>
            </label>
          </div>

          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">
              Aliases (comma-separated)
            </span>
            <input
              value={aliasesInput}
              onChange={(e) => setAliasesInput(e.target.value)}
              placeholder={aliasPlaceholderForKind(group.kind)}
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>

          <div className="grid grid-cols-3 gap-2.5">
            <label className="block col-span-1">
              <span className="font-medium text-slate-600 dark:text-slate-300">Cooldown (sec)</span>
              <input
                type="number"
                min={0}
                value={form.cooldown_seconds ?? ''}
                onChange={(e) =>
                  setForm((f) => ({
                    ...f,
                    cooldown_seconds: e.target.value ? Number(e.target.value) : null,
                  }))
                }
                placeholder="60"
                className="mt-1 w-full px-2.5 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block col-span-1">
              <span className="font-medium text-slate-600 dark:text-slate-300">Max Retries</span>
              <input
                type="number"
                min={0}
                value={form.max_retries ?? ''}
                onChange={(e) =>
                  setForm((f) => ({
                    ...f,
                    max_retries: e.target.value ? Number(e.target.value) : null,
                  }))
                }
                placeholder="3"
                className="mt-1 w-full px-2.5 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block col-span-1">
              <span className="font-medium text-slate-600 dark:text-slate-300">Description</span>
              <input
                value={form.description || ''}
                onChange={(e) => setForm((f) => ({ ...f, description: e.target.value || null }))}
                placeholder="Optional note"
                className="mt-1 w-full px-2.5 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          </div>

          {(group.kind === 'llm' ||
            form.vision_fallback_model ||
            form.audio_fallback_model ||
            form.vision_bridge_prompt ||
            form.audio_bridge_prompt) && (
            <div className="p-3 rounded-lg border border-slate-200 dark:border-slate-800 bg-slate-50/50 dark:bg-slate-900/30 space-y-2">
              <div className="font-semibold text-slate-700 dark:text-slate-200">
                Multimodal Fallback Bridges
              </div>
              <div className="grid grid-cols-2 gap-2.5">
                <label className="block">
                  <span className="text-slate-600 dark:text-slate-300">Vision Fallback Model</span>
                  <input
                    value={form.vision_fallback_model || ''}
                    onChange={(e) =>
                      setForm((f) => ({ ...f, vision_fallback_model: e.target.value || null }))
                    }
                    placeholder="e.g. vision-helper or provider/model"
                    className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </label>
                <label className="block">
                  <span className="text-slate-600 dark:text-slate-300">Audio Fallback Model</span>
                  <input
                    value={form.audio_fallback_model || ''}
                    onChange={(e) =>
                      setForm((f) => ({ ...f, audio_fallback_model: e.target.value || null }))
                    }
                    placeholder="e.g. audio-helper or provider/model"
                    className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </label>
              </div>
              <div className="grid grid-cols-2 gap-2.5">
                <label className="block">
                  <span className="text-slate-600 dark:text-slate-300">Vision Bridge Prompt</span>
                  <textarea
                    rows={2}
                    value={form.vision_bridge_prompt || ''}
                    onChange={(e) =>
                      setForm((f) => ({ ...f, vision_bridge_prompt: e.target.value || null }))
                    }
                    placeholder="Optional prompt for vision extraction"
                    className="mt-1 w-full px-2.5 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </label>
                <label className="block">
                  <span className="text-slate-600 dark:text-slate-300">Audio Bridge Prompt</span>
                  <textarea
                    rows={2}
                    value={form.audio_bridge_prompt || ''}
                    onChange={(e) =>
                      setForm((f) => ({ ...f, audio_bridge_prompt: e.target.value || null }))
                    }
                    placeholder="Optional prompt for audio extraction"
                    className="mt-1 w-full px-2.5 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </label>
              </div>
            </div>
          )}

          {group.kind === 'llm' && form.strategy !== 'split' && (
            <McpComboFields value={form.mcp_tools}
              servers={Object.entries(draft.mcp?.servers ?? {}).filter(([, server]) => server.enabled !== false).map(([name]) => name)}
              onChange={(value) => setForm((current) => ({ ...current, mcp_tools: value }))} />
          )}

          {group.kind === 'llm' && (
            <section className="space-y-3 rounded-lg border border-slate-200 p-3 dark:border-slate-700">
              <h3 className="font-semibold">JSON Guard</h3>
              <label className="flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={form.json_guard?.enabled ?? true}
                  onChange={(e) => {
                    const enabled = e.target.checked;
                    setForm((f) => ({
                      ...f,
                      json_guard: { enabled, max_repairs: f.json_guard?.max_repairs ?? 2, repair_strategy: 'same_then_next' },
                    }));
                  }}
                />
                Validate structured output
              </label>
              {(form.json_guard?.enabled ?? true) && (
                <label className="block">
                  Max repairs
                  <input
                    type="number"
                    min={0}
                    max={8}
                    value={form.json_guard?.max_repairs ?? 2}
                    onChange={(e) => {
                      const max = e.target.valueAsNumber;
                      const max_repairs = Number.isFinite(max) ? Math.max(0, Math.min(8, Math.trunc(max))) : 0;
                      setForm((f) => ({
                        ...f,
                        json_guard: { enabled: true, max_repairs, repair_strategy: 'same_then_next' },
                      }));
                    }}
                    className="mt-1 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 dark:border-slate-700 dark:bg-slate-900"
                  />
                  <span className="mt-1 block text-slate-500">Retry the same target first, then follow combo order.</span>
                </label>
              )}
            </section>
          )}

          {group.kind === 'llm' && (
            <section className="space-y-3 rounded-lg border border-slate-200 p-3 dark:border-slate-700">
              <h3 className="font-semibold">Cache</h3>
              <label className="flex items-center gap-2">
                <input type="checkbox" checked={cache.enabled} onChange={(e) => updateCache({ enabled: e.target.checked })} />
                Enable response cache
              </label>
              {(cache.enabled || form.cache?.semantic) && (
                <>
                  <div className="grid gap-2 sm:grid-cols-2">
                    <label className="block">
                      TTL (seconds)
                      <input type="number" min="1" value={cache.ttl_secs} onChange={(e) => updateCache({ ttl_secs: Number(e.target.value) })}
                        className="mt-1 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 dark:border-slate-700 dark:bg-slate-900" />
                    </label>
                    <label className="block">
                      Max entries
                      <input type="number" min="1" value={cache.max_entries} onChange={(e) => updateCache({ max_entries: Number(e.target.value) })}
                        className="mt-1 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 dark:border-slate-700 dark:bg-slate-900" />
                    </label>
                  </div>
                  <label className="flex items-center gap-2">
                    <input type="checkbox" checked={cache.allow_nonzero_temperature} onChange={(e) => updateCache({ allow_nonzero_temperature: e.target.checked })} />
                    Allow caching requests with positive temperature
                  </label>
                  <label className="flex items-center gap-2">
                    <input type="checkbox" checked={cache.semantic} onChange={(e) => updateCache({ semantic: e.target.checked })} />
                    Match similar text prompts
                  </label>
                  {cache.semantic && (
                    <div className="grid gap-2 sm:grid-cols-3">
                      <label className="block">
                        Embedding gateway
                        <select value={cache.embedding_gateway ?? ''} onChange={(e) => updateCache({ embedding_gateway: e.target.value || null, embedding_combo: null })}
                          className="mt-1 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 dark:border-slate-700 dark:bg-slate-900">
                          <option value="">Select gateway</option>
                          {embeddingGateways.map(([id]) => <option key={id}>{id}</option>)}
                        </select>
                      </label>
                      <label className="block">
                        Embedding combo
                        <select value={cache.embedding_combo ?? ''} onChange={(e) => updateCache({ embedding_combo: e.target.value || null })}
                          className="mt-1 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 dark:border-slate-700 dark:bg-slate-900">
                          <option value="">Select combo</option>
                          {embeddingCombos.map(({ id }) => <option key={id}>{id}</option>)}
                        </select>
                      </label>
                      <label className="block">
                        Similarity threshold
                        <input type="number" min="0" max="1" step="0.01" value={cache.similarity_threshold}
                          onChange={(e) => updateCache({ similarity_threshold: Number(e.target.value) })}
                          className="mt-1 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 dark:border-slate-700 dark:bg-slate-900" />
                      </label>
                    </div>
                  )}
                </>
              )}
            </section>
          )}

          {form.strategy === 'split' && form.split ? (
            <SplitConfigFields
              value={form.split}
              combos={splitCombos.map((combo) => combo.id)}
              onChange={(split) => setForm((current) => ({ ...current, split }))}
            />
          ) : form.strategy === 'auto' ? (
            <div className="p-3 rounded-lg border border-purple-200 dark:border-purple-900/60 bg-purple-50/40 dark:bg-purple-950/20 space-y-3">
              <div className="flex items-center justify-between gap-2">
                <span className="font-semibold text-purple-900 dark:text-purple-200">
                  Classifier Auto Routing
                </span>
                <a
                  href={buildHref('usage', { tab: 'live', event: 'auto_decision' })}
                  onClick={(e) => {
                    if (!isModifiedEvent(e) && onOpenAutoLogs) {
                      e.preventDefault();
                      setDrawerOpen(false);
                      onOpenAutoLogs();
                    }
                  }}
                  className="text-[11px] font-medium text-[#1155CB] dark:text-blue-400 hover:underline"
                >
                  Recent auto requests →
                </a>
              </div>

              {decisionGateways.length === 0 && (
                <p className="text-[11px] text-amber-700 dark:text-amber-300">
                  No gateway group with kind &quot;decision&quot; exists yet. Add a Decision gateway
                  group from the sidebar first.
                </p>
              )}

              <div className="grid grid-cols-2 gap-2.5">
                <label className="block">
                  <span className="text-slate-600 dark:text-slate-300">Decision Gateway</span>
                  <select
                    value={form.auto?.decision_gateway || ''}
                    onChange={(e) => {
                      const nextGw = e.target.value;
                      const gwObj = draft.gateways?.[nextGw];
                      const nextCombo = gwObj?.combos[0]?.id || '';
                      setForm((f) => ({
                        ...f,
                        auto: {
                          ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                          decision_gateway: nextGw,
                          decision_combo: nextCombo,
                        },
                      }));
                    }}
                    className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  >
                    <option value="">— select —</option>
                    {decisionGateways.map(([id]) => (
                      <option key={id} value={id}>
                        {id}
                      </option>
                    ))}
                  </select>
                </label>

                <label className="block">
                  <span className="text-slate-600 dark:text-slate-300">Decision Combo</span>
                  <select
                    value={form.auto?.decision_combo || ''}
                    onChange={(e) =>
                      setForm((f) => ({
                        ...f,
                        auto: {
                          ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                          decision_combo: e.target.value,
                        },
                      }))
                    }
                    className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  >
                    <option value="">— select —</option>
                    {(draft.gateways?.[form.auto?.decision_gateway || '']?.combos || []).map((c) => (
                      <option key={c.id} value={c.id}>
                        {c.id}
                      </option>
                    ))}
                  </select>
                </label>
              </div>

              <div className="grid grid-cols-3 gap-2.5">
                <label className="block">
                  <span className="text-slate-600 dark:text-slate-300">Mode</span>
                  <select
                    value={form.auto?.mode || 'difficulty'}
                    onChange={(e) =>
                      setForm((f) => ({
                        ...f,
                        auto: {
                          ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                          mode: e.target.value as ComboAutoMode,
                        },
                      }))
                    }
                    className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  >
                    <option value="difficulty">difficulty</option>
                    <option value="rules">rules</option>
                  </select>
                </label>

                <label className="block">
                  <span className="text-slate-600 dark:text-slate-300">Threshold</span>
                  <input
                    type="number"
                    min={0.5}
                    max={1}
                    step={0.05}
                    value={form.auto?.fast_threshold ?? 0.85}
                    onChange={(e) =>
                      setForm((f) => ({
                        ...f,
                        auto: {
                          ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                          fast_threshold: Number(e.target.value) || 0.85,
                        },
                      }))
                    }
                    className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </label>

                <label className="block">
                  <span className="text-slate-600 dark:text-slate-300">Timeout (ms)</span>
                  <input
                    type="number"
                    min={1}
                    max={10000}
                    step={50}
                    value={form.auto?.timeout_ms ?? 750}
                    onChange={(e) =>
                      setForm((f) => ({
                        ...f,
                        auto: {
                          ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                          timeout_ms: Number(e.target.value) || 750,
                        },
                      }))
                    }
                    className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </label>
              </div>

              {(form.auto?.mode || 'difficulty') === 'difficulty' ? (
                <div className="grid grid-cols-2 gap-2.5">
                  <label className="block">
                    <span className="text-slate-600 dark:text-slate-300">Fast Combo</span>
                    <select
                      value={form.auto?.fast_combo || ''}
                      onChange={(e) =>
                        setForm((f) => ({
                          ...f,
                          auto: {
                            ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                            fast_combo: e.target.value || null,
                          },
                        }))
                      }
                      className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    >
                      <option value="">— none —</option>
                      {nonAutoCombos.map((c) => (
                        <option key={c.id} value={c.id}>
                          {c.id}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="block">
                    <span className="text-slate-600 dark:text-slate-300">Strong Combo</span>
                    <select
                      value={form.auto?.strong_combo || ''}
                      onChange={(e) =>
                        setForm((f) => ({
                          ...f,
                          auto: {
                            ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                            strong_combo: e.target.value || null,
                          },
                        }))
                      }
                      className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    >
                      <option value="">— none —</option>
                      {nonAutoCombos.map((c) => (
                        <option key={c.id} value={c.id}>
                          {c.id}
                        </option>
                      ))}
                    </select>
                  </label>
                </div>
              ) : (
                <div className="space-y-2">
                  <label className="block">
                    <span className="text-slate-600 dark:text-slate-300">Default Fallback Combo</span>
                    <select
                      value={form.auto?.strong_combo || ''}
                      onChange={(e) =>
                        setForm((f) => ({
                          ...f,
                          auto: {
                            ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                            strong_combo: e.target.value || null,
                          },
                        }))
                      }
                      className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    >
                      <option value="">— none —</option>
                      {nonAutoCombos.map((c) => (
                        <option key={c.id} value={c.id}>
                          {c.id}
                        </option>
                      ))}
                    </select>
                  </label>

                  <div className="flex items-center justify-between">
                    <span className="font-medium text-slate-600 dark:text-slate-300">
                      Classification Rules ({form.auto?.rules?.length || 0})
                    </span>
                    <button
                      type="button"
                      onClick={() =>
                        setForm((f) => {
                          const base = f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos);
                          return {
                            ...f,
                            auto: {
                              ...base,
                              rules: [
                                ...(base.rules || []),
                                { condition: '', combo: nonAutoCombos[0]?.id || '' },
                              ],
                            },
                          };
                        })
                      }
                      className="px-2 py-0.5 rounded border border-slate-300 dark:border-slate-700"
                    >
                      + Add Rule
                    </button>
                  </div>

                  {(form.auto?.rules || []).map((rule, rIdx) => (
                    <div key={rIdx} className="grid grid-cols-[1fr_140px_28px] gap-1.5 items-center">
                      <input
                        value={rule.condition}
                        placeholder="Condition (e.g. Write code or debug)"
                        onChange={(e) =>
                          setForm((f) => {
                            const base =
                              f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos);
                            const rules = [...(base.rules || [])];
                            rules[rIdx] = { ...rule, condition: e.target.value };
                            return { ...f, auto: { ...base, rules } };
                          })
                        }
                        className="px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                      <select
                        value={rule.combo}
                        onChange={(e) =>
                          setForm((f) => {
                            const base =
                              f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos);
                            const rules = [...(base.rules || [])];
                            rules[rIdx] = { ...rule, combo: e.target.value };
                            return { ...f, auto: { ...base, rules } };
                          })
                        }
                        className="px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      >
                        {nonAutoCombos.map((c) => (
                          <option key={c.id} value={c.id}>
                            {c.id}
                          </option>
                        ))}
                      </select>
                      <button
                        type="button"
                        onClick={() =>
                          setForm((f) => {
                            const base =
                              f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos);
                            return {
                              ...f,
                              auto: {
                                ...base,
                                rules: (base.rules || []).filter((_, j) => j !== rIdx),
                              },
                            };
                          })
                        }
                        className="p-1 text-red-500"
                      >
                        <Trash2 className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  ))}
                </div>
              )}

              <label className="inline-flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={!!form.auto?.shadow}
                  onChange={(e) =>
                    setForm((f) => ({
                      ...f,
                      auto: {
                        ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                        shadow: e.target.checked,
                      },
                    }))
                  }
                />
                <span>Shadow mode (classify &amp; log only, serve default combo)</span>
              </label>
            </div>
          ) : (
            <div className="space-y-2">
            <div className="flex items-center justify-between">
              <span className="font-semibold text-slate-700 dark:text-slate-200">
                Upstream Targets ({form.targets.length})
              </span>
              <button
                type="button"
                disabled={!providerNames.length}
                onClick={() =>
                  setForm((f) => ({
                    ...f,
                    targets: [
                      ...f.targets,
                      emptyTarget(providerNames[0] || '', group.kind, f.targets.length + 1),
                    ],
                  }))
                }
                className="px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 disabled:opacity-40"
              >
                + Add Target
              </button>
            </div>

            {form.targets.map((t, idx) => (
              <div
                key={idx}
                draggable
                onDragStart={() => setDragIdx(idx)}
                onDragOver={(e) => e.preventDefault()}
                onDrop={() => {
                  if (dragIdx !== null && dragIdx !== idx) {
                    setForm((f) => ({
                      ...f,
                      targets: reorderTargetsWithPriority(f.targets, dragIdx, idx),
                    }));
                  }
                  setDragIdx(null);
                }}
                onDragEnd={() => setDragIdx(null)}
                className={`p-2.5 rounded-lg border space-y-2 ${
                  dragIdx === idx
                    ? 'border-[#1155CB] bg-blue-50/40 dark:bg-blue-950/20'
                    : 'border-slate-200 dark:border-slate-700'
                }`}
              >
                <div className="flex items-start gap-2">
                  <span
                    title="Drag to reorder target"
                    className="pt-1.5 text-slate-400 cursor-grab active:cursor-grabbing shrink-0"
                  >
                    <GripVertical className="w-3.5 h-3.5" />
                  </span>
                  <div className="flex-1 min-w-0 grid grid-cols-1 gap-2">
                    <select
                      value={t.provider}
                      onChange={(e) => {
                        const nextProv = e.target.value;
                        setForm((f) => {
                          const arr = [...f.targets];
                          arr[idx] = { ...t, provider: nextProv };
                          return { ...f, targets: arr };
                        });
                      }}
                      className="px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    >
                      {!providerNames.includes(t.provider) && (
                        <option value={t.provider}>{t.provider} (missing)</option>
                      )}
                      {providerNames.map((p) => (
                        <option key={p} value={p}>
                          {p}
                        </option>
                      ))}
                    </select>

                    <TargetModelInput
                      gatewayId={gatewayId}
                      kind={group.kind}
                      provider={t.provider}
                      providerConfig={group.providers[t.provider]}
                      catalog={catalog}
                      datalistId={`gw-models-${idx}`}
                      value={t.model}
                      decisionCombos={(() => {
                        const prov = group.providers[t.provider];
                        if (prov?.format !== 'decision') return undefined;
                        const decId = prov.decision_gateway?.trim();
                        const decGw =
                          (decId ? draft.gateways?.[decId] : undefined) ??
                          decisionGateways[0]?.[1];
                        return (decGw?.combos || []).filter((c) => c.enabled).map((c) => c.id);
                      })()}
                      onChange={(modelVal) =>
                        setForm((f) => {
                          const arr = [...f.targets];
                          arr[idx] = { ...t, model: modelVal };
                          return { ...f, targets: arr };
                        })
                      }
                      onApplyCost={
                        isUnitCostKind
                          ? undefined
                          : (inCost, outCost) =>
                              setForm((f) => {
                                const arr = [...f.targets];
                                arr[idx] = {
                                  ...arr[idx],
                                  input_cost_per_million: inCost,
                                  output_cost_per_million: outCost,
                                };
                                return { ...f, targets: arr };
                              })
                      }
                    />
                  </div>
                </div>

                <div className="flex flex-wrap items-center gap-3">
                  <label className="inline-flex items-center gap-1">
                    <input
                      type="checkbox"
                      checked={t.enabled}
                      onChange={(e) =>
                        setForm((f) => {
                          const arr = [...f.targets];
                          arr[idx] = { ...t, enabled: e.target.checked };
                          return { ...f, targets: arr };
                        })
                      }
                    />
                    <span className={t.enabled ? 'text-slate-500' : 'text-amber-600 font-medium'}>
                      {t.enabled ? 'Enabled' : 'Disabled'}
                    </span>
                  </label>
                  <label className="inline-flex items-center gap-1">
                    <span className="text-slate-500">Priority</span>
                    <input
                      type="number"
                      min={1}
                      value={t.priority}
                      onChange={(e) =>
                        setForm((f) => {
                          const arr = [...f.targets];
                          arr[idx] = { ...t, priority: Number(e.target.value) || 1 };
                          return { ...f, targets: arr };
                        })
                      }
                      className="w-12 px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                  </label>
                  <label className="inline-flex items-center gap-1">
                    <span className="text-slate-500">Weight</span>
                    <input
                      type="number"
                      min={1}
                      value={t.weight}
                      onChange={(e) =>
                        setForm((f) => {
                          const arr = [...f.targets];
                          arr[idx] = { ...t, weight: Number(e.target.value) || 1 };
                          return { ...f, targets: arr };
                        })
                      }
                      className="w-12 px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                  </label>

                  {isUnitCostKind ? (
                    <label className="inline-flex items-center gap-1">
                      <span className="text-slate-500">{unitCostLabelForKind(group.kind)}</span>
                      <input
                        type="number"
                        step="0.0001"
                        min={0}
                        value={t.unit_cost ?? ''}
                        onChange={(e) =>
                          setForm((f) => {
                            const arr = [...f.targets];
                            arr[idx] = {
                              ...t,
                              unit_cost: e.target.value ? Number(e.target.value) : null,
                            };
                            return { ...f, targets: arr };
                          })
                        }
                        className="w-20 px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                  ) : (
                    <>
                      <label className="inline-flex items-center gap-1">
                        <span className="text-slate-500">Input $/1M tokens</span>
                        <input
                          type="number"
                          step="0.01"
                          value={t.input_cost_per_million ?? 0}
                          onChange={(e) =>
                            setForm((f) => {
                              const arr = [...f.targets];
                              arr[idx] = {
                                ...t,
                                input_cost_per_million: Number(e.target.value) || 0,
                              };
                              return { ...f, targets: arr };
                            })
                          }
                          className="w-16 px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                      <label className="inline-flex items-center gap-1">
                        <span className="text-slate-500">Output $/1M tokens</span>
                        <input
                          type="number"
                          step="0.01"
                          value={t.output_cost_per_million ?? 0}
                          onChange={(e) =>
                            setForm((f) => {
                              const arr = [...f.targets];
                              arr[idx] = {
                                ...t,
                                output_cost_per_million: Number(e.target.value) || 0,
                              };
                              return { ...f, targets: arr };
                            })
                          }
                          className="w-16 px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                    </>
                  )}

                  {group.kind === 'llm' && (
                    <div className="flex items-center gap-2.5 text-[11px] text-slate-600 dark:text-slate-300">
                      <label className="inline-flex items-center gap-1">
                        <input
                          type="checkbox"
                          checked={t.supports_vision ?? true}
                          onChange={(e) =>
                            setForm((f) => {
                              const arr = [...f.targets];
                              arr[idx] = { ...t, supports_vision: e.target.checked };
                              return { ...f, targets: arr };
                            })
                          }
                        />
                        <span>Vision</span>
                      </label>
                      <label className="inline-flex items-center gap-1">
                        <input
                          type="checkbox"
                          checked={t.supports_audio ?? false}
                          onChange={(e) =>
                            setForm((f) => {
                              const arr = [...f.targets];
                              arr[idx] = { ...t, supports_audio: e.target.checked };
                              return { ...f, targets: arr };
                            })
                          }
                        />
                        <span>Audio</span>
                      </label>
                      <label className="inline-flex items-center gap-1">
                        <input
                          type="checkbox"
                          checked={t.supports_tools ?? true}
                          onChange={(e) =>
                            setForm((f) => {
                              const arr = [...f.targets];
                              arr[idx] = { ...t, supports_tools: e.target.checked };
                              return { ...f, targets: arr };
                            })
                          }
                        />
                        <span>Tools</span>
                      </label>
                    </div>
                  )}

                  {group.kind === 'llm' && t.supports_tools !== false && nativeTools && (
                    <TargetNativeTools
                      capabilities={nativeTools}
                      target={t}
                      provider={group.providers[t.provider]}
                      onChange={(tools) =>
                        setForm((current) => ({
                          ...current,
                          targets: current.targets.map((target, index) =>
                            index === idx ? { ...target, native_tools: tools } : target,
                          ),
                        }))
                      }
                    />
                  )}

                  <div className="ml-auto flex items-center gap-1">
                    {idx > 0 && (
                      <button
                        type="button"
                        aria-label="Move target up"
                        onClick={() =>
                          setForm((f) => ({
                            ...f,
                            targets: reorderTargetsWithPriority(f.targets, idx, idx - 1),
                          }))
                        }
                        className="p-1 text-slate-500 hover:text-slate-800"
                      >
                        <ArrowUp className="w-3 h-3" />
                      </button>
                    )}
                    {idx < form.targets.length - 1 && (
                      <button
                        type="button"
                        aria-label="Move target down"
                        onClick={() =>
                          setForm((f) => ({
                            ...f,
                            targets: reorderTargetsWithPriority(f.targets, idx, idx + 1),
                          }))
                        }
                        className="p-1 text-slate-500 hover:text-slate-800"
                      >
                        <ArrowDown className="w-3 h-3" />
                      </button>
                    )}
                    <button
                      type="button"
                      aria-label="Delete target"
                      onClick={() =>
                        setForm((f) => ({
                          ...f,
                          targets: f.targets.filter((_, j) => j !== idx),
                        }))
                      }
                      className="p-1 text-red-500"
                    >
                      <Trash2 className="w-3 h-3" />
                    </button>
                  </div>
                </div>

                {group.kind === 'live' && (
                  <div className="pt-2 border-t border-slate-200 dark:border-slate-800 grid grid-cols-2 sm:grid-cols-3 gap-2 text-[11px]">
                    <label className="space-y-0.5">
                      <span className="text-slate-500">Max Concurrent Sessions</span>
                      <input
                        type="number"
                        min={1}
                        placeholder="unlimited"
                        value={t.max_concurrent_sessions ?? ''}
                        onChange={(e) =>
                          setForm((f) => {
                            const arr = [...f.targets];
                            arr[idx] = {
                              ...arr[idx],
                              max_concurrent_sessions: e.target.value ? Number(e.target.value) : null,
                            };
                            return { ...f, targets: arr };
                          })
                        }
                        className="w-full px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                    <label className="space-y-0.5">
                      <span className="text-slate-500">Default Voice</span>
                      <input
                        type="text"
                        placeholder="e.g. Aoede, Puck"
                        value={t.default_voice ?? ''}
                        onChange={(e) =>
                          setForm((f) => {
                            const arr = [...f.targets];
                            arr[idx] = {
                              ...arr[idx],
                              default_voice: e.target.value.trim() ? e.target.value : null,
                            };
                            return { ...f, targets: arr };
                          })
                        }
                        className="w-full px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                    <label className="space-y-0.5">
                      <span className="text-slate-500">Context Compression</span>
                      <select
                        value={t.context_compression ?? 'auto'}
                        onChange={(e) =>
                          setForm((f) => {
                            const arr = [...f.targets];
                            arr[idx] = {
                              ...arr[idx],
                              context_compression: e.target.value as 'auto' | 'off',
                            };
                            return { ...f, targets: arr };
                          })
                        }
                        className="w-full px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      >
                        <option value="auto">auto</option>
                        <option value="off">off</option>
                      </select>
                    </label>
                    <label className="space-y-0.5">
                      <span className="text-slate-500">Audio In $/1M</span>
                      <input
                        type="number"
                        step="0.01"
                        min={0}
                        placeholder="default"
                        value={t.audio_input_cost_per_million ?? ''}
                        onChange={(e) =>
                          setForm((f) => {
                            const arr = [...f.targets];
                            arr[idx] = {
                              ...arr[idx],
                              audio_input_cost_per_million: e.target.value !== '' ? Number(e.target.value) : null,
                            };
                            return { ...f, targets: arr };
                          })
                        }
                        className="w-full px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                    <label className="space-y-0.5">
                      <span className="text-slate-500">Audio Out $/1M</span>
                      <input
                        type="number"
                        step="0.01"
                        min={0}
                        placeholder="default"
                        value={t.audio_output_cost_per_million ?? ''}
                        onChange={(e) =>
                          setForm((f) => {
                            const arr = [...f.targets];
                            arr[idx] = {
                              ...arr[idx],
                              audio_output_cost_per_million: e.target.value !== '' ? Number(e.target.value) : null,
                            };
                            return { ...f, targets: arr };
                          })
                        }
                        className="w-full px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                    <label className="space-y-0.5">
                      <span className="text-slate-500">Video In $/1M</span>
                      <input
                        type="number"
                        step="0.01"
                        min={0}
                        placeholder="default"
                        value={t.video_input_cost_per_million ?? ''}
                        onChange={(e) =>
                          setForm((f) => {
                            const arr = [...f.targets];
                            arr[idx] = {
                              ...arr[idx],
                              video_input_cost_per_million: e.target.value !== '' ? Number(e.target.value) : null,
                            };
                            return { ...f, targets: arr };
                          })
                        }
                        className="w-full px-1.5 py-0.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                    <label className="inline-flex items-center gap-1.5 col-span-2 sm:col-span-3 pt-1">
                      <input
                        type="checkbox"
                        checked={t.transparent_resume ?? true}
                        onChange={(e) =>
                          setForm((f) => {
                            const arr = [...f.targets];
                            arr[idx] = { ...arr[idx], transparent_resume: e.target.checked };
                            return { ...f, targets: arr };
                          })
                        }
                      />
                      <span className="text-slate-600 dark:text-slate-300">
                        Transparent Resume (inject sessionResumption defaults)
                      </span>
                    </label>
                  </div>
                )}
              </div>
            ))}
          </div>
          )}

          <label className="inline-flex items-center gap-2">
            <input
              type="checkbox"
              checked={form.enabled}
              onChange={(e) => setForm((f) => ({ ...f, enabled: e.target.checked }))}
            />
            <span>Combo enabled</span>
          </label>
          {formErr && <p className="text-red-600 dark:text-red-400">{formErr}</p>}
        </div>
      </Drawer>
    </div>
  );
}

function GroupLogsTab({
  gatewayId,
  onToast,
}: {
  gatewayId: string;
  onToast: (msg: string) => void;
}) {
  const [mode, setMode] = useState<'live' | 'history'>('live');
  const [rows, setRows] = useState<UsageLogRow[]>([]);
  const [total, setTotal] = useState(0);
  const [loading, setLoading] = useState(true);
  const [statusClass, setStatusClass] = useState('all');
  const [selected, setSelected] = useState<UsageLogRow | null>(null);
  const [attempts, setAttempts] = useState<ProviderAttempt[] | null>(null);

  const load = async () => {
    setLoading(true);
    try {
      const page = await api.getUsageLogs({
        limit: 50,
        offset: 0,
        gateway: gatewayId,
        status_class: statusClass === 'all' ? undefined : statusClass,
      });
      setRows(page.rows);
      setTotal(page.total);
    } catch (e) {
      onToast((e as Error).message);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    if (mode === 'history') load();
  }, [gatewayId, statusClass, mode]);

  useEffect(() => {
    if (!selected) {
      setAttempts(null);
      return;
    }
    const ctrl = new AbortController();
    api
      .getProviderAttempts(selected.request_id, ctrl.signal)
      .then((res) => !ctrl.signal.aborted && setAttempts(res.attempts))
      .catch(() => {});
    return () => ctrl.abort();
  }, [selected]);

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
        <div className="flex items-center gap-2">
          <div className="inline-flex rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] p-0.5">
            {(['live', 'history'] as const).map((m) => (
              <button
                key={m}
                type="button"
                onClick={() => setMode(m)}
                className={`px-3 py-1 rounded-md font-medium capitalize ${
                  mode === m
                    ? 'bg-[#1155CB] text-white'
                    : 'text-slate-600 dark:text-slate-300'
                }`}
              >
                {m}
              </button>
            ))}
          </div>
          <Activity className="w-4 h-4 text-[#1155CB]" />
          <span className="font-semibold">Logs for {gatewayId}</span>
          {mode === 'history' && <span className="text-slate-400">({total} total)</span>}
        </div>
        {mode === 'history' && (
          <div className="flex items-center gap-2">
            <select
              value={statusClass}
              onChange={(e) => setStatusClass(e.target.value)}
              className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827]"
            >
              <option value="all">All statuses</option>
              <option value="2xx">2xx success</option>
              <option value="4xx">4xx client error</option>
              <option value="5xx">5xx upstream error</option>
            </select>
            <button
              onClick={load}
              className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700"
            >
              <RefreshCw className="w-3.5 h-3.5" /> Refresh
            </button>
          </div>
        )}
      </div>

      {mode === 'live' ? (
        <LiveLogsPanel fixedGateway={gatewayId} onToast={onToast} />
      ) : (
        <>

      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        {loading ? (
          <div className="p-8 text-center text-xs text-slate-400">Loading logs…</div>
        ) : rows.length === 0 ? (
          <div className="p-8 text-center text-xs text-slate-400">
            No requests recorded for "{gatewayId}" yet.
          </div>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-xs">
              <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500 border-b border-slate-200 dark:border-slate-800">
                <tr>
                  <th className="text-left px-3 py-2.5">Time</th>
                  <th className="text-left px-3 py-2.5">Model / Combo</th>
                  <th className="text-left px-3 py-2.5">Provider</th>
                  <th className="text-left px-3 py-2.5">Status</th>
                  <th className="text-right px-3 py-2.5">Cost</th>
                  <th className="text-right px-3 py-2.5">Latency</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                {groupSplitRows(rows).map((r) => (
                  <tr
                    key={r.request_id}
                    onClick={() => setSelected(r)}
                    className="cursor-pointer hover:bg-slate-50 dark:hover:bg-slate-900/40"
                  >
                    <td className="px-3 py-2 text-slate-500 whitespace-nowrap">
                      {new Date(r.timestamp).toLocaleTimeString()}
                    </td>
                    <td className="px-3 py-2 font-mono">
                      {r.split_parent_id && <span className="ml-3 mr-1 text-slate-400" title={r.split_parent_id}>↳</span>}
                      {r.requested_model}
                    </td>
                    <td className="px-3 py-2 font-mono">
                      {r.resolved_provider}/{r.resolved_model}
                    </td>
                    <td className="px-3 py-2">
                      <div className="inline-flex items-center gap-1.5">
                        <StatusCodeBadge code={r.status_code} />
                        {r.capture_id && (
                          <a
                            href={buildCaptureDetailHref(r.capture_id)}
                            onClick={(e) => {
                              e.stopPropagation();
                              if (isModifiedEvent(e)) return;
                              e.preventDefault();
                              window.history.pushState(null, '', buildCaptureDetailHref(r.capture_id!));
                              window.dispatchEvent(new PopStateEvent('popstate'));
                            }}
                            title="Inspect captured payload"
                            className="inline-flex items-center px-1.5 py-0.5 rounded bg-rose-50 dark:bg-rose-950/40 text-rose-600 dark:text-rose-300 border border-rose-200 dark:border-rose-800/60"
                          >
                            <Camera className="w-2.5 h-2.5" />
                          </a>
                        )}
                      </div>
                    </td>
                    <td className="px-3 py-2 text-right font-mono">${r.cost_usd.toFixed(4)}</td>
                    <td className="px-3 py-2 text-right tabular-nums">
                      {r.latency_ms.toFixed(0)} ms
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>

      <Drawer
        open={!!selected}
        title={selected ? `Request ${selected.request_id}` : ''}
        subtitle={selected ? `${selected.resolved_provider} / ${selected.resolved_model}` : ''}
        onClose={() => setSelected(null)}
      >
        {selected && (
          <div className="space-y-3 text-xs">
            <div>
              <span className="text-slate-500">Status:</span>{' '}
              <StatusCodeBadge code={selected.status_code} />
            </div>
            <div>
              <span className="text-slate-500">Tokens:</span>{' '}
              {selected.total_tokens.toLocaleString()} ·{' '}
              <span className="text-slate-500">Cost:</span> ${selected.cost_usd.toFixed(4)}
            </div>
            {selected.error_message && (
              <div className="p-2.5 rounded bg-red-50 dark:bg-red-950/40 text-red-700 dark:text-red-300 font-mono">
                {selected.error_message}
              </div>
            )}
            <McpUsageTrace key={selected.request_id} row={selected} />
            {(selected.split_parent_id || selected.resolved_provider === 'split') && (
              <SplitUsageGroup
                key={selected.split_parent_id ?? selected.request_id}
                parentId={selected.split_parent_id ?? selected.request_id}
              />
            )}
            <div className="border-t border-slate-200 dark:border-slate-800 pt-3">
              <div className="font-semibold mb-2">Attempts</div>
              {!attempts ? (
                <p className="text-slate-400">Loading…</p>
              ) : attempts.length === 0 ? (
                <p className="text-slate-400">No attempts recorded.</p>
              ) : (
                <ul className="space-y-1.5">
                  {attempts.map((a) => (
                    <li
                      key={a.ordinal}
                      className="flex items-center justify-between p-2 rounded border border-slate-200 dark:border-slate-800 font-mono"
                    >
                      <span>
                        #{a.ordinal} {a.provider}/{a.model} ({a.key_label || '—'})
                      </span>
                      <span>
                        {a.outcome} · {a.latency_ms.toFixed(0)}ms
                      </span>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          </div>
        )}
      </Drawer>
        </>
      )}
    </div>
  );
}
