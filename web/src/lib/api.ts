import type { LocalModel, ModelInfo, PullProgress } from '../features/hosts/ollama';
import type {
  ComputeHost,
  HostMetrics,
  KeyPoolStats,
  ActiveAlertState,
  AgentInteractionRecord,
  AlertEventRow,
  AlertTestResult,
  AlertsConfig,
  ArenaRun,
  ArenaRunDetail,
  StartArenaRun,
  CachedProviderModelsResponse,
  CaptureDetail,
  CaptureListPage,
  CapturePolicy,
  CaptureReplayResponse,
  CaptureSession,
  CaptureStats,
  CatalogEnvDetection,
  CatalogProvider,
  ComboSloResponse,
  ComboSloThreshold,
  ComboSloThresholdInput,
  ConfigPreview,
  DoctorReport,
  ForecastResponse,
  ConnectFlowResponse,
  CreateCaptureSessionRequest,
  CreatedVirtualKey,
  DiscoverModelsResult,
  GatewayConfig,
  GatewayProviderConfig,
  GatewayVoicesResponse,
  McpKeyHealthSnapshot,
  McpOAuthProbeResult,
  McpServerConfig,
  McpServerInspectResult,
  McpToolCallResult,
  NativeToolCapabilities,
  McpToolsSnapshot,
  McpToolCallLog,
  McpToolStat,
  McpWorkflowConfig,
  McpWorkflowRunResult,
  McpWorkflowSuggestion,
  OAuthAuditEntry,
  OAuthConnectionSummary,
  OAuthPoolSummary,
  OAuthPoolTestResult,
  OAuthPresetInfo,
  ProviderAttempt,
  ProviderKeyHealthSnapshot,
  ProviderKeyProbeResult,
  ProviderProbeKey,
  ProviderTestResult,
  ResponseCacheEntry,
  ResponseCacheStats,
  RoutePreview,
  RouteSampleRequest,
  TargetHealthSnapshot,
  TaskPreset,
  TaskTargetHealthSnapshot,
  UiStatus,
  UpstreamCounter,
  UsageLogPage,
  UsageSummary,
  UsageTimeSeries,
  VirtualKeyRecord,
} from '../types';

declare global {
  interface Window {
    __OPEN_GATEWAY_BASE__?: string;
  }
}

export const LS_TOKEN = 'open-gateway.token';
export const LS_HEADER = 'open-gateway.header';

export function getBasePath(): string {
  if (typeof window !== 'undefined' && typeof window.__OPEN_GATEWAY_BASE__ === 'string') {
    return window.__OPEN_GATEWAY_BASE__.replace(/\/+$/, '');
  }
  return '/_gateway';
}

export function getAuthHeaders(): Record<string, string> {
  const token = localStorage.getItem(LS_TOKEN);
  if (!token) return {};
  const header = localStorage.getItem(LS_HEADER) || 'Authorization';
  return { [header]: token };
}

/** A new random master access token: `og_` + 32 random bytes, base64url. */
export function generateAccessToken(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  const b64 = btoa(String.fromCharCode(...bytes));
  return 'og_' + b64.replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

/**
 * Keep this browser signed in after an auth configuration save. The header
 * name can change even when the current credential still works. A raw token
 * that was removed, or a PIN session signed with old tokens, needs a replacement.
 */
export function adoptRotatedMasterToken(before: GatewayConfig | null, saved: GatewayConfig) {
  const next = saved.master_access_token;
  const prev = before?.master_access_token.tokens || [];
  const tokens = next.tokens || [];
  const changed = prev.length !== tokens.length || prev.some((t, i) => t !== tokens[i]);
  const current = localStorage.getItem(LS_TOKEN);
  if (!next.enabled || !current) return;
  localStorage.setItem(LS_HEADER, next.header_name || 'Authorization');
  if (changed && tokens.length && !tokens.includes(current)) {
    localStorage.setItem(LS_TOKEN, tokens[0]);
  }
}

export class ApiAuthError extends Error {
  constructor() {
    super('Unauthorized: valid access token required');
  }
}

export class ConfigConflictError extends Error {}

export class ApiError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

async function request(url: string, init?: RequestInit): Promise<Response> {
  const res = await fetch(url, {
    ...init,
    cache: 'no-store',
    headers: {
      ...(init?.headers || {}),
      ...getAuthHeaders(),
    },
  });
  if (res.status === 401) {
    throw new ApiAuthError();
  }
  if (res.status === 409) throw new ConfigConflictError(await res.text());
  if (!res.ok) {
    const text = await res.text().catch(() => '');
    throw new ApiError(res.status, text || `HTTP ${res.status}`);
  }
  return res;
}

async function requestJson<T>(url: string, init?: RequestInit): Promise<T> {
  return (await (await request(url, init)).json()) as T;
}

function ollamaPath(host: string, action: string) {
  return getBasePath() + '/api/hosts/' + encodeURIComponent(host) + '/ollama/' + action;
}

function modelRequest(host: string, action: 'delete' | 'pull' | 'unload' | 'show',
  model: string, options: { signal?: AbortSignal; embedding?: boolean }) {
  return request(ollamaPath(host, action), {
    method: action === 'delete' ? 'DELETE' : 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ model, embedding: options.embedding }),
    signal: options.signal,
  });
}

