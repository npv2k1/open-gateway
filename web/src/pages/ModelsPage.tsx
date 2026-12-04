import { useEffect, useRef, useState } from 'react';
import {
  AlertTriangle,
  ArrowDown,
  ArrowRight,
  ArrowUp,
  CheckCircle2,
  Edit2,
  Eye,
  GripVertical,
  ListTree,
  Mic,
  Play,
  Plus,
  RefreshCw,
  Search,
  Sparkles,
  Trash2,
  Wrench,
} from 'lucide-react';
import { Badge, StrategyBadge } from '../components/Badges';
import { Drawer } from '../components/Drawer';
import { api } from '../lib/api';
import type {
  CatalogProvider,
  GatewayConfig,
  LlmModelConfig,
  LlmModelTarget,
  LlmRoutingStrategy,
  PlaygroundTarget,
  TargetHealthSnapshot,
} from '../types';

export function ModelsPage({
  draft,
  healthSnapshots,
  editId = null,
  onEditIdChange,
  onChangeDraft,
  onResetCooldown,
  onTestInPlayground,
}: {
  draft: GatewayConfig | null;
  healthSnapshots: TargetHealthSnapshot[];
  editId?: string | null;
  onEditIdChange?: (id: string | null) => void;
  onChangeDraft: (updater: (d: GatewayConfig) => void) => void;
  onResetCooldown: (provider?: string, model?: string) => void;
  onTestInPlayground?: (target: PlaygroundTarget) => void;
}) {
  const [catalog, setCatalog] = useState<CatalogProvider[]>([]);
  const [liveModels, setLiveModels] = useState<Record<string, string[]>>({});
  const [fetchingProvider, setFetchingProvider] = useState<string | null>(null);

  const [editIdx, setEditIdx] = useState<number | null>(null);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [kindFilter, setKindFilter] = useState<'all' | 'combo' | 'single'>('all');
  const [search, setSearch] = useState('');
  const appliedEditIdRef = useRef<string | null>(null);
  const [form, setForm] = useState<LlmModelConfig>({
    id: '',
    aliases: [],
    strategy: 'priority',
    targets: [],
    cooldown_seconds: null,
    max_retries: null,
    description: null,
    enabled: true,
  });
  const [aliasesInput, setAliasesInput] = useState('');
  const [formErr, setFormErr] = useState<string | null>(null);
  const [dragCardTarget, setDragCardTarget] = useState<{ modelIdx: number; targetIdx: number } | null>(null);
  const [overCardTarget, setOverCardTarget] = useState<{ modelIdx: number; targetIdx: number } | null>(null);
  const [dragFormIdx, setDragFormIdx] = useState<number | null>(null);
  const [overFormIdx, setOverFormIdx] = useState<number | null>(null);

  useEffect(() => {
    api
      .getCatalog()
      .then(setCatalog)
      .catch(() => {});
  }, []);

  useEffect(() => {
    if (!draft) return;
    if (editId) {
      if (appliedEditIdRef.current !== editId) {
        const idx = draft.llm.models.findIndex((m) => m.id === editId);
        if (idx >= 0) {
          const m = JSON.parse(JSON.stringify(draft.llm.models[idx])) as LlmModelConfig;
          m.targets = [...m.targets].sort((a, b) => a.priority - b.priority);
          setEditIdx(idx);
          setForm(m);
          setAliasesInput((m.aliases || []).join(', '));
          setFormErr(null);
          setDragFormIdx(null);
          setOverFormIdx(null);
          setDrawerOpen(true);
          appliedEditIdRef.current = editId;
        }
      }
    } else if (appliedEditIdRef.current !== null) {
      appliedEditIdRef.current = null;
      setDrawerOpen(false);
    }
  }, [editId, draft]);

  if (!draft) {
    return (
      <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-sm text-slate-500">
        Enable <code className="font-mono">[admin] enabled = true</code> to configure LLM models
        and fallback chains.
      </div>
    );
  }

  const providerNames = Object.keys(draft.llm.providers).sort();
  const healthMap = new Map<string, TargetHealthSnapshot>();
  for (const h of healthSnapshots) {
    healthMap.set(`${h.model_id}|${h.provider}|${h.target_model}`, h);
  }

  const findCatalogForProvider = (providerKey: string): CatalogProvider | undefined => {
    const cfg = draft.llm.providers[providerKey];
    const normUrl = cfg?.base_url.trim().replace(/\/+$/, '');
    return catalog.find(
      (c) => c.id === providerKey || (normUrl && c.base_url.replace(/\/+$/, '') === normUrl),
    );
  };

  const closeDrawer = () => {
    setDrawerOpen(false);
    if (editId) onEditIdChange?.(null);
  };

  const openNew = () => {
    if (editId) onEditIdChange?.(null);
    setEditIdx(null);
    const defaultProvider = providerNames[0] || '';
    const cat = defaultProvider ? findCatalogForProvider(defaultProvider) : undefined;
    const firstModel = cat?.models[0];
    setForm({
      id: '',
      aliases: [],
      strategy: 'priority',
      targets: defaultProvider
        ? [
            {
              provider: defaultProvider,
              model: firstModel?.id || '',
              priority: 1,
              weight: 1,
              input_cost_per_million: firstModel?.input_cost_per_million || 0,
              output_cost_per_million: firstModel?.output_cost_per_million || 0,
              supports_vision: firstModel?.supports_vision ?? true,
              supports_audio: firstModel?.supports_audio ?? false,
              supports_tools: firstModel?.supports_tools ?? true,
              enabled: true,
            },
          ]
        : [],
      vision_fallback_model: null,
      audio_fallback_model: null,
      vision_bridge_prompt: null,
      audio_bridge_prompt: null,
      cooldown_seconds: null,
      max_retries: null,
      description: null,
      enabled: true,
    });
    setAliasesInput('');
    setFormErr(null);
    setDrawerOpen(true);
  };

  const openFallbackComboTemplate = () => {
    if (editId) onEditIdChange?.(null);
    setEditIdx(null);
    const orderedProviders = [...providerNames].sort((a, b) => {
      const rank = (k: string) =>
        ['anthropic', 'openai', 'gemini', 'deepseek', 'openrouter', 'groq', 'ollama'].indexOf(k);
      const ra = rank(a);
      const rb = rank(b);
      return (ra === -1 ? 99 : ra) - (rb === -1 ? 99 : rb);
    });
    const targets: LlmModelTarget[] = orderedProviders.slice(0, 4).map((pName, idx) => {
      const cat = findCatalogForProvider(pName);
      const m = cat?.models[0];
      return {
        provider: pName,
        model: m?.id || '',
        priority: idx + 1,
        weight: 1,
        input_cost_per_million: m?.input_cost_per_million || 0,
        output_cost_per_million: m?.output_cost_per_million || 0,
        supports_vision: m?.supports_vision ?? true,
        supports_audio: m?.supports_audio ?? false,
        supports_tools: m?.supports_tools ?? true,
        enabled: true,
      };
    });
    setForm({
      id: 'smart-combo',
      aliases: ['gpt-4o', 'claude-sonnet'],
      strategy: 'priority',
      targets,
      vision_fallback_model: null,
      audio_fallback_model: null,
      vision_bridge_prompt: null,
      audio_bridge_prompt: null,
      cooldown_seconds: 60,
      max_retries: Math.max(1, targets.length - 1),
      description: 'Auto-generated multi-tier fallback chain',
      enabled: true,
    });
    setAliasesInput('gpt-4o, claude-sonnet');
    setFormErr(null);
    setDrawerOpen(true);
  };

  const openEdit = (idx: number) => {
    const m = JSON.parse(JSON.stringify(draft.llm.models[idx])) as LlmModelConfig;
    m.targets = [...m.targets].sort((a, b) => a.priority - b.priority);
    setEditIdx(idx);
    setForm(m);
    setAliasesInput((m.aliases || []).join(', '));
    setFormErr(null);
    setDragFormIdx(null);
    setOverFormIdx(null);
    appliedEditIdRef.current = m.id;
    setDrawerOpen(true);
    onEditIdChange?.(m.id);
  };

  const reorderFormTargets = (fromIdx: number, toIdx: number) => {
    if (fromIdx === toIdx || fromIdx < 0 || toIdx < 0) return;
    setForm((prev) => {
      if (fromIdx >= prev.targets.length || toIdx >= prev.targets.length) return prev;
      const next = [...prev.targets];
      const [moved] = next.splice(fromIdx, 1);
      next.splice(toIdx, 0, moved);
      return {
        ...prev,
        targets: next.map((t, i) => ({ ...t, priority: i + 1 })),
      };
    });
  };

  const reorderCardTargets = (modelIdx: number, fromIdx: number, toIdx: number) => {
    if (fromIdx === toIdx || fromIdx < 0 || toIdx < 0) return;
    onChangeDraft((d) => {
      const m = d.llm.models[modelIdx];
      if (!m) return;
      const sorted = [...m.targets].sort((a, b) => a.priority - b.priority);
      if (fromIdx >= sorted.length || toIdx >= sorted.length) return;
      const [moved] = sorted.splice(fromIdx, 1);
      sorted.splice(toIdx, 0, moved);
      m.targets = sorted.map((t, i) => ({ ...t, priority: i + 1 }));
    });
  };

  const addTarget = () => {
    const nextPriority =
      form.targets.length > 0 ? Math.max(...form.targets.map((t) => t.priority)) + 1 : 1;
    const pName = providerNames[0] || '';
    const m = pName ? findCatalogForProvider(pName)?.models[0] : undefined;
    setForm((prev) => ({
      ...prev,
      targets: [
        ...prev.targets,
        {
          provider: pName,
          model: m?.id || '',
          priority: nextPriority,
          weight: 1,
          input_cost_per_million: m?.input_cost_per_million || 0,
          output_cost_per_million: m?.output_cost_per_million || 0,
          supports_vision: m?.supports_vision ?? true,
          supports_audio: m?.supports_audio ?? false,
          supports_tools: m?.supports_tools ?? true,
          enabled: true,
        },
      ],
    }));
  };

  const updateTarget = (idx: number, patch: Partial<LlmModelTarget>) => {
    setForm((prev) => {
      const next = [...prev.targets];
      next[idx] = { ...next[idx], ...patch };
      return { ...prev, targets: next };
    });
  };

  const removeTarget = (idx: number) => {
    setForm((prev) => ({
      ...prev,
      targets: prev.targets.filter((_, i) => i !== idx),
    }));
  };

  const fetchLive = async (providerKey: string) => {
    setFetchingProvider(providerKey);
    try {
      const res = await api.discoverModels(providerKey);
      setLiveModels((prev) => ({ ...prev, [providerKey]: res.models }));
    } catch {
      // ignore
    } finally {
      setFetchingProvider(null);
    }
  };

  const saveModel = () => {
    const cleanId = form.id.trim();
    if (!cleanId) return setFormErr('Model ID is required.');
    if (draft.llm.models.some((m, i) => i !== editIdx && m.id === cleanId)) {
      return setFormErr(`Model ID "${cleanId}" already exists.`);
    }
    for (const t of form.targets) {
      if (!t.provider || !draft.llm.providers[t.provider]) {
        return setFormErr(`Target references unknown provider "${t.provider}".`);
      }
      if (!t.model.trim()) {
        return setFormErr('Every target must specify an upstream model name.');
      }
    }

    const aliases = aliasesInput
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);

    const finalModel: LlmModelConfig = {
      ...form,
      id: cleanId,
      aliases,
      description: form.description?.trim() || null,
      targets: form.targets.map((t) => ({ ...t, model: t.model.trim() })),
    };

    onChangeDraft((d) => {
      if (editIdx === null) d.llm.models.push(finalModel);
      else d.llm.models[editIdx] = finalModel;
    });
    closeDrawer();
  };

  const indexedModels = draft.llm.models.map((m, idx) => ({ m, idx }));
  const comboTotal = indexedModels.filter(({ m }) => m.targets.length > 1).length;
  const singleTotal = indexedModels.filter(({ m }) => m.targets.length <= 1).length;
  const searchTerm = search.trim().toLowerCase();
  const matchesSearch = ({ m }: { m: LlmModelConfig }) => {
    if (!searchTerm) return true;
    const hay = [
      m.id,
      m.description || '',
      ...m.aliases,
      ...m.targets.flatMap((t) => [t.provider, t.model]),
    ]
      .join(' ')
      .toLowerCase();
    return hay.includes(searchTerm);
  };
  const filteredModels = indexedModels.filter(matchesSearch);
  const comboItems = filteredModels.filter(({ m }) => m.targets.length > 1);
  const singleItems = filteredModels.filter(({ m }) => m.targets.length <= 1);

  const renderModelCard = (m: LlmModelConfig, idx: number) => (
    <div
      key={`${m.id}-${idx}`}
      className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3"
    >
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0 flex-1 space-y-1">
          <div className="flex items-center gap-2 flex-wrap">
            <span className="text-sm font-bold font-mono text-slate-900 dark:text-white">
              {m.id}
            </span>
            <Badge tone={m.targets.length > 1 ? 'blue' : 'neutral'}>
              {m.targets.length > 1 ? `Combo · ${m.targets.length} targets` : 'Single model'}
            </Badge>
            <StrategyBadge strategy={m.strategy} />
            {m.enabled ? (
              <Badge tone="emerald">enabled</Badge>
            ) : (
              <Badge tone="neutral">disabled</Badge>
            )}
            {m.aliases.map((a) => (
              <Badge key={a} tone="neutral">
                alias: {a}
              </Badge>
            ))}
          </div>
          {m.description && <p className="text-xs text-slate-500 break-words">{m.description}</p>}
          {(m.vision_fallback_model || m.audio_fallback_model) && (
            <div className="flex flex-wrap items-center gap-1.5 pt-0.5 text-[11px]">
              {m.vision_fallback_model && (
                <Badge tone="purple">
                  <Eye className="w-3 h-3" /> vision bridge: {m.vision_fallback_model}
                </Badge>
              )}
              {m.audio_fallback_model && (
                <Badge tone="cyan">
                  <Mic className="w-3 h-3" /> audio bridge: {m.audio_fallback_model}
                </Badge>
              )}
            </div>
          )}
        </div>

        <div className="flex items-center gap-1.5 shrink-0">
          {onTestInPlayground && (
            <button
              onClick={() =>
                onTestInPlayground({
                  mode: 'combo',
                  comboId: m.id,
                })
              }
              className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-xs border border-[#1155CB]/40 text-[#1155CB] dark:text-blue-400 hover:bg-blue-50 dark:hover:bg-blue-950/30"
              title="Test combo in Playground"
            >
              <Play className="w-3 h-3" /> Test
            </button>
          )}
          <button
            onClick={() => openEdit(idx)}
            className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-xs border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
          >
            <Edit2 className="w-3 h-3" /> Edit
          </button>
          <button
            onClick={() =>
              onChangeDraft((d) => {
                d.llm.models.splice(idx, 1);
              })
            }
            className="inline-flex items-center gap-1 px-2 py-1 rounded-md text-xs border border-slate-200 dark:border-slate-700 text-red-600 hover:bg-red-50 dark:hover:bg-red-950/40"
          >
            <Trash2 className="w-3 h-3" />
          </button>
        </div>
      </div>

      {/* Visual Multi-Tier Fallback Chain */}
      <div className="space-y-1 pt-1">
        {m.targets.length > 1 && (
          <div className="text-[11px] text-slate-400">
            Drag &amp; drop targets to reorder fallback priority:
          </div>
        )}
        <div className="flex flex-wrap items-center gap-2">
          {[...m.targets]
            .sort((a, b) => a.priority - b.priority)
            .map((t, ti) => {
              const h = healthMap.get(`${m.id}|${t.provider}|${t.model}`);
              const inCooldown = h && !h.healthy;
              const providerEnabled = draft.llm.providers[t.provider]?.enabled ?? false;
              const isDragging =
                dragCardTarget?.modelIdx === idx && dragCardTarget?.targetIdx === ti;
              const isDropTarget =
                overCardTarget?.modelIdx === idx &&
                overCardTarget?.targetIdx === ti &&
                dragCardTarget?.targetIdx !== ti;
              return (
                <div key={`${t.provider}-${t.model}-${ti}`} className="flex items-center gap-2">
                  <div
                    draggable={m.targets.length > 1}
                    onDragStart={(e) => {
                      setDragCardTarget({ modelIdx: idx, targetIdx: ti });
                      e.dataTransfer.effectAllowed = 'move';
                      e.dataTransfer.setData('text/plain', String(ti));
                    }}
                    onDragOver={(e) => {
                      if (dragCardTarget?.modelIdx === idx) {
                        e.preventDefault();
                        setOverCardTarget({ modelIdx: idx, targetIdx: ti });
                      }
                    }}
                    onDragLeave={() => {
                      if (overCardTarget?.modelIdx === idx && overCardTarget?.targetIdx === ti) {
                        setOverCardTarget(null);
                      }
                    }}
                    onDrop={(e) => {
                      e.preventDefault();
                      if (dragCardTarget?.modelIdx === idx) {
                        reorderCardTargets(idx, dragCardTarget.targetIdx, ti);
                      }
                      setDragCardTarget(null);
                      setOverCardTarget(null);
                    }}
                    onDragEnd={() => {
                      setDragCardTarget(null);
                      setOverCardTarget(null);
                    }}
                    className={`px-3 py-2 rounded-lg border text-xs transition-all ${
                      m.targets.length > 1 ? 'cursor-grab active:cursor-grabbing' : ''
                    } ${isDragging ? 'opacity-50' : ''} ${
                      isDropTarget ? 'ring-2 ring-[#1155CB] border-[#1155CB]' : ''
                    } ${
                      !t.enabled || !providerEnabled
                        ? 'opacity-70 border-red-200 dark:border-red-900/70 bg-red-50/40 dark:bg-red-950/20'
                        : inCooldown
                          ? 'border-amber-300 bg-amber-50/70 dark:border-amber-800 dark:bg-amber-950/30'
                          : 'border-slate-200 dark:border-slate-700 bg-slate-50 dark:bg-slate-900/70'
                    }`}
                  >
                    <div className="flex items-center gap-2">
                      {m.targets.length > 1 && (
                        <GripVertical className="w-3.5 h-3.5 text-slate-400 shrink-0" />
                      )}
                      <span className="text-[10px] font-semibold uppercase px-1.5 py-0.5 rounded bg-slate-200/80 dark:bg-slate-800 text-slate-700 dark:text-slate-300">
                        Tier {t.priority}
                      </span>
                      <span className="font-mono font-semibold text-slate-900 dark:text-white">
                        {t.provider}/{t.model}
                      </span>
                      {!providerEnabled ? (
                        <Badge tone="red">provider disabled</Badge>
                      ) : !t.enabled ? (
                        <Badge tone="neutral">target disabled</Badge>
                      ) : inCooldown ? (
                        <button
                          onClick={() => onResetCooldown(t.provider, t.model)}
                          title="Click to reset cooldown"
                          className="inline-flex items-center gap-1 text-[11px] text-amber-700 dark:text-amber-300 hover:underline"
                        >
                          <AlertTriangle className="w-3 h-3" />
                          {h.cooldown_remaining_secs}s
                          <RefreshCw className="w-2.5 h-2.5" />
                        </button>
                      ) : (
                        <CheckCircle2 className="w-3.5 h-3.5 text-emerald-500" />
                      )}
                    </div>
                    <div className="text-[11px] text-slate-500 mt-1 flex items-center gap-2.5 flex-wrap">
                      <span>w={t.weight}</span>
                      <span>
                        ${t.input_cost_per_million}/1M in · ${t.output_cost_per_million}/1M out
                      </span>
                      {(t.supports_vision ?? true) && (
                        <span className="inline-flex items-center gap-0.5 text-emerald-600 dark:text-emerald-400">
                          <Eye className="w-3 h-3" /> vision
                        </span>
                      )}
                      {t.supports_audio && (
                        <span className="inline-flex items-center gap-0.5 text-cyan-600 dark:text-cyan-400">
                          <Mic className="w-3 h-3" /> audio
                        </span>
                      )}
                      {t.supports_tools === false && (
                        <span className="inline-flex items-center gap-0.5 text-amber-600 dark:text-amber-400">
                          <Wrench className="w-3 h-3" /> no tools
                        </span>
                      )}
                    </div>
                  </div>
                  {ti < m.targets.length - 1 && (
                    <ArrowRight className="w-4 h-4 text-slate-400 shrink-0" />
                  )}
                </div>
              );
            })}
        </div>
      </div>
    </div>
  );

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-base font-semibold">Virtual Models &amp; Fallback Combos</h2>
          <p className="text-xs text-slate-500">
            Define multi-tier fallback chains, aliases, load balancing strategies, and per-million
            token pricing.
          </p>
        </div>
        <div className="flex items-center gap-2">
          {providerNames.length >= 2 && (
            <button
              onClick={openFallbackComboTemplate}
              className="inline-flex items-center gap-1.5 px-3 py-2 rounded-lg text-xs font-medium border border-[#1155CB]/40 text-[#1155CB] dark:text-blue-400 hover:bg-blue-50 dark:hover:bg-blue-950/30"
            >
              <Sparkles className="w-3.5 h-3.5" />
              Create Fallback Combo
            </button>
          )}
          <button
            onClick={openNew}
            className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white shadow-xs"
          >
            <Plus className="w-4 h-4" />
            Add Model / Combo
          </button>
        </div>
      </div>

      {draft.llm.models.length > 0 && (
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="inline-flex rounded-lg border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] p-0.5 text-xs">
            {(
              [
                ['all', `All (${indexedModels.length})`],
                ['combo', `Combos (${comboTotal})`],
                ['single', `Single Models (${singleTotal})`],
              ] as const
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                onClick={() => setKindFilter(id)}
                className={`px-3 py-1 rounded-md font-medium transition-colors ${
                  kindFilter === id
                    ? 'bg-[#1155CB] text-white'
                    : 'text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-slate-800'
                }`}
              >
                {label}
              </button>
            ))}
          </div>

          <div className="relative">
            <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-2" />
            <input
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="Filter models, aliases, providers…"
              className="pl-8 pr-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-[#111827] w-64"
            />
          </div>
        </div>
      )}

      <div className="space-y-5">
        {!draft.llm.models.length ? (
          <div className="p-10 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center text-sm text-slate-400">
            No virtual models configured. Create a model or multi-tier fallback combo!
          </div>
        ) : kindFilter === 'combo' ? (
          comboItems.length ? (
            <div className="space-y-3">{comboItems.map(({ m, idx }) => renderModelCard(m, idx))}</div>
          ) : (
            <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center text-xs text-slate-400">
              No multi-target combos match the current filter.
            </div>
          )
        ) : kindFilter === 'single' ? (
          singleItems.length ? (
            <div className="space-y-3">{singleItems.map(({ m, idx }) => renderModelCard(m, idx))}</div>
          ) : (
            <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center text-xs text-slate-400">
              No single-target models match the current filter.
            </div>
          )
        ) : comboItems.length === 0 && singleItems.length === 0 ? (
          <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center text-xs text-slate-400 space-y-2">
            <div>No models match your filter.</div>
            <button
              type="button"
              onClick={() => {
                setSearch('');
                setKindFilter('all');
              }}
              className="text-[#1155CB] hover:underline font-medium"
            >
              Clear filter
            </button>
          </div>
        ) : (
          <>
            {comboItems.length > 0 && (
              <section className="space-y-2.5">
                <div className="flex items-center justify-between">
                  <h3 className="text-xs font-semibold uppercase tracking-wider text-slate-500 dark:text-slate-400">
                    Fallback Combos ({comboItems.length})
                  </h3>
                  <span className="text-[11px] text-slate-400">Multi-target routing chains</span>
                </div>
                <div className="space-y-3">
                  {comboItems.map(({ m, idx }) => renderModelCard(m, idx))}
                </div>
              </section>
            )}
            {singleItems.length > 0 && (
              <section className="space-y-2.5">
                <div className="flex items-center justify-between">
                  <h3 className="text-xs font-semibold uppercase tracking-wider text-slate-500 dark:text-slate-400">
                    Single Models ({singleItems.length})
                  </h3>
                  <span className="text-[11px] text-slate-400">Direct single-target aliases</span>
                </div>
                <div className="space-y-3">
                  {singleItems.map(({ m, idx }) => renderModelCard(m, idx))}
                </div>
              </section>
            )}
          </>
        )}
      </div>

      <Drawer
        open={drawerOpen}
        width="max-w-2xl"
        title={editIdx === null ? 'Add Virtual Model / Combo' : `Edit Model: ${form.id}`}
        subtitle="Configure aliases, routing strategy, and ordered fallback targets with auto-filled pricing."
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
              onClick={saveModel}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
            >
              Apply to Draft
            </button>
          </>
        }
      >
        <div className="grid grid-cols-2 gap-3">
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
              Virtual Model ID
            </span>
            <input
              value={form.id}
              onChange={(e) => setForm({ ...form, id: e.target.value })}
              placeholder="smart-coding"
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
              Routing Strategy
            </span>
            <select
              value={form.strategy}
              onChange={(e) =>
                setForm({ ...form, strategy: e.target.value as LlmRoutingStrategy })
              }
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="priority">priority (Tier 1 → Tier 2 → Tier 3 fallback)</option>
              <option value="round_robin">round_robin</option>
              <option value="weighted">weighted</option>
              <option value="random">random</option>
            </select>
          </label>
        </div>

        <label className="block">
          <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
            Aliases (comma-separated, e.g. claude-3-5-sonnet, gpt-4o)
          </span>
          <input
            value={aliasesInput}
            onChange={(e) => setAliasesInput(e.target.value)}
            className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>

        <div className="grid grid-cols-3 gap-3">
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
              Cooldown (s)
            </span>
            <input
              type="number"
              min={0}
              value={form.cooldown_seconds ?? ''}
              onChange={(e) =>
                setForm({
                  ...form,
                  cooldown_seconds: e.target.value ? Number(e.target.value) : null,
                })
              }
              placeholder="default (60)"
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
              Max Retries
            </span>
            <input
              type="number"
              min={0}
              value={form.max_retries ?? ''}
              onChange={(e) =>
                setForm({
                  ...form,
                  max_retries: e.target.value ? Number(e.target.value) : null,
                })
              }
              placeholder="default (3)"
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="flex items-end pb-2 gap-2 text-xs">
            <input
              type="checkbox"
              checked={form.enabled}
              onChange={(e) => setForm({ ...form, enabled: e.target.checked })}
            />
            <span>Enabled</span>
          </label>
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

        {/* Modality Fallback Bridge */}
        <div className="p-3 rounded-xl border border-slate-200 dark:border-slate-700 bg-slate-50/70 dark:bg-slate-900/50 space-y-2.5">
          <div>
            <div className="text-xs font-semibold text-slate-700 dark:text-slate-200">
              Multimodal Fallback Bridge (Text-Only Model + Vision/Audio Helper)
            </div>
            <p className="text-[11px] text-slate-500">
              If a target has Vision/Audio unchecked and a request includes images or audio, Open
              Gateway extracts descriptions/transcripts via these helper models first.
            </p>
          </div>
          <div className="grid grid-cols-2 gap-2.5">
            <label className="block">
              <span className="text-[11px] text-slate-500">Vision Fallback Helper Model</span>
              <input
                value={form.vision_fallback_model || ''}
                onChange={(e) =>
                  setForm({ ...form, vision_fallback_model: e.target.value || null })
                }
                placeholder="e.g. gemini/gemini-2.5-flash or vision-combo"
                className="mt-0.5 w-full px-2.5 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block">
              <span className="text-[11px] text-slate-500">Audio Fallback Helper Model</span>
              <input
                value={form.audio_fallback_model || ''}
                onChange={(e) =>
                  setForm({ ...form, audio_fallback_model: e.target.value || null })
                }
                placeholder="e.g. gemini/gemini-2.5-flash or audio-combo"
                className="mt-0.5 w-full px-2.5 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          </div>
        </div>

        {/* Targets Section */}
        <div className="pt-2 space-y-2.5">
          <div className="flex items-center justify-between">
            <span className="text-xs font-semibold text-slate-700 dark:text-slate-200">
              Target Deployments ({form.targets.length})
            </span>
            <button
              type="button"
              onClick={addTarget}
              className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-xs font-medium bg-slate-100 dark:bg-slate-800 hover:bg-slate-200 dark:hover:bg-slate-700"
            >
              <Plus className="w-3 h-3" /> Add Target Tier
            </button>
          </div>

          {form.targets.map((t, i) => {
            const catProvider = findCatalogForProvider(t.provider);
            const catModels = catProvider?.models || [];
            const fetched = liveModels[t.provider] || [];
            return (
              <div
                key={i}
                draggable={form.targets.length > 1}
                onDragStart={(e) => {
                  setDragFormIdx(i);
                  e.dataTransfer.effectAllowed = 'move';
                  e.dataTransfer.setData('text/plain', String(i));
                }}
                onDragOver={(e) => {
                  if (dragFormIdx !== null) {
                    e.preventDefault();
                    setOverFormIdx(i);
                  }
                }}
                onDragLeave={() => {
                  if (overFormIdx === i) setOverFormIdx(null);
                }}
                onDrop={(e) => {
                  e.preventDefault();
                  if (dragFormIdx !== null) reorderFormTargets(dragFormIdx, i);
                  setDragFormIdx(null);
                  setOverFormIdx(null);
                }}
                onDragEnd={() => {
                  setDragFormIdx(null);
                  setOverFormIdx(null);
                }}
                className={`p-3 rounded-lg border border-slate-200 dark:border-slate-700 bg-slate-50/70 dark:bg-slate-900/50 space-y-2.5 transition-all ${
                  dragFormIdx === i ? 'opacity-50' : ''
                } ${
                  overFormIdx === i && dragFormIdx !== i
                    ? 'ring-2 ring-[#1155CB] border-[#1155CB]'
                    : ''
                }`}
              >
                <div className="flex items-center justify-between">
                  <span className="inline-flex items-center gap-1.5 text-[11px] font-semibold text-slate-500 cursor-grab active:cursor-grabbing">
                    <GripVertical className="w-3.5 h-3.5 text-slate-400" />
                    Target #{i + 1} (Priority {t.priority})
                  </span>
                  <div className="flex items-center gap-2.5">
                    {form.targets.length > 1 && (
                      <div className="inline-flex items-center gap-0.5">
                        <button
                          type="button"
                          disabled={i === 0}
                          onClick={() => reorderFormTargets(i, i - 1)}
                          title="Move up"
                          className="p-0.5 rounded border border-slate-200 dark:border-slate-700 disabled:opacity-30 hover:border-[#1155CB]"
                        >
                          <ArrowUp className="w-3 h-3" />
                        </button>
                        <button
                          type="button"
                          disabled={i === form.targets.length - 1}
                          onClick={() => reorderFormTargets(i, i + 1)}
                          title="Move down"
                          className="p-0.5 rounded border border-slate-200 dark:border-slate-700 disabled:opacity-30 hover:border-[#1155CB]"
                        >
                          <ArrowDown className="w-3 h-3" />
                        </button>
                      </div>
                    )}
                    {t.provider && (
                      <button
                        type="button"
                        onClick={() => fetchLive(t.provider)}
                        disabled={fetchingProvider === t.provider}
                        className="inline-flex items-center gap-1 text-[11px] text-[#1155CB] hover:underline"
                      >
                        <ListTree className="w-3 h-3" />
                        {fetchingProvider === t.provider ? 'Fetching…' : 'Fetch Live Models'}
                      </button>
                    )}
                    <label className="inline-flex items-center gap-1.5 text-xs">
                      <input
                        type="checkbox"
                        checked={t.enabled}
                        onChange={(e) => updateTarget(i, { enabled: e.target.checked })}
                      />
                      Enabled
                    </label>
                    <button
                      type="button"
                      onClick={() => removeTarget(i)}
                      className="text-red-500 hover:text-red-700 text-xs"
                    >
                      Remove
                    </button>
                  </div>
                </div>

                <div className="grid grid-cols-2 gap-2.5">
                  <label className="block">
                    <span className="text-[11px] text-slate-500">Provider</span>
                    <select
                      value={t.provider}
                      onChange={(e) => {
                        const nextP = e.target.value;
                        const firstCat = findCatalogForProvider(nextP)?.models[0];
                        updateTarget(i, {
                          provider: nextP,
                          ...(firstCat
                            ? {
                                model: firstCat.id,
                                input_cost_per_million: firstCat.input_cost_per_million,
                                output_cost_per_million: firstCat.output_cost_per_million,
                              }
                            : {}),
                        });
                      }}
                      className="mt-0.5 w-full px-2.5 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    >
                      {providerNames.length === 0 && <option value="">(no providers)</option>}
                      {providerNames.map((p) => (
                        <option key={p} value={p}>
                          {p}
                          {!draft.llm.providers[p]?.enabled ? ' [disabled]' : ''}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="block">
                    <span className="text-[11px] text-slate-500">Upstream Model</span>
                    <input
                      value={t.model}
                      onChange={(e) => updateTarget(i, { model: e.target.value })}
                      placeholder="claude-sonnet-4-20250514"
                      className="mt-0.5 w-full px-2.5 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                  </label>
                </div>

                {(catModels.length > 0 || fetched.length > 0) && (
                  <label className="block">
                    <span className="text-[11px] text-slate-500">
                      Quick-pick Preset / Discovered Model (auto-fills $/1M pricing)
                    </span>
                    <select
                      value=""
                      onChange={(e) => {
                        const pickedId = e.target.value;
                        if (!pickedId) return;
                        const cm = catModels.find((x) => x.id === pickedId);
                        updateTarget(i, {
                          model: pickedId,
                          ...(cm
                            ? {
                                input_cost_per_million: cm.input_cost_per_million,
                                output_cost_per_million: cm.output_cost_per_million,
                              }
                            : {}),
                        });
                      }}
                      className="mt-0.5 w-full px-2.5 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    >
                      <option value="">-- Choose from catalog / live models --</option>
                      {catModels.map((cm) => (
                        <option key={`cat-${cm.id}`} value={cm.id}>
                          {cm.id} (${cm.input_cost_per_million} / ${cm.output_cost_per_million} per
                          1M)
                        </option>
                      ))}
                      {fetched
                        .filter((id) => !catModels.some((cm) => cm.id === id))
                        .map((id) => (
                          <option key={`live-${id}`} value={id}>
                            [live] {id}
                          </option>
                        ))}
                    </select>
                  </label>
                )}

                <div className="grid grid-cols-4 gap-2">
                  <label className="block">
                    <span className="text-[11px] text-slate-500">Priority</span>
                    <input
                      type="number"
                      min={1}
                      value={t.priority}
                      onChange={(e) => updateTarget(i, { priority: Number(e.target.value) || 1 })}
                      className="mt-0.5 w-full px-2 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                  </label>
                  <label className="block">
                    <span className="text-[11px] text-slate-500">Weight</span>
                    <input
                      type="number"
                      min={1}
                      value={t.weight}
                      onChange={(e) => updateTarget(i, { weight: Number(e.target.value) || 1 })}
                      className="mt-0.5 w-full px-2 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                  </label>
                  <label className="block">
                    <span className="text-[11px] text-slate-500">$/1M In</span>
                    <input
                      type="number"
                      step="0.01"
                      min={0}
                      value={t.input_cost_per_million}
                      onChange={(e) =>
                        updateTarget(i, { input_cost_per_million: Number(e.target.value) || 0 })
                      }
                      className="mt-0.5 w-full px-2 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                  </label>
                  <label className="block">
                    <span className="text-[11px] text-slate-500">$/1M Out</span>
                    <input
                      type="number"
                      step="0.01"
                      min={0}
                      value={t.output_cost_per_million}
                      onChange={(e) =>
                        updateTarget(i, { output_cost_per_million: Number(e.target.value) || 0 })
                      }
                      className="mt-0.5 w-full px-2 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                  </label>
                </div>

                <div className="flex items-center gap-4 pt-1 text-[11px] text-slate-600 dark:text-slate-300">
                  <label className="inline-flex items-center gap-1.5 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={t.supports_vision ?? true}
                      onChange={(e) => updateTarget(i, { supports_vision: e.target.checked })}
                    />
                    <Eye className="w-3 h-3" /> Supports Vision (Images)
                  </label>
                  <label className="inline-flex items-center gap-1.5 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={t.supports_audio ?? false}
                      onChange={(e) => updateTarget(i, { supports_audio: e.target.checked })}
                    />
                    <Mic className="w-3 h-3" /> Supports Native Audio
                  </label>
                  <label className="inline-flex items-center gap-1.5 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={t.supports_tools ?? true}
                      onChange={(e) => updateTarget(i, { supports_tools: e.target.checked })}
                    />
                    <Wrench className="w-3 h-3" /> Supports Tool Calling
                  </label>
                </div>
              </div>
            );
          })}
        </div>

        {formErr && (
          <div className="p-2.5 rounded-lg bg-red-50 text-red-700 dark:bg-red-950/60 dark:text-red-300 text-xs">
            {formErr}
          </div>
        )}
      </Drawer>
    </div>
  );
}
