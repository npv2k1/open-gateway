import { useQueryClient } from '@tanstack/react-query';
import { modelQueryKey } from '../../hooks/useProviderModels';
import { useState } from 'react';
import { Edit2, Sparkles, Wifi } from 'lucide-react';
import { Badge, FormatBadge } from '../../components/Badges';
import { ProviderModelCountBadge } from '../../pages/gateway-group/TargetModelInput';
import { api } from '../../lib/api';
import type { GatewayConfig, GatewayProviderConfig, ProviderKeyHealthSnapshot } from '../../types';
import { RemoveFromDraft } from '../../shared/ui/DraftActions';

export function ProviderCard({
  name,
  provider: p,
  draft,
  gatewayId,
  keyHealth,
  onEditIdChange,
  setDiagProvider,
  onRemove,
  onToast,
  warning,
}: {
  name: string;
  provider: GatewayProviderConfig;
  draft: GatewayConfig;
  gatewayId: string;
  keyHealth: ProviderKeyHealthSnapshot[];
  onEditIdChange: (name: string) => void;
  setDiagProvider: (name: string) => void;
  onRemove: () => void;
  onToast: (message: string) => void;
  warning?: string;
}) {
  const client = useQueryClient();
  const [busy, setBusy] = useState(false);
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
    <div className="min-w-0 break-words p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-2.5">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div>
          <div className="flex flex-wrap items-center gap-2">
            <span className="font-mono font-semibold text-sm break-all">{name}</span>
            <FormatBadge format={p.format} />
            <Badge tone={p.enabled ? 'emerald' : 'neutral'}>
              {p.enabled ? 'enabled' : 'disabled'}
            </Badge>
            {cooling > 0 && <Badge tone="amber">{cooling} cooling</Badge>}
            <ProviderModelCountBadge gatewayId={gatewayId} provider={name} />
          </div>
          <div className="mt-1 text-xs font-mono text-slate-500 break-all">{p.host ? `Ollama via SSH · ${p.host}` : p.base_url}</div>
        </div>
        <div className="flex items-center gap-1 shrink-0">
          <button
            disabled={busy}
            aria-busy={busy}
            onClick={async () => {
              setBusy(true);
              try {
                const res = await api.discoverGatewayModels(gatewayId, name, p);
                void client.invalidateQueries({ queryKey: modelQueryKey(gatewayId, name) });
                if (res.error && res.source === 'catalog') {
                  onToast(
                    `Fetched catalog (${res.models.length}) for "${name}" — upstream note: ${res.error}`,
                  );
                } else {
                  onToast(
                    `Discovered ${res.models.length} model(s) from "${name}" (${res.source}).`,
                  );
                }
              } catch (e) {
                onToast('Discover failed: ' + (e as Error).message);
              } finally {
                setBusy(false);
              }
            }}
            aria-label={'Discover models for ' + name}
            title="Discover models"
            className="inline-flex items-center gap-1 px-2 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-xs"
          >
            <Sparkles className="w-3.5 h-3.5" />
            <span className="hidden sm:inline">{busy ? 'Discovering…' : 'Discover'}</span>
          </button>
          <button
            onClick={() => setDiagProvider(name)}
            aria-label={'Test connection to ' + name}
            title="Test connection"
            className="inline-flex items-center gap-1 px-2 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-xs"
          >
            <Wifi className="w-3.5 h-3.5" />
            <span className="hidden sm:inline">Test</span>
          </button>
          <button
            aria-label={'Edit provider ' + name}
            onClick={() => onEditIdChange(name)}
            className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-xs"
          >
            <Edit2 className="w-3 h-3" /> Edit
          </button>
          <RemoveFromDraft
            label={'provider “' + name + '”'}
            onRemove={onRemove}
            warning={warning}
          />
        </div>
      </div>
      <div className="flex items-center justify-between text-[11px] text-slate-500">
        <span className="font-mono">{credDesc}</span>
        {p.description && <span className="truncate max-w-[220px]">{p.description}</span>}
      </div>
    </div>
  );
}
