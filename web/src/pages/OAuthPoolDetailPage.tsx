import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  AlertTriangle,
  ArrowLeft,
  Check,
  CheckCircle2,
  Copy,
  ExternalLink,
  KeyRound,
  Lock,
  Plus,
  RefreshCw,
  ShieldAlert,
  Wifi,
} from 'lucide-react';
import { Badge } from '../components/Badges';
import { Drawer } from '../components/Drawer';
import { api, getBasePath } from '../lib/api';
import { buildGatewayHref, buildHref, isModifiedEvent, type NavTab } from '../lib/router';
import type {
  GatewayConfig,
  OAuthAuditEntry,
  OAuthConnectionSummary,
  OAuthPoolConfig,
  OAuthPoolStrategy,
  OAuthPoolSummary,
  OAuthPoolTestResult,
  UiStatus,
} from '../types';

function formatExpiry(exp?: number | null): { text: string; tone: 'emerald' | 'amber' | 'red' | 'neutral' } {
  if (!exp) return { text: 'No expiry', tone: 'neutral' };
  const diff = exp - Math.floor(Date.now() / 1000);
  if (diff <= 0) return { text: `Expired ${Math.abs(diff)}s ago`, tone: 'red' };
  if (diff < 300) return { text: `in ${diff}s`, tone: 'amber' };
  if (diff < 3600) return { text: `in ${Math.floor(diff / 60)}m`, tone: 'emerald' };
  if (diff < 86400) return { text: `in ${Math.floor(diff / 3600)}h`, tone: 'emerald' };
  return { text: `in ${Math.floor(diff / 86400)}d`, tone: 'emerald' };
}

function stateBadgeTone(state: string): 'emerald' | 'amber' | 'red' | 'cyan' | 'neutral' {
  switch (state) {
    case 'active':
      return 'emerald';
    case 'expiring':
      return 'amber';
    case 'refreshing':
      return 'cyan';
    case 'needs_reauth':
    case 'revoked':
    case 'error':
      return 'red';
    default:
      return 'neutral';
  }
}

