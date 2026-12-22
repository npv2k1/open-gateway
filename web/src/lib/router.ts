import { useCallback, useEffect, useRef, useState } from 'react';
import { getBasePath } from './api';

export type GatewayTab = 'overview' | 'providers' | 'combos' | 'playground' | 'logs' | 'captures';

export const GATEWAY_TABS: GatewayTab[] = ['overview', 'providers', 'combos', 'playground', 'logs', 'captures'];

export type NavTab =
  | 'overview'
  | 'gateway'
  | 'virtual-keys'
  | 'key-pools'
  | 'oauth-pools'
  | 'playground'
  | 'compute-hosts'
  | 'doctor'
  | 'usage'
  | 'agents'
  | 'response-cache'
  | 'captures'
  | 'combo-slo'
  | 'forecast'
  | 'flow-graph'
  | 'live-flow'
  | 'alerts'
  | 'mcp'
  | 'sandbox-providers'
  | 'sandboxes'
  | 'sandbox-playground'
  | 'routes'
  | 'plugins'
  | 'settings'
  | 'config-history'
  | 'secrets'
  | 'raw';

export const TAB_PATHS: Record<NavTab, string> = {
  overview: '/',
  gateway: '/gateways',
  'virtual-keys': '/access/virtual-keys',
  'key-pools': '/access/key-pools',
  'oauth-pools': '/access/oauth-pools',
  playground: '/playground',
  'compute-hosts': '/observe/compute-hosts',
  doctor: '/observe/doctor',
  usage: '/observe/usage',
  agents: '/observe/agents',
  'response-cache': '/observe/cache',
  captures: '/observe/captures',
  'combo-slo': '/observe/slo',
  forecast: '/observe/forecast',
  'flow-graph': '/observe/flow',
  'live-flow': '/observe/live',
  alerts: '/observe/alerts',
  mcp: '/mcp',
  'sandbox-providers': '/sandbox/providers',
  sandboxes: '/sandbox/instances',
  'sandbox-playground': '/sandbox/playground',
  routes: '/api/routes',
  plugins: '/api/plugins',
  settings: '/config/settings',
  'config-history': '/config/history',
  secrets: '/config/secrets',
  raw: '/config/raw',
};

const PATH_TO_TAB: Record<string, NavTab> = Object.fromEntries(
  (Object.entries(TAB_PATHS) as [NavTab, string][])
    .filter(([tab]) => tab !== 'gateway')
    .map(([tab, path]) => [path, tab]),
) as Record<string, NavTab>;

interface LegacyAliasTarget {
  tab: NavTab;
  gatewayId?: string;
  gatewayTab?: GatewayTab;
  query?: Record<string, string>;
}

const LEGACY_PATH_ALIASES: Record<string, LegacyAliasTarget> = {
  '/llm/providers': { tab: 'gateway', gatewayId: 'llm', gatewayTab: 'providers' },
  '/llm/models': { tab: 'gateway', gatewayId: 'llm', gatewayTab: 'combos' },
  '/llm/tasks': { tab: 'gateway' },
  '/llm/auto-routing': {
    tab: 'gateway',
    gatewayId: 'llm',
    gatewayTab: 'combos',
    query: { strategy: 'auto' },
  },
  '/providers': { tab: 'gateway', gatewayId: 'llm', gatewayTab: 'providers' },
  '/models': { tab: 'gateway', gatewayId: 'llm', gatewayTab: 'combos' },
  '/tasks': { tab: 'gateway' },
  '/auto-routing': {
    tab: 'gateway',
    gatewayId: 'llm',
    gatewayTab: 'combos',
    query: { strategy: 'auto' },
  },
  '/virtual-keys': { tab: 'virtual-keys' },
  '/key-pools': { tab: 'key-pools' },
  '/oauth-pools': { tab: 'oauth-pools' },
  '/simulator': { tab: 'playground', query: { tab: 'simulate' } },
  '/route-preview': { tab: 'playground', query: { tab: 'route-preview' } },
  '/doctor': { tab: 'doctor' },
  '/usage': { tab: 'usage' },
  '/agents': { tab: 'agents' },
  '/combo-slo': { tab: 'combo-slo' },
  '/forecast': { tab: 'forecast' },
  '/flow-graph': { tab: 'flow-graph' },
  '/alerts': { tab: 'alerts' },
  '/sandbox-providers': { tab: 'sandbox-providers' },
  '/sandboxes': { tab: 'sandboxes' },
  '/sandbox-playground': { tab: 'sandbox-playground' },
  '/routes': { tab: 'routes' },
  '/plugins': { tab: 'plugins' },
  '/settings': { tab: 'settings' },
  '/raw': { tab: 'raw' },
};

