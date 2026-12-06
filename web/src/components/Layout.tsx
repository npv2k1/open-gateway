import React, { useEffect, useMemo, useState } from 'react';
import {
  Activity,
  BarChart3,
  Bell,
  Bot,
  Boxes,
  Box,
  Camera,
  ChevronLeft,
  ChevronRight,
  Code2,
  Database,
  Gauge,
  GitFork,
  KeyRound,
  Lock,
  Menu,
  Moon,
  Network,
  Play,
  Plug,
  Plus,
  Puzzle,
  Route,
  RotateCcw,
  Save,
  Search,
  Server,
  Settings,
  ShieldAlert,
  Stethoscope,
  Sun,
  Terminal,
  TrendingUp,
  X,
} from 'lucide-react';
import {
  buildGatewayHref,
  buildHref,
  GATEWAY_TABS,
  isModifiedEvent,
  type GatewayTab,
  type NavTab,
} from '../lib/router';
import {
  buildSidebarGatewayItems,
  gatewayIcon,
} from '../lib/gatewayMeta';
import type { GatewayConfig, UiStatus } from '../types';
import { QuickJumpModal, type QuickJumpItem } from './QuickJumpModal';

export type { NavTab };

interface NavItem {
  id: NavTab;
  label: string;
  icon: React.ComponentType<{ className?: string }>;
  keywords?: string[];
}

interface NavGroup {
  label: string;
  items: NavItem[];
}

const NAV_GROUPS_TOP: NavGroup[] = [
  {
    label: 'OVERVIEW',
    items: [
      { id: 'overview', label: 'Dashboard', icon: Activity, keywords: ['home', 'overview'] },
    ],
  },
];

const NAV_GROUPS_BOTTOM: NavGroup[] = [
  {
    label: 'ACCESS',
    items: [
      { id: 'virtual-keys', label: 'Virtual API Keys', icon: KeyRound },
      { id: 'key-pools', label: 'API Key Pools', icon: Boxes },
      { id: 'oauth-pools', label: 'OAuth Pools', icon: Lock, keywords: ['oauth', 'pkce', 'mcp', 'refresh'] },
    ],
  },
  {
    label: 'TEST',
    items: [
      { id: 'playground', label: 'Playground', icon: Play, keywords: ['chat', 'simulator', 'route preview'] },
    ],
  },
  {
    label: 'OBSERVE',
    items: [
      { id: 'doctor', label: 'Doctor', icon: Stethoscope, keywords: ['health', 'checkup', 'doctor', 'probe'] },
      { id: 'usage', label: 'Usage & Logs', icon: BarChart3 },
      { id: 'agents', label: 'Agents', icon: Bot, keywords: ['antigravity', 'interactions', 'agent'] },
      { id: 'response-cache', label: 'Response Cache', icon: Database },
      { id: 'captures', label: 'Captures', icon: Camera, keywords: ['capture', 'debug', 'trace'] },
      { id: 'combo-slo', label: 'Combo SLO', icon: Gauge },
      { id: 'forecast', label: 'Cost Forecast', icon: TrendingUp, keywords: ['budget', 'spend', 'projection'] },
      { id: 'flow-graph', label: 'Flow Graph', icon: GitFork },
      { id: 'alerts', label: 'Alerts', icon: Bell, keywords: ['telegram', 'webhook', 'notify'] },
    ],
  },
  {
    label: 'MCP',
    items: [{ id: 'mcp', label: 'MCP Gateway', icon: Plug }],
  },
  {
    label: 'SANDBOX',
    items: [
      { id: 'sandbox-providers', label: 'Providers', icon: Server, keywords: ['sandbox'] },
      { id: 'sandboxes', label: 'Instances', icon: Box, keywords: ['sandbox'] },
      { id: 'sandbox-playground', label: 'Playground', icon: Terminal, keywords: ['sandbox'] },
    ],
  },
  {
    label: 'API GATEWAY',
    items: [
      { id: 'routes', label: 'Gateway Routes', icon: Network },
      { id: 'plugins', label: 'Plugins', icon: Puzzle },
    ],
  },
  {
    label: 'CONFIG',
    items: [
      { id: 'settings', label: 'Gateway Settings', icon: Settings },
      { id: 'raw', label: 'Declarative Config', icon: Code2 },
    ],
  },
];

