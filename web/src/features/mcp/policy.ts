import type { McpServerConfig } from '../../types';

export function isToolAllowedInDraft(origName: string, srv?: McpServerConfig): boolean {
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
