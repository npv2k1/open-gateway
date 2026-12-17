import { useEffect, useMemo, useRef, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import { Badge } from '../../components/Badges';
import { formatCachedAgo, useProviderModels } from '../../hooks/useProviderModels';
import { api } from '../../lib/api';
import { suggestModelsForKind } from '../../lib/gatewayMeta';
import { type CatalogProvider, type GatewayKind, type GatewayProviderConfig } from '../../types';

export function ProviderModelCountBadge({
  gatewayId,
  provider,
}: {
  gatewayId: string;
  provider: string;
}) {
  const { models, fetchedAt, stale, loading, refresh, error } = useProviderModels(gatewayId, provider);
  if (loading && models.length === 0) return <span role="status" className="text-xs">Loading models…</span>;
  if (!loading && fetchedAt === 0 && models.length === 0) {
    return (
      <span className="inline-flex items-center gap-1.5">
        <Badge tone={error ? 'amber' : 'neutral'}>{error ? 'Models unavailable' : 'Not fetched'}</Badge>
        <button
          type="button"
          onClick={() => refresh()}
          title="Fetch models from provider"
          className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded border border-slate-200 dark:border-slate-700 text-[11px] font-medium text-slate-600 dark:text-slate-300 hover:border-[#1155CB] hover:text-[#1155CB]"
        >
          <RefreshCw className="w-2.5 h-2.5" />
          {error ? 'Retry' : 'Fetch'}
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
        disabled={loading}
        aria-label={'Refresh models for ' + provider}
        title="Refresh cached model list"
        className="p-0.5 text-slate-400 hover:text-[#1155CB]"
      >
        <RefreshCw className={`w-3 h-3 ${loading ? 'animate-spin' : ''}`} />
      </button>
    </span>
  );
}

export function TargetModelInput({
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

  const catalogButton = useRef<HTMLButtonElement>(null);
  const rootRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!catalogOpen) return;
    const closeOutside = (e: Event) => {
      if (!rootRef.current?.contains(e.target as Node)) setCatalogOpen(false);
    };
    const closeOnEscape = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || !rootRef.current?.contains(e.target as Node)) return;
      e.preventDefault();
      e.stopPropagation();
      setCatalogOpen(false);
      catalogButton.current?.focus();
    };
    document.addEventListener('mousedown', closeOutside);
    document.addEventListener('focusin', closeOutside);
    window.addEventListener('keydown', closeOnEscape, true);
    return () => {
      document.removeEventListener('mousedown', closeOutside);
      document.removeEventListener('focusin', closeOutside);
      window.removeEventListener('keydown', closeOnEscape, true);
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
          aria-label="Upstream model ID" list={datalistId}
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
          ref={catalogButton} aria-expanded={catalogOpen}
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
                      catalogButton.current?.focus();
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
        {fetchErr && <span role="alert" className="text-red-500 break-words">{fetchErr}</span>}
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