const ALL_STATIC_GROUPS = [...NAV_GROUPS_TOP, ...NAV_GROUPS_BOTTOM];

function fmtUptime(s: number) {
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  return d ? `${d}d ${h}h` : h ? `${h}h ${m}m` : `${m}m ${s % 60}s`;
}

export function Layout({
  activeTab,
  activeGatewayId,
  activeGatewayTab,
  onNavigate,
  onOpenAddGateway,
  draft,
  status,
  authError,
  dirty,
  saving,
  darkMode,
  onToggleDark,
  onOpenToken,
  onDiscard,
  onSave,
  toastMessage,
  onClearToast,
  children,
}: {
  activeTab: NavTab;
  activeGatewayId?: string;
  activeGatewayTab?: GatewayTab;
  onNavigate: (
    tab: NavTab,
    query?: Record<string, string>,
    opts?: { gatewayId?: string; gatewayTab?: GatewayTab; captureId?: string },
  ) => void;
  onOpenAddGateway?: () => void;
  draft: GatewayConfig | null;
  status: UiStatus | null;
  authError: boolean;
  dirty: boolean;
  saving: boolean;
  darkMode: boolean;
  onToggleDark: () => void;
  onOpenToken: () => void;
  onDiscard: () => void;
  onSave: () => void;
  toastMessage: string | null;
  onClearToast: () => void;
  children: React.ReactNode;
}) {
  const [collapsed, setCollapsed] = useState(false);
  const [mobileOpen, setMobileOpen] = useState(false);
  const [quickJumpOpen, setQuickJumpOpen] = useState(false);
  // The drawer always shows full labels; collapse only applies to the desktop rail.
  const compact = collapsed && !mobileOpen;

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setQuickJumpOpen((prev) => !prev);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const adminEnabled = status?.endpoints.admin.enabled !== false;
  const gatewayList = useMemo(
    () => buildSidebarGatewayItems(draft, status).filter((g) => adminEnabled || g.configured),
    [draft, status, adminEnabled],
  );
  const addGateway = adminEnabled ? onOpenAddGateway : undefined;
  const defaultGateway = gatewayList.find((g) => g.configured && g.default) || gatewayList.find((g) => g.configured);

  const quickJumpItems: QuickJumpItem[] = useMemo(
    () => [
      ...ALL_STATIC_GROUPS.flatMap((g) =>
        g.items.map((item) => ({
          id: item.id,
          label: item.label,
          group: g.label,
          href: buildHref(item.id),
          tab: item.id,
          icon: item.icon,
          keywords: item.keywords,
        })),
      ),
      ...gatewayList.flatMap((gw) => {
        const Icon = gatewayIcon(gw.kind);
        const tabs = gw.configured ? GATEWAY_TABS : (['providers', 'combos', 'overview'] as GatewayTab[]);
        return tabs.map((gtab) => ({
          id: `gw:${gw.id}:${gtab}`,
          label: `${gw.id} · ${gtab}`,
          group: `GATEWAY (${gw.kind})`,
          href: buildGatewayHref(gw.id, gtab),
          tab: 'gateway' as NavTab,
          gatewayId: gw.id,
          gatewayTab: gtab,
          icon: Icon,
          keywords: [gw.id, gw.kind, gtab, 'gateway', 'provider', 'combo'],
        }));
      }),
      {
        id: 'playground-simulate',
        label: 'Request Simulator',
        group: 'TEST',
        href: buildHref('playground', { tab: 'simulate' }),
        tab: 'playground' as NavTab,
        query: { tab: 'simulate' },
        icon: Activity,
        keywords: ['simulate', 'trace', 'invoice'],
      },
      {
        id: 'playground-route-preview',
        label: 'Routing Preview',
        group: 'TEST',
        href: buildHref('playground', { tab: 'route-preview' }),
        tab: 'playground' as NavTab,
        query: { tab: 'route-preview' },
        icon: Route,
        keywords: ['route', 'preview', 'dry run'],
      },
    ],
    [gatewayList],
  );

  const currentLabel =
    activeTab === 'gateway' && activeGatewayId
      ? `${activeGatewayId} / ${activeGatewayTab || 'overview'}`
      : ALL_STATIC_GROUPS.flatMap((g) => g.items).find((i) => i.id === activeTab)?.label ||
        'Dashboard';

  const healthText = authError ? 'unauthorized' : status ? status.health : 'connecting';
  const healthColor =
    healthText === 'healthy'
      ? 'bg-emerald-50 text-emerald-700 border-emerald-200 dark:bg-emerald-950/60 dark:text-emerald-300 dark:border-emerald-800'
      : healthText === 'unauthorized'
        ? 'bg-red-50 text-red-700 border-red-200 dark:bg-red-950/60 dark:text-red-300 dark:border-red-800'
        : 'bg-amber-50 text-amber-700 border-amber-200 dark:bg-amber-950/60 dark:text-amber-300 dark:border-amber-800';

  return (
    <div className="min-h-screen flex bg-[#F4F6FA] dark:bg-[#0B111E] text-slate-900 dark:text-slate-100">
      {/* Mobile drawer backdrop */}
      {mobileOpen && (
        <div
          className="fixed inset-0 z-40 bg-black/40 lg:hidden"
          onClick={() => setMobileOpen(false)}
          aria-hidden="true"
        />
      )}

      {/* Kong Manager Left Navy Sidebar: off-canvas drawer below lg, sticky rail from lg up */}
      <aside
        className={`${compact ? 'lg:w-[68px]' : 'lg:w-60'} w-64 ${
          mobileOpen ? 'translate-x-0' : '-translate-x-full'
        } lg:translate-x-0 fixed lg:sticky inset-y-0 left-0 z-50 lg:z-auto shrink-0 bg-[#0B172D] text-slate-300 flex flex-col border-r border-slate-800/80 transition-all duration-200 top-0 h-screen select-none`}
      >
        <div className="h-14 px-4 flex items-center justify-between border-b border-white/10">
          <a
            href={buildHref('overview')}
            onClick={(e) => {
              if (isModifiedEvent(e)) return;
              e.preventDefault();
              onNavigate('overview');
              setMobileOpen(false);
            }}
            className="flex items-center gap-2.5 overflow-hidden"
          >
            <div className="w-8 h-8 rounded-lg bg-[#1155CB] flex items-center justify-center shrink-0 shadow-sm">
              <Bot className="w-4.5 h-4.5 text-white" />
            </div>
            {!compact && (
              <div className="leading-tight truncate">
                <div className="text-sm font-semibold text-white tracking-tight">Open Gateway</div>
                <div className="text-[11px] text-slate-400 font-mono">
                  {status ? `v${status.version}` : 'control plane'}
                </div>
              </div>
            )}
          </a>
          <button
            onClick={() => setCollapsed((v) => !v)}
            className="hidden lg:block p-1 rounded hover:bg-white/10 text-slate-400 hover:text-white"
            title={collapsed ? 'Expand sidebar' : 'Collapse sidebar'}
          >
            {collapsed ? <ChevronRight className="w-4 h-4" /> : <ChevronLeft className="w-4 h-4" />}
          </button>
          <button
            onClick={() => setMobileOpen(false)}
            className="lg:hidden p-1 rounded hover:bg-white/10 text-slate-400 hover:text-white"
            title="Close menu"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <nav className="flex-1 overflow-y-auto py-4 px-2.5 space-y-5">
          {NAV_GROUPS_TOP.map((group) => (
            <div key={group.label}>
              {!compact && (
                <div className="px-2.5 mb-1.5 text-[10px] font-semibold tracking-wider text-slate-400/80 uppercase">
                  {group.label}
                </div>
              )}
              <div className="space-y-0.5">
                {group.items.map((item) => {
                  const Icon = item.icon;
                  const active = activeTab === item.id;
                  return (
                    <a
                      key={item.id}
                      href={buildHref(item.id)}
                      aria-current={active ? 'page' : undefined}
                      onClick={(e) => {
                        if (isModifiedEvent(e)) return;
                        e.preventDefault();
                        onNavigate(item.id);
                        setMobileOpen(false);
                      }}
                      title={compact ? item.label : undefined}
                      className={`w-full flex items-center gap-2.5 px-2.5 py-2 rounded-lg text-[13px] font-medium focus:outline-none focus-visible:ring-2 focus-visible:ring-white/50 ${
                        active
                          ? 'bg-[#1155CB] text-white shadow-sm'
                          : 'text-slate-300 hover:bg-[#142544] hover:text-white'
                      }`}
                    >
                      <Icon className="w-4 h-4 shrink-0" />
                      {!compact && <span className="truncate">{item.label}</span>}
                    </a>
                  );
                })}
              </div>
            </div>
          ))}

          <div>
            {!compact && (
              <div className="px-2.5 mb-1.5 flex items-center justify-between text-[10px] font-semibold tracking-wider text-slate-400/80 uppercase">
                <span>GATEWAYS</span>
                {addGateway && (
                  <button
                    type="button"
                    onClick={addGateway}
                    title="Add another gateway group"
                    className="inline-flex items-center gap-0.5 text-[10px] font-semibold text-blue-300 hover:text-white px-1.5 py-0.5 rounded hover:bg-white/10"
                  >
                    <Plus className="w-3 h-3" />
                    Add
                  </button>
                )}
              </div>
            )}
            <div className="space-y-0.5">
              {gatewayList.map((gw) => {
                const Icon = gatewayIcon(gw.kind);
                const active = activeTab === 'gateway' && activeGatewayId === gw.id;
                const targetTab: GatewayTab = gw.configured ? 'overview' : 'providers';
                const href = buildGatewayHref(gw.id, targetTab);
                const dotColor =
                  gw.statusDot === 'ready'
                    ? 'bg-emerald-400'
                    : gw.statusDot === 'empty'
                      ? 'bg-amber-400'
                      : 'bg-slate-500';
                const dotTitle =
                  gw.statusDot === 'ready'
                    ? `${gw.combosCount} combo(s) ready`
                    : gw.statusDot === 'empty'
                      ? 'Configured, no combos yet'
                      : 'Not set up yet';
                return (
                  <a
                    key={gw.id}
                    href={href}
                    aria-current={active ? 'page' : undefined}
                    onClick={(e) => {
                      if (isModifiedEvent(e)) return;
                      e.preventDefault();
                      onNavigate('gateway', undefined, { gatewayId: gw.id, gatewayTab: targetTab });
                      setMobileOpen(false);
                    }}
                    title={compact ? `${gw.id} (${gw.kind}) — ${dotTitle}` : dotTitle}
                    className={`w-full flex items-center justify-between gap-2 px-2.5 py-2 rounded-lg text-[13px] font-medium focus:outline-none focus-visible:ring-2 focus-visible:ring-white/50 ${
                      active
                        ? 'bg-[#1155CB] text-white shadow-sm'
                        : 'text-slate-300 hover:bg-[#142544] hover:text-white'
                    } ${!gw.enabled || !gw.configured ? 'opacity-65' : ''}`}
                  >
                    <span className="flex items-center gap-2 min-w-0">
                      <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${dotColor}`} />
                      <Icon className="w-4 h-4 shrink-0" />
                      {!compact && <span className="truncate">{gw.id}</span>}
                    </span>
                    {!compact && (
                      <span className="flex items-center gap-1 shrink-0">
                        {gw.configured ? (
                          <>
                            <span
                              className={`text-[10px] font-mono px-1.5 py-0.5 rounded ${
                                active ? 'bg-white/20 text-white' : 'bg-white/10 text-slate-300'
                              }`}
                            >
                              {gw.combosCount}
                            </span>
                            {gw.id !== gw.kind && (
                              <span className="text-[9px] font-mono uppercase text-slate-400">
                                {gw.kind}
                              </span>
                            )}
                          </>
                        ) : (
                          <span className="text-[10px] px-1.5 py-0.5 rounded bg-white/5 text-slate-400">
                            Not set up
                          </span>
                        )}
                      </span>
                    )}
                  </a>
                );
              })}
              {compact && addGateway && (
                <button
                  type="button"
                  onClick={addGateway}
                  title="Add another gateway"
                  className="w-full flex items-center justify-center px-2.5 py-2 rounded-lg text-slate-300 hover:bg-[#142544] hover:text-white"
                >
                  <Plus className="w-4 h-4" />
                </button>
              )}
              {!compact && addGateway && (
                <button
                  type="button"
                  onClick={addGateway}
                  className="w-full flex items-center gap-2 px-2.5 py-1.5 rounded-lg text-xs text-slate-400 hover:text-white hover:bg-[#142544] transition-colors"
                >
                  <Plus className="w-3.5 h-3.5 shrink-0" />
                  <span>Add another gateway</span>
                </button>
              )}
            </div>
          </div>

          {NAV_GROUPS_BOTTOM.map((group) => (
            <div key={group.label}>
              {!compact && (
                <div className="px-2.5 mb-1.5 text-[10px] font-semibold tracking-wider text-slate-400/80 uppercase">
                  {group.label}
                </div>
              )}
              <div className="space-y-0.5">
                {group.items.map((item) => {
                  const Icon = item.icon;
                  const active = activeTab === item.id;
                  return (
                    <a
                      key={item.id}
                      href={buildHref(item.id)}
                      aria-current={active ? 'page' : undefined}
                      onClick={(e) => {
                        if (isModifiedEvent(e)) return;
                        e.preventDefault();
                        onNavigate(item.id);
                        setMobileOpen(false);
                      }}
                      title={compact ? item.label : undefined}
                      className={`w-full flex items-center gap-2.5 px-2.5 py-2 rounded-lg text-[13px] font-medium focus:outline-none focus-visible:ring-2 focus-visible:ring-white/50 ${
                        active
                          ? 'bg-[#1155CB] text-white shadow-sm'
                          : 'text-slate-300 hover:bg-[#142544] hover:text-white'
                      }`}
                    >
                      <Icon className="w-4 h-4 shrink-0" />
                      {!compact && <span className="truncate">{item.label}</span>}
                    </a>
                  );
                })}
              </div>
            </div>
          ))}
        </nav>

        {!compact && status && (
          <div className="p-3 border-t border-white/10 text-[11px] text-slate-400 space-y-1">
            <div className="flex items-center justify-between">
              <span>Server</span>
              <span className="font-mono text-slate-200">
                {status.server.host}:{status.server.port}
              </span>
            </div>
            <div className="flex items-center justify-between">
              <span>Uptime</span>
              <span className="text-slate-200">{fmtUptime(status.uptime_seconds)}</span>
            </div>
            <div className="flex items-center justify-between">
              <span>Gateway groups</span>
              {defaultGateway ? (
                <a
                  href={buildGatewayHref(defaultGateway.id, 'overview')}
                  onClick={(e) => {
                    if (isModifiedEvent(e)) return;
                    e.preventDefault();
                    onNavigate('gateway', undefined, { gatewayId: defaultGateway.id, gatewayTab: 'overview' });
                    setMobileOpen(false);
                  }}
                  className="text-emerald-400 hover:underline font-mono"
                >
                  {gatewayList.filter((g) => g.configured).length} · {defaultGateway.id}
                </a>
              ) : (
                <span className="text-slate-500">none</span>
              )}
            </div>
          </div>
        )}
      </aside>

      {/* Main Content Shell */}
      <div className="flex-1 min-w-0 flex flex-col">
        <header className="h-14 bg-white dark:bg-[#111827] border-b border-slate-200 dark:border-slate-800 px-4 sm:px-6 2xl:px-8 flex items-center justify-between gap-3 sm:gap-4 sticky top-0 z-30">
          <div className="flex items-center gap-2.5 min-w-0">
            <button
              onClick={() => setMobileOpen(true)}
              className="lg:hidden -ml-1 p-1.5 rounded-lg text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-slate-800"
              title="Open menu"
            >
              <Menu className="w-5 h-5" />
            </button>
            <span className="hidden sm:inline text-xs font-medium text-slate-400 uppercase tracking-wider">
              {status?.server.name || 'default'}
            </span>
            <span className="hidden sm:inline text-slate-300 dark:text-slate-600">/</span>
            <h1 className="text-sm font-semibold text-slate-900 dark:text-white truncate">
              {currentLabel}
            </h1>
            {dirty && (
              <span className="ml-2 px-2 py-0.5 text-[11px] font-medium rounded-full bg-amber-50 text-amber-700 border border-amber-200 dark:bg-amber-950/60 dark:text-amber-300 dark:border-amber-800">
                Unsaved draft
              </span>
            )}
          </div>

          <div className="flex items-center gap-2 sm:gap-2.5 shrink-0">
            <button
              type="button"
              onClick={() => setQuickJumpOpen(true)}
              title="Quick Jump (Ctrl+K)"
              className="hidden md:inline-flex items-center gap-2 px-2.5 py-1 rounded-lg text-xs text-slate-500 dark:text-slate-400 border border-slate-200 dark:border-slate-700 bg-slate-50 dark:bg-slate-800/80 hover:border-[#1155CB] transition-colors"
            >
              <Search className="w-3.5 h-3.5" />
              <span>Jump</span>
              <kbd className="text-[10px] font-mono px-1 py-0.2 rounded bg-white dark:bg-slate-900 border border-slate-200 dark:border-slate-700">
                Ctrl+K
              </kbd>
            </button>

            {status?.capturing && (
              <a
                href={buildHref('captures')}
                onClick={(e) => {
                  if (isModifiedEvent(e)) return;
                  e.preventDefault();
                  onNavigate('captures');
                }}
                title={
                  status.active_capture_sessions
                    ? `Capturing (${status.active_capture_sessions} active session${status.active_capture_sessions > 1 ? 's' : ''})`
                    : 'Request capture is active'
                }
                className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-rose-50 text-rose-700 border border-rose-200 dark:bg-rose-950/60 dark:text-rose-300 dark:border-rose-800 hover:border-rose-400 transition-colors"
              >
                <span className="w-1.5 h-1.5 rounded-full bg-rose-500 animate-pulse" />
                <span>Capturing</span>
              </a>
            )}

            {(status?.oauth_needs_reauth ?? 0) > 0 && (
              <a
                href={buildHref('oauth-pools')}
                onClick={(e) => {
                  if (isModifiedEvent(e)) return;
                  e.preventDefault();
                  onNavigate('oauth-pools');
                }}
                title="OAuth connections require re-authentication"
                className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-red-50 text-red-700 border border-red-200 dark:bg-red-950/60 dark:text-red-300 dark:border-red-800 hover:border-red-400 transition-colors"
              >
                <ShieldAlert className="w-3.5 h-3.5" />
                <span>{status?.oauth_needs_reauth} OAuth needs reauth</span>
              </a>
            )}

            <span
              className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium border ${healthColor}`}
            >
              <span
                className={`w-1.5 h-1.5 rounded-full ${
                  healthText === 'healthy'
                    ? 'bg-emerald-500'
                    : healthText === 'unauthorized'
                      ? 'bg-red-500'
                      : 'bg-amber-500'
                }`}
              />
              {healthText}
            </span>

            <button
              onClick={onOpenToken}
              title="Access Token"
              className="inline-flex items-center gap-1.5 px-2 sm:px-3 py-1.5 rounded-lg text-xs font-medium border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-800 hover:border-[#1155CB] transition-colors"
            >
              <Lock className="w-3.5 h-3.5 text-slate-500" />
              <span className="hidden sm:inline">Access Token</span>
            </button>

            <button
              onClick={onToggleDark}
              className="p-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-800 text-slate-600 dark:text-slate-300 hover:border-[#1155CB]"
              title="Toggle theme"
            >
              {darkMode ? <Sun className="w-4 h-4" /> : <Moon className="w-4 h-4" />}
            </button>
          </div>
        </header>

        <main className="flex-1 w-full min-w-0 p-4 sm:p-6 2xl:px-8 pb-24 space-y-5">
          {authError && (
            <div className="p-3.5 rounded-xl bg-red-50 dark:bg-red-950/50 border border-red-200 dark:border-red-800/80 flex items-center justify-between gap-4 text-sm text-red-700 dark:text-red-300">
              <div className="flex items-center gap-2.5">
                <ShieldAlert className="w-4 h-4 shrink-0" />
                <span>
                  Master access token required or rejected (401). Set your token to view live
                  analytics and manage configuration.
                </span>
              </div>
              <button
                onClick={onOpenToken}
                className="px-3 py-1 rounded-lg bg-red-600 text-white text-xs font-medium hover:bg-red-700 shrink-0"
              >
                Set Token
              </button>
            </div>
          )}

          {status &&
            status.endpoints.admin.enabled &&
            !status.endpoints.master_access_token_enabled && (
              <div className="p-3 rounded-xl bg-amber-50 dark:bg-amber-950/40 border border-amber-200 dark:border-amber-800/80 text-xs text-amber-800 dark:text-amber-200 flex items-center gap-2">
                <ShieldAlert className="w-4 h-4 shrink-0" />
                <span>
                  Admin API is enabled without a Master Access Token guard. Enable{' '}
                  <code className="font-mono">[master_access_token]</code> in Settings before
                  exposing to untrusted networks.
                </span>
              </div>
            )}

          {children}
        </main>
      </div>

      {/* Bottom Sticky Save & Reload Bar */}
      {dirty && (
        <div className="fixed bottom-0 left-0 right-0 z-40 bg-white/95 dark:bg-[#111827]/95 backdrop-blur border-t border-slate-200 dark:border-slate-800 px-4 sm:px-6 py-3 flex items-center justify-between gap-4 shadow-lg">
          <div className="text-sm min-w-0">
            <span className="font-semibold text-slate-900 dark:text-white">Unsaved changes</span>
            <span className="hidden md:inline ml-2 text-xs text-slate-500 dark:text-slate-400">
              Applies in-place with zero downtime (restarts listener only if host/port changes).
            </span>
          </div>
          <div className="flex items-center gap-2.5 shrink-0">
            <button
              onClick={onDiscard}
              disabled={saving}
              className="inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg text-xs font-medium border border-slate-300 dark:border-slate-700 hover:bg-slate-100 dark:hover:bg-slate-800 disabled:opacity-50"
            >
              <RotateCcw className="w-3.5 h-3.5" />
              Discard
            </button>
            <button
              onClick={onSave}
              disabled={saving}
              className="inline-flex items-center gap-1.5 px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white shadow-sm disabled:opacity-50"
            >
              <Save className="w-3.5 h-3.5" />
              Review changes
            </button>
          </div>
        </div>
      )}

      {/* Toast */}
      {toastMessage && (
        <div className="fixed right-4 left-4 sm:left-auto sm:right-5 bottom-20 z-50 bg-slate-900 dark:bg-slate-800 text-white text-xs px-4 py-2.5 rounded-lg shadow-xl border border-slate-700 flex items-center gap-3 max-w-md">
          <span>{toastMessage}</span>
          <button onClick={onClearToast} className="text-slate-400 hover:text-white">
            <X className="w-3.5 h-3.5" />
          </button>
        </div>
      )}

      <QuickJumpModal
        open={quickJumpOpen}
        items={quickJumpItems}
        onClose={() => setQuickJumpOpen(false)}
        onSelect={(tab, query, opts) => {
          onNavigate(tab, query, opts);
          setMobileOpen(false);
        }}
      />
    </div>
  );
}