export interface ParsedRoute {
  tab: NavTab;
  gatewayId?: string;
  gatewayTab?: GatewayTab;
  captureId?: string;
  oauthPoolId?: string;
  query: Record<string, string>;
  canonical: boolean;
}

export function normalizeBase(base: string): string {
  return base.replace(/\/+$/, '');
}

export function stripBasePath(pathname: string, base: string): string {
  const normBase = normalizeBase(base);
  let rel = pathname || '/';
  if (normBase) {
    if (rel === normBase) {
      rel = '/';
    } else if (rel.startsWith(normBase + '/')) {
      rel = rel.slice(normBase.length) || '/';
    }
  }
  if (!rel.startsWith('/')) rel = '/' + rel;
  if (rel.length > 1) {
    rel = rel.replace(/\/+$/, '') || '/';
  }
  return rel;
}

export function buildHref(
  tab: NavTab,
  query?: Record<string, string | null | undefined>,
  base = getBasePath(),
  gateway?: { id?: string; tab?: GatewayTab; captureId?: string; oauthPoolId?: string },
): string {
  const normBase = normalizeBase(base);
  let rel = TAB_PATHS[tab];
  if (tab === 'gateway' && gateway?.id) {
    const gTab = gateway.tab || 'overview';
    rel = `/gateways/${encodeURIComponent(gateway.id)}/${gTab}`;
  } else if (tab === 'captures' && gateway?.captureId) {
    rel = `/observe/captures/${encodeURIComponent(gateway.captureId)}`;
  } else if (tab === 'oauth-pools' && gateway?.oauthPoolId) {
    rel = `/access/oauth-pools/${encodeURIComponent(gateway.oauthPoolId)}`;
  }
  const path = rel === '/' ? `${normBase}/` : `${normBase}${rel}`;
  if (!query) return path;

  const params = new URLSearchParams();
  for (const [k, v] of Object.entries(query)) {
    if (v !== null && v !== undefined && v !== '') {
      params.set(k, v);
    }
  }
  const qs = params.toString();
  return qs ? `${path}?${qs}` : path;
}

export function buildCaptureDetailHref(
  captureId: string,
  query?: Record<string, string | null | undefined>,
  base = getBasePath(),
): string {
  return buildHref('captures', query, base, { captureId });
}

export function buildGatewayHref(
  gatewayId: string,
  gatewayTab: GatewayTab = 'overview',
  query?: Record<string, string | null | undefined>,
  base = getBasePath(),
): string {
  return buildHref('gateway', query, base, { id: gatewayId, tab: gatewayTab });
}

export function buildOAuthPoolHref(
  poolId: string,
  query?: Record<string, string | null | undefined>,
  base = getBasePath(),
): string {
  return buildHref('oauth-pools', query, base, { oauthPoolId: poolId });
}

