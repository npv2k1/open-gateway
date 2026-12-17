import { queryOptions, useQuery } from '@tanstack/react-query';
import { api } from '../../lib/api';

export const catalogQuery = queryOptions({
  queryKey: ['providers', 'catalog'],
  queryFn: ({ signal }) => api.getCatalog(signal),
  staleTime: 10 * 60_000,
  gcTime: 15 * 60_000,
});

export function useCatalog() {
  const { data = [] } = useQuery(catalogQuery);
  return data;
}