export interface HostConnectRequest {
  config: ComputeHost;
  secret?: { password?: string; private_key?: string; passphrase?: string } | null;
  trust_new_key?: boolean;
}

/** Tell the configuration draft that the server changed the active config. */
export const CONFIG_CHANGED_EVENT = 'open-gateway:config-changed';
export function notifyConfigChanged() {
  window.dispatchEvent(new Event(CONFIG_CHANGED_EVENT));
}

export interface AuthInfo {
  guard_enabled: boolean;
  password_enabled: boolean;
  header_name: string;
}

async function authPost<T>(action: string, password: string, headers: Record<string, string> = {}) {
  const res = await fetch(getBasePath() + '/api/auth/' + action, {
    method: 'POST',
    cache: 'no-store',
    headers: { 'Content-Type': 'application/json', ...headers },
    body: JSON.stringify({ password }),
  });
  const body = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(body.error || `HTTP ${res.status}`);
  return body as T;
}

export const api = {
  authInfo: () => requestJson<AuthInfo>(getBasePath() + '/api/auth'),
  // Wrong PIN answers 401; keep it a plain error so it is not mistaken for a missing token.
  login: (password: string) =>
    authPost<{ token: string; header_name: string; expires_at: number }>('login', password),
  hashPassword: (password: string) =>
    authPost<{ password_hash: string }>('hash', password, getAuthHeaders()),
  ollamaList: (host: string, action: 'tags' | 'ps', signal?: AbortSignal) =>
    requestJson<{ models: LocalModel[] }>(ollamaPath(host, action), { signal }),
  ollamaPulls: (host: string, signal?: AbortSignal) =>
    requestJson<{ pulls: { model: string; progress: PullProgress }[] }>(ollamaPath(host, 'pulls'), { signal }),
  ollamaInfo: async (host: string, model: string, signal?: AbortSignal): Promise<ModelInfo> =>
    (await modelRequest(host, 'show', model, { signal })).json(),
  modelRequest,
  getHosts: (signal?: AbortSignal) =>
    requestJson<{ revision: string; hosts: { name: string; config: ComputeHost; status: string }[]; secret_key_configured: boolean }>(
      `${getBasePath()}/api/hosts`, { signal },
    ),
  hostMetrics: (name: string, signal?: AbortSignal) =>
    requestJson<HostMetrics>(
      `${getBasePath()}/api/hosts/${encodeURIComponent(name)}/metrics`, { signal },
    ),
  detectHost: (name: string) =>
    request(`${getBasePath()}/api/hosts/${encodeURIComponent(name)}/detect`, { method: 'POST' }),
  testHost: (name: string) =>
    requestJson<{ status: string; fingerprint?: string; ollama_reachable?: boolean }>(
      `${getBasePath()}/api/hosts/${encodeURIComponent(name)}/test`, { method: 'POST' },
    ),
  // Log in over SSH, then save the host and its credential. Errors carry the server's message.
  connectHost: async (name: string, body: HostConnectRequest) => {
    const res = await fetch(`${getBasePath()}/api/hosts/${encodeURIComponent(name)}/connect`, {
      method: 'POST',
      cache: 'no-store',
      headers: { 'Content-Type': 'application/json', ...getAuthHeaders() },
      body: JSON.stringify(body),
    });
    if (res.status === 401) throw new ApiAuthError();
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw Object.assign(new Error(data.error || `HTTP ${res.status}`), { data });
    notifyConfigChanged();
    return data as { fingerprint: string; first_use: boolean };
  },
  removeHost: async (name: string) => {
    await request(`${getBasePath()}/api/hosts/${encodeURIComponent(name)}`, { method: 'DELETE' });
    notifyConfigChanged();
  },
  getStatus: (signal?: AbortSignal) => requestJson<UiStatus>(`${getBasePath()}/api/status`, { signal }),
  getNativeToolCapabilities: () =>
    requestJson<NativeToolCapabilities>(`${getBasePath()}/api/llm/native-tools`),
  getConfig: async (adminPath: string, signal?: AbortSignal) => {
    const res = await request(adminPath, { signal });
    return { config: (await res.json()) as GatewayConfig, revision: res.headers.get('ETag')?.replace(/^W\//, '') ?? null };
  },
  previewConfig: (adminPath: string, cfg: GatewayConfig, revision: string) =>
    requestJson<ConfigPreview>(`${adminPath.replace(/\/+$/, '')}/preview`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'If-Match': revision },
      body: JSON.stringify(cfg),
    }),
  previewRoute: (
    adminPath: string,
    request: RouteSampleRequest,
    draft?: GatewayConfig,
  ) =>
    requestJson<RoutePreview>(`${adminPath.replace(/\/+$/, '')}/route-preview`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(
        draft ? { source: 'draft', config: draft, request } : { source: 'active', request },
      ),
    }),
  saveConfig: (adminPath: string, cfg: GatewayConfig, revision: string) =>
    requestJson<{ ok?: boolean; mode?: string; message?: string }>(adminPath, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'If-Match': revision },
      body: JSON.stringify(cfg),
    }),
  getLlmHealth: (signal?: AbortSignal) =>
    requestJson<TargetHealthSnapshot[]>(`${getBasePath()}/api/llm/health`, { signal }),
  getProviderKeyHealth: (signal?: AbortSignal) =>
    requestJson<ProviderKeyHealthSnapshot[]>(`${getBasePath()}/api/llm/provider-keys/health`, { signal }),
  getKeyPoolStats: (hours: number, signal?: AbortSignal) =>
    requestJson<KeyPoolStats>(`${getBasePath()}/api/key-pools/stats?hours=${hours}`, { signal }),
  resetUpstreamQuota: (quotaId: string, counter: UpstreamCounter) =>
    requestJson<{ ok: boolean }>(`${getBasePath()}/api/llm/provider-keys/quota/reset`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ quota_id: quotaId, counter }),
    }),
  getCatalog: (signal?: AbortSignal) =>
    requestJson<CatalogProvider[]>(`${getBasePath()}/api/llm/catalog`, { signal }),
  getCatalogEnv: () =>
    requestJson<CatalogEnvDetection>(`${getBasePath()}/api/llm/catalog/env`),
  discoverModels: (provider: string) =>
    requestJson<DiscoverModelsResult>(`${getBasePath()}/api/llm/providers/discover`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ provider }),
    }),
  resetCooldown: (provider?: string, model?: string) =>
    requestJson<{ ok: boolean }>(`${getBasePath()}/api/llm/cooldown/reset`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ provider: provider || null, model: model || null }),
    }),
  listProviderProbeKeys: (provider: string, signal?: AbortSignal) =>
    requestJson<ProviderProbeKey[]>(
      `${getBasePath()}/api/llm/providers/keys?${new URLSearchParams({ provider })}`,
      { signal },
    ),
  testProviderKeys: (provider: string, keyIndex?: number, signal?: AbortSignal) =>
    requestJson<ProviderKeyProbeResult[]>(`${getBasePath()}/api/llm/providers/test-keys`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ provider, key_index: keyIndex }),
      signal,
    }),
  getUsageSummary: (hours = 24, signal?: AbortSignal) =>
    requestJson<UsageSummary>(`${getBasePath()}/api/llm/usage/summary?hours=${hours}`, { signal }),
  getUsageTimeSeries: (
    params: { hours?: number; gateway?: string; account_id?: string; provider?: string; key_label?: string },
    signal?: AbortSignal,
  ) => {
    const qs = new URLSearchParams();
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined && v !== '') qs.set(k, String(v));
    }
    return requestJson<UsageTimeSeries>(`${getBasePath()}/api/llm/usage/timeseries?${qs.toString()}`, {
      signal,
    });
  },
  getUsageLogs: (params: Record<string, string | number | undefined>, signal?: AbortSignal) => {
    const qs = new URLSearchParams();
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined && v !== '') qs.set(k, String(v));
    }
    return requestJson<UsageLogPage>(`${getBasePath()}/api/llm/logs?${qs.toString()}`, { signal });
  },
  exportUsageLogsCsv: async (params: Record<string, string | number | undefined>) => {
    const qs = new URLSearchParams();
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined && v !== '') qs.set(k, String(v));
    }
    const res = await request(`${getBasePath()}/api/llm/logs/export.csv?${qs.toString()}`);
    const disposition = res.headers.get('Content-Disposition') || '';
    const filename = /filename="([^"]+)"/.exec(disposition)?.[1] || 'llm-usage.csv';
    return { blob: await res.blob(), filename };
  },
  getProviderAttempts: (requestId: string, signal: AbortSignal) =>
    requestJson<{ attempts: ProviderAttempt[] }>(
      `${getBasePath()}/api/llm/logs/${encodeURIComponent(requestId)}/attempts`,
      { signal },
    ),
  listVirtualKeys: (signal?: AbortSignal) =>
    requestJson<VirtualKeyRecord[]>(`${getBasePath()}/api/llm/keys`, { signal }),
  createVirtualKey: (payload: {
    name: string;
    allowed_models: string[];
    allowed_gateways?: string[];
    allowed_mcp_servers?: string[];
    capture?: CapturePolicy;
    max_budget_usd: number | null;
    rpm_limit: number | null;
    tpm_limit: number | null;
    enabled: boolean;
  }) =>
    requestJson<CreatedVirtualKey>(`${getBasePath()}/api/llm/keys`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    }),
  updateVirtualKey: (
    id: string,
    payload: {
      name?: string;
      allowed_models?: string[];
      allowed_gateways?: string[];
    allowed_mcp_servers?: string[];
      capture?: CapturePolicy;
      max_budget_usd?: number | null;
      rpm_limit?: number | null;
      tpm_limit?: number | null;
      enabled?: boolean;
    },
  ) =>
    requestJson<VirtualKeyRecord>(`${getBasePath()}/api/llm/keys/${encodeURIComponent(id)}`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    }),
  resetVirtualKeySpend: (id: string) =>
    requestJson<{ ok: boolean }>(
      `${getBasePath()}/api/llm/keys/${encodeURIComponent(id)}/reset-spend`,
      { method: 'POST' },
    ),
  getResponseCacheStats: (signal?: AbortSignal) =>
    requestJson<{ combos: ResponseCacheStats[] }>(`${getBasePath()}/api/cache/stats`, { signal }),
  getResponseCacheEntries: (
    params: { gateway?: string; combo?: string; q?: string; limit?: number },
    signal?: AbortSignal,
  ) => {
    const query = new URLSearchParams();
    for (const [key, value] of Object.entries(params)) {
      if (value !== undefined && value !== '') query.set(key, String(value));
    }
    return requestJson<{ entries: ResponseCacheEntry[] }>(
      `${getBasePath()}/api/cache/entries?${query}`, { signal },
    );
  },
  deleteResponseCacheEntry: (key: string) =>
    requestJson<{ deleted: number }>(`${getBasePath()}/api/cache/entries/${encodeURIComponent(key)}`, {
      method: 'DELETE',
    }),
  purgeResponseCache: (scope: { gateway?: string; combo?: string }) =>
    requestJson<{ deleted: number }>(`${getBasePath()}/api/cache/purge`, {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(scope),
    }),
  getComboSlo: (
    params: { hours?: number; from?: string; to?: string; combo?: string; gateway?: string },
    signal?: AbortSignal,
  ) => {
    const qs = new URLSearchParams();
    for (const [k, v] of Object.entries(params)) if (v !== undefined && v !== '') qs.set(k, String(v));
    return requestJson<ComboSloResponse>(`${getBasePath()}/api/llm/slo?${qs}`, { signal });
  },
  saveComboSloThreshold: (combo: string, input: ComboSloThresholdInput) =>
    requestJson<ComboSloThreshold>(
      `${getBasePath()}/api/llm/slo/thresholds/${encodeURIComponent(combo)}`,
      { method: 'PUT', headers: { 'content-type': 'application/json' }, body: JSON.stringify(input) },
    ),
  deleteComboSloThreshold: async (combo: string) => {
    await request(`${getBasePath()}/api/llm/slo/thresholds/${encodeURIComponent(combo)}`, {
      method: 'DELETE',
    });
  },
  deleteVirtualKey: (id: string) =>
    requestJson<{ ok: boolean }>(`${getBasePath()}/api/llm/keys/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  getMcpTools: (signal?: AbortSignal) =>
    requestJson<McpToolsSnapshot>(`${getBasePath()}/api/mcp/tools`, { signal }),
  inspectMcpServer: (server: string, config?: McpServerConfig, signal?: AbortSignal) =>
    requestJson<McpServerInspectResult>(`${getBasePath()}/api/mcp/servers/inspect`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      signal,
      body: JSON.stringify({ server, config: config || null }),
    }),
  getMcpKeyHealth: (signal?: AbortSignal) =>
    requestJson<McpKeyHealthSnapshot[]>(`${getBasePath()}/api/mcp/keys/health`, { signal }),
  getMcpLogs: (q: Partial<Record<'tool' | 'server' | 'combo' | 'status' | 'parent_id', string>> & { limit?: number; before_id?: number } = {}, signal?: AbortSignal) => {
    const params = new URLSearchParams();
    for (const [k, v] of Object.entries(q)) {
      if (v !== undefined && v !== null && v !== '') params.set(k, String(v));
    }
    const qs = params.toString();
    return requestJson<McpToolCallLog[]>(`${getBasePath()}/api/mcp/logs${qs ? `?${qs}` : ''}`, { signal });
  },
  getMcpLogStats: (signal?: AbortSignal) => requestJson<McpToolStat[]>(`${getBasePath()}/api/mcp/logs/stats`, { signal }),
  clearMcpLogs: () =>
    requestJson<{ ok: boolean; deleted: number }>(`${getBasePath()}/api/mcp/logs`, {
      method: 'DELETE',
    }),
  testMcpWorkflow: (name: string, workflow: McpWorkflowConfig, argumentsObj: unknown, combo?: string) =>
    requestJson<McpWorkflowRunResult>(`${getBasePath()}/api/mcp/workflows/test`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ name, workflow, arguments: argumentsObj, combo: combo || null }),
    }),
  getMcpWorkflowSuggestions: () =>
    requestJson<McpWorkflowSuggestion[]>(`${getBasePath()}/api/mcp/workflows/suggestions`),
  resetMcpKeyCooldown: (server?: string) =>
    requestJson<{ ok: boolean }>(`${getBasePath()}/api/mcp/keys/reset`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ server: server || null }),
    }),
  callMcpTool: (
    name: string,
    argumentsObj: unknown,
    opts?: { server?: string; original_tool?: string; config?: McpServerConfig; combo?: string },
  ) =>
    requestJson<McpToolCallResult>(`${getBasePath()}/api/mcp/call`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        name,
        arguments: argumentsObj,
        server: opts?.server || null,
        original_tool: opts?.original_tool || null,
        config: opts?.config || null,
        combo: opts?.combo || null,
      }),
    }),
  getGatewayHealth: (gw: string) =>
    requestJson<TargetHealthSnapshot[]>(
      `${getBasePath()}/api/gateways/${encodeURIComponent(gw)}/health`,
    ),
  getGatewayVoices: (
    gw: string,
    opts?: { combo?: string; provider?: string; refresh?: boolean },
  ) => {
    const qs = new URLSearchParams();
    if (opts?.combo) qs.set('combo', opts.combo);
    if (opts?.provider) qs.set('provider', opts.provider);
    if (opts?.refresh) qs.set('refresh', 'true');
    const suffix = qs.toString() ? `?${qs.toString()}` : '';
    return requestJson<GatewayVoicesResponse>(
      `${getBasePath()}/api/gateways/${encodeURIComponent(gw)}/voices${suffix}`,
    );
  },
  listAgentInteractions: (params?: { limit?: number; status?: string; gateway?: string }) => {
    const qs = new URLSearchParams();
    if (params?.limit) qs.set('limit', String(params.limit));
    if (params?.status) qs.set('status', params.status);
    if (params?.gateway) qs.set('gateway', params.gateway);
    const suffix = qs.toString() ? `?${qs.toString()}` : '';
    return requestJson<{ interactions: AgentInteractionRecord[] }>(
      `${getBasePath()}/api/agents/interactions${suffix}`,
    );
  },
  getAgentInteraction: (id: string) =>
    requestJson<AgentInteractionRecord>(
      `${getBasePath()}/api/agents/interactions/${encodeURIComponent(id)}`,
    ),
  pollAgentInteraction: (id: string) =>
    requestJson<{ interaction: AgentInteractionRecord; upstream: unknown }>(
      `${getBasePath()}/api/agents/interactions/${encodeURIComponent(id)}/poll`,
      { method: 'POST' },
    ),
  cancelAgentInteraction: (id: string) =>
    requestJson<{ interaction: AgentInteractionRecord; upstream: unknown }>(
      `${getBasePath()}/api/agents/interactions/${encodeURIComponent(id)}/cancel`,
      { method: 'POST' },
    ),
  getGatewayProviderKeysHealth: (gw: string, signal?: AbortSignal) =>
    requestJson<ProviderKeyHealthSnapshot[]>(
      `${getBasePath()}/api/gateways/${encodeURIComponent(gw)}/provider-keys/health`, { signal },
    ),
  resetGatewayUpstreamQuota: (gw: string, quotaId: string, counter: UpstreamCounter) =>
    requestJson<{ ok: boolean }>(
      `${getBasePath()}/api/gateways/${encodeURIComponent(gw)}/provider-keys/quota/reset`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ quota_id: quotaId, counter }),
      },
    ),
  resetGatewayCooldown: (gw: string, provider?: string, model?: string) =>
    requestJson<{ ok: boolean }>(
      `${getBasePath()}/api/gateways/${encodeURIComponent(gw)}/cooldown/reset`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ provider: provider || null, model: model || null }),
      },
    ),
  listGatewayProviderProbeKeys: (gw: string, provider: string, signal?: AbortSignal) =>
    requestJson<ProviderProbeKey[]>(
      `${getBasePath()}/api/gateways/${encodeURIComponent(gw)}/providers/keys?${new URLSearchParams({ provider })}`,
      { signal },
    ),
  testGatewayProviderKeys: (
    gw: string,
    provider: string,
    keyIndex?: number,
    signal?: AbortSignal,
  ) =>
    requestJson<ProviderKeyProbeResult[]>(
      `${getBasePath()}/api/gateways/${encodeURIComponent(gw)}/providers/test-keys`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ provider, key_index: keyIndex }),
        signal,
      },
    ),
  testGatewayProvider: (
    gw: string,
    provider: string,
    providerConfig?: GatewayProviderConfig,
    testModel?: string,
  ) =>
    requestJson<ProviderTestResult>(
      `${getBasePath()}/api/gateways/${encodeURIComponent(gw)}/providers/test`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(
          providerConfig
            ? { provider, provider_config: providerConfig, test_model: testModel || undefined }
            : { provider },
        ),
      },
    ),
  discoverGatewayModels: (
    gw: string,
    provider: string,
    providerConfig?: GatewayProviderConfig,
  ) =>
    requestJson<DiscoverModelsResult>(
      `${getBasePath()}/api/gateways/${encodeURIComponent(gw)}/providers/discover`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(
          providerConfig ? { provider, provider_config: providerConfig } : { provider },
        ),
      },
    ),
  getGatewayProviderModels: (gw: string, provider: string, refresh = false, signal?: AbortSignal) =>
    requestJson<CachedProviderModelsResponse>(
      `${getBasePath()}/api/gateways/${encodeURIComponent(gw)}/providers/${encodeURIComponent(provider)}/models${refresh ? '?refresh=1' : ''}`,
      { signal },
    ),
  getFlowLogs: (query: URLSearchParams, signal?: AbortSignal) =>
    requestJson<import('./traceLogs').TraceLogPage>(`${getBasePath()}/api/logs/flow?${query}`, { signal }),
  getRequestTimeline: (id: string, byRequestId: boolean, signal?: AbortSignal) =>
    requestJson<import('./traceLogs').TraceTimelineData>(
      `${getBasePath()}/api/logs/timeline/${encodeURIComponent(id)}?by_request_id=${byRequestId}`,
      { signal },
    ),
  getLogBodies: (id: string, signal?: AbortSignal) =>
    requestJson<import('./traceLogs').TraceBodyPart[]>(
      `${getBasePath()}/api/logs/body/${encodeURIComponent(id)}`, { signal },
    ),
  getLogStoreStatus: (signal?: AbortSignal) =>
    requestJson<import('../types').LogStoreStatus>(`${getBasePath()}/api/log-store/status`, { signal }),
  verifyLogStore: () =>
    requestJson<{ connected: boolean; migration_verified: boolean }>(
      `${getBasePath()}/api/log-store/verify`, { method: 'POST' },
    ),
  buildLogsStreamUrl: (params: {
    flow?: boolean;
    window?: number;
    gateway?: string;
    combo?: string;
    provider?: string;
    status?: string;
    errors_only?: boolean;
    event?: string;
  }) => {
    const qs = new URLSearchParams();
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined && v !== '' && v !== false) {
        qs.set(k, String(v));
      }
    }
    const query = qs.toString();
    return `${getBasePath()}/api/logs/stream${query ? `?${query}` : ''}`;
  },
  getTaskPresets: () =>
    requestJson<TaskPreset[]>(`${getBasePath()}/api/tasks/presets`),
  getTaskHealth: () =>
    requestJson<TaskTargetHealthSnapshot[]>(`${getBasePath()}/api/tasks/health`),
  resetTaskCooldown: (taskId?: string) =>
    requestJson<{ ok: boolean }>(`${getBasePath()}/api/tasks/cooldown/reset`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ task_id: taskId || null }),
    }),
  startArenaRun: (body: StartArenaRun) =>
    requestJson<{ id: string }>(`${getBasePath()}/api/arena/runs`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body),
    }),
  listArenaRuns: (signal?: AbortSignal) =>
    requestJson<{ runs: ArenaRun[] }>(`${getBasePath()}/api/arena/runs`, { signal }),
  getArenaRun: (id: string, signal?: AbortSignal) =>
    requestJson<ArenaRunDetail>(`${getBasePath()}/api/arena/runs/${encodeURIComponent(id)}`, { signal }),
  cancelArenaRun: (id: string) =>
    requestJson<{ ok: boolean }>(`${getBasePath()}/api/arena/runs/${encodeURIComponent(id)}/cancel`, { method: 'POST' }),
  deleteArenaRun: (id: string) =>
    requestJson<{ ok: boolean }>(`${getBasePath()}/api/arena/runs/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  getCaptureStats: (signal?: AbortSignal) =>
    requestJson<CaptureStats>(`${getBasePath()}/api/captures/stats`, { signal }),
  listCaptures: (
    params: {
      gateway?: string;
      combo?: string;
      vk?: string;
      status?: string;
      type?: string;
      split_parent_id?: string;
      from?: string;
      to?: string;
      q?: string;
      limit?: number;
      cursor?: string;
    },
    signal?: AbortSignal,
  ) => {
    const qs = new URLSearchParams();
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined && v !== '') qs.set(k, String(v));
    }
    const query = qs.toString();
    return requestJson<CaptureListPage>(
      `${getBasePath()}/api/captures${query ? `?${query}` : ''}`,
      { signal },
    );
  },
  getCapture: (id: string, signal?: AbortSignal) =>
    requestJson<CaptureDetail>(`${getBasePath()}/api/captures/${encodeURIComponent(id)}`, {
      signal,
    }),
  deleteCapture: (id: string) =>
    requestJson<{ ok: boolean }>(`${getBasePath()}/api/captures/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  deleteCaptures: (params: {
    gateway?: string;
    combo?: string;
    vk?: string;
    status?: string;
    type?: string;
    from?: string;
    to?: string;
    q?: string;
  }) => {
    const qs = new URLSearchParams();
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined && v !== '') qs.set(k, String(v));
    }
    const query = qs.toString();
    return requestJson<{ ok: boolean; deleted: number }>(
      `${getBasePath()}/api/captures${query ? `?${query}` : ''}`,
      { method: 'DELETE' },
    );
  },
  getCaptureExportUrl: (id: string, format: 'json' | 'curl' | 'har') =>
    `${getBasePath()}/api/captures/${encodeURIComponent(id)}/export?format=${format}`,
  exportCaptureText: async (id: string, format: 'json' | 'curl' | 'har') => {
    const res = await request(
      `${getBasePath()}/api/captures/${encodeURIComponent(id)}/export?format=${format}`,
    );
    return res.text();
  },
  exportCapturesJsonl: async (params: {
    gateway?: string;
    combo?: string;
    vk?: string;
    status?: string;
    type?: string;
    from?: string;
    to?: string;
    q?: string;
    limit?: number;
  }) => {
    const qs = new URLSearchParams();
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined && v !== '') qs.set(k, String(v));
    }
    const query = qs.toString();
    const res = await request(`${getBasePath()}/api/captures/export${query ? `?${query}` : ''}`);
    return res.text();
  },
  replayCapture: (
    id: string,
    opts?: { target?: 'combo' | 'attempt'; n?: number; capture?: boolean },
  ) => {
    const qs = new URLSearchParams();
    qs.set('target', opts?.target || 'combo');
    if (opts?.target === 'attempt' && opts.n !== undefined) qs.set('n', String(opts.n));
    return requestJson<CaptureReplayResponse>(
      `${getBasePath()}/api/captures/${encodeURIComponent(id)}/replay?${qs.toString()}`,
      {
        method: 'POST',
        headers: opts?.capture ? { 'x-og-capture': '1' } : undefined,
      },
    );
  },
  listCaptureSessions: (signal?: AbortSignal) =>
    requestJson<{ sessions: CaptureSession[] }>(`${getBasePath()}/api/captures/sessions`, {
      signal,
    }),
  createCaptureSession: (payload: CreateCaptureSessionRequest) =>
    requestJson<CaptureSession>(`${getBasePath()}/api/captures/sessions`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    }),
  deleteCaptureSession: (id: string) =>
    requestJson<{ ok: boolean }>(
      `${getBasePath()}/api/captures/${encodeURIComponent(id)}`.replace('/api/captures/', '/api/captures/sessions/'),
      { method: 'DELETE' },
    ),
  getOAuthPresets: (signal?: AbortSignal) =>
    requestJson<{ presets: OAuthPresetInfo[] }>(`${getBasePath()}/api/oauth/presets`, { signal }),
  listOAuthPools: (signal?: AbortSignal) =>
    requestJson<{
      pools: OAuthPoolSummary[];
      secret_key_configured: boolean;
      public_base_url: string | null;
      redirect_uri: string | null;
    }>(`${getBasePath()}/api/oauth/pools`, { signal }),
  getOAuthPool: (id: string, signal?: AbortSignal) =>
    requestJson<{
      pool: OAuthPoolSummary;
      connections: OAuthConnectionSummary[];
      audit: OAuthAuditEntry[];
      secret_key_configured: boolean;
      public_base_url: string | null;
      redirect_uri: string | null;
    }>(`${getBasePath()}/api/oauth/pools/${encodeURIComponent(id)}`, { signal }),
  listOAuthPoolConnections: (id: string, signal?: AbortSignal) =>
    requestJson<{ connections: OAuthConnectionSummary[] }>(
      `${getBasePath()}/api/oauth/pools/${encodeURIComponent(id)}/connections`,
      { signal },
    ),
  createOAuthConnection: (
    poolId: string,
    payload: {
      label?: string;
      owner?: string;
      access_token?: string;
      refresh_token?: string;
      expires_in?: number;
      expires_at?: number;
      service_account_json?: string;
      scopes?: string[];
      client_id?: string;
      client_secret?: string;
      token_url?: string;
    },
  ) =>
    requestJson<{ connection: OAuthConnectionSummary }>(
      `${getBasePath()}/api/oauth/pools/${encodeURIComponent(poolId)}/connections`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      },
    ),
  startOAuthConnect: (poolId: string, label?: string) =>
    requestJson<ConnectFlowResponse>(
      `${getBasePath()}/api/oauth/pools/${encodeURIComponent(poolId)}/connect`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(label ? { label } : {}),
      },
    ),
  refreshOAuthConnection: (cid: string) =>
    requestJson<{ connection: OAuthConnectionSummary }>(
      `${getBasePath()}/api/oauth/connections/${encodeURIComponent(cid)}/refresh`,
      { method: 'POST' },
    ),
  setOAuthConnectionEnabled: (cid: string, enabled: boolean) =>
    requestJson<{ ok: boolean; enabled: boolean }>(
      `${getBasePath()}/api/oauth/connections/${encodeURIComponent(cid)}/disable`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ enabled }),
      },
    ),
  deleteOAuthConnection: (cid: string) =>
    requestJson<{ ok: boolean; deleted: boolean }>(
      `${getBasePath()}/api/oauth/connections/${encodeURIComponent(cid)}`,
      { method: 'DELETE' },
    ),
  testOAuthPool: (poolId: string) =>
    requestJson<OAuthPoolTestResult>(
      `${getBasePath()}/api/oauth/pools/${encodeURIComponent(poolId)}/test`,
      { method: 'POST' },
    ),
  listOAuthAudit: (poolId?: string, limit = 50, signal?: AbortSignal) => {
    const qs = new URLSearchParams();
    if (poolId) qs.set('pool_id', poolId);
    qs.set('limit', String(limit));
    return requestJson<{ entries: OAuthAuditEntry[] }>(
      `${getBasePath()}/api/oauth/audit?${qs.toString()}`,
      { signal },
    );
  },
  probeMcpOAuth: (url: string) =>
    requestJson<McpOAuthProbeResult>(`${getBasePath()}/api/oauth/probe-mcp`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ url }),
    }),
  getAlertEvents: (limit = 50, signal?: AbortSignal) =>
    requestJson<{ events: AlertEventRow[] }>(
      `${getBasePath()}/api/alerts/events?limit=${limit}`,
      { signal },
    ),
  getAlertState: (signal?: AbortSignal) =>
    requestJson<{ enabled: boolean; firing: ActiveAlertState[] }>(
      `${getBasePath()}/api/alerts/state`,
      { signal },
    ),
  testAlertChannel: (channel: string, alerts?: AlertsConfig) =>
    requestJson<AlertTestResult>(`${getBasePath()}/api/alerts/test`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(alerts ? { channel, alerts } : { channel }),
    }),
  runDoctor: (payload: { live: boolean; gateway?: string }) =>
    requestJson<DoctorReport>(`${getBasePath()}/api/doctor/run`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    }),
  getLastDoctorReport: (signal?: AbortSignal) =>
    requestJson<DoctorReport | null>(`${getBasePath()}/api/doctor/last`, { signal }),
  getCostForecast: (month?: string, signal?: AbortSignal) => {
    const qs = new URLSearchParams();
    if (month) qs.set('month', month);
    const q = qs.toString();
    return requestJson<ForecastResponse>(
      `${getBasePath()}/api/forecast${q ? `?${q}` : ''}`,
      { signal },
    );
  },
};

// ---- Config source, revision history and secrets (Postgres config store) ----

export interface ConfigSourceStatus {
  source: 'file' | 'postgres';
  /** Current revision number (0 for file mode). */
  revision: number;
  /** False means the store is unreachable and the gateway runs on last-known-good. */
  healthy: boolean;
  from_lkg: boolean;
  detail: string | null;
}

export interface RevisionChange {
  kind: string;
  name: string;
  op: 'create' | 'update' | 'delete' | string;
}

export interface RevisionSummary {
  rev: number;
  created_at: string;
  actor: string;
  reason: string | null;
  changes: RevisionChange[] | null;
  checksum: string;
}

export interface RevisionDetail extends RevisionSummary {
  /** Canonical config with secrets as `secret://` refs. Never plaintext. */
  snapshot: unknown;
}