export function parseRoute(
  pathname: string,
  search: string,
  base = getBasePath(),
): ParsedRoute {
  const normBase = normalizeBase(base);
  let rawRel = pathname || '/';
  if (normBase) {
    if (rawRel === normBase) {
      rawRel = '/';
    } else if (rawRel.startsWith(normBase + '/')) {
      rawRel = rawRel.slice(normBase.length) || '/';
    }
  }
  if (!rawRel.startsWith('/')) rawRel = '/' + rawRel;

  const hadTrailingSlashOnSubpath = rawRel.length > 1 && rawRel.endsWith('/');
  const rel = stripBasePath(pathname, base);

  const params = new URLSearchParams(search.startsWith('?') ? search.slice(1) : search);
  const parsedParams: Record<string, string> = {};
  params.forEach((value, key) => {
    if (value !== '') {
      parsedParams[key] = value;
    }
  });

  if (rel === '/gateways') {
    return {
      tab: 'gateway',
      gatewayTab: 'overview',
      query: parsedParams,
      canonical: !hadTrailingSlashOnSubpath && !(normBase && pathname === normBase),
    };
  }

  if (rel.startsWith('/gateways/')) {
    const parts = rel.slice('/gateways/'.length).split('/').filter(Boolean);
    if (parts.length >= 1) {
      let gatewayId = parts[0];
      try {
        gatewayId = decodeURIComponent(parts[0]);
      } catch {
        // Keep raw segment if invalid percent encoding
      }
      const rawTab = parts[1] as GatewayTab | undefined;
      const validTab = rawTab && GATEWAY_TABS.includes(rawTab) ? rawTab : 'overview';
      const canonical =
        parts.length === 2 &&
        rawTab !== undefined &&
        GATEWAY_TABS.includes(rawTab) &&
        !hadTrailingSlashOnSubpath &&
        !(normBase && pathname === normBase);
      return {
        tab: 'gateway',
        gatewayId,
        gatewayTab: validTab,
        query: parsedParams,
        canonical,
      };
    }
  }

  if (rel.startsWith('/access/oauth-pools/')) {
    const rest = rel.slice('/access/oauth-pools/'.length);
    if (rest && !rest.includes('/')) {
      let oauthPoolId = rest;
      try {
        oauthPoolId = decodeURIComponent(rest);
      } catch {
        // Keep raw segment if invalid percent encoding
      }
      return {
        tab: 'oauth-pools',
        oauthPoolId,
        query: parsedParams,
        canonical: !hadTrailingSlashOnSubpath && !(normBase && pathname === normBase),
      };
    }
  }

  if (rel.startsWith('/observe/captures/')) {
    const rest = rel.slice('/observe/captures/'.length);
    if (rest && !rest.includes('/')) {
      let captureId = rest;
      try {
        captureId = decodeURIComponent(rest);
      } catch {
        // Keep raw segment if invalid percent encoding
      }
      return {
        tab: 'captures',
        captureId,
        query: parsedParams,
        canonical: !hadTrailingSlashOnSubpath && !(normBase && pathname === normBase),
      };
    }
  }

  const matchedTab = PATH_TO_TAB[rel];
  const legacyMatch = !matchedTab ? LEGACY_PATH_ALIASES[rel] : undefined;

  if (!matchedTab && !legacyMatch) {
    return { tab: 'overview', query: {}, canonical: false };
  }

  const query: Record<string, string> = { ...(legacyMatch?.query || {}), ...parsedParams };

  if (legacyMatch) {
    return {
      tab: legacyMatch.tab,
      gatewayId: legacyMatch.gatewayId,
      gatewayTab: legacyMatch.gatewayTab,
      query,
      canonical: false,
    };
  }

  return {
    tab: matchedTab,
    query,
    canonical: !hadTrailingSlashOnSubpath && !(normBase && pathname === normBase),
  };
}

export function isModifiedEvent(e: {
  metaKey: boolean;
  ctrlKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
  button: number;
}): boolean {
  return e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0;
}

export function mergeQuery(
  current: Record<string, string>,
  patch: Record<string, string | null | undefined>,
): Record<string, string> {
  const nextQuery: Record<string, string> = { ...current };
  for (const [k, v] of Object.entries(patch)) {
    if (v === null || v === undefined || v === '') {
      delete nextQuery[k];
    } else {
      nextQuery[k] = v;
    }
  }
  return nextQuery;
}

export interface EditHistoryState {
  editPushed?: boolean;
}

export type CloseEditAction = 'back' | 'replace';

export function resolveCloseEditAction(historyState: unknown): CloseEditAction {
  return (historyState as EditHistoryState | null | undefined)?.editPushed === true
    ? 'back'
    : 'replace';
}

export type PlayMode = 'chat' | 'embeddings' | 'jev' | 'compare';

export function playModeFromQuery(raw?: string): PlayMode {
  if (raw === 'embeddings') return 'embeddings';
  if (raw === 'decision' || raw === 'jev') return 'jev';
  if (raw === 'compare') return 'compare';
  return 'chat';
}

export function playModeToQuery(tab: PlayMode): string | null {
  if (tab === 'embeddings') return 'embeddings';
  if (tab === 'jev') return 'decision';
  if (tab === 'compare') return 'compare';
  return null;
}

export const leaveEvent = 'open-gateway:before-navigate';

function allowNavigation(resume: () => void) {
  return window.dispatchEvent(new CustomEvent(leaveEvent, { cancelable: true, detail: resume }));
}