export function OAuthPoolDetailPage({
  poolId,
  draft,
  status,
  dirty,
  onChangeDraft,
  onBack,
  onNavigate,
  onToast,
}: {
  poolId: string;
  draft: GatewayConfig | null;
  status: UiStatus | null;
  dirty: boolean;
  onChangeDraft: (updater: (d: GatewayConfig) => void) => void;
  onBack: () => void;
  onNavigate: (
    tab: NavTab,
    query?: Record<string, string>,
    opts?: { gatewayId?: string; gatewayTab?: 'overview' | 'providers' | 'combos' | 'playground' | 'logs' | 'captures' },
  ) => void;
  onToast: (msg: string) => void;
}) {
  const [poolSummary, setPoolSummary] = useState<OAuthPoolSummary | null>(null);
  const [connections, setConnections] = useState<OAuthConnectionSummary[]>([]);
  const [audit, setAudit] = useState<OAuthAuditEntry[]>([]);
  const [secretOk, setSecretOk] = useState<boolean | null>(null);
  const [publicBase, setPublicBase] = useState<string | null>(null);
  const [redirectUri, setRedirectUri] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [notSavedYet, setNotSavedYet] = useState(false);

  const [connecting, setConnecting] = useState(false);
  const [connectUrlNotice, setConnectUrlNotice] = useState<string | null>(null);
  const [pastedCallback, setPastedCallback] = useState('');
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<OAuthPoolTestResult | null>(null);
  const [copiedRedirect, setCopiedRedirect] = useState(false);

  // Add non-browser connection modal
  const [addModalOpen, setAddModalOpen] = useState(false);
  const [connLabel, setConnLabel] = useState('');
  const [saJson, setSaJson] = useState('');
  const [staticToken, setStaticToken] = useState('');
  const [staticRefresh, setStaticRefresh] = useState('');
  const [staticExpiresIn, setStaticExpiresIn] = useState('3600');
  const [ccClientId, setCcClientId] = useState('');
  const [ccClientSecret, setCcClientSecret] = useState('');
  const [ccTokenUrl, setCcTokenUrl] = useState('');
  const [addingConn, setAddingConn] = useState(false);

  const loadPool = useCallback(async () => {
    setLoading(true);
    setNotSavedYet(false);
    try {
      const res = await api.getOAuthPool(poolId);
      setPoolSummary(res.pool);
      setConnections(res.connections);
      setAudit(res.audit);
      setSecretOk(res.secret_key_configured);
      setPublicBase(res.public_base_url);
      setRedirectUri(res.redirect_uri);
    } catch {
      setNotSavedYet(true);
      setPoolSummary(null);
      setConnections([]);
      setAudit([]);
    } finally {
      setLoading(false);
    }
  }, [poolId]);

  useEffect(() => {
    loadPool();
  }, [loadPool]);

  // Refresh automatically when popup callback sends postMessage
  useEffect(() => {
    const onMsg = (ev: MessageEvent) => {
      if (
        ev.origin === window.location.origin &&
        ev.data &&
        typeof ev.data === 'object' &&
        (ev.data as { type?: string; poolId?: string }).type === 'og-oauth-connected' &&
        (ev.data as { poolId?: string }).poolId === poolId
      ) {
        onToast(`Connected OAuth account into "${poolId}".`);
        setConnectUrlNotice(null);
        void loadPool();
      }
    };
    window.addEventListener('message', onMsg);
    return () => window.removeEventListener('message', onMsg);
  }, [poolId, loadPool, onToast]);

  const draftConfig: OAuthPoolConfig | undefined = draft?.oauth_pools?.[poolId] || poolSummary?.config;
  const isSecretConfigured = secretOk ?? status?.oauth_secret_key_configured ?? true;
  const effectivePublicBase =
    publicBase ?? status?.oauth_public_base_url ?? draft?.oauth?.public_base_url ?? null;
  const computedRedirect =
    redirectUri ||
    (effectivePublicBase
      ? `${effectivePublicBase.replace(/\/+$/, '')}${getBasePath() || ''}/oauth/callback`
      : null);

  // Installed-app clients (e.g. Google CLI clients) only accept loopback redirects: the browser
  // lands on a localhost page that does not load, so the user pastes that URL here to finish.
  const isLoopbackRedirect = !!computedRedirect && /^http:\/\/(localhost|127\.0\.0\.1)(:\d+)?\//.test(computedRedirect);
  const finishPastedCallback = () => {
    try {
      const pasted = new URL(pastedCallback.trim());
      const code = pasted.searchParams.get('code');
      const state = pasted.searchParams.get('state');
      const error = pasted.searchParams.get('error');
      if (!state || (!code && !error)) throw new Error('missing code/state');
      window.location.href = `${getBasePath() || ''}/oauth/callback${pasted.search}`;
    } catch {
      onToast('Paste the full URL from the address bar (it must contain code and state).');
    }
  };

  const isBrowserGrant =
    draftConfig?.grant === 'authorization_code' || draftConfig?.grant === 'mcp_discovery';

  const usedRefs = useMemo(() => {
    const list: { kind: string; label: string; onClick: () => void; href: string }[] = [];
    if (!draft) return list;
    for (const [gwId, gw] of Object.entries(draft.gateways || {})) {
      for (const [provName, prov] of Object.entries(gw.providers || {})) {
        if (prov.oauth_pool === poolId) {
          list.push({
            kind: 'Provider',
            label: `${gwId} / ${provName}`,
            href: buildGatewayHref(gwId, 'providers', { edit: provName }),
            onClick: () => onNavigate('gateway', { edit: provName }, { gatewayId: gwId, gatewayTab: 'providers' }),
          });
        }
      }
    }
    for (const [srvName, srv] of Object.entries(draft.mcp?.servers || {})) {
      if (srv.oauth_pool === poolId) {
        list.push({
          kind: 'MCP Server',
          label: srvName,
          href: buildHref('mcp', { edit: srvName }),
          onClick: () => onNavigate('mcp', { edit: srvName }),
        });
      }
    }
    for (const r of draft.routes || []) {
      if (r.oauth_pool === poolId) {
        list.push({
          kind: 'Proxy Route',
          label: `${r.name || r.path} (${r.path})`,
          href: buildHref('routes'),
          onClick: () => onNavigate('routes'),
        });
      }
    }
    return list;
  }, [draft, poolId, onNavigate]);

  const startBrowserConnect = async () => {
    setConnecting(true);
    setConnectUrlNotice(null);
    try {
      const res = await api.startOAuthConnect(poolId);
      setConnectUrlNotice(res.authorize_url);
      window.open(res.authorize_url, '_blank', 'noopener,noreferrer');
      onToast('Opened authorization URL in a new tab.');
    } catch (e) {
      onToast('Connect failed: ' + (e as Error).message);
    } finally {
      setConnecting(false);
    }
  };

  const runTestPool = async () => {
    setTesting(true);
    setTestResult(null);
    try {
      const res = await api.testOAuthPool(poolId);
      setTestResult(res);
    } catch (e) {
      setTestResult({
        ok: false,
        pool_id: poolId,
        message: (e as Error).message,
      });
    } finally {
      setTesting(false);
    }
  };

  const submitAddConnection = async () => {
    if (!draftConfig) return;
    setAddingConn(true);
    try {
      await api.createOAuthConnection(poolId, {
        label: connLabel.trim() || undefined,
        ...(draftConfig.grant === 'google_service_account'
          ? { service_account_json: saJson }
          : draftConfig.grant === 'client_credentials'
            ? {
                client_id: ccClientId.trim() || undefined,
                client_secret: ccClientSecret.trim() || undefined,
                token_url: ccTokenUrl.trim() || undefined,
              }
            : {
                access_token: staticToken.trim(),
                refresh_token: staticRefresh.trim() || undefined,
                expires_in: staticExpiresIn.trim() ? Number(staticExpiresIn.trim()) : undefined,
              }),
      });
      setAddModalOpen(false);
      setConnLabel('');
      setSaJson('');
      setStaticToken('');
      setStaticRefresh('');
      onToast('Connection added.');
      await loadPool();
    } catch (e) {
      onToast('Failed to add connection: ' + (e as Error).message);
    } finally {
      setAddingConn(false);
    }
  };

  if (!draftConfig) {
    return (
      <div className="space-y-4">
        <button
          type="button"
          onClick={onBack}
          className="inline-flex items-center gap-1.5 text-xs text-slate-500 hover:text-slate-800 dark:hover:text-slate-200"
        >
          <ArrowLeft className="w-3.5 h-3.5" /> Back to OAuth Pools
        </button>
        <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center text-sm text-slate-500">
          OAuth pool <code className="font-mono">{poolId}</code> not found.
        </div>
      </div>
    );
  }

  return (
    <div className="space-y-4 text-xs">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <button
            type="button"
            onClick={onBack}
            className="p-2 rounded-lg border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
            title="Back to OAuth Pools"
          >
            <ArrowLeft className="w-4 h-4" />
          </button>
          <div>
            <div className="flex flex-wrap items-center gap-2">
              <Lock className="w-4 h-4 text-[#1155CB]" />
              <h2 className="text-base font-bold font-mono">{poolId}</h2>
              <Badge tone="blue">{draftConfig.grant}</Badge>
              <Badge tone="neutral">{draftConfig.strategy || 'failover'}</Badge>
              {notSavedYet && <Badge tone="amber">unsaved draft</Badge>}
            </div>
            {draftConfig.description && (
              <p className="text-slate-500 mt-0.5">{draftConfig.description}</p>
            )}
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={loadPool}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loading ? 'animate-spin' : ''}`} /> Refresh
          </button>
          <button
            type="button"
            onClick={runTestPool}
            disabled={testing || notSavedYet}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] disabled:opacity-40"
          >
            <Wifi className="w-3.5 h-3.5" /> {testing ? 'Testing…' : 'Test Pool'}
          </button>
          {isBrowserGrant ? (
            <button
              type="button"
              onClick={startBrowserConnect}
              disabled={connecting || !isSecretConfigured || !effectivePublicBase || notSavedYet}
              className="inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg bg-[#1155CB] hover:bg-[#0D44A5] text-white font-medium disabled:opacity-40"
            >
              <ExternalLink className="w-3.5 h-3.5" /> {connecting ? 'Starting…' : 'Connect'}
            </button>
          ) : (
            <button
              type="button"
              onClick={() => setAddModalOpen(true)}
              disabled={!isSecretConfigured || notSavedYet}
              className="inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg bg-[#1155CB] hover:bg-[#0D44A5] text-white font-medium disabled:opacity-40"
            >
              <Plus className="w-3.5 h-3.5" /> Add Connection
            </button>
          )}
        </div>
      </div>

      {notSavedYet && (
        <div className="p-3 rounded-xl border border-amber-200 bg-amber-50/70 dark:border-amber-900/70 dark:bg-amber-950/30 text-amber-800 dark:text-amber-200">
          This pool only exists in the draft. Click <b>Review changes</b> in the bottom bar to save it before adding or connecting accounts.
        </div>
      )}

      {!isSecretConfigured && (
        <div className="p-3.5 rounded-xl border border-red-200 bg-red-50/70 dark:border-red-900/70 dark:bg-red-950/30 text-red-800 dark:text-red-200 flex items-start gap-2">
          <KeyRound className="w-4 h-4 shrink-0 mt-0.5" />
          <div>
            <b>OPEN_GATEWAY_SECRET_KEY missing:</b> set the 32-byte base64 environment variable so tokens can be encrypted before creating a connection.
          </div>
        </div>
      )}

      {isBrowserGrant && !effectivePublicBase && (
        <div className="p-3.5 rounded-xl border border-amber-200 bg-amber-50/70 dark:border-amber-900/70 dark:bg-amber-950/30 text-amber-800 dark:text-amber-200 flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-start gap-2">
            <AlertTriangle className="w-4 h-4 shrink-0 mt-0.5" />
            <span>
              Set <code className="font-mono">oauth.public_base_url</code> in Settings before connecting through the browser (Google/GitHub usually require <code className="font-mono">https</code> or <code className="font-mono">localhost</code>).
            </span>
          </div>
          <a
            href={buildHref('settings')}
            onClick={(e) => {
              if (isModifiedEvent(e)) return;
              e.preventDefault();
              onNavigate('settings');
            }}
            className="font-semibold text-[#1155CB] dark:text-blue-400 hover:underline"
          >
            Open Settings →
          </a>
        </div>
      )}

      {connectUrlNotice && (
        <div className="p-3 rounded-xl border border-blue-200 bg-blue-50/70 dark:border-blue-900/60 dark:bg-blue-950/30 space-y-1">
          <div className="font-semibold text-blue-900 dark:text-blue-200">
            Finish authorization in the newly opened browser tab:
          </div>
          <a
            href={connectUrlNotice}
            target="_blank"
            rel="noopener noreferrer"
            className="font-mono text-[11px] text-[#1155CB] dark:text-blue-400 underline break-all"
          >
            {connectUrlNotice}
          </a>
        </div>
      )}

      {isBrowserGrant && isLoopbackRedirect && (
        <div className="p-3 rounded-xl border border-amber-200 bg-amber-50/70 dark:border-amber-900/60 dark:bg-amber-950/30 space-y-1.5">
          <div className="font-semibold text-amber-900 dark:text-amber-200">Finish a localhost (CLI client) connection</div>
          <div className="text-amber-900 dark:text-amber-200">
            Click <b>Connect</b> and approve in Google. The browser then opens{' '}
            <span className="font-mono">{computedRedirect}</span>, which will not load. Copy the full URL from
            its address bar and paste it here within 10 minutes:
          </div>
          <div className="flex gap-2">
            <input
              value={pastedCallback}
              onChange={(e) => setPastedCallback(e.target.value)}
              placeholder="http://localhost:8085/oauth2callback?state=...&code=..."
              className="flex-1 px-3 py-1.5 font-mono text-[11px] rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
            <button
              type="button"
              disabled={!pastedCallback.trim()}
              onClick={finishPastedCallback}
              className="px-3 py-1.5 rounded-lg bg-[#1155CB] text-white font-semibold disabled:opacity-50"
            >
              Finish
            </button>
          </div>
        </div>
      )}

      {testResult && (
        <div
          className={`p-3 rounded-xl border flex flex-wrap items-center justify-between gap-2 ${
            testResult.ok
              ? 'border-emerald-200 bg-emerald-50/70 text-emerald-800 dark:border-emerald-900/60 dark:bg-emerald-950/30 dark:text-emerald-200'
              : 'border-red-200 bg-red-50/70 text-red-800 dark:border-red-900/60 dark:bg-red-950/30 dark:text-red-200'
          }`}
        >
          <div className="flex items-center gap-2">
            {testResult.ok ? <CheckCircle2 className="w-4 h-4" /> : <ShieldAlert className="w-4 h-4" />}
            <b>{testResult.ok ? 'Pool OK' : 'Pool Test Failed'}:</b>
            <span>{testResult.message}</span>
          </div>
          <div className="flex items-center gap-1.5 font-mono">
            {testResult.status && <Badge tone={testResult.ok ? 'emerald' : 'red'}>HTTP {testResult.status}</Badge>}
            {testResult.token_preview && <Badge tone="neutral">{testResult.token_preview}</Badge>}
          </div>
        </div>
      )}

      {/* Connections Table */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        <div className="px-4 py-3 border-b border-slate-200 dark:border-slate-800 flex items-center justify-between">
          <div>
            <h3 className="text-sm font-semibold">Connections ({connections.length})</h3>
            <p className="text-[11px] text-slate-500">
              Tokens are AES-256-GCM encrypted in SQLite and only shown masked (<code className="font-mono">prefix…suffix</code>).
            </p>
          </div>
          {draftConfig.grant === 'static_token' && (
            <Badge tone="amber">Static tokens do not auto-refresh — replace them before they expire</Badge>
          )}
        </div>

        {connections.length === 0 ? (
          <div className="p-8 text-center text-slate-400">
            No connections in pool <code className="font-mono">{poolId}</code> yet.
            {draftConfig.grant === 'client_credentials' &&
              ' With client_id, client_secret and token_url in the config, one is created on the first request.'}
          </div>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-xs">
              <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500 border-b border-slate-200 dark:border-slate-800">
                <tr>
                  <th className="text-left px-3 py-2.5">Account / Label</th>
                  <th className="text-left px-3 py-2.5">Token</th>
                  <th className="text-left px-3 py-2.5">Scopes</th>
                  <th className="text-left px-3 py-2.5">Expires</th>
                  <th className="text-left px-3 py-2.5">Last Refresh</th>
                  <th className="text-left px-3 py-2.5">State</th>
                  <th className="text-right px-3 py-2.5">Actions</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                {connections.map((c) => {
                  const exp = formatExpiry(c.expires_at);
                  return (
                    <tr key={c.id} className={!c.enabled ? 'opacity-60' : ''}>
                      <td className="px-3 py-2.5">
                        <div className="font-semibold text-slate-800 dark:text-slate-100">
                          {c.email || c.label || c.subject || c.id.slice(0, 8)}
                        </div>
                        <div className="text-[10px] font-mono text-slate-400">
                          {c.id.slice(0, 8)} · uses: {c.use_count}
                        </div>
                      </td>
                      <td className="px-3 py-2.5 font-mono text-slate-600 dark:text-slate-300">
                        {c.token_preview}
                      </td>
                      <td className="px-3 py-2.5 max-w-[200px]">
                        <div className="flex flex-wrap gap-1">
                          {(c.scopes || []).slice(0, 3).map((s) => (
                            <Badge key={s} tone="neutral">
                              {s}
                            </Badge>
                          ))}
                          {(c.scopes || []).length > 3 && (
                            <span className="text-[10px] text-slate-400">
                              +{c.scopes.length - 3}
                            </span>
                          )}
                        </div>
                      </td>
                      <td className="px-3 py-2.5">
                        <Badge tone={exp.tone}>{exp.text}</Badge>
                      </td>
                      <td className="px-3 py-2.5 text-slate-500 whitespace-nowrap">
                        {c.last_refreshed_at
                          ? new Date(c.last_refreshed_at * 1000).toLocaleTimeString()
                          : '—'}
                      </td>
                      <td className="px-3 py-2.5">
                        <div className="space-y-0.5">
                          <Badge tone={stateBadgeTone(c.state)}>{c.state}</Badge>
                          {!c.enabled && <Badge tone="neutral">disabled</Badge>}
                          {c.last_error && (
                            <div className="text-[10px] text-red-500 max-w-[180px] truncate" title={c.last_error}>
                              {c.last_error}
                            </div>
                          )}
                        </div>
                      </td>
                      <td className="px-3 py-2.5 text-right whitespace-nowrap space-x-1">
                        {c.state === 'needs_reauth' && isBrowserGrant && (
                          <button
                            type="button"
                            onClick={startBrowserConnect}
                            className="px-2 py-1 rounded bg-red-600 text-white font-medium hover:bg-red-700"
                          >
                            Reconnect
                          </button>
                        )}
                        <button
                          type="button"
                          onClick={async () => {
                            try {
                              await api.refreshOAuthConnection(c.id);
                              onToast('Refreshed connection token.');
                              await loadPool();
                            } catch (e) {
                              onToast('Refresh failed: ' + (e as Error).message);
                              await loadPool();
                            }
                          }}
                          className="px-2 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                        >
                          Refresh
                        </button>
                        <button
                          type="button"
                          onClick={async () => {
                            await api.setOAuthConnectionEnabled(c.id, !c.enabled);
                            await loadPool();
                          }}
                          className="px-2 py-1 rounded border border-slate-200 dark:border-slate-700"
                        >
                          {c.enabled ? 'Disable' : 'Enable'}
                        </button>
                        <button
                          type="button"
                          onClick={async () => {
                            await api.deleteOAuthConnection(c.id);
                            onToast('Revoked & deleted connection.');
                            await loadPool();
                          }}
                          className="px-2 py-1 rounded border border-slate-200 dark:border-slate-700 text-red-600 hover:bg-red-50 dark:hover:bg-red-950/30"
                        >
                          Revoke
                        </button>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </div>

      {/* Config + Redirect URI + Used By */}
      <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
        <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3">
          <h3 className="text-sm font-semibold">Pool Configuration {dirty && '(edits staged in draft)'}</h3>

          {computedRedirect && (
            <div className="p-2.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-slate-50 dark:bg-slate-900/50 space-y-1">
              <div className="text-[11px] font-medium text-slate-500">OAuth Redirect URI</div>
              <div className="flex items-center justify-between gap-2">
                <code className="font-mono text-[11px] break-all">{computedRedirect}</code>
                <button
                  type="button"
                  onClick={async () => {
                    await navigator.clipboard.writeText(computedRedirect);
                    setCopiedRedirect(true);
                    setTimeout(() => setCopiedRedirect(false), 1500);
                  }}
                  className="inline-flex items-center gap-1 px-2 py-1 rounded border border-slate-300 dark:border-slate-600 shrink-0"
                >
                  {copiedRedirect ? <Check className="w-3 h-3 text-emerald-500" /> : <Copy className="w-3 h-3" />}
                  {copiedRedirect ? 'Copied' : 'Copy'}
                </button>
              </div>
            </div>
          )}

          <div className="grid grid-cols-2 gap-2.5">
            <label className="block">
              <span className="text-slate-500">Strategy</span>
              <select
                value={draftConfig.strategy || 'failover'}
                onChange={(e) =>
                  onChangeDraft((d) => {
                    if (d.oauth_pools?.[poolId]) {
                      d.oauth_pools[poolId].strategy = e.target.value as OAuthPoolStrategy;
                    }
                  })
                }
                className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                <option value="failover">failover</option>
                <option value="round_robin">round_robin</option>
                <option value="least_used">least_used</option>
              </select>
            </label>
            <label className="block">
              <span className="text-slate-500">Client ID ($ENV supported)</span>
              <input
                value={draftConfig.client_id || ''}
                onChange={(e) =>
                  onChangeDraft((d) => {
                    if (d.oauth_pools?.[poolId]) {
                      d.oauth_pools[poolId].client_id = e.target.value || null;
                    }
                  })
                }
                className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          </div>

          <div className="grid grid-cols-2 gap-2.5">
            <label className="block">
              <span className="text-slate-500">Inject Header</span>
              <input
                value={draftConfig.inject?.header || 'Authorization'}
                onChange={(e) =>
                  onChangeDraft((d) => {
                    if (d.oauth_pools?.[poolId]) {
                      const prev = d.oauth_pools[poolId].inject || { header: 'Authorization', prefix: 'Bearer ' };
                      d.oauth_pools[poolId].inject = { ...prev, header: e.target.value || 'Authorization' };
                    }
                  })
                }
                className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block">
              <span className="text-slate-500">Inject Prefix</span>
              <input
                value={draftConfig.inject?.prefix ?? 'Bearer '}
                onChange={(e) =>
                  onChangeDraft((d) => {
                    if (d.oauth_pools?.[poolId]) {
                      const prev = d.oauth_pools[poolId].inject || { header: 'Authorization', prefix: 'Bearer ' };
                      d.oauth_pools[poolId].inject = { ...prev, prefix: e.target.value };
                    }
                  })
                }
                className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          </div>

          <label className="block">
            <span className="text-slate-500">Scopes (comma-separated)</span>
            <input
              value={(draftConfig.scopes || []).join(', ')}
              onChange={(e) =>
                onChangeDraft((d) => {
                  if (d.oauth_pools?.[poolId]) {
                    d.oauth_pools[poolId].scopes = e.target.value
                      .split(',')
                      .map((s) => s.trim())
                      .filter(Boolean);
                  }
                })
              }
              className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>

        <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3">
          <h3 className="text-sm font-semibold">Used By ({usedRefs.length})</h3>
          {usedRefs.length === 0 ? (
            <p className="text-slate-400">
              No provider, MCP server or API route uses <code className="font-mono">oauth_pool = "{poolId}"</code> yet.
            </p>
          ) : (
            <div className="space-y-1.5">
              {usedRefs.map((ref, i) => (
                <a
                  key={i}
                  href={ref.href}
                  onClick={(e) => {
                    if (isModifiedEvent(e)) return;
                    e.preventDefault();
                    ref.onClick();
                  }}
                  className="flex items-center justify-between p-2.5 rounded-lg border border-slate-200 dark:border-slate-800 hover:border-[#1155CB]"
                >
                  <div className="flex items-center gap-2">
                    <Badge tone="blue">{ref.kind}</Badge>
                    <span className="font-mono font-medium">{ref.label}</span>
                  </div>
                  <ExternalLink className="w-3.5 h-3.5 text-slate-400" />
                </a>
              ))}
            </div>
          )}

          <div className="pt-2 border-t border-slate-100 dark:border-slate-800">
            <h4 className="font-semibold mb-2">Recent Audit ({audit.length})</h4>
            {audit.length === 0 ? (
              <p className="text-slate-400">No audit events recorded yet.</p>
            ) : (
              <div className="max-h-44 overflow-y-auto space-y-1">
                {audit.slice(0, 20).map((a) => (
                  <div
                    key={a.id}
                    className="flex items-center justify-between gap-2 py-1 border-b border-slate-100 dark:border-slate-800/60 text-[11px]"
                  >
                    <span>
                      <b className="font-mono">{a.action}</b> by {a.actor}
                      {a.detail ? ` — ${a.detail}` : ''}
                    </span>
                    <span className="text-slate-400 shrink-0">
                      {new Date(a.timestamp).toLocaleTimeString()}
                    </span>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      </div>

      <Drawer
        open={addModalOpen}
        title={`Add Connection to ${poolId} (${draftConfig.grant})`}
        onClose={() => setAddModalOpen(false)}
        footer={
          <>
            <button
              type="button"
              onClick={() => setAddModalOpen(false)}
              className="px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              type="button"
              onClick={submitAddConnection}
              disabled={addingConn}
              className="px-4 py-1.5 rounded-lg bg-[#1155CB] text-white font-medium disabled:opacity-50"
            >
              {addingConn ? 'Saving…' : 'Save Connection'}
            </button>
          </>
        }
      >
        <div className="space-y-3 text-xs">
          <label className="block">
            <span className="font-medium">Label (optional)</span>
            <input
              value={connLabel}
              onChange={(e) => setConnLabel(e.target.value)}
              placeholder="e.g. prod-service-account"
              className="mt-1 w-full px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>

          {draftConfig.grant === 'google_service_account' && (
            <div className="space-y-2">
              <label className="block">
                <span className="font-medium">Upload JSON key file</span>
                <input
                  type="file"
                  accept="application/json,.json"
                  onChange={(e) => {
                    const f = e.target.files?.[0];
                    if (!f) return;
                    f.text().then(setSaJson);
                  }}
                  className="mt-1 w-full"
                />
              </label>
              <label className="block">
                <span className="font-medium">Service Account JSON</span>
                <textarea
                  rows={5}
                  value={saJson}
                  onChange={(e) => setSaJson(e.target.value)}
                  placeholder='{"type":"service_account","client_email":"...","private_key":"..."}'
                  className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>
          )}

          {draftConfig.grant === 'client_credentials' && (
            <div className="space-y-2">
              <label className="block">
                <span className="font-medium">Token URL override (optional)</span>
                <input
                  value={ccTokenUrl}
                  onChange={(e) => setCcTokenUrl(e.target.value)}
                  placeholder={draftConfig.token_url || 'https://...'}
                  className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <div className="grid grid-cols-2 gap-2">
                <input
                  value={ccClientId}
                  onChange={(e) => setCcClientId(e.target.value)}
                  placeholder="client_id override"
                  className="px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
                <input
                  type="password"
                  value={ccClientSecret}
                  onChange={(e) => setCcClientSecret(e.target.value)}
                  placeholder="client_secret override"
                  className="px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </div>
            </div>
          )}

          {draftConfig.grant === 'static_token' && (
            <div className="space-y-2">
              <div className="p-2 rounded bg-amber-50 dark:bg-amber-950/30 border border-amber-200 dark:border-amber-800 text-amber-800 dark:text-amber-200">
                Use static tokens only temporarily; you must replace them by hand when they expire.
              </div>
              <label className="block">
                <span className="font-medium">Access Token</span>
                <input
                  type="password"
                  value={staticToken}
                  onChange={(e) => setStaticToken(e.target.value)}
                  className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <div className="grid grid-cols-2 gap-2">
                <input
                  type="password"
                  value={staticRefresh}
                  onChange={(e) => setStaticRefresh(e.target.value)}
                  placeholder="Refresh token (optional)"
                  className="px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
                <input
                  type="number"
                  value={staticExpiresIn}
                  onChange={(e) => setStaticExpiresIn(e.target.value)}
                  placeholder="Expires in (sec)"
                  className="px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </div>
            </div>
          )}
        </div>
      </Drawer>
    </div>
  );
}
