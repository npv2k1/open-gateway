import { useCallback, useEffect, useRef, useState } from 'react';
import { getBasePath } from './api';

export type NavTab =
  | 'overview'
  | 'providers'
  | 'models'
  | 'auto-routing'
  | 'tasks'
  | 'virtual-keys'
  | 'key-pools'
  | 'playground'
  | 'usage'
  | 'combo-slo'
  | 'flow-graph'
  | 'mcp'
  | 'sandbox-providers'
  | 'sandboxes'
  | 'sandbox-playground'
  | 'routes'
  | 'plugins'
  | 'settings'
  | 'raw';

export const TAB_PATHS: Record<NavTab, string> = {
  overview: '/',
  providers: '/llm/providers',
  models: '/llm/models',
  'auto-routing': '/llm/auto-routing',
  tasks: '/llm/tasks',
  'virtual-keys': '/access/virtual-keys',
  'key-pools': '/access/key-pools',
  playground: '/playground',
  usage: '/observe/usage',
  'combo-slo': '/observe/slo',
  'flow-graph': '/observe/flow',
  mcp: '/mcp',
  'sandbox-providers': '/sandbox/providers',
  sandboxes: '/sandbox/instances',
  'sandbox-playground': '/sandbox/playground',
  routes: '/api/routes',
  plugins: '/api/plugins',
  settings: '/config/settings',
  raw: '/config/raw',
};

const PATH_TO_TAB: Record<string, NavTab> = Object.fromEntries(
  (Object.entries(TAB_PATHS) as [NavTab, string][]).map(([tab, path]) => [path, tab]),
) as Record<string, NavTab>;

const LEGACY_PATH_ALIASES: Record<string, { tab: NavTab; query?: Record<string, string> }> = {
  '/providers': { tab: 'providers' },
  '/models': { tab: 'models' },
  '/auto-routing': { tab: 'auto-routing' },
  '/tasks': { tab: 'tasks' },
  '/virtual-keys': { tab: 'virtual-keys' },
  '/key-pools': { tab: 'key-pools' },
  '/simulator': { tab: 'playground', query: { tab: 'simulate' } },
  '/route-preview': { tab: 'playground', query: { tab: 'route-preview' } },
  '/usage': { tab: 'usage' },
  '/combo-slo': { tab: 'combo-slo' },
  '/flow-graph': { tab: 'flow-graph' },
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
): string {
  const normBase = normalizeBase(base);
  const rel = TAB_PATHS[tab];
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
  const matchedTab = PATH_TO_TAB[rel];
  const legacyMatch = !matchedTab ? LEGACY_PATH_ALIASES[rel] : undefined;

  if (!matchedTab && !legacyMatch) {
    return { tab: 'overview', query: {}, canonical: false };
  }

  const query: Record<string, string> = { ...(legacyMatch?.query || {}) };
  const params = new URLSearchParams(search.startsWith('?') ? search.slice(1) : search);
  params.forEach((value, key) => {
    if (value !== '') {
      query[key] = value;
    }
  });

  if (legacyMatch) {
    return { tab: legacyMatch.tab, query, canonical: false };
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

export function useRouter() {
  const [route, setRoute] = useState<ParsedRoute>(() =>
    parseRoute(window.location.pathname, window.location.search),
  );
  const routeRef = useRef<ParsedRoute>(route);

  useEffect(() => {
    const current = parseRoute(window.location.pathname, window.location.search);
    if (!current.canonical) {
      const targetUrl = buildHref(current.tab, current.query);
      window.history.replaceState(window.history.state, '', targetUrl);
      const normalized: ParsedRoute = { ...current, canonical: true };
      routeRef.current = normalized;
      setRoute(normalized);
    }
  }, []);

  useEffect(() => {
    const onPopState = () => {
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
      opts?: { replace?: boolean },
    ) => {
      const targetUrl = buildHref(tab, query);
      const currentUrl = window.location.pathname + window.location.search;
      if (targetUrl !== currentUrl) {
        if (opts?.replace) {
          window.history.replaceState(null, '', targetUrl);
        } else {
          window.history.pushState(null, '', targetUrl);
        }
      }
      const nextQuery = mergeQuery({}, query || {});
      const nextRoute: ParsedRoute = { tab, query: nextQuery, canonical: true };
      routeRef.current = nextRoute;
      setRoute(nextRoute);
    },
    [],
  );

  const updateQuery = useCallback(
    (
      patch: Record<string, string | null | undefined>,
      opts?: { replace?: boolean; state?: unknown },
    ) => {
      const prev = routeRef.current;
      const nextQuery = mergeQuery(prev.query, patch);
      const targetUrl = buildHref(prev.tab, nextQuery);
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
      const nextRoute: ParsedRoute = { tab: prev.tab, query: nextQuery, canonical: true };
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
        updateQuery({ edit: id }, { replace: false, state: { editPushed: true } satisfies EditHistoryState });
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

  return { route, navigate, updateQuery, openEdit, closeEdit };
}
