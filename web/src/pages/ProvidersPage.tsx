import { useEffect, useRef, useState } from 'react';
import {
  AlertTriangle,
  Edit2,
  ExternalLink,
  Eye,
  EyeOff,
  ListTree,
  Play,
  Plus,
  RefreshCw,
  Search,
  Sparkles,
  Trash2,
  Wifi,
} from 'lucide-react';
import { Badge, FormatBadge, StrategyBadge } from '../components/Badges';
import { Drawer } from '../components/Drawer';
import { ProviderKeyDiagnostics } from '../components/ProviderKeyDiagnostics';
import { formatQuotaSummary, UpstreamQuota, quotaKeyMatches } from '../components/UpstreamQuota';
import { api } from '../lib/api';
import { parseBulkKeys } from '../lib/parseBulkKeys';
import type {
  ApiKeyStrategy,
  CatalogProvider,
  DiscoverModelsResult,
  GatewayConfig,
  LlmProviderConfig,
  PlaygroundTarget,
  ProviderApiKeyConfig,
  ProviderFormat,
  ProviderKeyHealthSnapshot,
} from '../types';

const CATEGORIES: { id: string; label: string }[] = [
  { id: 'all', label: 'All Providers' },
  { id: 'frontier', label: 'Frontier Cloud' },
  { id: 'coding_budget', label: 'Coding & Budget' },
  { id: 'aggregator_fast', label: 'Aggregators & Fast' },
  { id: 'local', label: 'Local / Self-Hosted' },
];

type CredMode = 'single' | 'multi' | 'pool';

