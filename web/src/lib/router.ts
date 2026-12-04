import { useCallback, useEffect, useState } from 'react';
import { getBasePath } from './api';

export type NavTab =
  | 'overview'
  | 'providers'
  | 'models'
  | 'auto-routing'
  | 'virtual-keys'
  | 'simulator'
  | 'route-preview'
  | 'playground'
  | 'sandboxes'
  | 'sandbox-playground'
  | 'sandbox-providers'
  | 'mcp'
  | 'tasks'
  | 'usage'
  | 'flow-graph'
  | 'combo-slo'
  | 'plugins'
  | 'routes'
  | 'key-pools'
  | 'settings'
  | 'raw';

export const TAB_PATHS: Record<NavTab, string> = {
  overview: '/',
  providers: '/providers',
  models: '/models',
  'auto-routing': '/auto-routing',
  'virtual-keys': '/virtual-keys',
  playground: '/playground',
  simulator: '/simulator',
  'route-preview': '/route-preview',
  mcp: '/mcp',
  tasks: '/tasks',
  usage: '/usage',
  'flow-graph': '/flow-graph',
  'combo-slo': '/combo-slo',
  'sandbox-providers': '/sandbox-providers',
  sandboxes: '/sandboxes',
  'sandbox-playground': '/sandbox-playground',
  routes: '/routes',
  plugins: '/plugins',
  'key-pools': '/key-pools',
  settings: '/settings',
  raw: '/raw',
};

const PATH_TO_TAB: Record<string, NavTab> = Object.fromEntries(
  (Object.entries(TAB_PATHS) as [NavTab, string][]).map(([tab, path]) => [path, tab]),
) as Record<string, NavTab>;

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

  if (!matchedTab) {
    return { tab: 'overview', query: {}, canonical: false };
  }

  const query: Record<string, string> = {};
  const params = new URLSearchParams(search.startsWith('?') ? search.slice(1) : search);
  params.forEach((value, key) => {
    if (value !== '') {
      query[key] = value;
    }
  });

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

export function useRouter() {
  const [route, setRoute] = useState<ParsedRoute>(() =>
    parseRoute(window.location.pathname, window.location.search),
  );

  useEffect(() => {
    const current = parseRoute(window.location.pathname, window.location.search);
    if (!current.canonical) {
      const targetUrl = buildHref(current.tab, current.query);
      window.history.replaceState(null, '', targetUrl);
    }
  }, []);

  useEffect(() => {
    const onPopState = () => {
      setRoute(parseRoute(window.location.pathname, window.location.search));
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
      const nextQuery: Record<string, string> = {};
      if (query) {
        for (const [k, v] of Object.entries(query)) {
          if (v !== null && v !== undefined && v !== '') {
            nextQuery[k] = v;
          }
        }
      }
      setRoute({ tab, query: nextQuery, canonical: true });
    },
    [],
  );

  const updateQuery = useCallback(
    (
      patch: Record<string, string | null | undefined>,
      opts?: { replace?: boolean },
    ) => {
      setRoute((prev) => {
        const nextQuery: Record<string, string> = { ...prev.query };
        for (const [k, v] of Object.entries(patch)) {
          if (v === null || v === undefined || v === '') {
            delete nextQuery[k];
          } else {
            nextQuery[k] = v;
          }
        }
        const targetUrl = buildHref(prev.tab, nextQuery);
        const currentUrl = window.location.pathname + window.location.search;
        if (targetUrl !== currentUrl) {
          if (opts?.replace ?? true) {
            window.history.replaceState(null, '', targetUrl);
          } else {
            window.history.pushState(null, '', targetUrl);
          }
        }
        return { tab: prev.tab, query: nextQuery, canonical: true };
      });
    },
    [],
  );

  return { route, navigate, updateQuery };
}
