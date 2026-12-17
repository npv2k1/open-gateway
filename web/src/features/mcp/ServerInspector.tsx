import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { CheckCircle2, XCircle, Play, ToggleRight, ToggleLeft, RefreshCw } from 'lucide-react';
import { Drawer } from '../../components/Drawer';
import { Badge } from '../../components/Badges';
import { api } from '../../lib/api';
import type { AggregatedToolInfo, McpServerConfig, McpOAuthProbeResult } from '../../types';
import { isToolAllowedInDraft } from './policy';

export function ServerInspector({
  name: inspectServerName,
  server,
  onClose,
  toggleServerTool,
  setServerToolsBulk,
  createDiscoveryOAuthPool,
  setSelectedTool,
}: {
  name: string;
  server: McpServerConfig;
  onClose: () => void;
  toggleServerTool: (server: string, tool: string, enabled: boolean) => void;
  setServerToolsBulk: (server: string, tools: string[], enabled: boolean) => void;
  createDiscoveryOAuthPool: (probe: McpOAuthProbeResult, url: string, server: string) => void;
  setSelectedTool: (tool: AggregatedToolInfo) => void;
}) {
  const [expandedSchemas, setExpandedSchemas] = useState<Record<string, boolean>>({});
  const {
    data: inspectResult,
    error,
    isFetching: inspecting,
    refetch,
  } = useQuery({
    queryKey: ['mcp-inspection', inspectServerName],
    queryFn: ({ signal }) => api.inspectMcpServer(inspectServerName, server, signal),
    retry: false,
    gcTime: 0,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
  return (
    <Drawer
      open={!!inspectServerName}
      width="max-w-3xl"
      title={inspectServerName ? `MCP Server Inspector: ${inspectServerName}` : ''}
      subtitle={
        inspectServerName ? `URL: ${server?.url || ''} — toggle tools or run live tests` : ''
      }
      onClose={onClose}
      footer={
        <>
          <button
            type="button"
            onClick={() => void refetch()}
            disabled={inspecting}
            className="mr-auto inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${inspecting ? 'animate-spin' : ''}`} />
            Re-Inspect Live
          </button>
          <button
            onClick={onClose}
            className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
          >
            Done
          </button>
        </>
      }
    >
      {error && (
        <p role="alert" className="text-sm text-red-600 dark:text-red-400">
          {error.message}
        </p>
      )}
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
                  Server requires OAuth 2.1 (
                  {inspectResult.oauth_discovery.supports_dcr
                    ? 'supports Dynamic Client Registration'
                    : 'needs a Client ID'}
                  )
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
                  const enabled = isToolAllowedInDraft(t.original_name, server);
                  const sKey = `insp:${t.server}:${t.original_name}`;
                  const open = !!expandedSchemas[sKey];
                  return (
                    <div key={t.original_name} className="p-3 space-y-2">
                      <div className="flex flex-wrap items-center justify-between gap-3">
                        <div className="flex items-start gap-2.5 min-w-0">
                          <button
                            type="button"
                            onClick={() =>
                              toggleServerTool(inspectServerName, t.original_name, !enabled)
                            }
                            aria-label={'Enable ' + t.original_name}
                            aria-pressed={enabled}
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
                            aria-expanded={open}
                            onClick={() => setExpandedSchemas((p) => ({ ...p, [sKey]: !p[sKey] }))}
                            className="px-2 py-1 rounded border border-slate-200 dark:border-slate-700"
                          >
                            Schema
                          </button>
                          <button
                            type="button"
                            onClick={() => setSelectedTool(t)}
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
                  <div className="p-4 text-center text-slate-400">Server reported 0 tools.</div>
                )}
              </div>
            </div>
          )}
        </div>
      ) : null}
    </Drawer>
  );
}