export function useRouter() {
  const [route, setRoute] = useState<ParsedRoute>(() =>
    parseRoute(window.location.pathname, window.location.search),
  );
  const routeRef = useRef<ParsedRoute>(route);

  useEffect(() => {
    const current = parseRoute(window.location.pathname, window.location.search);
    if (!current.canonical) {
      const targetUrl = buildHref(current.tab, current.query, getBasePath(), {
        id: current.gatewayId,
        tab: current.gatewayTab,
        captureId: current.captureId,
        oauthPoolId: current.oauthPoolId,
      });
      window.history.replaceState(window.history.state, '', targetUrl);
      const normalized: ParsedRoute = { ...current, canonical: true };
      routeRef.current = normalized;
      setRoute(normalized);
    }
  }, []);

  useEffect(() => {
    let replayingBack = false;
    const onPopState = () => {
      // Restore the editor URL while the dialog is open. Replay only the approved Back.
      const resume = () => {
        replayingBack = true;
        window.history.back();
      };
      if (!replayingBack && !allowNavigation(resume)) {
        const prev = routeRef.current;
        const url = buildHref(prev.tab, prev.query, getBasePath(), {
          id: prev.gatewayId, tab: prev.gatewayTab, captureId: prev.captureId, oauthPoolId: prev.oauthPoolId,
        });
        window.history.pushState(prev.query.edit ? { editPushed: true } : null, '', url);
        return;
      }
      replayingBack = false;
      const next = parseRoute(window.location.pathname, window.location.search);
      routeRef.current = next;
      setRoute(next);
    };
    window.addEventListener('popstate', onPopState);
    return () => window.removeEventListener('popstate', onPopState);
  }, []);

  const navigate = useCallback(
    (
      tab: NavTab,
      query?: Record<string, string | null | undefined>,
      opts?: {
        replace?: boolean;
        gatewayId?: string;
        gatewayTab?: GatewayTab;
        captureId?: string;
        oauthPoolId?: string;
      },
    ) => {
      const targetUrl = buildHref(tab, query, getBasePath(), {
        id: opts?.gatewayId,
        tab: opts?.gatewayTab,
        captureId: opts?.captureId,
        oauthPoolId: opts?.oauthPoolId,
      });
      const currentUrl = window.location.pathname + window.location.search;
      const commit = () => {
        if (targetUrl !== currentUrl) {
          if (opts?.replace) {
            window.history.replaceState(null, '', targetUrl);
          } else {
            window.history.pushState(null, '', targetUrl);
          }
        }
        const nextQuery = mergeQuery({}, query || {});
        const nextRoute: ParsedRoute = {
          tab,
          gatewayId: opts?.gatewayId,
          gatewayTab: opts?.gatewayTab,
          captureId: opts?.captureId,
          oauthPoolId: opts?.oauthPoolId,
          query: nextQuery,
          canonical: true,
        };
        routeRef.current = nextRoute;
        setRoute(nextRoute);
      };
      if (targetUrl === currentUrl || allowNavigation(commit)) commit();
    },
    [],
  );

  const navigateGateway = useCallback(
    (
      gatewayId: string,
      gatewayTab: GatewayTab = 'overview',
      query?: Record<string, string | null | undefined>,
      opts?: { replace?: boolean },
    ) => {
      navigate('gateway', query, {
        replace: opts?.replace,
        gatewayId,
        gatewayTab,
      });
    },
    [navigate],
  );

  const updateQuery = useCallback(
    (
      patch: Record<string, string | null | undefined>,
      opts?: { replace?: boolean; state?: unknown },
    ) => {
      const prev = routeRef.current;
      const nextQuery = mergeQuery(prev.query, patch);
      const targetUrl = buildHref(prev.tab, nextQuery, getBasePath(), {
        id: prev.gatewayId,
        tab: prev.gatewayTab,
        captureId: prev.captureId,
        oauthPoolId: prev.oauthPoolId,
      });
      const currentUrl = window.location.pathname + window.location.search;
      const nextState =
        opts?.state !== undefined ? opts.state : nextQuery.edit ? window.history.state : null;
      if (targetUrl !== currentUrl) {
        if (opts?.replace ?? true) {
          window.history.replaceState(nextState, '', targetUrl);
        } else {
          window.history.pushState(nextState, '', targetUrl);
        }
      }
      const nextRoute: ParsedRoute = {
        tab: prev.tab,
        gatewayId: prev.gatewayId,
        gatewayTab: prev.gatewayTab,
        captureId: prev.captureId,
        query: nextQuery,
        canonical: true,
      };
      routeRef.current = nextRoute;
      setRoute(nextRoute);
    },
    [],
  );

  const openEdit = useCallback(
    (id: string) => {
      if (routeRef.current.query.edit) {
        updateQuery({ edit: id }, { replace: true });
      } else {
        updateQuery(
          { edit: id },
          { replace: false, state: { editPushed: true } satisfies EditHistoryState },
        );
      }
    },
    [updateQuery],
  );

  const closeEdit = useCallback(() => {
    if (!routeRef.current.query.edit) return;
    if (resolveCloseEditAction(window.history.state) === 'back') {
      window.history.back();
    } else {
      updateQuery({ edit: null }, { replace: true, state: null });
    }
  }, [updateQuery]);

  return { route, navigate, navigateGateway, updateQuery, openEdit, closeEdit };
}