export interface SecretInfo {
  id: string;
  secret_ref: string;
  label: string;
  /** Last 4 hex chars of sha256(plaintext). */
  fingerprint: string;
  created_at: string;
  rotated_at: string | null;
  used_by: string[];
}

export const getConfigSource = (signal?: AbortSignal) =>
  requestJson<ConfigSourceStatus>(`${getBasePath()}/api/config/source`, { signal });

export const listConfigRevisions = (limit = 50, signal?: AbortSignal) =>
  requestJson<RevisionSummary[]>(`${getBasePath()}/api/config/revisions?limit=${limit}`, {
    signal,
  });

export const getConfigRevision = (rev: number, signal?: AbortSignal) =>
  requestJson<RevisionDetail>(`${getBasePath()}/api/config/revisions/${rev}`, { signal });

/** Creates a new revision equal to `rev`. File mode answers 409 (ConfigConflictError). */
export const rollbackConfigRevision = (rev: number) =>
  requestJson<{ ok: boolean; revision: number }>(
    `${getBasePath()}/api/config/revisions/${rev}/rollback`,
    { method: 'POST' },
  );

/** Secrets need the Postgres config store; otherwise the server answers 409 (ConfigConflictError). */
export const listSecrets = (signal?: AbortSignal) =>
  requestJson<SecretInfo[]>(`${getBasePath()}/api/secrets`, { signal });

export const rotateSecret = (id: string, value: string) =>
  requestJson<{ ok: boolean; fingerprint: string }>(
    `${getBasePath()}/api/secrets/${encodeURIComponent(id)}`,
    {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ value }),
    },
  );
