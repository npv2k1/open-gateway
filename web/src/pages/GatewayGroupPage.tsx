import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  ArrowDown,
  ArrowUp,
  Camera,
  Check,
  Copy,
  Edit2,
  Mic,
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
import { formatCachedAgo, useProviderModels } from '../hooks/useProviderModels';
import { api, getAuthHeaders } from '../lib/api';
import {
  defaultVirtualGroup,
  ensureDefaultGatewayGroup,
  GATEWAY_KIND_META,
  gatewayIcon,
  isDefaultGatewayKindId,
} from '../lib/gatewayMeta';
import { parseBulkKeys } from '../lib/parseBulkKeys';
import { buildCaptureDetailHref, buildGatewayHref, buildHref, GATEWAY_TABS, isModifiedEvent, type GatewayTab } from '../lib/router';
import { CapturesPage } from './CapturesPage';
import type {
  ApiKeyStrategy,
  CatalogProvider,
  ComboAutoConfig,
  ComboAutoMode,
  GatewayComboConfig,
  GatewayConfig,
  GatewayGroupConfig,
  GatewayKind,
  GatewayProviderConfig,
  GatewayProviderFormat,
  GatewayTargetConfig,
  LlmRoutingStrategy,
  ProviderAttempt,
  ProviderKeyHealthSnapshot,
  TargetHealthSnapshot,
  UiStatus,
  UsageLogRow,
} from '../types';

type CredMode = 'single' | 'multi' | 'pool';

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

function emptyTarget(provider: string, priority = 1): GatewayTargetConfig {
  return {
    provider,
    model: '',
    priority,
    weight: 1,
    input_cost_per_million: 0,
    output_cost_per_million: 0,
    unit_cost: null,
    supports_vision: true,
    supports_audio: false,
    supports_tools: true,
    enabled: true,
  };
}

function emptyCombo(defaultProvider: string): GatewayComboConfig {
  return {
    id: '',
    aliases: [],
    strategy: 'priority',
    targets: defaultProvider ? [emptyTarget(defaultProvider, 1)] : [],
    cooldown_seconds: null,
    max_retries: null,
    description: null,
    enabled: true,
  };
}

