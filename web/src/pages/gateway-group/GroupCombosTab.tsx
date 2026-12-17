import { McpComboFields } from '../../components/McpComboFields';
import { NativeToolsPicker } from '../../components/NativeToolsPicker';
import { SplitConfigFields } from '../../components/SplitStages';
import { useEffect, useMemo, useRef, useState } from 'react';
import { ArrowDown, ArrowUp, Edit2, GripVertical, Play, Plus, RotateCcw, Search, Trash2 } from 'lucide-react';
import { Badge, StrategyBadge } from '../../components/Badges';
import { Drawer } from '../../components/Drawer';
import { api } from '../../lib/api';
import { aliasPlaceholderForKind, normalizeTargetForKind, quickComboModelForKind, reorderTargetsWithPriority, unitCostLabelForKind } from '../../lib/gatewayMeta';
import { buildHref, isModifiedEvent } from '../../lib/router';
import { type CatalogProvider, type ComboAutoMode, type GatewayComboConfig, type ResponseCacheConfig, type GatewayConfig, type GatewayGroupConfig, type GatewayProviderConfig, type GatewayTargetConfig, type LlmRoutingStrategy, type NativeToolCapabilities, type TargetHealthSnapshot } from '../../types';
import { TargetModelInput } from './TargetModelInput';
import { DEFAULT_RESPONSE_CACHE, defaultAutoConfig, defaultSplitConfig, emptyCombo, emptyTarget, isAntigravityTarget } from './helpers';

export function TargetNativeTools({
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

export function GroupCombosTab({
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
