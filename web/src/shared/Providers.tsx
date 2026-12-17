import { useState, type ReactNode } from 'react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { Toaster } from 'sonner';
import { ApiAuthError, ConfigConflictError } from '../lib/api';

export function createQueryClient() {
  return new QueryClient({
    defaultOptions: {
      queries: {
        retry: (failures, error) =>
          failures < 1 && !(error instanceof ApiAuthError || error instanceof ConfigConflictError),
      },
      mutations: { retry: false },
    },
  });
}

export function Providers({ children, darkMode }: { children: ReactNode; darkMode: boolean }) {
  const [client] = useState(createQueryClient);
  return (
    <QueryClientProvider client={client}>
      {children}
      <Toaster theme={darkMode ? 'dark' : 'light'} richColors />
    </QueryClientProvider>
  );
}
