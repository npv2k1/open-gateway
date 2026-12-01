import { getAuthHeaders, getBasePath } from './api';

export async function sandboxFetch(path: string, init: RequestInit = {}): Promise<Response> {
  const response = await fetch(getBasePath() + '/api/sandboxes' + path, {
    ...init, headers: { ...getAuthHeaders(), ...init.headers }, cache: 'no-store',
  });
  if (!response.ok) {
    const data = await response.text();
    let message = data;
    try { message = JSON.parse(data).error || data; } catch { /* Plain-text auth response. */ }
    throw new Error(message || String(response.status));
  }
  return response;
}

export async function sandboxRequest<T>(path = '', method = 'GET', body?: unknown, requestId?: string): Promise<T> {
  const response = await sandboxFetch(path, {
    method,
    headers: {
      ...(body ? { 'Content-Type': 'application/json' } : {}),
      ...(requestId ? { 'Idempotency-Key': requestId } : {}),
    },
    body: body ? JSON.stringify(body) : undefined,
  });
  return response.json();
}
