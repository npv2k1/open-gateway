import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  AlertTriangle,
  ArrowRight,
  KeyRound,
  Lock,
  Plus,
  RefreshCw,
  ShieldAlert,
  Trash2,
} from 'lucide-react';
import { Badge } from '../components/Badges';
import { Drawer } from '../components/Drawer';
import { api } from '../lib/api';
import { buildOAuthPoolHref, isModifiedEvent } from '../lib/router';
import type {
  GatewayConfig,
  OAuthGrantType,
  OAuthPoolConfig,
  OAuthPoolStrategy,
  OAuthPoolSummary,
  OAuthPresetInfo,
  UiStatus,
} from '../types';

function defaultPoolConfig(grant: OAuthGrantType = 'authorization_code'): OAuthPoolConfig {
  return {
    grant,
    preset: null,
    strategy: 'failover',
    client_id: null,
    client_secret: null,
    authorize_url: null,
    token_url: null,
    revoke_url: null,
    userinfo_url: null,
    resource: null,
    scopes: [],
    inject: { header: 'Authorization', prefix: 'Bearer ' },
    extra_headers: {},
    description: null,
    enabled: true,
  };
}

function collectUsedBy(draft: GatewayConfig | null, poolId: string): string[] {
  if (!draft) return [];
  const refs: string[] = [];
  for (const [gwId, gw] of Object.entries(draft.gateways || {})) {
    for (const [provName, prov] of Object.entries(gw.providers || {})) {
      if (prov.oauth_pool === poolId) refs.push(`${gwId}:${provName}`);
    }
  }
  for (const [srvName, srv] of Object.entries(draft.mcp?.servers || {})) {
    if (srv.oauth_pool === poolId) refs.push(`mcp:${srvName}`);
  }
  for (const r of draft.routes || []) {
    if (r.oauth_pool === poolId) refs.push(`route:${r.name || r.path}`);
  }
  return refs;
}

function grantBadgeTone(grant: OAuthGrantType): 'blue' | 'purple' | 'emerald' | 'amber' | 'cyan' {
  switch (grant) {
    case 'mcp_discovery':
      return 'purple';
    case 'google_service_account':
      return 'emerald';
    case 'client_credentials':
      return 'cyan';
    case 'static_token':
      return 'amber';
    default:
      return 'blue';
  }
}

