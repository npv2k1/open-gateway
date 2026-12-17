import { skipToken, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { api } from '../lib/api';
import type { ProviderModelMeta } from '../types';

export function formatCachedAgo(fetchedAtSec: number): string {
  if (!fetchedAtSec) return 'catalog';
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - fetchedAtSec);
  if (diff < 60) return `${diff}s ago`;
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
  return `${Math.floor(diff / 86400)}d ago`;
}

export function modelQueryKey(gateway?: string, provider?: string) {
  return ['gateway', 'models', gateway, provider] as const;
}

export function useProviderModels(gateway?: string, provider?: string) {
  const client = useQueryClient();
  const query = useQuery({
    queryKey: modelQueryKey(gateway, provider),
    queryFn:
      gateway && provider
        ? ({ signal }) => api.getGatewayProviderModels(gateway, provider, false, signal)
        : skipToken,
    staleTime: 60000,
    retry: false,
  });
  const refresh = useMutation({
    mutationFn: ({ gateway, provider }: { gateway: string; provider: string }) =>
      api.getGatewayProviderModels(gateway, provider, true),
    onSuccess: (data, args) =>
      client.setQueryData(modelQueryKey(args.gateway, args.provider), data),
  });
  const data = query.data;
  return {
    models: data?.models ?? [],
    metadata: data?.metadata ?? ({} as Record<string, ProviderModelMeta>),
    source: data?.source ?? null,
    fetchedAt: data?.fetched_at ?? 0,
    stale: data?.stale ?? false,
    error: refresh.error?.message ?? query.error?.message ?? data?.error ?? null,
    loading: query.isFetching || refresh.isPending,
    refresh: () => {
      if (gateway && provider) refresh.mutate({ gateway, provider });
    },
  };
}
