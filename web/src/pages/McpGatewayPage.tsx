import { useEffect, useState } from 'react';
import {
  Activity,
  AlertTriangle,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  Copy,
  Edit2,
  Eye,
  EyeOff,
  Play,
  Plug,
  Plus,
  RefreshCw,
  Search,
  ToggleLeft,
  ToggleRight,
  Trash2,
  Wifi,
  Wrench,
  XCircle,
} from 'lucide-react';
import { Badge, StrategyBadge } from '../components/Badges';
import { Drawer } from '../components/Drawer';
import { McpCombosPanel } from '../components/mcp/McpCombosPanel';
import { McpLogsPanel } from '../components/mcp/McpLogsPanel';
import { McpWorkflowsPanel } from '../components/mcp/McpWorkflowsPanel';
import { api } from '../lib/api';
import { parseBulkKeys } from '../lib/parseBulkKeys';
import type {
  AggregatedToolInfo,
  ApiKeyStrategy,
  GatewayConfig,
  McpKeyHealthSnapshot,
  McpOAuthProbeResult,
  McpServerConfig,
  McpServerInspectResult,
  McpToolCallResult,
  McpToolsSnapshot,
  ProviderApiKeyConfig,
} from '../types';

type CredMode = 'single' | 'multi' | 'pool' | 'oauth';

function defaultMcpConfig(): NonNullable<GatewayConfig['mcp']> {
  return {
    enabled: true,
    path: '/mcp',
    server_name: 'open-gateway-mcp',
    server_version: '0.1.0',
    default_timeout_seconds: 60,
    default_cooldown_seconds: 60,
    servers: {},
  };
}

function isToolAllowedInDraft(origName: string, srv?: McpServerConfig): boolean {
  if (!srv) return true;
  const matchesPat = (pat: string) => {
    const p = pat.trim();
    if (!p) return false;
    return p.endsWith('*') ? origName.startsWith(p.slice(0, -1)) : origName === p;
  };
  if (srv.allowed_tools && srv.allowed_tools.length > 0) {
    if (!srv.allowed_tools.some(matchesPat)) return false;
  }
  if (srv.denied_tools && srv.denied_tools.some(matchesPat)) {
    return false;
  }
  return true;
}

interface SchemaProp {
  type?: string;
  description?: string;
  enum?: unknown[];
  default?: unknown;
}

function buildInitialArgsFromSchema(schema: Record<string, unknown>): Record<string, unknown> {
  const props = (schema?.properties as Record<string, SchemaProp>) || {};
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(props)) {
    if (v.default !== undefined) {
      out[k] = v.default;
    } else if (v.enum && v.enum.length > 0) {
      out[k] = v.enum[0];
    } else if (v.type === 'number' || v.type === 'integer') {
      out[k] = 0;
    } else if (v.type === 'boolean') {
      out[k] = false;
    } else if (v.type === 'array') {
      out[k] = [];
    } else if (v.type === 'object') {
      out[k] = {};
    } else {
      out[k] = '';
    }
  }
  return out;
}