export function GatewayGroupPage({
  gatewayId,
  activeTab,
  draft,
  status,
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

  useEffect(() => {
    if (!gatewayId && gatewayIds.length > 0) {
      onSelectGateway(gatewayIds[0], activeTab);
    }
  }, [gatewayId, gatewayIds, activeTab, onSelectGateway]);

  if (!draft) {
    return (
      <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-sm text-slate-500">
        Enable <code className="font-mono">[admin] enabled = true</code> to configure gateway groups.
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
                onClick={(e) => {
                  if (isModifiedEvent(e)) return;
                  e.preventDefault();
                  onSelectTab(t);
                }}
                className={`px-3 py-1.5 rounded-lg font-medium capitalize transition-colors ${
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
          gatewayId={resolvedGatewayId}
          group={group}
          draft={draft}
          editId={query.edit || null}
          onEditIdChange={onEditIdChange}
          onUpdateGroup={updateGroup}
          onToast={onToast}
        />
      )}

      {activeTab === 'combos' && (
        <GroupCombosTab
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
        <GroupPlaygroundTab
          gatewayId={resolvedGatewayId}
          group={group}
          basePath={basePath}
          onSelectTab={(t) => onSelectGateway(resolvedGatewayId, t)}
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
  provider,
  datalistId,
  value,
  onChange,
  onApplyCost,
}: {
  gatewayId: string;
  provider: string;
  datalistId: string;
  value: string;
  onChange: (model: string) => void;
  onApplyCost?: (inputPerM: number, outputPerM: number) => void;
}) {
  const { models, metadata, fetchedAt, stale, loading, error, refresh } = useProviderModels(
    gatewayId,
    provider,
  );
  const meta = metadata[value];
  return (
    <div className="space-y-1">
      <div className="flex gap-1">
        <input
          list={datalistId}
          value={value}
          onChange={(e) => onChange(e.target.value)}
          placeholder="upstream model ID"
          className="flex-1 px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
        />
        <datalist id={datalistId}>
          {models.map((m) => (
            <option key={m} value={m} />
          ))}
        </datalist>
        <button
          type="button"
          title={`cached ${formatCachedAgo(fetchedAt)} · Refresh`}
          onClick={() => refresh()}
          className="inline-flex items-center gap-1 px-2 py-1 rounded border border-slate-200 dark:border-slate-700 text-[10px] text-slate-500 hover:border-[#1155CB] shrink-0"
        >
          <RefreshCw className={`w-3 h-3 ${loading ? 'animate-spin' : ''}`} />
          <span>{formatCachedAgo(fetchedAt)}</span>
        </button>
      </div>
      <div className="flex flex-wrap items-center gap-2 text-[10px] text-slate-400">
        {stale && <span className="text-amber-600">stale</span>}
        {error && <span className="text-red-500 truncate max-w-[200px]">{error}</span>}
        {meta?.context_window && <span>ctx {(meta.context_window / 1000).toFixed(0)}k</span>}
        {meta?.input_cost_per_million != null && onApplyCost && (
          <button
            type="button"
            onClick={() =>
              onApplyCost(meta.input_cost_per_million || 0, meta.output_cost_per_million || 0)
            }
            className="text-[#1155CB] hover:underline"
          >
            Fill ${meta.input_cost_per_million.toFixed(2)}/${(meta.output_cost_per_million || 0).toFixed(2)}/M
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

  const curlSnippet = useMemo(() => {
    switch (group.kind) {
      case 'llm':
        return `curl ${fullBase}/chat/completions \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","messages":[{"role":"user","content":"Hello"}]}'`;
      case 'embedding':
        return `curl ${fullBase}/embeddings \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","input":"Hello Open Gateway"}'`;
      case 'decision':
        return `curl ${fullBase}/decisions \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","input":"Customer asks for a refund on order #42","questions":{"route":{"type":"choice","criteria":{"billing":"Payments & refunds","tech":"Technical issue"}},"urgent":{"type":"noul","criteria":"Needs immediate attention"}}}'`;
      case 'stt':
        return `curl ${fullBase}/audio/transcriptions \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -F "model=${sampleCombo}" -F "file=@sample.wav"`;
      case 'tts':
        return `curl ${fullBase}/audio/speech \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","input":"Hello world"}' --output speech.mp3`;
      case 'image':
        return `curl ${fullBase}/images/generations \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","prompt":"A serene lake at dawn","n":1}'`;
      case 'rerank':
        return `curl ${fullBase}/rerank \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","query":"fast gateway","documents":["doc A","doc B"]}'`;
    }
  }, [group.kind, fullBase, sampleCombo]);

  return (
    <div className="space-y-4">
      <div className="grid grid-cols-1 md:grid-cols-4 gap-3.5">
        <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 md:col-span-2">
          <div className="text-xs text-slate-500">Group Base URL</div>
          <div className="mt-1.5 flex items-center justify-between gap-2">
            <code className="text-xs font-mono font-semibold text-slate-900 dark:text-white truncate">
              {fullBase}
            </code>
            <button
              onClick={() => copy('base', fullBase)}
              className="inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-slate-200 dark:border-slate-700 text-xs hover:border-[#1155CB]"
            >
              {copiedKey === 'base' ? <Check className="w-3 h-3" /> : <Copy className="w-3 h-3" />}
              Copy
            </button>
          </div>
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
                ? `Thiết lập ${gatewayId} (${meta.shortLabel})`
                : `Hoàn tất cấu hình ${gatewayId}`}
            </div>
            <p className="text-xs text-slate-500 mt-0.5">
              {isVirtualUnconfigured
                ? `Group này chưa có trong config — thêm provider đầu tiên sẽ tự động tạo [${gatewayId}] vào draft.`
                : 'Tạo ít nhất một combo để dùng endpoint và snippet cho group này.'}
            </p>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-3 gap-2.5 text-xs">
            <div className="p-3 rounded-lg border border-slate-200 dark:border-slate-800 flex items-center justify-between gap-2">
              <div>
                <div className="font-medium">
                  {hasProvider ? '✓ ' : '1. '}Thêm provider
                </div>
                <div className="text-[11px] text-slate-500">
                  {hasProvider ? `${Object.keys(group.providers).length} provider(s)` : 'Kết nối API upstream'}
                </div>
              </div>
              <button
                type="button"
                onClick={() => onSelectTab('providers')}
                className="px-2.5 py-1 rounded bg-[#1155CB] text-white font-medium shrink-0"
              >
                {hasProvider ? 'Providers' : 'Thêm'}
              </button>
            </div>
            <div className="p-3 rounded-lg border border-slate-200 dark:border-slate-800 flex items-center justify-between gap-2">
              <div>
                <div className="font-medium">
                  {hasCombo ? '✓ ' : '2. '}Tạo combo
                </div>
                <div className="text-[11px] text-slate-500">Gán model & thứ tự fallback</div>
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
                <div className="font-medium">3. Gửi request thử</div>
                <div className="text-[11px] text-slate-500">Kiểm tra trong Playground</div>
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
                <span className="text-slate-500 font-medium">cURL</span>
                <button
                  onClick={() => copy('curl', curlSnippet)}
                  className="text-[#1155CB] hover:underline"
                >
                  {copiedKey === 'curl' ? 'Copied' : 'Copy'}
                </button>
              </div>
              <pre className="p-3 rounded-lg bg-slate-950 text-slate-100 font-mono overflow-x-auto">
                {curlSnippet}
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
  gatewayId,
  group,
  draft,
  editId,
  onEditIdChange,
  onUpdateGroup,
  onToast,
}: {
  gatewayId: string;
  group: GatewayGroupConfig;
  draft: GatewayConfig;
  editId: string | null;
  onEditIdChange: (id: string | null) => void;
  onUpdateGroup: (fn: (g: GatewayGroupConfig) => void) => void;
  onToast: (msg: string) => void;
}) {
  const [catalog, setCatalog] = useState<CatalogProvider[]>([]);
  const [keyHealth, setKeyHealth] = useState<ProviderKeyHealthSnapshot[]>([]);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editingKey, setEditingKey] = useState<string | null>(null);
  const [nameInput, setNameInput] = useState('');
  const [credMode, setCredMode] = useState<CredMode>('single');
  const [form, setForm] = useState<GatewayProviderConfig>(() => emptyProvider(group.kind));
  const [bulkText, setBulkText] = useState('');
  const [formErr, setFormErr] = useState<string | null>(null);
  const [diagProvider, setDiagProvider] = useState<string | null>(null);
  const appliedRef = useRef<string | null>(null);

  const validFormats = GATEWAY_KIND_META[group.kind].validFormats;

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

  const openNew = (preset?: CatalogProvider) => {
    setEditingKey(null);
    const p = emptyProvider(group.kind);
    if (preset) {
      setNameInput(preset.id);
      p.base_url = preset.base_url;
      const fmt = preset.format as GatewayProviderFormat;
      p.format = validFormats.includes(fmt) ? fmt : validFormats[0];
      p.description = preset.description;
    } else {
      setNameInput('');
    }
    setCredMode('single');
    setForm(p);
    setBulkText('');
    setFormErr(null);
    setDrawerOpen(true);
  };

  const openEdit = (name: string) => {
    const p = JSON.parse(JSON.stringify(group.providers[name])) as GatewayProviderConfig;
    setEditingKey(name);
    setNameInput(name);
    setCredMode(
      p.api_keys && p.api_keys.length > 0 ? 'multi' : p.api_key_pool ? 'pool' : 'single',
    );
    setForm(p);
    setBulkText('');
    setFormErr(null);
    setDrawerOpen(true);
  };

  const saveProvider = () => {
    const cleanName = nameInput.trim();
    if (!cleanName) return setFormErr('Provider name is required.');
    if (!form.base_url.trim()) return setFormErr('Base URL is required.');
    if (!editingKey && group.providers[cleanName]) {
      return setFormErr(`Provider "${cleanName}" already exists in "${gatewayId}".`);
    }
    const next: GatewayProviderConfig = {
      ...form,
      base_url: form.base_url.trim(),
      api_key: credMode === 'single' ? form.api_key || null : null,
      api_keys: credMode === 'multi' ? (form.api_keys || []) : [],
      api_key_pool: credMode === 'pool' ? form.api_key_pool || null : null,
    };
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
    onToast(`Saved provider "${cleanName}" in "${gatewayId}".`);
  };

  const providers = Object.entries(group.providers);
  const pools = Object.keys(draft.api_key_pools || {}).sort();

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="text-xs text-slate-500">
          Providers scoped to <b>{gatewayId}</b> ({group.kind}). Combos inside this group can only target these providers.
        </p>
        <button
          onClick={() => openNew()}
          className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
        >
          <Plus className="w-4 h-4" /> Add Provider
        </button>
      </div>

      {providers.length === 0 ? (
        <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3">
          <div className="text-sm font-medium text-center text-slate-500">
            No providers in "{gatewayId}" yet.
          </div>
          {catalog.length > 0 && (
            <div className="flex flex-wrap justify-center gap-2">
              {catalog.slice(0, 6).map((c) => (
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
            const credDesc = p.api_key_pool
              ? `pool:${p.api_key_pool}`
              : p.api_keys?.length
                ? `${p.api_keys.filter((k) => k.enabled).length}/${p.api_keys.length} keys (${p.key_strategy || 'round_robin'})`
                : p.api_key
                  ? '1 inline key'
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
                          const res = await api.getGatewayProviderModels(gatewayId, name, true);
                          onToast(`Refreshed ${res.models.length} model(s) from "${name}" (${res.source}).`);
                        } catch (e) {
                          onToast('Refresh failed: ' + (e as Error).message);
                        }
                      }}
                      title="Refresh model list cache"
                      className="p-1.5 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-xs"
                    >
                      <Sparkles className="w-3.5 h-3.5" />
                    </button>
                    <button
                      onClick={() => setDiagProvider(name)}
                      title="Test provider keys"
                      className="p-1.5 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-xs"
                    >
                      <Wifi className="w-3.5 h-3.5" />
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
                onChange={(e) =>
                  setForm((f) => ({ ...f, format: e.target.value as GatewayProviderFormat }))
                }
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                {validFormats.map((fmt) => (
                  <option key={fmt} value={fmt}>
                    {fmt}
                  </option>
                ))}
              </select>
            </label>
          </div>

          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">Base URL</span>
            <input
              value={form.base_url}
              onChange={(e) => setForm((f) => ({ ...f, base_url: e.target.value }))}
              placeholder="https://api.openai.com/v1"
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>

          <div>
            <span className="block font-medium text-slate-600 dark:text-slate-300 mb-1">
              Authentication
            </span>
            <div className="flex gap-1.5 mb-2">
              {(['single', 'multi', 'pool'] as CredMode[]).map((m) => (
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
                  {m === 'single' ? 'Single Key' : m === 'multi' ? 'Multiple Keys' : 'Shared Key Pool'}
                </button>
              ))}
            </div>

            {credMode === 'single' && (
              <input
                value={form.api_key || ''}
                onChange={(e) => setForm((f) => ({ ...f, api_key: e.target.value || null }))}
                placeholder="${OPENAI_API_KEY} or literal key"
                className="w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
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
                    <input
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
                    + Add Key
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

          {formErr && <p className="text-red-600 dark:text-red-400">{formErr}</p>}
        </div>
      </Drawer>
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

function GroupCombosTab({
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
  const [form, setForm] = useState<GatewayComboConfig>(() => emptyCombo(''));
  const [aliasesInput, setAliasesInput] = useState('');
  const [formErr, setFormErr] = useState<string | null>(null);
  const appliedRef = useRef<string | null>(null);

  const providerNames = useMemo(() => Object.keys(group.providers).sort(), [group.providers]);
  const isUnitCostKind = ['stt', 'tts', 'image', 'rerank'].includes(group.kind);
  const decisionGateways = useMemo(
    () => Object.entries(draft.gateways || {}).filter(([, g]) => g.kind === 'decision'),
    [draft.gateways],
  );
  const nonAutoCombos = useMemo(
    () => group.combos.filter((c) => c.id !== form.id && c.strategy !== 'auto'),
    [group.combos, form.id],
  );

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
    setForm(emptyCombo(providerNames[0] || ''));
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
    const aliases = aliasesInput
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    const saved: GatewayComboConfig = {
      ...form,
      id: cleanId,
      aliases,
      targets: form.strategy === 'auto' ? [] : form.targets,
      auto: form.strategy === 'auto' ? form.auto : null,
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
    onToast(`Saved combo "${cleanId}" in "${gatewayId}".`);
  };

  const filtered = group.combos.filter((c) => {
    const isMulti = c.targets.length > 1 || c.strategy === 'auto';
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
            Chưa có combo
          </div>
          <p className="text-xs text-slate-500">
            Tạo combo để ánh xạ tên model đầu vào tới một hoặc nhiều provider target trong group{' '}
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
                  const firstModel = group.kind === 'llm' ? 'gpt-4o-mini' : 'default';
                  const candidateBase = `${group.kind}-default`;
                  let newId = candidateBase;
                  let idx = 2;
                  while (group.combos.some((c) => c.id === newId)) {
                    newId = `${candidateBase}-${idx++}`;
                  }
                  const newCombo: GatewayComboConfig = {
                    ...emptyCombo(firstProvider),
                    id: newId,
                    targets: [{ ...emptyTarget(firstProvider, 1), model: firstModel }],
                  };
                  onUpdateGroup((g) => {
                    g.combos.push(newCombo);
                  });
                  onToast('Added to draft. Review changes to apply.');
                }}
                className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] text-slate-700 dark:text-slate-200"
              >
                Tạo nhanh combo một model từ provider {providerNames[0]}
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
                placeholder="smart-coding"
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
              placeholder="gpt-4o, default-chat"
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>

          {form.strategy === 'auto' ? (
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
                      emptyTarget(providerNames[0] || '', f.targets.length + 1),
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
                className="p-2.5 rounded-lg border border-slate-200 dark:border-slate-700 space-y-2"
              >
                <div className="grid grid-cols-2 gap-2">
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
                    provider={t.provider}
                    datalistId={`gw-models-${idx}`}
                    value={t.model}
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
                                ...t,
                                input_cost_per_million: inCost,
                                output_cost_per_million: outCost,
                              };
                              return { ...f, targets: arr };
                            })
                    }
                  />
                </div>

                <div className="flex flex-wrap items-center gap-2">
                  <label className="inline-flex items-center gap-1">
                    <span className="text-slate-500">Pri</span>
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
                    <span className="text-slate-500">Wt</span>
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
                      <span className="text-slate-500">$/unit</span>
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
                        <span className="text-slate-500">In$/M</span>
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
                        <span className="text-slate-500">Out$/M</span>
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

                  <div className="ml-auto flex items-center gap-1">
                    {idx > 0 && (
                      <button
                        type="button"
                        onClick={() =>
                          setForm((f) => {
                            const arr = [...f.targets];
                            [arr[idx - 1], arr[idx]] = [arr[idx], arr[idx - 1]];
                            return { ...f, targets: arr };
                          })
                        }
                        className="p-1 text-slate-500"
                      >
                        <ArrowUp className="w-3 h-3" />
                      </button>
                    )}
                    {idx < form.targets.length - 1 && (
                      <button
                        type="button"
                        onClick={() =>
                          setForm((f) => {
                            const arr = [...f.targets];
                            [arr[idx], arr[idx + 1]] = [arr[idx + 1], arr[idx]];
                            return { ...f, targets: arr };
                          })
                        }
                        className="p-1 text-slate-500"
                      >
                        <ArrowDown className="w-3 h-3" />
                      </button>
                    )}
                    <button
                      type="button"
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

function GroupPlaygroundTab({
  gatewayId,
  group,
  basePath,
  onSelectTab,
  onToast,
}: {
  gatewayId: string;
  group: GatewayGroupConfig;
  basePath: string;
  onSelectTab: (t: GatewayTab) => void;
  onToast: (msg: string) => void;
}) {
  const combos = group.combos.filter((c) => c.enabled);
  const [model, setModel] = useState(combos[0]?.id || '');
  const [inputText, setInputText] = useState('Hello from Open Gateway playground!');
  const [secondaryText, setSecondaryText] = useState('Open Gateway is fast.\nRedis is an in-memory cache.');
  const [decisionQuestions, setDecisionQuestions] = useState<
    { key: string; type: 'choice' | 'score' | 'noul'; criteria: string }[]
  >([
    {
      key: 'route',
      type: 'choice',
      criteria: '{"billing":"Payments & refunds","tech":"Technical bug"}',
    },
    { key: 'risk', type: 'score', criteria: 'Rate risk from 0 to 1' },
    { key: 'urgent', type: 'noul', criteria: 'Needs immediate attention?' },
  ]);
  const [decisionAnswers, setDecisionAnswers] = useState<{
    provider?: string;
    provider_model?: string;
    emulated?: boolean;
    answers?: Record<string, Record<string, unknown>>;
    usage?: { input_tokens?: number; output_tokens?: number; total_tokens?: number };
  } | null>(null);
  const [audioFile, setAudioFile] = useState<File | null>(null);
  const [running, setRunning] = useState(false);
  const [resultText, setResultText] = useState('');
  const [audioUrl, setAudioUrl] = useState<string | null>(null);
  const [imageUrls, setImageUrls] = useState<string[]>([]);
  const [metaHeaders, setMetaHeaders] = useState<Record<string, string>>({});

  useEffect(() => {
    if (!model && combos.length > 0) setModel(combos[0].id);
  }, [combos, model]);

  useEffect(() => {
    try {
      const raw = sessionStorage.getItem('og_playground_handoff');
      if (!raw) return;
      const handoff = JSON.parse(raw) as {
        gateway?: string;
        combo?: string;
        body?: unknown;
      };
      if (handoff.gateway && handoff.gateway !== gatewayId) return;
      if (handoff.combo) setModel(handoff.combo);
      const b = handoff.body as Record<string, unknown> | null;
      if (b && typeof b === 'object') {
        if (Array.isArray(b.messages)) {
          const lastUser = [...b.messages]
            .reverse()
            .find((m) => (m as Record<string, unknown>)?.role === 'user') as
            | Record<string, unknown>
            | undefined;
          if (lastUser && typeof lastUser.content === 'string') {
            setInputText(lastUser.content);
          }
        } else if (typeof b.prompt === 'string') {
          setInputText(b.prompt);
        } else if (typeof b.text === 'string') {
          setInputText(b.text);
        } else if (typeof b.input === 'string') {
          setInputText(b.input);
        } else if (typeof b.query === 'string') {
          setInputText(b.query);
        }
      }
      sessionStorage.removeItem('og_playground_handoff');
      onToast('Loaded captured payload into Playground.');
    } catch {
      // Ignore malformed handoff
    }
  }, [gatewayId, onToast]);

  const authHdrs = getAuthHeaders();

  const runTest = async () => {
    setRunning(true);
    setResultText('');
    setImageUrls([]);
    setDecisionAnswers(null);
    if (audioUrl) {
      URL.revokeObjectURL(audioUrl);
      setAudioUrl(null);
    }
    setMetaHeaders({});
    try {
      const origin = window.location.origin;
      let res: Response;
      if (group.kind === 'stt') {
        const fd = new FormData();
        fd.append('model', model);
        if (!audioFile) throw new Error('Select an audio file first.');
        fd.append('file', audioFile);
        res = await fetch(`${origin}${basePath}/audio/transcriptions`, {
          method: 'POST',
          headers: { ...authHdrs },
          body: fd,
        });
      } else if (group.kind === 'tts') {
        res = await fetch(`${origin}${basePath}/audio/speech`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...authHdrs },
          body: JSON.stringify({ model, input: inputText }),
        });
      } else if (group.kind === 'embedding') {
        res = await fetch(`${origin}${basePath}/embeddings`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...authHdrs },
          body: JSON.stringify({ model, input: inputText }),
        });
      } else if (group.kind === 'image') {
        res = await fetch(`${origin}${basePath}/images/generations`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...authHdrs },
          body: JSON.stringify({ model, prompt: inputText, n: 1 }),
        });
      } else if (group.kind === 'rerank') {
        const documents = secondaryText.split('\n').map((s) => s.trim()).filter(Boolean);
        res = await fetch(`${origin}${basePath}/rerank`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...authHdrs },
          body: JSON.stringify({ model, query: inputText, documents }),
        });
      } else if (group.kind === 'decision') {
        let parsedInput: unknown = inputText;
        try {
          parsedInput = JSON.parse(inputText);
        } catch {
          parsedInput = inputText;
        }
        const questionsObj: Record<string, unknown> = {};
        for (const q of decisionQuestions) {
          const k = q.key.trim();
          if (!k) continue;
          let criteriaVal: unknown = q.criteria;
          try {
            criteriaVal = JSON.parse(q.criteria);
          } catch {
            criteriaVal = q.criteria;
          }
          questionsObj[k] = { type: q.type, criteria: criteriaVal };
        }
        res = await fetch(`${origin}${basePath}/decisions`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...authHdrs },
          body: JSON.stringify({
            model,
            input: parsedInput,
            questions: questionsObj,
          }),
        });
      } else {
        res = await fetch(`${origin}${basePath}/chat/completions`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...authHdrs },
          body: JSON.stringify({
            model,
            messages: [{ role: 'user', content: inputText }],
          }),
        });
      }

      const gwMeta: Record<string, string> = {};
      res.headers.forEach((v, k) => {
        if (k.startsWith('x-open-gateway-')) gwMeta[k] = v;
      });
      setMetaHeaders(gwMeta);

      if (!res.ok) {
        const txt = await res.text();
        setResultText(`HTTP ${res.status}\n${txt}`);
        return;
      }

      if (group.kind === 'tts') {
        const blob = await res.blob();
        setAudioUrl(URL.createObjectURL(blob));
        setResultText(`Synthesized ${(blob.size / 1024).toFixed(1)} KB (${blob.type || 'audio/mpeg'})`);
      } else {
        const data = await res.json();
        if (group.kind === 'decision' && data?.answers) {
          setDecisionAnswers(data);
        }
        if (group.kind === 'image' && Array.isArray(data?.data)) {
          const urls = data.data
            .map((d: { url?: string; b64_json?: string }) =>
              d.url ? d.url : d.b64_json ? `data:image/png;base64,${d.b64_json}` : null,
            )
            .filter(Boolean) as string[];
          setImageUrls(urls);
        }
        setResultText(JSON.stringify(data, null, 2));
      }
    } catch (e) {
      onToast((e as Error).message);
      setResultText((e as Error).message);
    } finally {
      setRunning(false);
    }
  };

  return (
    <div className="grid grid-cols-1 lg:grid-cols-2 gap-4 text-xs">
      <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3">
        <div className="flex items-center justify-between">
          <div className="font-semibold text-sm">
            Test {gatewayId} ({GATEWAY_KIND_META[group.kind].shortLabel})
          </div>
          <span className="font-mono text-[11px] text-slate-400">{basePath}</span>
        </div>

        <label className="block">
          <span className="font-medium text-slate-600 dark:text-slate-300">Combo / Model</span>
          {combos.length === 0 ? (
            <div className="mt-1 p-2.5 rounded-lg border border-amber-200 dark:border-amber-900/60 bg-amber-50/70 dark:bg-amber-950/30 flex items-center justify-between gap-2 text-xs text-amber-800 dark:text-amber-200">
              <span>Chưa có combo, tạo combo trước</span>
              <a
                href={buildGatewayHref(gatewayId, 'combos')}
                onClick={(e) => {
                  if (isModifiedEvent(e)) return;
                  e.preventDefault();
                  onSelectTab('combos');
                }}
                className="font-semibold text-[#1155CB] dark:text-blue-400 hover:underline shrink-0"
              >
                Tạo combo →
              </a>
            </div>
          ) : (
            <select
              value={model}
              onChange={(e) => setModel(e.target.value)}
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

        {group.kind === 'stt' ? (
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
              {group.kind === 'rerank' ? 'Query' : group.kind === 'image' ? 'Image Prompt' : 'Input / Prompt'}
            </span>
            <textarea
              rows={4}
              value={inputText}
              onChange={(e) => setInputText(e.target.value)}
              className="mt-1 w-full px-3 py-2 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        )}

        {group.kind === 'rerank' && (
          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">
              Documents (one per line)
            </span>
            <textarea
              rows={4}
              value={secondaryText}
              onChange={(e) => setSecondaryText(e.target.value)}
              className="mt-1 w-full px-3 py-2 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        )}

        {group.kind === 'decision' && (
          <div className="space-y-2">
            <div className="flex items-center justify-between">
              <span className="font-medium text-slate-600 dark:text-slate-300">
                Questions ({decisionQuestions.length})
              </span>
              <button
                type="button"
                onClick={() =>
                  setDecisionQuestions((qs) => [
                    ...qs,
                    { key: `q${qs.length + 1}`, type: 'choice', criteria: '{"a":"Option A","b":"Option B"}' },
                  ])
                }
                className="px-2 py-0.5 rounded border border-slate-300 dark:border-slate-700"
              >
                + Add Question
              </button>
            </div>
            {decisionQuestions.map((q, qi) => (
              <div key={qi} className="p-2 rounded-lg border border-slate-200 dark:border-slate-700 space-y-1.5">
                <div className="grid grid-cols-[1fr_100px_28px] gap-1.5 items-center">
                  <input
                    value={q.key}
                    placeholder="question key"
                    onChange={(e) =>
                      setDecisionQuestions((qs) =>
                        qs.map((item, idx) => (idx === qi ? { ...item, key: e.target.value } : item)),
                      )
                    }
                    className="px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                  <select
                    value={q.type}
                    onChange={(e) =>
                      setDecisionQuestions((qs) =>
                        qs.map((item, idx) =>
                          idx === qi ? { ...item, type: e.target.value as 'choice' | 'score' | 'noul' } : item,
                        ),
                      )
                    }
                    className="px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  >
                    <option value="choice">choice</option>
                    <option value="score">score</option>
                    <option value="noul">noul</option>
                  </select>
                  <button
                    type="button"
                    onClick={() => setDecisionQuestions((qs) => qs.filter((_, idx) => idx !== qi))}
                    className="p-1 text-red-500"
                  >
                    <Trash2 className="w-3.5 h-3.5" />
                  </button>
                </div>
                <input
                  value={q.criteria}
                  placeholder='Criteria (JSON {"a":"..."} or prompt string)'
                  onChange={(e) =>
                    setDecisionQuestions((qs) =>
                      qs.map((item, idx) => (idx === qi ? { ...item, criteria: e.target.value } : item)),
                    )
                  }
                  className="w-full px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </div>
            ))}
          </div>
        )}

        <button
          onClick={runTest}
          disabled={running || !model}
          className="inline-flex items-center gap-1.5 px-4 py-2 rounded-lg font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white disabled:opacity-50"
        >
          <Play className="w-3.5 h-3.5" />
          {running ? 'Running…' : 'Send Request'}
        </button>
      </div>

      <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3">
        <div className="font-semibold text-sm">Response</div>
        {Object.keys(metaHeaders).length > 0 && (
          <div className="flex flex-wrap gap-1.5">
            {Object.entries(metaHeaders).map(([k, v]) => (
              <Badge key={k} tone="cyan">
                {k.replace('x-open-gateway-', '')}: {v}
              </Badge>
            ))}
          </div>
        )}
        {audioUrl && <audio controls src={audioUrl} className="w-full" />}
        {imageUrls.length > 0 && (
          <div className="grid grid-cols-2 gap-2">
            {imageUrls.map((u, i) => (
              <img key={i} src={u} alt={`Generated ${i + 1}`} className="rounded-lg border border-slate-200 dark:border-slate-700" />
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
                        <td className="px-2.5 py-1.5 font-mono text-slate-500">{String(ans.type || '—')}</td>
                        <td className="px-2.5 py-1.5 space-y-1">
                          <div className="font-mono">
                            {ans.choice != null && <Badge tone="blue">{String(ans.choice)}</Badge>}
                            {ans.score != null && <Badge tone="purple">score: {String(ans.score)}</Badge>}
                            {ans.noul != null && (
                              <span>noul: {typeof ans.noul === 'number' ? (ans.noul * 100).toFixed(1) + '%' : String(ans.noul)}</span>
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
                                      style={{ width: `${Math.max(0, Math.min(100, Number(p) * 100))}%` }}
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
        <pre className="p-3 rounded-lg bg-slate-950 text-slate-100 font-mono text-[11px] overflow-auto max-h-96 whitespace-pre-wrap">
          {resultText || 'Run a test request to inspect the response.'}
        </pre>
      </div>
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
                {rows.map((r) => (
                  <tr
                    key={r.request_id}
                    onClick={() => setSelected(r)}
                    className="cursor-pointer hover:bg-slate-50 dark:hover:bg-slate-900/40"
                  >
                    <td className="px-3 py-2 text-slate-500 whitespace-nowrap">
                      {new Date(r.timestamp).toLocaleTimeString()}
                    </td>
                    <td className="px-3 py-2 font-mono">{r.requested_model}</td>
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