export function ProvidersPage({
  draft,
  editId = null,
  onEditIdChange,
  onChangeDraft,
  onToast,
  onTestInPlayground,
}: {
  draft: GatewayConfig | null;
  editId?: string | null;
  onEditIdChange?: (id: string | null) => void;
  onChangeDraft: (updater: (d: GatewayConfig) => void) => void;
  onToast: (msg: string) => void;
  onTestInPlayground?: (target: PlaygroundTarget) => void;
}) {
  const [catalog, setCatalog] = useState<CatalogProvider[]>([]);
  const [keyHealth, setKeyHealth] = useState<ProviderKeyHealthSnapshot[]>([]);
  const [catFilter, setCatFilter] = useState('all');
  const [hubSearch, setHubSearch] = useState('');

  const [editingKey, setEditingKey] = useState<string | null>(null);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const appliedEditIdRef = useRef<string | null>(null);
  const [activeCatalogEntry, setActiveCatalogEntry] = useState<CatalogProvider | null>(null);
  const [nameInput, setNameInput] = useState('');
  const [credMode, setCredMode] = useState<CredMode>('single');
  const [form, setForm] = useState<LlmProviderConfig>({
    format: 'openai',
    base_url: '',
    api_key: null,
    api_keys: [],
    key_strategy: 'round_robin',
    api_key_pool: null,
    headers: {},
    timeout_seconds: null,
    description: null,
    enabled: true,
  });
  const [headersText, setHeadersText] = useState('');
  const [bulkOpen, setBulkOpen] = useState(false);
  const [bulkText, setBulkText] = useState('');
  const [revealedKeys, setRevealedKeys] = useState<Record<number, boolean>>({});
  const [formErr, setFormErr] = useState<string | null>(null);

  const [diagnosticProvider, setDiagnosticProvider] = useState<string | null>(null);
  const [discovering, setDiscovering] = useState<string | null>(null);
  const [discovered, setDiscovered] = useState<Record<string, DiscoverModelsResult>>({});

  const refreshKeyHealth = () => {
    api
      .getProviderKeyHealth()
      .then(setKeyHealth)
      .catch(() => {});
  };

  useEffect(() => {
    api
      .getCatalog()
      .then(setCatalog)
      .catch(() => {});
    refreshKeyHealth();
    const interval = window.setInterval(refreshKeyHealth, 5000);
    return () => window.clearInterval(interval);
  }, []);

  useEffect(() => {
    if (!draft) return;
    if (editId) {
      if (appliedEditIdRef.current !== editId && draft.llm.providers[editId]) {
        const p = draft.llm.providers[editId];
        setEditingKey(editId);
        setActiveCatalogEntry(catalog.find((c) => c.id === editId) || null);
        setNameInput(editId);
        setCredMode(
          p.api_keys && p.api_keys.length > 0 ? 'multi' : p.api_key_pool ? 'pool' : 'single',
        );
        setForm({
          ...p,
          api_keys: (p.api_keys || []).map((k) => ({ ...k })),
          key_strategy: p.key_strategy || 'round_robin',
          headers: { ...(p.headers || {}) },
        });
        setHeadersText(
          Object.entries(p.headers || {})
            .map(([k, v]) => `${k}: ${v}`)
            .join('\n'),
        );
        setBulkOpen(false);
        setBulkText('');
        setRevealedKeys({});
        setFormErr(null);
        appliedEditIdRef.current = editId;
        setDrawerOpen(true);
      }
    } else if (appliedEditIdRef.current !== null) {
      appliedEditIdRef.current = null;
      setDrawerOpen(false);
    }
  }, [editId, draft, catalog]);

  if (!draft) {
    return (
      <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-sm text-slate-500">
        Enable <code className="font-mono">[admin] enabled = true</code> to configure LLM
        providers from the dashboard.
      </div>
    );
  }

  const providers = Object.entries(draft.llm.providers).sort(([a], [b]) => a.localeCompare(b));
  const poolNames = Object.keys(draft.api_key_pools).sort();

  const detectCredMode = (p: LlmProviderConfig): CredMode => {
    if (p.api_keys && p.api_keys.length > 0) return 'multi';
    if (p.api_key_pool) return 'pool';
    return 'single';
  };

  const openNew = () => {
    setEditingKey(null);
    setActiveCatalogEntry(null);
    setNameInput('');
    setCredMode('single');
    setForm({
      format: 'openai',
      base_url: 'https://api.openai.com/v1',
      api_key: null,
      api_key_limits: undefined,
      api_keys: [],
      key_strategy: 'round_robin',
      api_key_pool: null,
      headers: {},
      timeout_seconds: null,
      description: null,
      enabled: true,
    });
    setHeadersText('');
    setBulkOpen(false);
    setBulkText('');
    setRevealedKeys({});
    setFormErr(null);
    setDrawerOpen(true);
  };

  const openFromCatalog = (c: CatalogProvider) => {
    const existing = draft.llm.providers[c.id];
    setActiveCatalogEntry(c);
    setBulkOpen(false);
    setBulkText('');
    setRevealedKeys({});
    if (existing) {
      setEditingKey(c.id);
      setNameInput(c.id);
      setCredMode(detectCredMode(existing));
      setForm({
        ...existing,
        api_keys: (existing.api_keys || []).map((k) => ({ ...k })),
        key_strategy: existing.key_strategy || 'round_robin',
        headers: { ...(existing.headers || {}) },
      });
      setHeadersText(
        Object.entries(existing.headers || {})
          .map(([k, v]) => `${k}: ${v}`)
          .join('\n'),
      );
    } else {
      setEditingKey(null);
      setNameInput(c.id);
      setCredMode('single');
      const hdrs: Record<string, string> = {};
      for (const h of c.default_headers) hdrs[h.name] = h.value;
      setForm({
        format: c.format,
        base_url: c.base_url,
        api_key: c.env_var ? `$${c.env_var}` : null,
        api_key_limits: c.default_key_limits ? { ...c.default_key_limits } : undefined,
        api_keys: [],
        key_strategy: 'round_robin',
        api_key_pool: null,
        headers: hdrs,
        timeout_seconds: null,
        description: c.description,
        enabled: true,
      });
      setHeadersText(c.default_headers.map((h) => `${h.name}: ${h.value}`).join('\n'));
    }
    setFormErr(null);
    setDrawerOpen(true);
  };

  const closeDrawer = () => {
    setDrawerOpen(false);
    if (editId) onEditIdChange?.(null);
  };

  const openEdit = (key: string) => {
    const p = draft.llm.providers[key];
    setEditingKey(key);
    setActiveCatalogEntry(catalog.find((c) => c.id === key) || null);
    setNameInput(key);
    setCredMode(detectCredMode(p));
    setForm({
      ...p,
      api_keys: (p.api_keys || []).map((k) => ({ ...k })),
      key_strategy: p.key_strategy || 'round_robin',
      headers: { ...(p.headers || {}) },
    });
    setHeadersText(
      Object.entries(p.headers || {})
        .map(([k, v]) => `${k}: ${v}`)
        .join('\n'),
    );
    setBulkOpen(false);
    setBulkText('');
    setRevealedKeys({});
    setFormErr(null);
    appliedEditIdRef.current = key;
    setDrawerOpen(true);
    onEditIdChange?.(key);
  };

  const addEmptyKeyRow = () => {
    const defaultLimits = activeCatalogEntry?.default_key_limits
      ? { ...activeCatalogEntry.default_key_limits }
      : undefined;
    setForm((prev) => ({
      ...prev,
      api_keys: [
        ...(prev.api_keys || []),
        {
          label: `key-${(prev.api_keys?.length || 0) + 1}`,
          key: '',
          weight: 1,
          enabled: true,
          limits: defaultLimits,
        },
      ],
    }));
  };

  const updateKeyRow = (idx: number, patch: Partial<ProviderApiKeyConfig>) => {
    setForm((prev) => {
      const next = [...(prev.api_keys || [])];
      next[idx] = { ...next[idx], ...patch };
      return { ...prev, api_keys: next };
    });
  };

  const applyBulkPaste = () => {
    const parsed = parseBulkKeys(bulkText);
    if (!parsed.length) return;
    const defaultLimits = activeCatalogEntry?.default_key_limits
      ? { ...activeCatalogEntry.default_key_limits }
      : undefined;
    setForm((prev) => {
      const existing = (prev.api_keys || []).filter((k) => k.key.trim().length > 0);
      const existingSet = new Set(existing.map((k) => k.key.trim()));
      const uniqueNew = parsed.filter((p) => !existingSet.has(p.key));
      const baseIdx = existing.length;
      const added: ProviderApiKeyConfig[] = uniqueNew.map((entry, i) => ({
        label: entry.label || `key-${baseIdx + i + 1}`,
        key: entry.key,
        weight: entry.weight,
        enabled: true,
        limits: defaultLimits ? { ...defaultLimits } : undefined,
      }));
      return { ...prev, api_keys: [...existing, ...added] };
    });
    setBulkText('');
    setBulkOpen(false);
  };

  const saveDrawer = () => {
    const cleanName = nameInput.trim();
    if (!cleanName) return setFormErr('Provider ID is required.');
    if (!/^[a-zA-Z0-9_-]+$/.test(cleanName)) {
      return setFormErr('Provider ID can only contain letters, numbers, hyphens, and underscores.');
    }
    const url = form.base_url.trim();
    if (!/^https?:\/\//i.test(url)) {
      return setFormErr('Base URL must start with http:// or https://.');
    }
    const headers: Record<string, string> = {};
    for (const line of headersText.split('\n')) {
      if (!line.trim()) continue;
      const idx = line.indexOf(':');
      if (idx < 1) return setFormErr(`Invalid header line: "${line}"`);
      headers[line.slice(0, idx).trim()] = line.slice(idx + 1).trim();
    }

    if (editingKey !== cleanName && draft.llm.providers[cleanName]) {
      return setFormErr(`Provider "${cleanName}" already exists.`);
    }

    let api_key: string | null = null;
    let api_keys: ProviderApiKeyConfig[] = [];
    let api_key_pool: string | null = null;

    if (credMode === 'multi') {
      api_keys = (form.api_keys || [])
        .map((k) => ({ ...k, label: k.label?.trim() || null, key: k.key.trim() }))
        .filter((k) => k.key.length > 0);
      if (!api_keys.length) {
        return setFormErr('Add at least one non-empty API key in Multi-Key mode.');
      }
      if (form.enabled && !api_keys.some((k) => k.enabled)) {
        return setFormErr('At least one API key must be enabled.');
      }
    } else if (credMode === 'pool') {
      api_key_pool = form.api_key_pool?.trim() || null;
      if (!api_key_pool) {
        return setFormErr('Select an API Key Pool.');
      }
    } else {
      api_key = form.api_key?.trim() || null;
    }

    const updated: LlmProviderConfig = {
      ...form,
      base_url: url,
      api_key,
      api_keys,
      api_key_pool,
      description: form.description?.trim() || null,
      headers,
    };

    onChangeDraft((d) => {
      if (editingKey && editingKey !== cleanName) {
        delete d.llm.providers[editingKey];
        for (const m of d.llm.models) {
          for (const t of m.targets) {
            if (t.provider === editingKey) t.provider = cleanName;
          }
        }
      }
      d.llm.providers[cleanName] = updated;
    });
    closeDrawer();
  };

  const deleteProvider = (key: string) => {
    const usedBy = draft.llm.models.filter((m) => m.targets.some((t) => t.provider === key));
    if (usedBy.length) {
      onToast(
        `Provider "${key}" is referenced by model(s): ${usedBy.map((m) => m.id).join(', ')}.`,
      );
      return;
    }
    onChangeDraft((d) => {
      delete d.llm.providers[key];
    });
  };

  const runDiscover = async (key: string) => {
    setDiscovering(key);
    try {
      const res = await api.discoverModels(key);
      setDiscovered((prev) => ({ ...prev, [key]: res }));
    } catch (e) {
      onToast('Model discovery failed: ' + (e as Error).message);
    } finally {
      setDiscovering(null);
    }
  };

  const filteredCatalog = catalog.filter((c) => {
    const matchCat = catFilter === 'all' || c.category === catFilter;
    const q = hubSearch.trim().toLowerCase();
    const matchQ =
      !q ||
      c.name.toLowerCase().includes(q) ||
      c.id.toLowerCase().includes(q) ||
      c.description.toLowerCase().includes(q);
    return matchCat && matchQ;
  });

  const activeProviderKeyHealth = editingKey
    ? keyHealth.filter((k) => k.provider === editingKey)
    : [];

  return (
    <div className="space-y-6">
      {/* Configured Providers Table */}
      <div className="space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 className="text-base font-semibold">Configured LLM Providers</h2>
            <p className="text-xs text-slate-500">
              Supports multi-key load balancing (<code className="font-mono">round_robin</code>,{' '}
              <code className="font-mono">weight</code>, <code className="font-mono">random</code>),
              per-key failover cooldown, <code className="font-mono">$ENV_VAR</code>, and shared
              pools.
            </p>
          </div>
          <button
            onClick={openNew}
            className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white shadow-xs"
          >
            <Plus className="w-4 h-4" />
            Custom Provider
          </button>
        </div>

        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
          {providers.length ? (
            <div className="overflow-x-auto">
              <table className="w-full text-xs">
                <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500 border-b border-slate-200 dark:border-slate-800">
                  <tr>
                    <th className="text-left px-4 py-3 font-medium">Provider ID</th>
                    <th className="text-left px-4 py-3 font-medium">Format</th>
                    <th className="text-left px-4 py-3 font-medium">Base URL</th>
                    <th className="text-left px-4 py-3 font-medium">Keys / Load Balancing</th>
                    <th className="text-left px-4 py-3 font-medium">Status / Discovery</th>
                    <th className="text-right px-4 py-3 font-medium">Actions</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                  {providers.map(([key, p]) => {
                    const disc = discovered[key];
                    const isEnv = !!p.api_key && p.api_key.trim().startsWith('$');
                    const multiCount = p.api_keys?.length || 0;
                    const multiEnabled = (p.api_keys || []).filter((k) => k.enabled).length;
                    const providerKeyHealth = keyHealth.filter(
                      (k) => k.provider === key || (p.api_key_pool && k.pool === p.api_key_pool),
                    );
                    const cooledKeys = providerKeyHealth.filter((k) => !k.healthy);
                    const mostFailingKey = providerKeyHealth.find((k) => k.is_most_failing);
                    return (
                      <tr key={key} className="hover:bg-slate-50/70 dark:hover:bg-slate-900/40">
                        <td className="px-4 py-3">
                          <div className="font-mono font-semibold text-slate-900 dark:text-white">
                            {key}
                          </div>
                          {p.description && (
                            <div className="text-[11px] text-slate-400 max-w-xs truncate">
                              {p.description}
                            </div>
                          )}
                        </td>
                        <td className="px-4 py-3">
                          <FormatBadge format={p.format} />
                        </td>
                        <td className="px-4 py-3 font-mono text-slate-600 dark:text-slate-300 max-w-xs truncate">
                          {p.base_url}
                        </td>
                        <td className="px-4 py-3 space-y-1">
                          {multiCount > 0 ? (
                            <div className="flex flex-wrap items-center gap-1">
                              <Badge tone="blue">
                                {multiEnabled}/{multiCount} keys
                              </Badge>
                              <StrategyBadge strategy={p.key_strategy || 'round_robin'} />
                              {cooledKeys.length > 0 && (
                                <button
                                  onClick={async () => {
                                    await api.resetCooldown(key);
                                    refreshKeyHealth();
                                    onToast(`Reset key cooldowns for ${key}`);
                                  }}
                                  className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full text-[11px] bg-amber-50 text-amber-700 border border-amber-200 dark:bg-amber-950/60 dark:text-amber-300 dark:border-amber-800"
                                  title="Click to reset cooled-down keys"
                                >
                                  <AlertTriangle className="w-3 h-3" />
                                  {cooledKeys.length} cooldown
                                  <RefreshCw className="w-2.5 h-2.5" />
                                </button>
                              )}
                              {mostFailingKey && (
                                <Badge tone="red">
                                  Most errors: {mostFailingKey.label}
                                </Badge>
                              )}
                            </div>
                          ) : p.api_key_pool ? (
                            <div className="flex flex-wrap items-center gap-1">
                              <Badge tone="purple">pool: {p.api_key_pool}</Badge>
                              {cooledKeys.length > 0 && (
                                <Badge tone="amber">{cooledKeys.length} cooldown</Badge>
                              )}
                              {mostFailingKey && (
                                <Badge tone="red">Most errors: {mostFailingKey.label}</Badge>
                              )}
                            </div>
                          ) : isEnv ? (
                            <Badge tone="cyan">{p.api_key}</Badge>
                          ) : p.api_key ? (
                            <Badge tone="neutral">inline key</Badge>
                          ) : (
                            <span className="text-slate-400">keyless</span>
                          )}
                        </td>
                        <td className="px-4 py-3 space-y-1">
                          <div className="flex items-center gap-1.5">
                            <button
                              type="button"
                              onClick={() =>
                                onChangeDraft((d) => {
                                  d.llm.providers[key].enabled = !p.enabled;
                                })
                              }
                              title="Click to enable/disable provider"
                              className="cursor-pointer"
                            >
                              {p.enabled ? (
                                <Badge tone="emerald">enabled</Badge>
                              ) : (
                                <Badge tone="red">disabled</Badge>
                              )}
                            </button>
                          </div>
                          {disc && (
                            <div className="text-[11px] text-slate-500">
                              <span className="font-medium">
                                {disc.source === 'live' ? 'Live' : 'Catalog'} ({disc.models.length}):
                              </span>{' '}
                              <span className="font-mono">
                                {disc.models.slice(0, 4).join(', ')}
                                {disc.models.length > 4 ? ` +${disc.models.length - 4}` : ''}
                              </span>
                            </div>
                          )}
                        </td>
                        <td className="px-4 py-3 text-right whitespace-nowrap space-x-1">
                          {onTestInPlayground && (
                            <button
                              onClick={() => {
                                const normUrl = p.base_url.trim().replace(/\/+$/, '');
                                const cat = catalog.find(
                                  (c) =>
                                    c.id === key ||
                                    c.base_url.replace(/\/+$/, '') === normUrl,
                                );
                                onTestInPlayground({
                                  mode: 'provider',
                                  providerId: key,
                                  providerModel:
                                    discovered[key]?.models[0] || cat?.models[0]?.id || '',
                                });
                              }}
                              className="inline-flex items-center gap-1 px-2 py-1 rounded-md border border-[#1155CB]/40 text-[#1155CB] dark:text-blue-400 hover:bg-blue-50 dark:hover:bg-blue-950/30"
                              title="Send test LLM request in Playground"
                            >
                              <Play className="w-3 h-3" />
                              Playground
                            </button>
                          )}
                          <button
                            onClick={() => runDiscover(key)}
                            disabled={discovering === key}
                            className="inline-flex items-center gap-1 px-2 py-1 rounded-md border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                            title="Discover upstream models"
                          >
                            <ListTree className="w-3 h-3" />
                            {discovering === key ? '…' : 'Models'}
                          </button>
                          <button
                            onClick={() => setDiagnosticProvider(key)}
                            className="inline-flex items-center gap-1 px-2 py-1 rounded-md border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                            title="Test connectivity against active saved config"
                          >
                            <Wifi className="w-3 h-3" />
                            Test keys
                          </button>
                          <button
                            onClick={() => openEdit(key)}
                            className="inline-flex items-center gap-1 px-2 py-1 rounded-md border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                          >
                            <Edit2 className="w-3 h-3" />
                          </button>
                          <button
                            onClick={() => deleteProvider(key)}
                            className="inline-flex items-center gap-1 px-2 py-1 rounded-md border border-slate-200 dark:border-slate-700 text-red-600 hover:bg-red-50 dark:hover:bg-red-950/40"
                          >
                            <Trash2 className="w-3 h-3" />
                          </button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          ) : (
            <div className="p-8 text-center text-sm text-slate-400">
              No providers configured yet. Pick a popular provider from the hub below!
            </div>
          )}
        </div>
      </div>

      {/* Kong Plugin Hub-style Built-in Provider Catalog */}
      <div className="space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 className="text-base font-semibold flex items-center gap-1.5">
              <Sparkles className="w-4 h-4 text-[#1155CB]" />
              Built-in Provider Hub ({catalog.length})
            </h2>
            <p className="text-xs text-slate-500">
              One-click presets with pre-configured base URLs, wire formats, headers, and model
              pricing.
            </p>
          </div>
          <div className="relative">
            <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-2" />
            <input
              value={hubSearch}
              onChange={(e) => setHubSearch(e.target.value)}
              placeholder="Search providers…"
              className="pl-8 pr-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#111827] w-56"
            />
          </div>
        </div>

        <div className="flex flex-wrap gap-1.5">
          {CATEGORIES.map((cat) => (
            <button
              key={cat.id}
              onClick={() => setCatFilter(cat.id)}
              className={`px-3 py-1 rounded-lg text-xs font-medium border transition-colors ${
                catFilter === cat.id
                  ? 'bg-[#1155CB] text-white border-[#1155CB]'
                  : 'bg-white dark:bg-[#111827] border-slate-200 dark:border-slate-800 text-slate-600 dark:text-slate-300 hover:border-[#1155CB]'
              }`}
            >
              {cat.label}
            </button>
          ))}
        </div>

        <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 2xl:grid-cols-4 min-[1920px]:grid-cols-5 gap-3">
          {filteredCatalog.map((c) => {
            const configured = draft.llm.providers[c.id];
            return (
              <div
                key={c.id}
                className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 hover:border-[#1155CB]/70 transition-all flex flex-col justify-between gap-3"
              >
                <div className="space-y-1.5">
                  <div className="flex items-start justify-between gap-2">
                    <div>
                      <div className="text-sm font-semibold text-slate-900 dark:text-white flex items-center gap-2">
                        {c.name}
                        {configured && (
                          <Badge tone={configured.enabled ? 'emerald' : 'neutral'}>
                            {configured.enabled ? 'configured' : 'disabled'}
                          </Badge>
                        )}
                      </div>
                      <div className="text-[11px] font-mono text-slate-400 truncate max-w-[230px]">
                        {c.base_url}
                      </div>
                    </div>
                    <FormatBadge format={c.format} />
                  </div>
                  <p className="text-xs text-slate-500 dark:text-slate-400 leading-relaxed">
                    {c.description}
                  </p>
                  {c.default_key_limits && (
                    <div className="pt-1">
                      <Badge tone="cyan">Free Tier: {formatQuotaSummary(c.default_key_limits)}</Badge>
                    </div>
                  )}
                </div>

                <div className="flex items-center justify-between pt-2 border-t border-slate-100 dark:border-slate-800/80 text-xs">
                  <span className="text-[11px] text-slate-400">
                    {c.models.length} preset model{c.models.length > 1 ? 's' : ''}
                    {c.env_var ? ` · $${c.env_var}` : ' · keyless'}
                  </span>
                  <div className="flex items-center gap-2">
                    <a
                      href={c.docs_url}
                      target="_blank"
                      rel="noreferrer"
                      className="text-slate-400 hover:text-[#1155CB]"
                      title="Provider documentation"
                    >
                      <ExternalLink className="w-3.5 h-3.5" />
                    </a>
                    <button
                      onClick={() => openFromCatalog(c)}
                      className={`px-3 py-1 rounded-lg text-xs font-medium ${
                        configured
                          ? 'border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]'
                          : 'bg-[#1155CB] hover:bg-[#0D44A5] text-white'
                      }`}
                    >
                      {configured ? 'Configure' : 'Add'}
                    </button>
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      </div>

      {diagnosticProvider && (
        <ProviderKeyDiagnostics
          key={diagnosticProvider}
          provider={diagnosticProvider}
          onClose={() => setDiagnosticProvider(null)}
        />
      )}

      <Drawer
        open={drawerOpen}
        width="max-w-2xl"
        title={editingKey ? `Edit Provider: ${editingKey}` : 'Add LLM Provider'}
        subtitle="Changes apply to draft; click Review changes to validate and apply."
        onClose={closeDrawer}
        footer={
          <>
            <button
              onClick={closeDrawer}
              className="px-3.5 py-1.5 rounded-lg text-xs font-medium border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              onClick={saveDrawer}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
            >
              Apply to Draft
            </button>
          </>
        }
      >
        <div
          className={`px-3 py-2 rounded-lg border flex items-center justify-between text-xs ${
            form.enabled
              ? 'bg-emerald-50/70 border-emerald-200 text-emerald-800 dark:bg-emerald-950/30 dark:border-emerald-800 dark:text-emerald-300'
              : 'bg-red-50/70 border-red-200 text-red-800 dark:bg-red-950/30 dark:border-red-800 dark:text-red-300'
          }`}
        >
          <span>
            {form.enabled
              ? 'Provider is Enabled (will serve model targets)'
              : 'Provider is Disabled — enable it so models using this provider can route requests'}
          </span>
          <label className="inline-flex items-center gap-1.5 font-semibold cursor-pointer">
            <input
              type="checkbox"
              checked={form.enabled}
              onChange={(e) => setForm({ ...form, enabled: e.target.checked })}
            />
            Enabled
          </label>
        </div>

        <div className="grid grid-cols-2 gap-3">
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
              Provider ID
            </span>
            <input
              value={nameInput}
              onChange={(e) => setNameInput(e.target.value)}
              placeholder="openai"
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
              Wire Format
            </span>
            <select
              value={form.format}
              onChange={(e) => setForm({ ...form, format: e.target.value as ProviderFormat })}
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="openai">openai (OpenAI-compatible)</option>
              <option value="anthropic">anthropic (/v1/messages)</option>
              <option value="gemini">gemini (Google Gemini)</option>
              <option value="jev">jev (TypeSafe AI System One)</option>
            </select>
          </label>
        </div>

        <div className="grid grid-cols-3 gap-3">
          <label className="block col-span-2">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">Base URL</span>
            <input
              value={form.base_url}
              onChange={(e) => setForm({ ...form, base_url: e.target.value })}
              placeholder="https://api.openai.com/v1"
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
              Timeout (s)
            </span>
            <input
              type="number"
              min={1}
              value={form.timeout_seconds ?? ''}
              onChange={(e) =>
                setForm({
                  ...form,
                  timeout_seconds: e.target.value ? Number(e.target.value) : null,
                })
              }
              placeholder="default (120)"
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>

        {/* 3-Mode Credentials & Load Balancing Selector */}
        <div className="p-3.5 rounded-xl border border-slate-200 dark:border-slate-700 bg-slate-50/70 dark:bg-slate-900/50 space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="text-xs font-semibold text-slate-700 dark:text-slate-200">
              Authentication &amp; Key Load Balancing
            </span>
            <div className="flex rounded-lg border border-slate-200 dark:border-slate-700 overflow-hidden text-[11px]">
              {(
                [
                  ['single', 'Single Key'],
                  ['multi', 'Multi-Key LB'],
                  ['pool', 'Shared Pool'],
                ] as const
              ).map(([m, lbl]) => (
                <button
                  key={m}
                  type="button"
                  onClick={() => {
                    setCredMode(m);
                    if (m === 'multi' && (!form.api_keys || form.api_keys.length === 0)) {
                      if (!form.api_key) {
                        setBulkOpen(true);
                      }
                      const defaultLimits = activeCatalogEntry?.default_key_limits
                        ? { ...activeCatalogEntry.default_key_limits }
                        : undefined;
                      setForm((prev) => ({
                        ...prev,
                        api_keys: prev.api_key
                          ? [{ label: 'key-1', key: prev.api_key, weight: 1, enabled: true, limits: prev.api_key_limits || defaultLimits }]
                          : [{ label: 'key-1', key: '', weight: 1, enabled: true, limits: defaultLimits }],
                      }));
                    }
                  }}
                  className={`px-2.5 py-1 font-medium ${
                    credMode === m
                      ? 'bg-[#1155CB] text-white'
                      : 'bg-white dark:bg-slate-900 text-slate-600 dark:text-slate-300'
                  }`}
                >
                  {lbl}
                </button>
              ))}
            </div>
          </div>

          {credMode === 'single' && (
            <label className="block">
              <div className="flex items-center justify-between">
                <span className="text-xs text-slate-500">
                  API Key or <code className="font-mono">$ENV_VAR</code> (leave blank if keyless)
                </span>
                {activeCatalogEntry?.env_var && (
                  <button
                    type="button"
                    onClick={() =>
                      setForm({ ...form, api_key: `$${activeCatalogEntry.env_var}` })
                    }
                    className="text-[11px] text-[#1155CB] hover:underline font-mono"
                  >
                    Use ${activeCatalogEntry.env_var}
                  </button>
                )}
              </div>
              <input
                type={form.api_key?.startsWith('$') ? 'text' : 'password'}
                value={form.api_key || ''}
                onChange={(e) => setForm({ ...form, api_key: e.target.value || null })}
                placeholder={activeCatalogEntry?.api_key_hint || 'sk-... or $OPENAI_API_KEY'}
                autoComplete="off"
                className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          )}

          {credMode === 'single' && form.api_key && (
            <div className="space-y-1.5">
              {activeCatalogEntry?.default_key_limits && (
                <div className="flex items-center justify-between text-[11px] text-slate-500">
                  <span>
                    Default Free Tier: {formatQuotaSummary(activeCatalogEntry.default_key_limits)}
                  </span>
                  <button
                    type="button"
                    onClick={() =>
                      setForm((prev) => ({
                        ...prev,
                        api_key_limits: { ...activeCatalogEntry.default_key_limits },
                      }))
                    }
                    className="text-[#1155CB] hover:underline font-medium"
                  >
                    Apply Free Tier defaults
                  </button>
                </div>
              )}
              <UpstreamQuota
                limits={form.api_key_limits}
                onChange={(api_key_limits) => setForm((prev) => ({ ...prev, api_key_limits }))}
                health={activeProviderKeyHealth.find((key) => quotaKeyMatches(form.api_key || '', key))}
                onReset={refreshKeyHealth}
                onToast={onToast}
              />
            </div>
          )}

          {credMode === 'multi' && (
            <div className="space-y-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <label className="flex items-center gap-2 text-xs">
                  <span className="text-slate-500">Strategy:</span>
                  <select
                    value={form.key_strategy || 'round_robin'}
                    onChange={(e) =>
                      setForm({ ...form, key_strategy: e.target.value as ApiKeyStrategy })
                    }
                    className="px-2.5 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900 text-xs"
                  >
                    <option value="round_robin">round_robin</option>
                    <option value="weight">weight</option>
                    <option value="random">random</option>
                  </select>
                </label>
                <div className="flex items-center gap-2">
                  {activeCatalogEntry?.default_key_limits && (
                    <button
                      type="button"
                      onClick={() =>
                        setForm((prev) => ({
                          ...prev,
                          api_keys: (prev.api_keys || []).map((k) => ({
                            ...k,
                            limits: { ...activeCatalogEntry.default_key_limits },
                          })),
                        }))
                      }
                      className="px-2.5 py-1 rounded border border-[#1155CB]/40 text-[#1155CB] dark:text-blue-400 bg-white dark:bg-slate-900 text-[11px]"
                    >
                      Apply Free Tier defaults
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => setBulkOpen((v) => !v)}
                    className="px-2.5 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900 text-[11px]"
                  >
                    {bulkOpen ? 'Close Bulk Paste' : 'Bulk Paste Keys'}
                  </button>
                  <button
                    type="button"
                    onClick={addEmptyKeyRow}
                    className="inline-flex items-center gap-1 px-2.5 py-1 rounded bg-slate-900 dark:bg-slate-700 text-white text-[11px]"
                  >
                    <Plus className="w-3 h-3" /> Add Key
                  </button>
                </div>
              </div>

              {bulkOpen && (
                <div className="p-2.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-950 space-y-2">
                  <div className="text-[11px] text-slate-400">
                    One key per line. Supports <code className="font-mono">key</code>,{' '}
                    <code className="font-mono">label,key</code>,{' '}
                    <code className="font-mono">key,weight</code>, or{' '}
                    <code className="font-mono">label,key,weight</code>.
                  </div>
                  <textarea
                    rows={4}
                    value={bulkText}
                    onChange={(e) => setBulkText(e.target.value)}
                    placeholder={'sk-key-1\nbackup,sk-key-2,2\n$OPENAI_API_KEY_3'}
                    className="w-full px-2.5 py-1.5 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-slate-50 dark:bg-slate-900"
                  />
                  <div className="flex items-center justify-between">
                    <span className="text-[11px] text-slate-400">
                      {parseBulkKeys(bulkText).length} key(s) detected
                    </span>
                    <button
                      type="button"
                      onClick={applyBulkPaste}
                      className="px-3 py-1 rounded text-xs font-medium bg-[#1155CB] text-white"
                    >
                      Append {parseBulkKeys(bulkText).length || ''} Key(s)
                    </button>
                  </div>
                </div>
              )}

              <div className="space-y-2">
                {(form.api_keys || []).map((k, idx) => {
                  const kh = activeProviderKeyHealth.find((x) => x.key_index === idx);
                  const shown = !!revealedKeys[idx] || k.key.startsWith('$');
                  return (
                    <div
                      key={idx}
                      className="p-2.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-900 space-y-1.5"
                    >
                      <div className="grid grid-cols-12 gap-2 items-center">
                        <input
                          value={k.label || ''}
                          onChange={(e) => updateKeyRow(idx, { label: e.target.value || null })}
                          placeholder={`key-${idx + 1}`}
                          className="col-span-3 px-2 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-slate-50 dark:bg-slate-950"
                        />
                        <div className="col-span-5 flex items-center gap-1">
                          <input
                            type={shown ? 'text' : 'password'}
                            value={k.key}
                            onChange={(e) => updateKeyRow(idx, { key: e.target.value })}
                            placeholder="sk-... or $ENV_VAR"
                            autoComplete="off"
                            className="w-full px-2 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-slate-50 dark:bg-slate-950"
                          />
                          <button
                            type="button"
                            onClick={() =>
                              setRevealedKeys((p) => ({ ...p, [idx]: !p[idx] }))
                            }
                            className="p-1 text-slate-400 hover:text-slate-600"
                            title={shown ? 'Hide' : 'Show'}
                          >
                            {shown ? <EyeOff className="w-3.5 h-3.5" /> : <Eye className="w-3.5 h-3.5" />}
                          </button>
                        </div>
                        <input
                          type="number"
                          min={1}
                          value={k.weight}
                          onChange={(e) =>
                            updateKeyRow(idx, { weight: Math.max(1, Number(e.target.value) || 1) })
                          }
                          title="Weight"
                          className="col-span-2 px-2 py-1 text-xs text-right rounded border border-slate-300 dark:border-slate-700 bg-slate-50 dark:bg-slate-950"
                        />
                        <div className="col-span-2 flex items-center justify-end gap-2">
                          <input
                            type="checkbox"
                            checked={k.enabled}
                            onChange={(e) => updateKeyRow(idx, { enabled: e.target.checked })}
                            title="Enabled"
                          />
                          <button
                            type="button"
                            onClick={() =>
                              setForm((prev) => ({
                                ...prev,
                                api_keys: (prev.api_keys || []).filter((_, i) => i !== idx),
                              }))
                            }
                            className="text-red-500 hover:text-red-700"
                          >
                            <Trash2 className="w-3.5 h-3.5" />
                          </button>
                        </div>
                      </div>
                      <UpstreamQuota
                        limits={k.limits}
                        onChange={(limits) => updateKeyRow(idx, { limits })}
                        health={quotaKeyMatches(k.key, kh) ? kh : undefined}
                        onReset={refreshKeyHealth}
                        onToast={onToast}
                      />
                      {kh && (
                        <div className="flex flex-wrap items-center justify-between gap-2 text-[11px] text-slate-400">
                          <span className="inline-flex items-center gap-1.5">
                            {kh.healthy ? (
                              <span className="text-emerald-600 dark:text-emerald-400">
                                healthy
                              </span>
                            ) : (
                              <span className="text-amber-600 dark:text-amber-400">
                                {kh.cooldown_remaining_secs ? `cooldown ${kh.cooldown_remaining_secs}s` : 'limit reached'}
                              </span>
                            )}
                            {kh.is_most_failing && <Badge tone="red">Most errors</Badge>}
                          </span>
                          <span className="tabular-nums">
                            live: {kh.total_requests}/{kh.total_failures} · 24h fail:{' '}
                            {kh.failures_24h ?? 0}/{kh.attempts_24h ?? 0} (
                            {((kh.error_rate ?? 0) * 100).toFixed(1)}%)
                          </span>
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
              <p className="text-[11px] text-slate-400">
                When a key hits 429 / 401 / 5xx, Open Gateway puts only that key into cooldown and
                automatically fails over to the next healthy key on this provider.
              </p>
            </div>
          )}

          {credMode === 'pool' && (
            <label className="block">
              <span className="text-xs text-slate-500">Shared API Key Pool</span>
              <select
                value={form.api_key_pool || ''}
                onChange={(e) => setForm({ ...form, api_key_pool: e.target.value || null })}
                className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                <option value="">-- Select an API key pool --</option>
                {poolNames.map((n) => (
                  <option key={n} value={n}>
                    {n}
                  </option>
                ))}
              </select>
            </label>
          )}
        </div>

        <label className="block">
          <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
            Description
          </span>
          <input
            value={form.description || ''}
            onChange={(e) => setForm({ ...form, description: e.target.value || null })}
            className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>

        <label className="block">
          <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
            Extra Upstream Headers (one &quot;Name: value&quot; per line)
          </span>
          <textarea
            rows={3}
            value={headersText}
            onChange={(e) => setHeadersText(e.target.value)}
            placeholder="HTTP-Referer: https://myapp.local"
            className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>

        <label className="inline-flex items-center gap-2 text-xs">
          <input
            type="checkbox"
            checked={form.enabled}
            onChange={(e) => setForm({ ...form, enabled: e.target.checked })}
          />
          <span>Enabled</span>
        </label>

        {formErr && (
          <div className="p-2.5 rounded-lg bg-red-50 text-red-700 dark:bg-red-950/60 dark:text-red-300 text-xs">
            {formErr}
          </div>
        )}
      </Drawer>
    </div>
  );
}
