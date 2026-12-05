import { useCallback, useEffect, useState } from 'react';
import { api } from '../lib/api';
import type { CachedProviderModelsResponse, ProviderModelMeta } from '../types';

export function formatCachedAgo(fetchedAtSec: number): string {
  if (!fetchedAtSec) return 'catalog';
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - fetchedAtSec);
  if (diff < 60) return `${diff}s ago`;
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
  return `${Math.floor(diff / 86400)}d ago`;
}

export function useProviderModels(gateway: string | undefined, provider: string | undefined) {
  const [data, setData] = useState<CachedProviderModelsResponse | null>(null);
  const [loading, setLoading] = useState(false);

  const load = useCallback(
    async (refresh = false) => {
      if (!gateway || !provider) return;
      setLoading(true);
      try {
        const res = await api.getGatewayProviderModels(gateway, provider, refresh);
        setData(res);
      } catch {
        // Ignore transient UI errors; component can retry via refresh
      } finally {
        setLoading(false);
      }
    },
    [gateway, provider],
  );

  useEffect(() => {
    load(false);
  }, [load]);

  const refresh = useCallback(() => load(true), [load]);

  return {
    models: data?.models ?? ([] as string[]),
    metadata: data?.metadata ?? ({} as Record<string, ProviderModelMeta>),
    source: data?.source ?? null,
    fetchedAt: data?.fetched_at ?? 0,
    stale: data?.stale ?? false,
    error: data?.error ?? null,
    loading,
    refresh,
  };
}
