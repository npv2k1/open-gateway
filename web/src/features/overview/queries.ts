import { queryOptions } from '@tanstack/react-query';
import { api } from '../../lib/api';

export const gatewayQueries = {
  status: queryOptions({
    queryKey: ['gateway', 'status'],
    queryFn: ({ signal }) => api.getStatus(signal),
    refetchInterval: 3000,
  }),
  health: queryOptions({
    queryKey: ['gateway', 'health'],
    queryFn: ({ signal }) => api.getLlmHealth(signal),
    refetchInterval: 3000,
  }),
};