export function OAuthPoolsPage({
  draft,
  status,
  onChangeDraft,
  onOpenPool,
  onOpenSettings,
  onToast,
}: {
  draft: GatewayConfig | null;
  status: UiStatus | null;
  onChangeDraft: (updater: (d: GatewayConfig) => void) => void;
  onOpenPool: (poolId: string) => void;
  onOpenSettings: () => void;
  onToast: (msg: string) => void;
}) {
  const [presets, setPresets] = useState<OAuthPresetInfo[]>([]);
  const [summaries, setSummaries] = useState<OAuthPoolSummary[]>([]);
  const [secretConfigured, setSecretConfigured] = useState<boolean | null>(null);
  const [publicBaseUrl, setPublicBaseUrl] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  const [drawerOpen, setDrawerOpen] = useState(false);
  const [poolIdInput, setPoolIdInput] = useState('');
  const [form, setForm] = useState<OAuthPoolConfig>(() => defaultPoolConfig());
  const [scopesText, setScopesText] = useState('');
  const [extraHeadersText, setExtraHeadersText] = useState('');
  const [formErr, setFormErr] = useState<string | null>(null);

  const loadRuntime = useCallback(async () => {
    setLoading(true);
    try {
      const [presetRes, poolsRes] = await Promise.all([
        api.getOAuthPresets().catch(() => ({ presets: [] as OAuthPresetInfo[] })),
        api.listOAuthPools(),
      ]);
      setPresets(presetRes.presets);
      setSummaries(poolsRes.pools);
      setSecretConfigured(poolsRes.secret_key_configured);
      setPublicBaseUrl(poolsRes.public_base_url);
    } catch (e) {
      onToast('Failed to load OAuth pools: ' + (e as Error).message);
    } finally {
      setLoading(false);
    }
  }, [onToast]);

  useEffect(() => {
    loadRuntime();
  }, [loadRuntime]);

  const summaryMap = useMemo(() => {
    const m = new Map<string, OAuthPoolSummary>();
    for (const s of summaries) m.set(s.id, s);
    return m;
  }, [summaries]);

  const draftPools = useMemo(
    () => Object.entries(draft?.oauth_pools || {}).sort(([a], [b]) => a.localeCompare(b)),
    [draft?.oauth_pools],
  );

  const isSecretOk = secretConfigured ?? status?.oauth_secret_key_configured ?? true;
  const effectivePublicBase =
    publicBaseUrl ?? status?.oauth_public_base_url ?? draft?.oauth?.public_base_url ?? null;

  const openCreateDrawer = () => {
    setPoolIdInput('');
    setForm(defaultPoolConfig('authorization_code'));
    setScopesText('');
    setExtraHeadersText('');
    setFormErr(null);
    setDrawerOpen(true);
  };

  const applyPreset = (presetId: string) => {
    const p = presets.find((x) => x.id === presetId);
    if (!p) {
      setForm((f) => ({ ...f, preset: presetId || null }));
      return;
    }
    if (!poolIdInput.trim()) {
      setPoolIdInput(p.id);
    }
    setForm((f) => ({
      ...f,
      preset: p.id,
      grant: p.grant,
      authorize_url: p.authorize_url || null,
      token_url: p.token_url || null,
      revoke_url: p.revoke_url || null,
      userinfo_url: p.userinfo_url || null,
      resource: p.resource || f.resource || null,
      scopes: p.default_scopes || [],
      description: f.description || p.description,
    }));
    setScopesText((p.default_scopes || []).join(', '));
  };

  const saveNewPool = () => {
    const id = poolIdInput.trim();
    if (!id) return setFormErr('Pool ID is required (e.g. google-stt, github, notion-mcp).');
    if (draft?.oauth_pools?.[id]) return setFormErr(`OAuth pool "${id}" already exists in draft.`);
    if (form.grant === 'mcp_discovery' && !form.resource?.trim()) {
      return setFormErr('MCP server Resource URL is required for mcp_discovery grant.');
    }

    const extraHeaders: Record<string, string> = {};
    for (const line of extraHeadersText.split('\n')) {
      const idx = line.indexOf('=');
      if (idx > 0) {
        const k = line.slice(0, idx).trim();
        const v = line.slice(idx + 1).trim();
        if (k) extraHeaders[k] = v;
      }
    }

    const scopes = scopesText
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);

    const nextPool: OAuthPoolConfig = {
      ...form,
      preset: form.preset?.trim() || null,
      client_id: form.client_id?.trim() || null,
      client_secret: form.client_secret?.trim() || null,
      authorize_url: form.authorize_url?.trim() || null,
      token_url: form.token_url?.trim() || null,
      revoke_url: form.revoke_url?.trim() || null,
      userinfo_url: form.userinfo_url?.trim() || null,
      resource: form.resource?.trim() || null,
      redirect_uri: form.redirect_uri?.trim() || null,
      scopes,
      extra_headers: extraHeaders,
      description: form.description?.trim() || null,
    };

    onChangeDraft((d) => {
      if (!d.oauth_pools) d.oauth_pools = {};
      d.oauth_pools[id] = nextPool;
    });
    setDrawerOpen(false);
    onToast('Added to draft. Review changes to apply.');
  };

  if (!draft) {
    return (
      <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-sm text-slate-500">
        Enable <code className="font-mono">[admin] enabled = true</code> to manage OAuth pools.
      </div>
    );
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-base font-semibold flex items-center gap-2">
            <Lock className="w-4 h-4 text-[#1155CB]" />
            OAuth Pools
          </h2>
          <p className="text-xs text-slate-500">
            Central OAuth2 / OAuth 2.1 / Google Service Account connections, encrypted with AES-256-GCM and refreshed automatically.
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={loadRuntime}
            className="inline-flex items-center gap-1.5 px-3 py-2 rounded-lg text-xs border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loading ? 'animate-spin' : ''}`} /> Refresh
          </button>
          <button
            type="button"
            onClick={openCreateDrawer}
            className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
          >
            <Plus className="w-4 h-4" /> New OAuth Pool
          </button>
        </div>
      </div>

      {!isSecretOk && (
        <div className="rounded-xl border border-red-200 bg-red-50/70 dark:border-red-900/70 dark:bg-red-950/30 p-4 text-xs text-red-800 dark:text-red-200 flex items-start gap-2.5">
          <KeyRound className="w-4 h-4 shrink-0 mt-0.5 text-red-600 dark:text-red-400" />
          <div className="space-y-1">
            <div className="font-semibold">
              Environment variable not set: <code className="font-mono">OPEN_GATEWAY_SECRET_KEY</code>
            </div>
            <p>
              Connections cannot be encrypted or added without a 32-byte base64 key. Generate one with:
              <code className="ml-1.5 px-1.5 py-0.5 rounded bg-red-100 dark:bg-red-950 font-mono">
                export OPEN_GATEWAY_SECRET_KEY=$(openssl rand -base64 32)
              </code>
            </p>
          </div>
        </div>
      )}

      {!effectivePublicBase && (
        <div className="rounded-xl border border-amber-200 bg-amber-50/70 dark:border-amber-900/70 dark:bg-amber-950/30 px-4 py-3 text-xs text-amber-800 dark:text-amber-200 flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <AlertTriangle className="w-4 h-4 shrink-0 text-amber-600" />
            <span>
              <code className="font-mono">oauth.public_base_url</code> is not set. Connect stays disabled for browser pools (<code className="font-mono">authorization_code</code> / <code className="font-mono">mcp_discovery</code>) until the callback URL is set (Google/GitHub usually require <code className="font-mono">https</code> or <code className="font-mono">localhost</code>).
            </span>
          </div>
          <button
            type="button"
            onClick={onOpenSettings}
            className="font-semibold text-[#1155CB] dark:text-blue-400 hover:underline shrink-0"
          >
            Open Settings →
          </button>
        </div>
      )}

      {draftPools.length === 0 ? (
        <div className="p-10 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center space-y-3">
          <div className="text-sm font-medium text-slate-600 dark:text-slate-300">
            No OAuth pools configured
          </div>
          <p className="text-xs text-slate-500 max-w-md mx-auto">
            Create an OAuth pool to connect Google Cloud STT v2 (Service Account), GitHub/Google OAuth2, or remote MCP servers (Notion, Linear, Atlassian) via Discovery/DCR.
          </p>
          <button
            type="button"
            onClick={openCreateDrawer}
            className="inline-flex items-center gap-1.5 px-4 py-2 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
          >
            <Plus className="w-4 h-4" /> Create the first OAuth pool
          </button>
        </div>
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-3.5">
          {draftPools.map(([id, cfg]) => {
            const sum = summaryMap.get(id);
            const usedBy = collectUsedBy(draft, id);
            const totalConns = sum?.total_connections ?? 0;
            const activeConns = sum?.active_connections ?? 0;
            const expiringConns = sum?.expiring_connections ?? 0;
            const needsReauth = sum?.needs_reauth_connections ?? 0;
            const errConns = sum?.error_connections ?? 0;
            const saved = !!sum;

            return (
              <div
                key={id}
                className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 hover:border-[#1155CB]/70 transition-colors space-y-3"
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-2">
                      <a
                        href={buildOAuthPoolHref(id)}
                        onClick={(e) => {
                          if (isModifiedEvent(e)) return;
                          e.preventDefault();
                          onOpenPool(id);
                        }}
                        className="font-mono font-semibold text-sm text-[#1155CB] dark:text-blue-400 hover:underline truncate"
                      >
                        {id}
                      </a>
                      <Badge tone={grantBadgeTone(cfg.grant)}>{cfg.grant}</Badge>
                      {cfg.preset && <Badge tone="neutral">{cfg.preset}</Badge>}
                      <Badge tone="neutral">{cfg.strategy || 'failover'}</Badge>
                      {!cfg.enabled && <Badge tone="neutral">disabled</Badge>}
                      {!saved && <Badge tone="amber">draft</Badge>}
                      {needsReauth > 0 && (
                        <Badge tone="red">
                          <ShieldAlert className="w-3 h-3" /> {needsReauth} needs reauth
                        </Badge>
                      )}
                    </div>
                    {cfg.description && (
                      <p className="mt-1 text-xs text-slate-500 truncate">{cfg.description}</p>
                    )}
                    {cfg.resource && (
                      <div className="mt-1 text-[11px] font-mono text-slate-400 truncate">
                        resource: {cfg.resource}
                      </div>
                    )}
                  </div>

                  <div className="flex items-center gap-1.5 shrink-0">
                    <a
                      href={buildOAuthPoolHref(id)}
                      onClick={(e) => {
                        if (isModifiedEvent(e)) return;
                        e.preventDefault();
                        onOpenPool(id);
                      }}
                      className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-xs font-medium"
                    >
                      Manage <ArrowRight className="w-3 h-3" />
                    </a>
                    <button
                      type="button"
                      onClick={() => {
                        if (usedBy.length > 0) {
                          onToast(`Pool "${id}" is used by: ${usedBy.join(', ')}`);
                          return;
                        }
                        onChangeDraft((d) => {
                          if (d.oauth_pools) delete d.oauth_pools[id];
                        });
                        onToast(`Removed OAuth pool "${id}" from draft.`);
                      }}
                      title="Delete OAuth pool"
                      aria-label={`Delete OAuth pool ${id}`}
                      className="p-1.5 rounded border border-slate-200 dark:border-slate-700 text-red-600 hover:bg-red-50 dark:hover:bg-red-950/30"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </button>
                  </div>
                </div>

                <div className="flex flex-wrap items-center justify-between gap-2 text-[11px] text-slate-500 pt-2 border-t border-slate-100 dark:border-slate-800">
                  <div className="flex flex-wrap items-center gap-2">
                    <span>Connections: <b>{totalConns}</b></span>
                    {totalConns === 0 && cfg.grant === 'client_credentials' && (
                      <Badge tone="cyan">connects on first request</Badge>
                    )}
                    {activeConns > 0 && <Badge tone="emerald">{activeConns} active</Badge>}
                    {expiringConns > 0 && <Badge tone="amber">{expiringConns} expiring</Badge>}
                    {errConns > 0 && <Badge tone="red">{errConns} error</Badge>}
                  </div>
                  <div className="font-mono text-slate-400">
                    {usedBy.length > 0 ? (
                      <span title={usedBy.join(', ')}>
                        Used by {usedBy.length}: {usedBy.slice(0, 2).join(', ')}
                        {usedBy.length > 2 ? '…' : ''}
                      </span>
                    ) : (
                      'unused'
                    )}
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      )}

      <Drawer
        open={drawerOpen}
        title="New OAuth Pool"
        subtitle="Tokens and secrets are stored encrypted in SQLite; the TOML config only holds the pool definition."
        onClose={() => setDrawerOpen(false)}
        footer={
          <>
            <button
              type="button"
              onClick={() => setDrawerOpen(false)}
              className="px-3.5 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              type="button"
              onClick={saveNewPool}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
            >
              Add to Draft
            </button>
          </>
        }
      >
        <div className="space-y-3 text-xs">
          {presets.length > 0 && (
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Preset</span>
              <select
                value={form.preset || ''}
                onChange={(e) => applyPreset(e.target.value)}
                className="mt-1 w-full px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                <option value="">-- Choose a preset (optional) --</option>
                {presets.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.label} ({p.grant})
                  </option>
                ))}
              </select>
            </label>
          )}

          <div className="grid grid-cols-2 gap-3">
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Pool ID</span>
              <input
                value={poolIdInput}
                onChange={(e) => setPoolIdInput(e.target.value)}
                placeholder="google-stt / notion-mcp / github"
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Grant Type</span>
              <select
                value={form.grant}
                onChange={(e) =>
                  setForm((f) => ({ ...f, grant: e.target.value as OAuthGrantType }))
                }
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                <option value="authorization_code">authorization_code (PKCE)</option>
                <option value="mcp_discovery">mcp_discovery (RFC 9728/8414/DCR)</option>
                <option value="google_service_account">google_service_account (JWT)</option>
                <option value="client_credentials">client_credentials</option>
                <option value="static_token">static_token (temporary)</option>
              </select>
            </label>
          </div>

          {(form.grant === 'mcp_discovery' || form.resource) && (
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">
                Resource / MCP Server URL (RFC 8707)
              </span>
              <input
                value={form.resource || ''}
                onChange={(e) => setForm((f) => ({ ...f, resource: e.target.value || null }))}
                placeholder="https://mcp.notion.com/mcp"
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          )}

          {(form.grant === 'authorization_code' || form.grant === 'client_credentials' || form.grant === 'mcp_discovery') && (
            <div className="grid grid-cols-2 gap-3">
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Client ID (supports $ENV)
                </span>
                <input
                  value={form.client_id || ''}
                  onChange={(e) => setForm((f) => ({ ...f, client_id: e.target.value || null }))}
                  placeholder={form.grant === 'mcp_discovery' ? 'Optional (auto DCR)' : '$OAUTH_CLIENT_ID'}
                  className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Client Secret (supports $ENV)
                </span>
                <input
                  type="password"
                  value={form.client_secret || ''}
                  onChange={(e) => setForm((f) => ({ ...f, client_secret: e.target.value || null }))}
                  placeholder="$OAUTH_CLIENT_SECRET"
                  className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Redirect URI override (optional)
                </span>
                <input
                  value={form.redirect_uri || ''}
                  onChange={(e) => setForm((f) => ({ ...f, redirect_uri: e.target.value || null }))}
                  placeholder="Default: {public_base_url}/_gateway/oauth/callback. Use http://localhost:8085/oauth2callback for CLI clients"
                  className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>
          )}

          {form.grant === 'authorization_code' && (
            <div className="grid grid-cols-2 gap-3">
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">Authorize URL</span>
                <input
                  value={form.authorize_url || ''}
                  onChange={(e) => setForm((f) => ({ ...f, authorize_url: e.target.value || null }))}
                  placeholder="https://accounts.google.com/o/oauth2/v2/auth"
                  className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">Token URL</span>
                <input
                  value={form.token_url || ''}
                  onChange={(e) => setForm((f) => ({ ...f, token_url: e.target.value || null }))}
                  placeholder="https://oauth2.googleapis.com/token"
                  className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>
          )}

          {form.grant === 'client_credentials' && (
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Token URL</span>
              <input
                value={form.token_url || ''}
                onChange={(e) => setForm((f) => ({ ...f, token_url: e.target.value || null }))}
                placeholder="https://auth.example.com/oauth/token"
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          )}

          <div className="grid grid-cols-2 gap-3">
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">
                Scopes (comma-separated)
              </span>
              <input
                value={scopesText}
                onChange={(e) => setScopesText(e.target.value)}
                placeholder="https://www.googleapis.com/auth/cloud-platform"
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Selection Strategy</span>
              <select
                value={form.strategy || 'failover'}
                onChange={(e) =>
                  setForm((f) => ({ ...f, strategy: e.target.value as OAuthPoolStrategy }))
                }
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                <option value="failover">failover (default)</option>
                <option value="round_robin">round_robin</option>
                <option value="least_used">least_used</option>
              </select>
            </label>
          </div>

          <div className="grid grid-cols-2 gap-3">
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Inject Header</span>
              <input
                value={form.inject?.header || 'Authorization'}
                onChange={(e) =>
                  setForm((f) => ({
                    ...f,
                    inject: { header: e.target.value || 'Authorization', prefix: f.inject?.prefix ?? 'Bearer ' },
                  }))
                }
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Header Prefix</span>
              <input
                value={form.inject?.prefix ?? 'Bearer '}
                onChange={(e) =>
                  setForm((f) => ({
                    ...f,
                    inject: { header: f.inject?.header || 'Authorization', prefix: e.target.value },
                  }))
                }
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          </div>

          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">
              Extra Headers (one per line: <code className="font-mono">key=value</code>)
            </span>
            <textarea
              rows={2}
              value={extraHeadersText}
              onChange={(e) => setExtraHeadersText(e.target.value)}
              placeholder="x-goog-user-project=my-gcp-project"
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>

          {formErr && (
            <div className="p-2.5 rounded-lg bg-red-50 text-red-700 dark:bg-red-950/50 dark:text-red-300">
              {formErr}
            </div>
          )}
        </div>
      </Drawer>
    </div>
  );
}