export function McpGatewayPage({
  draft,
  onChangeDraft,
  onOpenOAuthPool,
  onToast,
}: {
  draft: GatewayConfig | null;
  onChangeDraft: (updater: (d: GatewayConfig) => void) => void;
  onOpenOAuthPool?: (poolId: string) => void;
  onToast: (msg: string) => void;
}) {
  const [toolsSnap, setToolsSnap] = useState<McpToolsSnapshot | null>(null);
  const [loadingTools, setLoadingTools] = useState(false);
  const [keyHealth, setKeyHealth] = useState<McpKeyHealthSnapshot[]>([]);
  const [toolSearch, setToolSearch] = useState('');
  const [serverFilter, setServerFilter] = useState<string>('all');
  const [statusFilter, setStatusFilter] = useState<'all' | 'enabled' | 'disabled'>('all');
  const [expandedSchemas, setExpandedSchemas] = useState<Record<string, boolean>>({});

  // Server Add/Edit Drawer state
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editingKey, setEditingKey] = useState<string | null>(null);
  const [nameInput, setNameInput] = useState('');
  const [credMode, setCredMode] = useState<CredMode>('single');
  const [form, setForm] = useState<McpServerConfig>({
    url: 'http://127.0.0.1:9000/mcp',
    auth_header: 'Authorization',
    auth_prefix: 'Bearer ',
    api_key: null,
    api_keys: [],
    key_strategy: 'round_robin',
    api_key_pool: null,
    headers: {},
    tool_prefix: null,
    allowed_tools: [],
    denied_tools: [],
    timeout_seconds: null,
    description: null,
    enabled: true,
  });
  const [allowedInput, setAllowedInput] = useState('');
  const [deniedInput, setDeniedInput] = useState('');
  const [headersText, setHeadersText] = useState('');
  const [bulkOpen, setBulkOpen] = useState(false);
  const [bulkText, setBulkText] = useState('');
  const [revealed, setRevealed] = useState<Record<number, boolean>>({});
  const [formErr, setFormErr] = useState<string | null>(null);
  const [drawerTesting, setDrawerTesting] = useState(false);
  const [drawerInspect, setDrawerInspect] = useState<McpServerInspectResult | null>(null);

  // Server Inspector Drawer state
  const [inspectServerName, setInspectServerName] = useState<string | null>(null);
  const [inspecting, setInspecting] = useState(false);
  const [inspectResult, setInspectResult] = useState<McpServerInspectResult | null>(null);

  // Tool Caller Drawer state
  const [selectedTool, setSelectedTool] = useState<AggregatedToolInfo | null>(null);
  const [argsJson, setArgsJson] = useState('{}');
  const [calling, setCalling] = useState(false);
  const [callResult, setCallResult] = useState<McpToolCallResult | null>(null);
  const [tab, setTab] = useState<'servers' | 'combos' | 'workflows' | 'logs'>('servers');

  const refreshData = async () => {
    setLoadingTools(true);
    try {
      const [ts, kh] = await Promise.all([api.getMcpTools(), api.getMcpKeyHealth()]);
      setToolsSnap(ts);
      setKeyHealth(kh);
    } catch (e) {
      onToast('Failed to inspect MCP servers: ' + (e as Error).message);
    } finally {
      setLoadingTools(false);
    }
  };

  useEffect(() => {
    api.getMcpTools().then(setToolsSnap).catch(() => {});
    api.getMcpKeyHealth().then(setKeyHealth).catch(() => {});
  }, []);

  if (!draft) {
    return (
      <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-sm text-slate-500">
        Enable <code className="font-mono">[admin] enabled = true</code> to configure MCP Gateway.
      </div>
    );
  }

  const mcp = draft.mcp || defaultMcpConfig();
  const servers = Object.entries(mcp.servers || {}).sort(([a], [b]) => a.localeCompare(b));
  const poolNames = Object.keys(draft.api_key_pools).sort();
  const oauthPoolNames = Object.keys(draft.oauth_pools || {}).sort();

  const ensureMcp = (d: GatewayConfig) => {
    if (!d.mcp) d.mcp = defaultMcpConfig();
    if (!d.mcp.servers) d.mcp.servers = {};
    return d.mcp;
  };

  const toggleServerTool = (serverName: string, origTool: string, nextEnabled: boolean) => {
    onChangeDraft((d) => {
      const srv = ensureMcp(d).servers[serverName];
      if (!srv) return;
      const allowed = [...(srv.allowed_tools || [])];
      const denied = [...(srv.denied_tools || [])];

      if (allowed.length > 0) {
        if (nextEnabled) {
          if (!allowed.includes(origTool) && !allowed.some((p) => p.endsWith('*') && origTool.startsWith(p.slice(0, -1)))) {
            allowed.push(origTool);
          }
          srv.denied_tools = denied.filter((x) => x !== origTool);
          srv.allowed_tools = allowed;
        } else {
          const nextAllowed = allowed.filter((x) => x !== origTool);
          const stillAllowedByWildcard = nextAllowed.some(
            (p) => p.endsWith('*') && origTool.startsWith(p.slice(0, -1)),
          );
          if (stillAllowedByWildcard && !denied.includes(origTool)) {
            denied.push(origTool);
          }
          srv.allowed_tools = nextAllowed;
          srv.denied_tools = denied;
        }
      } else if (nextEnabled) {
        srv.denied_tools = denied.filter((x) => x !== origTool);
      } else if (!denied.includes(origTool)) {
        srv.denied_tools = [...denied, origTool];
      }
    });
  };

  const setServerToolsBulk = (serverName: string, origTools: string[], nextEnabled: boolean) => {
    onChangeDraft((d) => {
      const srv = ensureMcp(d).servers[serverName];
      if (!srv) return;
      if (nextEnabled) {
        srv.allowed_tools = [];
        srv.denied_tools = (srv.denied_tools || []).filter((x) => !origTools.includes(x));
      } else {
        const nextDenied = new Set(srv.denied_tools || []);
        for (const t of origTools) nextDenied.add(t);
        srv.denied_tools = Array.from(nextDenied);
        if (srv.allowed_tools?.length) {
          srv.allowed_tools = srv.allowed_tools.filter((x) => !origTools.includes(x));
        }
      }
    });
  };

  const buildFormServerConfig = (): { cfg?: McpServerConfig; err?: string } => {
    if (!/^https?:\/\//i.test(form.url.trim())) {
      return { err: 'MCP URL must start with http:// or https://.' };
    }
    const headers: Record<string, string> = {};
    for (const line of headersText.split('\n')) {
      if (!line.trim()) continue;
      const idx = line.indexOf(':');
      if (idx < 1) return { err: `Invalid header line: "${line}"` };
      headers[line.slice(0, idx).trim()] = line.slice(idx + 1).trim();
    }

    let api_key: string | null = null;
    let api_keys: ProviderApiKeyConfig[] = [];
    let api_key_pool: string | null = null;
    let oauth_pool: string | null = null;

    if (credMode === 'multi') {
      api_keys = (form.api_keys || [])
        .map((k) => ({ ...k, label: k.label?.trim() || null, key: k.key.trim() }))
        .filter((k) => k.key.length > 0);
      if (!api_keys.length) return { err: 'Add at least one API key in Multi-Key mode.' };
      if (form.enabled && !api_keys.some((k) => k.enabled)) {
        return { err: 'At least one API key must be enabled.' };
      }
    } else if (credMode === 'pool') {
      api_key_pool = form.api_key_pool?.trim() || null;
      if (!api_key_pool) return { err: 'Select a shared API key pool.' };
    } else if (credMode === 'oauth') {
      oauth_pool = form.oauth_pool?.trim() || null;
      if (!oauth_pool) return { err: 'Select an OAuth pool.' };
    } else {
      api_key = form.api_key?.trim() || null;
    }

    return {
      cfg: {
        ...form,
        url: form.url.trim(),
        auth_header: form.auth_header.trim() || 'Authorization',
        auth_prefix: form.auth_prefix,
        api_key,
        api_keys,
        api_key_pool,
        oauth_pool,
        headers,
        tool_prefix: form.tool_prefix !== null ? form.tool_prefix.trim() : null,
        allowed_tools: allowedInput
          .split(',')
          .map((s) => s.trim())
          .filter(Boolean),
        denied_tools: deniedInput
          .split(',')
          .map((s) => s.trim())
          .filter(Boolean),
        description: form.description?.trim() || null,
      },
    };
  };

  const openNewServer = () => {
    setEditingKey(null);
    setNameInput('');
    setCredMode('single');
    setForm({
      url: 'http://127.0.0.1:9000/mcp',
      auth_header: 'Authorization',
      auth_prefix: 'Bearer ',
      api_key: null,
      api_keys: [],
      key_strategy: 'round_robin',
      api_key_pool: null,
      oauth_pool: null,
      headers: {},
      tool_prefix: null,
      allowed_tools: [],
      denied_tools: [],
      timeout_seconds: null,
      description: null,
      enabled: true,
    });
    setAllowedInput('');
    setDeniedInput('');
    setHeadersText('');
    setBulkOpen(false);
    setBulkText('');
    setRevealed({});
    setFormErr(null);
    setDrawerInspect(null);
    setDrawerOpen(true);
  };

  const openEditServer = (key: string) => {
    const s = mcp.servers[key];
    setEditingKey(key);
    setNameInput(key);
    const mode: CredMode = s.oauth_pool
      ? 'oauth'
      : s.api_keys && s.api_keys.length > 0
        ? 'multi'
        : s.api_key_pool
          ? 'pool'
          : 'single';
    setCredMode(mode);
    setForm({
      ...s,
      api_keys: (s.api_keys || []).map((k) => ({ ...k })),
      headers: { ...(s.headers || {}) },
    });
    setAllowedInput((s.allowed_tools || []).join(', '));
    setDeniedInput((s.denied_tools || []).join(', '));
    setHeadersText(
      Object.entries(s.headers || {})
        .map(([k, v]) => `${k}: ${v}`)
        .join('\n'),
    );
    setBulkOpen(false);
    setBulkText('');
    setRevealed({});
    setFormErr(null);
    setDrawerInspect(null);
    setDrawerOpen(true);
  };

  const createDiscoveryOAuthPool = (
    probe: McpOAuthProbeResult,
    targetUrl: string,
    serverKey?: string,
  ) => {
    const rawStem = (serverKey || nameInput || 'mcp-server')
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9-_]+/g, '-');
    let poolId = `${rawStem || 'mcp'}-oauth`;
    let n = 2;
    while (draft.oauth_pools?.[poolId]) {
      poolId = `${rawStem || 'mcp'}-oauth-${n++}`;
    }

    onChangeDraft((d) => {
      if (!d.oauth_pools) d.oauth_pools = {};
      d.oauth_pools[poolId] = {
        grant: 'mcp_discovery',
        strategy: 'failover',
        resource: probe.resource || targetUrl,
        authorize_url: probe.authorization_endpoint || null,
        token_url: probe.token_endpoint || null,
        revoke_url: probe.revocation_endpoint || null,
        userinfo_url: probe.userinfo_endpoint || null,
        scopes: probe.suggested_scopes || [],
        inject: { header: 'Authorization', prefix: 'Bearer ' },
        extra_headers: {},
        description: `Auto-discovered MCP OAuth for ${targetUrl}`,
        enabled: true,
      };
      if (serverKey && d.mcp?.servers?.[serverKey]) {
        d.mcp.servers[serverKey].oauth_pool = poolId;
        d.mcp.servers[serverKey].api_key = null;
        d.mcp.servers[serverKey].api_keys = [];
        d.mcp.servers[serverKey].api_key_pool = null;
      }
    });

    if (!serverKey) {
      setCredMode('oauth');
      setForm((f) => ({
        ...f,
        oauth_pool: poolId,
        api_key: null,
        api_keys: [],
        api_key_pool: null,
      }));
    }
    onToast(`Created OAuth pool "${poolId}" (mcp_discovery) in draft. Save changes then Connect.`);
    if (onOpenOAuthPool && serverKey) {
      setInspectServerName(null);
      onOpenOAuthPool(poolId);
    }
  };

  const testDrawerServer = async () => {
    setFormErr(null);
    const { cfg, err } = buildFormServerConfig();
    if (err || !cfg) {
      setFormErr(err || 'Invalid server settings');
      return;
    }
    setDrawerTesting(true);
    setDrawerInspect(null);
    try {
      const res = await api.inspectMcpServer(nameInput.trim() || 'preview', cfg);
      setDrawerInspect(res);
    } catch (e) {
      setFormErr('Inspect request failed: ' + (e as Error).message);
    } finally {
      setDrawerTesting(false);
    }
  };

  const inspectConfiguredServer = async (serverName: string) => {
    setInspectServerName(serverName);
    setInspectResult(null);
    setInspecting(true);
    try {
      const draftCfg = mcp.servers[serverName];
      const res = await api.inspectMcpServer(serverName, draftCfg);
      setInspectResult(res);
    } catch (e) {
      setInspectResult({
        ok: false,
        server: serverName,
        url: mcp.servers[serverName]?.url || '',
        latency_ms: 0,
        key_label: null,
        protocol_version: null,
        server_info: null,
        capabilities: null,
        tools: [],
        enabled_tools_count: 0,
        resources_count: 0,
        prompts_count: 0,
        error: (e as Error).message,
      });
    } finally {
      setInspecting(false);
    }
  };

  const applyBulkPaste = () => {
    const parsed = parseBulkKeys(bulkText);
    if (!parsed.length) return;
    setForm((prev) => {
      const existing = (prev.api_keys || []).filter((k) => k.key.trim().length > 0);
      const existingSet = new Set(existing.map((k) => k.key.trim()));
      const uniqueNew = parsed.filter((p) => !existingSet.has(p.key));
      const baseIdx = existing.length;
      const added: ProviderApiKeyConfig[] = uniqueNew.map((entry, i) => ({
        label: entry.label || `mcp-key-${baseIdx + i + 1}`,
        key: entry.key,
        weight: entry.weight,
        enabled: true,
      }));
      return { ...prev, api_keys: [...existing, ...added] };
    });
    setBulkText('');
    setBulkOpen(false);
  };

  const saveServer = () => {
    const cleanName = nameInput.trim();
    if (!cleanName || !/^[a-zA-Z0-9_-]+$/.test(cleanName)) {
      return setFormErr('Server ID is required (letters, numbers, hyphens, underscores).');
    }
    if (editingKey !== cleanName && mcp.servers[cleanName]) {
      return setFormErr(`MCP server "${cleanName}" already exists.`);
    }
    const { cfg, err } = buildFormServerConfig();
    if (err || !cfg) return setFormErr(err || 'Invalid server configuration.');

    onChangeDraft((d) => {
      const m = ensureMcp(d);
      if (!d.mcp?.enabled) m.enabled = true;
      if (editingKey && editingKey !== cleanName) delete m.servers[editingKey];
      m.servers[cleanName] = cfg;
    });
    setDrawerOpen(false);
  };

  const openToolRunner = (t: AggregatedToolInfo) => {
    setSelectedTool(t);
    setCallResult(null);
    setArgsJson(JSON.stringify(buildInitialArgsFromSchema(t.inputSchema), null, 2));
  };

  const runTool = async () => {
    if (!selectedTool) return;
    setCalling(true);
    setCallResult(null);
    try {
      const parsedArgs = argsJson.trim() ? JSON.parse(argsJson) : {};
      const draftCfg = mcp.servers[selectedTool.server];
      const res = await api.callMcpTool(selectedTool.name, parsedArgs, {
        server: selectedTool.server,
        original_tool: selectedTool.original_name,
        config: draftCfg,
      });
      setCallResult(res);
    } catch (e) {
      setCallResult({
        ok: false,
        server: selectedTool.server,
        original_tool: selectedTool.original_name,
        key_label: null,
        latency_ms: 0,
        result: null,
        error: (e as Error).message,
      });
    } finally {
      setCalling(false);
    }
  };

  // Merge live discovered tools with live draft policy (`isToolAllowedInDraft`)
  const enrichedTools = (toolsSnap?.tools || []).map((t) => ({
    ...t,
    draftEnabled: isToolAllowedInDraft(t.original_name, mcp.servers[t.server]),
  }));

  const filteredTools = enrichedTools.filter((t) => {
    if (serverFilter !== 'all' && t.server !== serverFilter) return false;
    if (statusFilter === 'enabled' && !t.draftEnabled) return false;
    if (statusFilter === 'disabled' && t.draftEnabled) return false;
    const q = toolSearch.trim().toLowerCase();
    if (!q) return true;
    return (
      t.name.toLowerCase().includes(q) ||
      t.original_name.toLowerCase().includes(q) ||
      t.server.toLowerCase().includes(q) ||
      (t.description || '').toLowerCase().includes(q)
    );
  });

  const enabledTotalCount = enrichedTools.filter((t) => t.draftEnabled).length;

  // Schema form helper for Tool Tester Drawer
  const parsedArgsObj: Record<string, unknown> | null = (() => {
    try {
      const v = argsJson.trim() ? JSON.parse(argsJson) : {};
      return v && typeof v === 'object' && !Array.isArray(v)
        ? (v as Record<string, unknown>)
        : null;
    } catch {
      return null;
    }
  })();

  const schemaProps =
    (selectedTool?.inputSchema?.properties as Record<string, SchemaProp> | undefined) || {};
  const requiredFields = Array.isArray(selectedTool?.inputSchema?.required)
    ? (selectedTool?.inputSchema?.required as string[])
    : [];

  const updateArgField = (field: string, value: unknown) => {
    const base = parsedArgsObj ? { ...parsedArgsObj } : {};
    base[field] = value;
    setArgsJson(JSON.stringify(base, null, 2));
  };

  return (
    <div className="space-y-5">
      {/* Header & Unified Endpoint Config */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-base font-semibold flex items-center gap-2">
            <Plug className="w-4 h-4 text-[#1155CB]" />
            Unified MCP Gateway, Inspector &amp; Tool Toggles
          </h2>
          <p className="text-xs text-slate-500">
            Inspect live upstream MCP servers, toggle individual tools on/off, test tool calls
            directly, and load balance multi-key requests behind one endpoint.
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            onClick={refreshData}
            disabled={loadingTools}
            className="inline-flex items-center gap-1.5 px-3 py-2 rounded-lg text-xs font-medium border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loadingTools ? 'animate-spin' : ''}`} />
            {loadingTools ? 'Syncing Tools…' : 'Discover & Sync All Tools'}
          </button>
          <button
            onClick={openNewServer}
            className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
          >
            <Plus className="w-4 h-4" />
            Add MCP Server
          </button>
        </div>
      </div>

      {/* Global MCP Switch & Endpoint Card */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 grid grid-cols-1 md:grid-cols-3 gap-3 items-center">
        <label className="inline-flex items-center gap-2 text-xs font-semibold cursor-pointer">
          <input
            type="checkbox"
            checked={mcp.enabled}
            onChange={(e) =>
              onChangeDraft((d) => {
                ensureMcp(d).enabled = e.target.checked;
              })
            }
          />
          <span>Enable Unified MCP Gateway</span>
          <Badge tone={mcp.enabled ? 'emerald' : 'neutral'}>
            {mcp.enabled ? 'active' : 'disabled'}
          </Badge>
        </label>

        <label className="flex items-center gap-2 text-xs">
          <span className="text-slate-500 whitespace-nowrap">Mount Path:</span>
          <input
            value={mcp.path}
            onChange={(e) =>
              onChangeDraft((d) => {
                ensureMcp(d).path = e.target.value;
              })
            }
            className="w-full px-2.5 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>

        <div className="flex items-center justify-end gap-2">
          <code className="px-2.5 py-1 rounded bg-slate-100 dark:bg-slate-900 font-mono text-[11px] truncate">
            POST {window.location.origin}
            {mcp.path}
          </code>
          <button
            type="button"
            onClick={() => {
              navigator.clipboard.writeText(`${window.location.origin}${mcp.path}`);
              onToast('Copied MCP endpoint URL');
            }}
            className="p-1.5 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
            title="Copy endpoint URL"
          >
            <Copy className="w-3.5 h-3.5" />
          </button>
        </div>
      </div>

      <div className="flex gap-1 border-b border-slate-200 dark:border-slate-800">
        {(
          [
            ['servers', 'Servers & Tools'],
            ['combos', `Combos (${Object.keys(mcp.combos || {}).length})`],
            ['workflows', `Workflows (${Object.keys(mcp.workflows || {}).length})`],
            ['logs', 'Tool call log'],
          ] as const
        ).map(([id, label]) => (
          <button
            key={id}
            onClick={() => setTab(id)}
            className={`px-3 py-2 text-xs font-medium border-b-2 -mb-px ${
              tab === id
                ? 'border-[#1155CB] text-[#1155CB]'
                : 'border-transparent text-slate-500 hover:text-slate-800 dark:hover:text-slate-200'
            }`}
          >
            {label}
          </button>
        ))}
      </div>

      {tab === 'combos' && (
        <McpCombosPanel
          mcp={mcp}
          tools={toolsSnap?.tools || []}
          endpointUrl={`${window.location.origin}${mcp.path}`}
          updateMcp={(fn) => onChangeDraft((d) => fn(ensureMcp(d)))}
          onToast={onToast}
        />
      )}
      {tab === 'workflows' && (
        <McpWorkflowsPanel
          mcp={mcp}
          updateMcp={(fn) => onChangeDraft((d) => fn(ensureMcp(d)))}
          onToast={onToast}
        />
      )}
      {tab === 'logs' && <McpLogsPanel combos={Object.keys(mcp.combos || {}).sort()} onToast={onToast} />}

      <div className={tab === 'servers' ? 'space-y-5' : 'hidden'}>
      {/* Configured Upstream MCP Servers */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        <div className="px-4 py-3 border-b border-slate-200 dark:border-slate-800 flex items-center justify-between">
          <div>
            <h3 className="text-sm font-semibold">Upstream MCP Servers ({servers.length})</h3>
            <p className="text-xs text-slate-500">
              Click <b>Inspect &amp; Tools</b> on any server to run a live MCP handshake, list all
              tools, toggle them on/off, or invoke tools interactively.
            </p>
          </div>
          {keyHealth.some((k) => !k.healthy) && (
            <button
              onClick={() =>
                api.resetMcpKeyCooldown().then(() => {
                  onToast('MCP key cooldowns reset.');
                  refreshData();
                })
              }
              className="text-xs text-amber-600 hover:underline flex items-center gap-1"
            >
              <RefreshCw className="w-3 h-3" /> Reset Key Cooldowns
            </button>
          )}
        </div>
        {servers.length ? (
          <div className="divide-y divide-slate-100 dark:divide-slate-800">
            {servers.map(([name, s]) => {
              const keysCount = s.api_keys?.length || (s.api_key ? 1 : s.api_key_pool ? 1 : 0);
              const srvStatus = toolsSnap?.servers.find((st) => st.name === name);
              const srvKeyHealth = keyHealth.filter((k) => k.server === name);
              const prefix =
                s.tool_prefix !== null && s.tool_prefix !== undefined ? s.tool_prefix : name;
              const serverTools = enrichedTools.filter((t) => t.server === name);
              const enabledServerTools = serverTools.filter((t) => t.draftEnabled).length;
              return (
                <div key={name} className="p-4 flex flex-wrap items-center justify-between gap-3">
                  <div className="space-y-1 min-w-0">
                    <div className="flex items-center gap-2 flex-wrap">
                      <span className="font-mono font-bold text-sm">{name}</span>
                      <button
                        type="button"
                        onClick={() =>
                          onChangeDraft((d) => {
                            ensureMcp(d).servers[name].enabled = !s.enabled;
                          })
                        }
                        title="Toggle MCP server enabled/disabled"
                      >
                        <Badge tone={s.enabled ? 'emerald' : 'neutral'}>
                          {s.enabled ? 'enabled' : 'disabled'}
                        </Badge>
                      </button>
                      <Badge tone="blue">prefix: {prefix || '(none)'}</Badge>
                      {s.oauth_pool ? (
                        <Badge tone="purple">oauth: {s.oauth_pool}</Badge>
                      ) : s.api_keys && s.api_keys.length > 0 ? (
                        <>
                          <Badge tone="purple">{keysCount} keys LB</Badge>
                          <StrategyBadge strategy={s.key_strategy} />
                        </>
                      ) : s.api_key_pool ? (
                        <Badge tone="purple">pool: {s.api_key_pool}</Badge>
                      ) : (
                        <Badge tone="neutral">{s.api_key ? 'single key' : 'keyless'}</Badge>
                      )}
                      {srvStatus && srvStatus.enabled && (
                        srvStatus.ok ? (
                          <Badge tone="emerald">
                            <CheckCircle2 className="w-3 h-3" />
                            {serverTools.length > 0
                              ? `${enabledServerTools}/${serverTools.length} tools active`
                              : `${srvStatus.tools_count} tools`}
                            {srvStatus.latency_ms !== undefined
                              ? ` · ${srvStatus.latency_ms.toFixed(0)}ms`
                              : ''}
                          </Badge>
                        ) : (
                          <Badge tone="red">
                            <AlertTriangle className="w-3 h-3" /> {srvStatus.error || 'unreachable'}
                          </Badge>
                        )
                      )}
                    </div>
                    <div className="text-xs font-mono text-slate-400 truncate">{s.url}</div>
                    {srvKeyHealth.length > 0 && (
                      <div className="flex flex-wrap gap-1.5 pt-1">
                        {srvKeyHealth.map((kh) => (
                          <span
                            key={kh.key_index}
                            className={`text-[10px] font-mono px-1.5 py-0.5 rounded border ${
                              kh.healthy
                                ? 'bg-emerald-50/60 border-emerald-200 text-emerald-700 dark:bg-emerald-950/30 dark:border-emerald-800 dark:text-emerald-300'
                                : 'bg-amber-50 border-amber-200 text-amber-700 dark:bg-amber-950/40 dark:border-amber-800 dark:text-amber-300'
                            }`}
                          >
                            {kh.label}:{' '}
                            {kh.healthy
                              ? `ok (${kh.total_requests} req)`
                              : `cooldown ${kh.cooldown_remaining_secs}s`}
                          </span>
                        ))}
                      </div>
                    )}
                  </div>
                  <div className="flex items-center gap-1.5">
                    <button
                      onClick={() => inspectConfiguredServer(name)}
                      className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-xs font-medium bg-[#00B887]/10 text-[#008C67] dark:text-[#34D399] border border-[#00B887]/40 hover:bg-[#00B887]/20"
                    >
                      <Activity className="w-3 h-3" /> Inspect &amp; Tools
                    </button>
                    <button
                      onClick={() => openEditServer(name)}
                      className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-xs border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                    >
                      <Edit2 className="w-3 h-3" /> Edit
                    </button>
                    <button
                      onClick={() =>
                        onChangeDraft((d) => {
                          if (d.mcp?.servers) delete d.mcp.servers[name];
                        })
                      }
                      className="inline-flex items-center gap-1 px-2 py-1 rounded-md text-xs border border-slate-200 dark:border-slate-700 text-red-600 hover:bg-red-50 dark:hover:bg-red-950/40"
                    >
                      <Trash2 className="w-3 h-3" />
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        ) : (
          <div className="p-8 text-center text-xs text-slate-400">
            No MCP upstream servers configured yet. Click &quot;Add MCP Server&quot; to connect and
            unify your MCP tools.
          </div>
        )}
      </div>

      {/* Aggregated Tools Explorer with Per-Tool Enable/Disable Toggles */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        <div className="px-4 py-3 border-b border-slate-200 dark:border-slate-800 flex flex-wrap items-center justify-between gap-3">
          <div>
            <h3 className="text-sm font-semibold flex items-center gap-1.5">
              <Wrench className="w-4 h-4 text-[#1155CB]" />
              Merged Tool Catalog ({enabledTotalCount} enabled / {enrichedTools.length} discovered)
            </h3>
            <p className="text-xs text-slate-500">
              Toggle individual tools on or off (updates{' '}
              <code className="font-mono">allowed_tools</code> /{' '}
              <code className="font-mono">denied_tools</code>), inspect schemas, or test tools live.
              Click <b>Review changes</b> after toggling to push changes to clients.
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <select
              value={serverFilter}
              onChange={(e) => setServerFilter(e.target.value)}
              className="px-2.5 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900 font-mono"
            >
              <option value="all">All servers ({servers.length})</option>
              {servers.map(([n]) => (
                <option key={n} value={n}>
                  {n}
                </option>
              ))}
            </select>
            <div className="inline-flex rounded-lg border border-slate-200 dark:border-slate-700 overflow-hidden text-[11px]">
              {(['all', 'enabled', 'disabled'] as const).map((st) => (
                <button
                  key={st}
                  type="button"
                  onClick={() => setStatusFilter(st)}
                  className={`px-2.5 py-1 font-medium capitalize ${
                    statusFilter === st
                      ? 'bg-[#1155CB] text-white'
                      : 'bg-white dark:bg-slate-900 text-slate-600 dark:text-slate-300'
                  }`}
                >
                  {st}
                </button>
              ))}
            </div>
            <div className="relative">
              <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-2" />
              <input
                value={toolSearch}
                onChange={(e) => setToolSearch(e.target.value)}
                placeholder="Filter tools…"
                className="pl-8 pr-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </div>
          </div>
        </div>

        {filteredTools.length > 0 && serverFilter !== 'all' && (
          <div className="px-4 py-2 bg-slate-50/70 dark:bg-slate-900/50 border-b border-slate-100 dark:border-slate-800 flex items-center justify-between text-xs">
            <span className="text-slate-500">
              Bulk toggle for server <code className="font-mono font-semibold">{serverFilter}</code>:
            </span>
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={() =>
                  setServerToolsBulk(
                    serverFilter,
                    filteredTools.map((t) => t.original_name),
                    true,
                  )
                }
                className="px-2.5 py-1 rounded border border-emerald-300 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-50 dark:hover:bg-emerald-950/30"
              >
                Enable All ({filteredTools.length})
              </button>
              <button
                type="button"
                onClick={() =>
                  setServerToolsBulk(
                    serverFilter,
                    filteredTools.map((t) => t.original_name),
                    false,
                  )
                }
                className="px-2.5 py-1 rounded border border-slate-300 dark:border-slate-700 text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-slate-800"
              >
                Disable All ({filteredTools.length})
              </button>
            </div>
          </div>
        )}

        {filteredTools.length ? (
          <div className="divide-y divide-slate-100 dark:divide-slate-800">
            {filteredTools.map((t) => {
              const schemaKey = `${t.server}:${t.original_name}`;
              const schemaOpen = !!expandedSchemas[schemaKey];
              return (
                <div
                  key={t.name}
                  className={`p-3.5 transition-colors ${
                    t.draftEnabled ? '' : 'opacity-65 bg-slate-50/60 dark:bg-slate-950/40'
                  }`}
                >
                  <div className="flex flex-wrap items-center justify-between gap-3">
                    <div className="flex items-start gap-3 min-w-0 flex-1">
                      <button
                        type="button"
                        onClick={() =>
                          toggleServerTool(t.server, t.original_name, !t.draftEnabled)
                        }
                        title={
                          t.draftEnabled
                            ? 'Tool is enabled — click to disable'
                            : 'Tool is disabled — click to enable'
                        }
                        className="mt-0.5 shrink-0"
                      >
                        {t.draftEnabled ? (
                          <ToggleRight className="w-7 h-7 text-emerald-500" />
                        ) : (
                          <ToggleLeft className="w-7 h-7 text-slate-400" />
                        )}
                      </button>

                      <div className="min-w-0 space-y-0.5">
                        <div className="flex items-center gap-2 flex-wrap">
                          <span className="font-mono font-semibold text-xs text-slate-900 dark:text-white">
                            {t.name}
                          </span>
                          <Badge tone="blue">{t.server}</Badge>
                          {t.name !== t.original_name && (
                            <span className="text-[11px] font-mono text-slate-400">
                              orig: {t.original_name}
                            </span>
                          )}
                          <Badge tone={t.draftEnabled ? 'emerald' : 'neutral'}>
                            {t.draftEnabled ? 'exposed on /mcp' : 'hidden'}
                          </Badge>
                        </div>
                        <p className="text-xs text-slate-500 dark:text-slate-400">
                          {t.description || 'No description'}
                        </p>
                      </div>
                    </div>

                    <div className="flex items-center gap-1.5 shrink-0">
                      <button
                        type="button"
                        onClick={() =>
                          setExpandedSchemas((prev) => ({
                            ...prev,
                            [schemaKey]: !prev[schemaKey],
                          }))
                        }
                        className="inline-flex items-center gap-1 px-2.5 py-1 rounded text-xs border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                      >
                        Schema
                        {schemaOpen ? (
                          <ChevronUp className="w-3 h-3" />
                        ) : (
                          <ChevronDown className="w-3 h-3" />
                        )}
                      </button>
                      <button
                        type="button"
                        onClick={() => openToolRunner(t)}
                        className="inline-flex items-center gap-1 px-2.5 py-1 rounded text-xs font-medium bg-[#1155CB] text-white hover:bg-[#0D44A5]"
                      >
                        <Play className="w-3 h-3" /> Test Tool
                      </button>
                    </div>
                  </div>

                  {schemaOpen && (
                    <pre className="mt-2.5 ml-10 p-2.5 rounded-lg bg-slate-950 text-slate-100 text-[11px] font-mono overflow-x-auto max-h-52">
                      {JSON.stringify(t.inputSchema, null, 2)}
                    </pre>
                  )}
                </div>
              );
            })}
          </div>
        ) : (
          <div className="p-8 text-center text-xs text-slate-400">
            {enrichedTools.length === 0
              ? 'Save MCP servers first, then click "Discover & Sync All Tools" (or "Inspect & Tools" on any server) to list and toggle tools.'
              : 'No tools match your current search/filter.'}
          </div>
        )}
      </div>
      </div>

      {/* Add/Edit MCP Server Drawer (with inline Test Connection & Inspect!) */}
      <Drawer
        open={drawerOpen}
        width="max-w-2xl"
        title={editingKey ? `Edit MCP Server: ${editingKey}` : 'Add Upstream MCP Server'}
        subtitle="Configure upstream MCP URL, multi-key load balancing, prefix, and test live connectivity before saving."
        onClose={() => setDrawerOpen(false)}
        footer={
          <>
            <button
              type="button"
              onClick={testDrawerServer}
              disabled={drawerTesting}
              className="mr-auto inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg text-xs font-medium bg-[#00B887] hover:bg-[#009E73] text-white disabled:opacity-50"
            >
              <Wifi className="w-3.5 h-3.5" />
              {drawerTesting ? 'Testing Connection…' : 'Test & Inspect Connection'}
            </button>
            <button
              onClick={() => setDrawerOpen(false)}
              className="px-3.5 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              onClick={saveServer}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
            >
              Apply to Draft
            </button>
          </>
        }
      >
        {drawerInspect && (
          <div
            className={`p-3 rounded-lg border text-xs space-y-2 ${
              drawerInspect.ok
                ? 'bg-emerald-50/70 border-emerald-200 dark:bg-emerald-950/30 dark:border-emerald-800'
                : 'bg-red-50/70 border-red-200 dark:bg-red-950/30 dark:border-red-800'
            }`}
          >
            <div className="flex items-center justify-between flex-wrap gap-2">
              <div className="flex items-center gap-2">
                {drawerInspect.ok ? (
                  <CheckCircle2 className="w-4 h-4 text-emerald-600" />
                ) : (
                  <XCircle className="w-4 h-4 text-red-600" />
                )}
                <span className="font-semibold">
                  {drawerInspect.ok ? 'MCP Connection Verified' : 'Connection Failed'}
                </span>
                {drawerInspect.server_info?.name && (
                  <span className="font-mono text-slate-600 dark:text-slate-300">
                    ({drawerInspect.server_info.name}{' '}
                    {drawerInspect.server_info.version || ''})
                  </span>
                )}
              </div>
              <div className="flex items-center gap-1.5">
                <Badge tone="neutral">{drawerInspect.latency_ms.toFixed(0)} ms</Badge>
                {drawerInspect.key_label && (
                  <Badge tone="purple">key: {drawerInspect.key_label}</Badge>
                )}
                {drawerInspect.ok && (
                  <Badge tone="blue">{drawerInspect.tools.length} tools found</Badge>
                )}
              </div>
            </div>
            {drawerInspect.error && (
              <div className="font-mono text-[11px] text-red-700 dark:text-red-300">
                {drawerInspect.error}
              </div>
            )}
            {drawerInspect.oauth_discovery?.requires_oauth && (
              <div className="p-2.5 rounded-lg bg-amber-50 dark:bg-amber-950/40 border border-amber-200 dark:border-amber-800 space-y-2 text-amber-900 dark:text-amber-200">
                <div className="font-semibold">
                  MCP server returned 401 with OAuth Discovery metadata (RFC 9728 / 8414{drawerInspect.oauth_discovery.supports_dcr ? ' + DCR' : ''})
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    onClick={() =>
                      createDiscoveryOAuthPool(
                        drawerInspect.oauth_discovery!,
                        form.url.trim(),
                      )
                    }
                    className="px-3 py-1 rounded bg-[#1155CB] text-white font-medium"
                  >
                    Create OAuth pool (discovery)
                  </button>
                  {form.oauth_pool && onOpenOAuthPool && (
                    <button
                      type="button"
                      onClick={() => onOpenOAuthPool(form.oauth_pool!)}
                      className="px-3 py-1 rounded border border-slate-300 dark:border-slate-700 font-medium"
                    >
                      Open OAuth pool ({form.oauth_pool}) →
                    </button>
                  )}
                </div>
              </div>
            )}
          </div>
        )}

        <div className="grid grid-cols-2 gap-3">
          <label className="block">
            <span className="text-xs font-medium">Server ID</span>
            <input
              value={nameInput}
              onChange={(e) => setNameInput(e.target.value)}
              placeholder="github"
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs font-medium">Tool Prefix (blank = none, unset = server ID)</span>
            <input
              value={form.tool_prefix ?? ''}
              onChange={(e) => setForm({ ...form, tool_prefix: e.target.value })}
              placeholder={nameInput || 'server_id'}
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>

        <label className="block">
          <span className="text-xs font-medium">Upstream MCP URL (JSON-RPC HTTP / SSE)</span>
          <input
            value={form.url}
            onChange={(e) => setForm({ ...form, url: e.target.value })}
            placeholder="https://api.githubcopilot.com/mcp/"
            className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>

        <div className="grid grid-cols-3 gap-3">
          <label className="block">
            <span className="text-xs font-medium">Auth Header</span>
            <input
              value={form.auth_header}
              onChange={(e) => setForm({ ...form, auth_header: e.target.value })}
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs font-medium">Auth Prefix</span>
            <input
              value={form.auth_prefix}
              onChange={(e) => setForm({ ...form, auth_prefix: e.target.value })}
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="flex items-end pb-2 gap-2 text-xs">
            <input
              type="checkbox"
              checked={form.enabled}
              onChange={(e) => setForm({ ...form, enabled: e.target.checked })}
            />
            <span>Enabled</span>
          </label>
        </div>

        {/* 3-mode Key LB */}
        <div className="p-3 rounded-xl border border-slate-200 dark:border-slate-700 bg-slate-50/70 dark:bg-slate-900/50 space-y-3">
          <div className="flex items-center justify-between">
            <span className="text-xs font-semibold">MCP Server Key Load Balancing</span>
            <div className="flex flex-wrap rounded-lg border border-slate-200 dark:border-slate-700 overflow-hidden text-[11px]">
              {(['single', 'multi', 'pool', 'oauth'] as const).map((m) => (
                <button
                  key={m}
                  type="button"
                  onClick={() => {
                    setCredMode(m);
                    if (m === 'multi' && (!form.api_keys || !form.api_keys.length)) {
                      setForm((prev) => ({
                        ...prev,
                        api_keys: [
                          { label: 'key-1', key: prev.api_key || '', weight: 1, enabled: true },
                        ],
                      }));
                    }
                  }}
                  className={`px-2.5 py-1 font-medium ${
                    credMode === m
                      ? 'bg-[#1155CB] text-white'
                      : 'bg-white dark:bg-slate-900 text-slate-600 dark:text-slate-300'
                  }`}
                >
                  {m === 'single'
                    ? 'API Key'
                    : m === 'multi'
                      ? 'Multi-Key LB'
                      : m === 'pool'
                        ? 'Key Pool'
                        : 'OAuth Pool'}
                </button>
              ))}
            </div>
          </div>

          {credMode === 'single' && (
            <input
              type="password"
              value={form.api_key || ''}
              onChange={(e) => setForm({ ...form, api_key: e.target.value || null })}
              placeholder="Optional token or $ENV_VAR"
              className="w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          )}

          {credMode === 'multi' && (
            <div className="space-y-2">
              <div className="flex items-center justify-between">
                <select
                  value={form.key_strategy}
                  onChange={(e) =>
                    setForm({ ...form, key_strategy: e.target.value as ApiKeyStrategy })
                  }
                  className="px-2 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                >
                  <option value="round_robin">round_robin</option>
                  <option value="weight">weight</option>
                  <option value="random">random</option>
                </select>
                <div className="flex gap-2">
                  <button
                    type="button"
                    onClick={() => setBulkOpen((v) => !v)}
                    className="px-2.5 py-1 text-[11px] rounded border border-slate-300 dark:border-slate-700"
                  >
                    Bulk Paste Keys
                  </button>
                  <button
                    type="button"
                    onClick={() =>
                      setForm((prev) => ({
                        ...prev,
                        api_keys: [
                          ...(prev.api_keys || []),
                          {
                            label: `key-${(prev.api_keys?.length || 0) + 1}`,
                            key: '',
                            weight: 1,
                            enabled: true,
                          },
                        ],
                      }))
                    }
                    className="px-2.5 py-1 text-[11px] rounded bg-slate-900 text-white"
                  >
                    + Add Key
                  </button>
                </div>
              </div>

              {bulkOpen && (
                <div className="p-2 rounded border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-950 space-y-1.5">
                  <textarea
                    rows={3}
                    value={bulkText}
                    onChange={(e) => setBulkText(e.target.value)}
                    placeholder="One key per line (label,key,weight)"
                    className="w-full px-2 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-slate-50 dark:bg-slate-900"
                  />
                  <button
                    type="button"
                    onClick={applyBulkPaste}
                    className="px-3 py-1 rounded text-xs bg-[#1155CB] text-white"
                  >
                    Append Keys
                  </button>
                </div>
              )}

              {(form.api_keys || []).map((k, idx) => {
                const shown = !!revealed[idx] || k.key.startsWith('$');
                return (
                  <div key={idx} className="grid grid-cols-12 gap-1.5 items-center">
                    <input
                      value={k.label || ''}
                      onChange={(e) => {
                        const next = [...form.api_keys];
                        next[idx] = { ...next[idx], label: e.target.value || null };
                        setForm({ ...form, api_keys: next });
                      }}
                      placeholder={`key-${idx + 1}`}
                      className="col-span-3 px-2 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                    <div className="col-span-5 flex items-center gap-1">
                      <input
                        type={shown ? 'text' : 'password'}
                        value={k.key}
                        onChange={(e) => {
                          const next = [...form.api_keys];
                          next[idx] = { ...next[idx], key: e.target.value };
                          setForm({ ...form, api_keys: next });
                        }}
                        className="w-full px-2 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                      <button
                        type="button"
                        onClick={() => setRevealed((p) => ({ ...p, [idx]: !p[idx] }))}
                        className="text-slate-400"
                      >
                        {shown ? (
                          <EyeOff className="w-3.5 h-3.5" />
                        ) : (
                          <Eye className="w-3.5 h-3.5" />
                        )}
                      </button>
                    </div>
                    <input
                      type="number"
                      min={1}
                      value={k.weight}
                      onChange={(e) => {
                        const next = [...form.api_keys];
                        next[idx] = {
                          ...next[idx],
                          weight: Math.max(1, Number(e.target.value) || 1),
                        };
                        setForm({ ...form, api_keys: next });
                      }}
                      className="col-span-2 px-2 py-1 text-xs text-right rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                    <div className="col-span-2 flex justify-end gap-2">
                      <input
                        type="checkbox"
                        checked={k.enabled}
                        onChange={(e) => {
                          const next = [...form.api_keys];
                          next[idx] = { ...next[idx], enabled: e.target.checked };
                          setForm({ ...form, api_keys: next });
                        }}
                      />
                      <button
                        type="button"
                        onClick={() =>
                          setForm({
                            ...form,
                            api_keys: form.api_keys.filter((_, i) => i !== idx),
                          })
                        }
                        className="text-red-500"
                      >
                        <Trash2 className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          )}

          {credMode === 'pool' && (
            <select
              value={form.api_key_pool || ''}
              onChange={(e) => setForm({ ...form, api_key_pool: e.target.value || null })}
              className="w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="">-- Select API Key Pool --</option>
              {poolNames.map((p) => (
                <option key={p} value={p}>
                  {p}
                </option>
              ))}
            </select>
          )}

          {credMode === 'oauth' && (
            <select
              value={form.oauth_pool || ''}
              onChange={(e) => setForm({ ...form, oauth_pool: e.target.value || null })}
              className="w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="">-- Select OAuth Pool --</option>
              {oauthPoolNames.map((p) => (
                <option key={p} value={p}>
                  {p}
                </option>
              ))}
            </select>
          )}
        </div>

        <div className="grid grid-cols-2 gap-3">
          <label className="block">
            <span className="text-xs font-medium">Allowed Tools (comma-sep, wildcard *)</span>
            <input
              value={allowedInput}
              onChange={(e) => setAllowedInput(e.target.value)}
              placeholder="search_*, get_file"
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs font-medium">Denied Tools (comma-sep, wildcard *)</span>
            <input
              value={deniedInput}
              onChange={(e) => setDeniedInput(e.target.value)}
              placeholder="delete_*, drop_*"
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>

        {formErr && (
          <div className="p-2.5 rounded-lg bg-red-50 text-red-700 dark:bg-red-950/60 dark:text-red-300 text-xs">
            {formErr}
          </div>
        )}
      </Drawer>

      {/* Dedicated Server Inspector & Tool Toggle Drawer */}
      <Drawer
        open={!!inspectServerName}
        width="max-w-3xl"
        title={inspectServerName ? `MCP Server Inspector: ${inspectServerName}` : ''}
        subtitle={
          inspectServerName
            ? `URL: ${mcp.servers[inspectServerName]?.url || ''} — toggle tools or run live tests`
            : ''
        }
        onClose={() => setInspectServerName(null)}
        footer={
          <>
            <button
              type="button"
              onClick={() => inspectServerName && inspectConfiguredServer(inspectServerName)}
              disabled={inspecting}
              className="mr-auto inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${inspecting ? 'animate-spin' : ''}`} />
              Re-Inspect Live
            </button>
            <button
              onClick={() => setInspectServerName(null)}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
            >
              Done
            </button>
          </>
        }
      >
        {inspecting ? (
          <div className="p-8 text-center text-xs text-slate-500">
            Running MCP <code className="font-mono">initialize</code> &amp;{' '}
            <code className="font-mono">tools/list</code> handshake…
          </div>
        ) : inspectResult ? (
          <div className="space-y-4 text-xs">
            <div
              className={`p-3.5 rounded-xl border space-y-2 ${
                inspectResult.ok
                  ? 'bg-emerald-50/70 border-emerald-200 dark:bg-emerald-950/30 dark:border-emerald-800'
                  : 'bg-red-50/70 border-red-200 dark:bg-red-950/30 dark:border-red-800'
              }`}
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2">
                  {inspectResult.ok ? (
                    <CheckCircle2 className="w-4 h-4 text-emerald-600" />
                  ) : (
                    <XCircle className="w-4 h-4 text-red-600" />
                  )}
                  <span className="font-semibold">
                    {inspectResult.ok ? 'Connected & Ready' : 'Inspection Failed'}
                  </span>
                  {inspectResult.server_info?.name && (
                    <span className="font-mono text-slate-600 dark:text-slate-300">
                      {inspectResult.server_info.name} {inspectResult.server_info.version || ''}
                    </span>
                  )}
                </div>
                <div className="flex flex-wrap items-center gap-1.5">
                  <Badge tone="neutral">{inspectResult.latency_ms.toFixed(0)} ms</Badge>
                  {inspectResult.protocol_version && (
                    <Badge tone="cyan">MCP {inspectResult.protocol_version}</Badge>
                  )}
                  {inspectResult.key_label && (
                    <Badge tone="purple">key: {inspectResult.key_label}</Badge>
                  )}
                  <Badge tone="blue">{inspectResult.resources_count} resources</Badge>
                  <Badge tone="blue">{inspectResult.prompts_count} prompts</Badge>
                </div>
              </div>
              {inspectResult.error && (
                <div className="font-mono text-[11px] text-red-700 dark:text-red-300">
                  {inspectResult.error}
                </div>
              )}
              {inspectResult.oauth_discovery?.requires_oauth && inspectServerName && (
                <div className="p-2.5 rounded-lg bg-amber-50 dark:bg-amber-950/40 border border-amber-200 dark:border-amber-800 space-y-2 text-amber-900 dark:text-amber-200">
                  <div className="font-semibold">
                    Server requires OAuth 2.1 ({inspectResult.oauth_discovery.supports_dcr ? 'supports Dynamic Client Registration' : 'needs a Client ID'})
                  </div>
                  <button
                    type="button"
                    onClick={() =>
                      createDiscoveryOAuthPool(
                        inspectResult.oauth_discovery!,
                        inspectResult.url,
                        inspectServerName,
                      )
                    }
                    className="px-3 py-1.5 rounded bg-[#1155CB] text-white font-medium"
                  >
                    Create OAuth pool (discovery) &amp; go to Connect →
                  </button>
                </div>
              )}
            </div>

            {inspectResult.ok && inspectServerName && (
              <div className="space-y-2">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="font-semibold text-slate-700 dark:text-slate-200">
                    Discovered Tools ({inspectResult.tools.length})
                  </span>
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      onClick={() =>
                        setServerToolsBulk(
                          inspectServerName,
                          inspectResult.tools.map((t) => t.original_name),
                          true,
                        )
                      }
                      className="px-2.5 py-1 rounded border border-emerald-300 text-emerald-700 dark:text-emerald-300"
                    >
                      Enable All
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        setServerToolsBulk(
                          inspectServerName,
                          inspectResult.tools.map((t) => t.original_name),
                          false,
                        )
                      }
                      className="px-2.5 py-1 rounded border border-slate-300 dark:border-slate-700 text-slate-600 dark:text-slate-300"
                    >
                      Disable All
                    </button>
                  </div>
                </div>

                <div className="rounded-xl border border-slate-200 dark:border-slate-800 divide-y divide-slate-100 dark:divide-slate-800">
                  {inspectResult.tools.map((t) => {
                    const enabled = isToolAllowedInDraft(
                      t.original_name,
                      mcp.servers[inspectServerName],
                    );
                    const sKey = `insp:${t.server}:${t.original_name}`;
                    const open = !!expandedSchemas[sKey];
                    return (
                      <div key={t.original_name} className="p-3 space-y-2">
                        <div className="flex items-center justify-between gap-3">
                          <div className="flex items-start gap-2.5 min-w-0">
                            <button
                              type="button"
                              onClick={() =>
                                toggleServerTool(inspectServerName, t.original_name, !enabled)
                              }
                              className="shrink-0"
                            >
                              {enabled ? (
                                <ToggleRight className="w-6 h-6 text-emerald-500" />
                              ) : (
                                <ToggleLeft className="w-6 h-6 text-slate-400" />
                              )}
                            </button>
                            <div className="min-w-0">
                              <div className="flex items-center gap-2 flex-wrap">
                                <span className="font-mono font-semibold">{t.original_name}</span>
                                <Badge tone={enabled ? 'emerald' : 'neutral'}>
                                  {enabled ? 'enabled' : 'disabled'}
                                </Badge>
                              </div>
                              {t.description && (
                                <p className="text-[11px] text-slate-500 mt-0.5">{t.description}</p>
                              )}
                            </div>
                          </div>
                          <div className="flex items-center gap-1.5 shrink-0">
                            <button
                              type="button"
                              onClick={() =>
                                setExpandedSchemas((p) => ({ ...p, [sKey]: !p[sKey] }))
                              }
                              className="px-2 py-1 rounded border border-slate-200 dark:border-slate-700"
                            >
                              Schema
                            </button>
                            <button
                              type="button"
                              onClick={() => openToolRunner(t)}
                              className="inline-flex items-center gap-1 px-2.5 py-1 rounded bg-[#1155CB] text-white"
                            >
                              <Play className="w-3 h-3" /> Test
                            </button>
                          </div>
                        </div>
                        {open && (
                          <pre className="p-2 rounded bg-slate-950 text-slate-100 text-[11px] font-mono overflow-x-auto max-h-48">
                            {JSON.stringify(t.inputSchema, null, 2)}
                          </pre>
                        )}
                      </div>
                    );
                  })}
                  {inspectResult.tools.length === 0 && (
                    <div className="p-4 text-center text-slate-400">
                      Server reported 0 tools.
                    </div>
                  )}
                </div>
              </div>
            )}
          </div>
        ) : null}
      </Drawer>

      {/* Interactive Tool Tester Drawer (Schema-driven Form + Raw JSON + Formatted Result) */}
      <Drawer
        open={!!selectedTool}
        width="max-w-xl"
        title={selectedTool ? `Test MCP Tool: ${selectedTool.name}` : ''}
        subtitle={
          selectedTool
            ? `Server: ${selectedTool.server} · Upstream tool: ${selectedTool.original_name}`
            : ''
        }
        onClose={() => setSelectedTool(null)}
        footer={
          <>
            <button
              onClick={() => setSelectedTool(null)}
              className="px-3.5 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Close
            </button>
            <button
              onClick={runTool}
              disabled={calling}
              className="inline-flex items-center gap-1.5 px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white disabled:opacity-50"
            >
              <Play className="w-3.5 h-3.5" />
              {calling ? 'Calling…' : 'Execute Tool'}
            </button>
          </>
        }
      >
        <div className="space-y-3 text-xs">
          {selectedTool?.description && <p className="text-slate-500">{selectedTool.description}</p>}

          {Object.keys(schemaProps).length > 0 && parsedArgsObj && (
            <div className="p-3 rounded-xl border border-slate-200 dark:border-slate-700 bg-slate-50/70 dark:bg-slate-900/50 space-y-2.5">
              <div className="text-[11px] font-semibold text-slate-500 uppercase tracking-wider">
                Schema Parameters
              </div>
              {Object.entries(schemaProps).map(([propName, spec]) => {
                const isReq = requiredFields.includes(propName);
                const curVal = parsedArgsObj[propName];
                return (
                  <label key={propName} className="block space-y-0.5">
                    <div className="flex items-center gap-1.5">
                      <span className="font-mono font-semibold">{propName}</span>
                      {isReq && <span className="text-red-500">*</span>}
                      {spec.type && (
                        <span className="text-[10px] text-slate-400 font-mono">({spec.type})</span>
                      )}
                    </div>
                    {spec.description && (
                      <div className="text-[11px] text-slate-500">{spec.description}</div>
                    )}
                    {spec.enum && spec.enum.length > 0 ? (
                      <select
                        value={String(curVal ?? '')}
                        onChange={(e) => updateArgField(propName, e.target.value)}
                        className="w-full px-2.5 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      >
                        {spec.enum.map((opt) => (
                          <option key={String(opt)} value={String(opt)}>
                            {String(opt)}
                          </option>
                        ))}
                      </select>
                    ) : spec.type === 'boolean' ? (
                      <input
                        type="checkbox"
                        checked={Boolean(curVal)}
                        onChange={(e) => updateArgField(propName, e.target.checked)}
                      />
                    ) : spec.type === 'number' || spec.type === 'integer' ? (
                      <input
                        type="number"
                        value={typeof curVal === 'number' ? curVal : 0}
                        onChange={(e) => updateArgField(propName, Number(e.target.value))}
                        className="w-full px-2.5 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    ) : spec.type === 'object' || spec.type === 'array' ? (
                      <input
                        value={typeof curVal === 'string' ? curVal : JSON.stringify(curVal ?? {})}
                        onChange={(e) => {
                          try {
                            updateArgField(propName, JSON.parse(e.target.value));
                          } catch {
                            updateArgField(propName, e.target.value);
                          }
                        }}
                        className="w-full px-2.5 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    ) : (
                      <input
                        value={typeof curVal === 'string' ? curVal : String(curVal ?? '')}
                        onChange={(e) => updateArgField(propName, e.target.value)}
                        className="w-full px-2.5 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    )}
                  </label>
                );
              })}
            </div>
          )}

          <label className="block">
            <span className="font-medium">Arguments JSON</span>
            <textarea
              rows={6}
              value={argsJson}
              onChange={(e) => setArgsJson(e.target.value)}
              className="mt-1 w-full px-3 py-2 font-mono text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          {callResult && (
            <div
              className={`p-3 rounded-lg border space-y-2 ${
                callResult.ok
                  ? 'bg-emerald-50/70 border-emerald-200 dark:bg-emerald-950/30 dark:border-emerald-800'
                  : 'bg-red-50/70 border-red-200 dark:bg-red-950/30 dark:border-red-800'
              }`}
            >
              <div className="flex items-center gap-2 flex-wrap">
                <Badge tone={callResult.ok ? 'emerald' : 'red'}>
                  {callResult.ok ? 'Success' : 'Failed'}
                </Badge>
                <Badge tone="blue">{callResult.server}</Badge>
                {callResult.key_label && <Badge tone="purple">key: {callResult.key_label}</Badge>}
                <Badge tone="neutral">{callResult.latency_ms.toFixed(0)} ms</Badge>
              </div>
              {callResult.ok &&
                Array.isArray((callResult.result as { content?: { type?: string; text?: string }[] })?.content) && (
                  <div className="p-2.5 rounded bg-white dark:bg-slate-900 border border-slate-200 dark:border-slate-700 whitespace-pre-wrap font-mono text-[11px] max-h-44 overflow-y-auto">
                    {(callResult.result as { content: { type?: string; text?: string }[] }).content
                      .map((c) => c.text || JSON.stringify(c))
                      .join('\n')}
                  </div>
                )}
              <pre className="p-2.5 rounded bg-slate-950 text-slate-100 text-[11px] font-mono overflow-x-auto max-h-56">
                {callResult.ok
                  ? JSON.stringify(callResult.result, null, 2)
                  : callResult.error}
              </pre>
            </div>
          )}
        </div>
      </Drawer>
    </div>
  );
}
