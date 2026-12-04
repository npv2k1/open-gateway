import { useCallback, useEffect, useMemo, useState, type ComponentType } from 'react';
import {
  Background,
  BackgroundVariant,
  Controls,
  Handle,
  MiniMap,
  Position,
  ReactFlow,
  type NodeProps,
} from '@xyflow/react';
import '@xyflow/react/dist/style.css';
import {
  ArrowLeft,
  Bot,
  Box,
  CircleCheck,
  CircleX,
  Cpu,
  Globe,
  Layers,
  Network,
  Plug,
  RefreshCw,
  Send,
  Split,
  User,
  Workflow,
} from 'lucide-react';
import { api } from '../lib/api';
import {
  buildAttemptGraph,
  buildTopologyGraph,
  buildTrafficGraph,
  type FlowEdge,
  type FlowGraph,
  type FlowHealth,
  type FlowNode,
  type FlowNodeKind,
} from '../lib/flowGraph';
import type { GatewayConfig, TargetHealthSnapshot, UiStatus, UsageLogRow } from '../types';

type Mode = 'topology' | 'traffic' | 'request';

const KIND_ICON: Record<FlowNodeKind, ComponentType<{ className?: string }>> = {
  client: User,
  endpoint: Globe,
  router: Split,
  model: Layers,
  provider: Cpu,
  mcp: Plug,
  pipeline: Workflow,
  route: Network,
  upstream: Box,
  request: Send,
  attempt: Bot,
  result: CircleCheck,
};

const HEALTH_RING: Record<FlowHealth, string> = {
  ok: 'border-l-green-600',
  warn: 'border-l-amber-500',
  error: 'border-l-red-600',
  disabled: 'border-l-slate-300 opacity-60',
  neutral: 'border-l-[#1155CB]',
};

function GatewayNode({ data, selected }: NodeProps<FlowNode>) {
  const Icon = data.kind === 'result' && data.health === 'error' ? CircleX : KIND_ICON[data.kind];
  return (
    <div
      className={`w-[240px] rounded-lg border border-l-4 bg-white px-3 py-2 text-left shadow-sm dark:bg-slate-900 ${
        HEALTH_RING[data.health]
      } ${selected ? 'border-[#1155CB] ring-2 ring-[#1155CB]/30' : 'border-slate-200 dark:border-slate-700'}`}
    >
      <Handle type="target" position={Position.Left} className="!h-2 !w-2 !bg-slate-400" />
      <div className="flex items-center gap-2">
        <Icon className="h-4 w-4 shrink-0 text-slate-500" />
        <span className="truncate font-mono text-xs font-semibold text-slate-800 dark:text-slate-100" title={data.title}>
          {data.title}
        </span>
      </div>
      {data.subtitle && (
        <div className="mt-0.5 truncate text-[11px] text-slate-500" title={data.subtitle}>
          {data.subtitle}
        </div>
      )}
      {!!data.stats?.length && (
        <div className="mt-1 flex flex-wrap gap-1">
          {data.stats.map((s, i) => (
            <span key={i} className="rounded bg-slate-100 px-1.5 py-px text-[10px] text-slate-600 dark:bg-slate-800 dark:text-slate-300">
              {s}
            </span>
          ))}
        </div>
      )}
      <Handle type="source" position={Position.Right} className="!h-2 !w-2 !bg-slate-400" />
    </div>
  );
}

const nodeTypes = { gw: GatewayNode };

type Selection = { kind: 'node'; title: string; details: [string, string][] } | null;

function GraphCanvas({
  graph,
  darkMode,
  onSelect,
}: {
  graph: FlowGraph;
  darkMode: boolean;
  onSelect: (s: Selection) => void;
}) {
  // Re-key on graph identity so fitView applies to freshly built graphs.
  const key = useMemo(() => graph.nodes.map((n) => n.id).join('|'), [graph]);
  return (
    <ReactFlow<FlowNode, FlowEdge>
      key={key}
      nodes={graph.nodes}
      edges={graph.edges}
      nodeTypes={nodeTypes}
      forceColorMode={darkMode ? 'dark' : 'light'}
      fitView
      fitViewOptions={{ padding: 0.15 }}
      minZoom={0.1}
      nodesConnectable={false}
      edgesFocusable
      proOptions={{ hideAttribution: true }}
      onNodeClick={(_, n) => onSelect({ kind: 'node', title: n.data.title, details: n.data.details })}
      onEdgeClick={(_, e) =>
        onSelect({
          kind: 'node',
          title: `${graph.nodes.find((n) => n.id === e.source)?.data.title ?? e.source} → ${
            graph.nodes.find((n) => n.id === e.target)?.data.title ?? e.target
          }`,
          details: e.data?.details ?? [],
        })
      }
      onPaneClick={() => onSelect(null)}
    >
      <Background variant={BackgroundVariant.Dots} gap={18} size={1} />
      <Controls showInteractive={false} />
      {graph.nodes.length > 12 && (
        <MiniMap pannable zoomable style={{ width: 160, height: 100 }} className="!hidden md:!block" />
      )}
    </ReactFlow>
  );
}

const btn = (active: boolean) =>
  `px-3 py-1.5 text-xs font-medium rounded-md ${
    active ? 'bg-[#1155CB] text-white' : 'text-slate-600 hover:bg-slate-100 dark:text-slate-300 dark:hover:bg-slate-800'
  }`;

export function FlowGraphPage({
  draft,
  status,
  healthSnapshots,
}: {
  draft: GatewayConfig | null;
  status: UiStatus | null;
  healthSnapshots: TargetHealthSnapshot[];
}) {
  const [mode, setMode] = useState<Mode>('topology');
  const [gatewayFilter, setGatewayFilter] = useState<string>('all');
  const [selection, setSelection] = useState<Selection>(null);
  const [darkMode, setDarkMode] = useState(() => document.documentElement.classList.contains('dark'));

  // Traffic state
  const [limit, setLimit] = useState(200);
  const [errorsOnly, setErrorsOnly] = useState(false);
  const [rows, setRows] = useState<UsageLogRow[] | null>(null);
  const [trafficError, setTrafficError] = useState('');
  const [loadingTraffic, setLoadingTraffic] = useState(false);

  // Single-request state
  const [focused, setFocused] = useState<UsageLogRow | null>(null);
  const [attemptGraph, setAttemptGraph] = useState<FlowGraph | null>(null);
  const [attemptError, setAttemptError] = useState('');

  useEffect(() => {
    const obs = new MutationObserver(() => setDarkMode(document.documentElement.classList.contains('dark')));
    obs.observe(document.documentElement, { attributes: true, attributeFilter: ['class'] });
    return () => obs.disconnect();
  }, []);

  const loadTraffic = useCallback(async () => {
    setLoadingTraffic(true);
    setTrafficError('');
    try {
      const page = await api.getUsageLogs({ limit, offset: 0 });
      setRows(page.rows);
    } catch (e) {
      setTrafficError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoadingTraffic(false);
    }
  }, [limit]);

  useEffect(() => {
    if (mode === 'traffic' && status?.llm.enabled) loadTraffic();
  }, [mode, loadTraffic, status?.llm.enabled]);

  useEffect(() => {
    if (!focused) return;
    const controller = new AbortController();
    setAttemptGraph(null);
    setAttemptError('');
    api
      .getProviderAttempts(focused.request_id, controller.signal)
      .then(({ attempts }) => setAttemptGraph(buildAttemptGraph(focused, attempts)))
      .catch((e) => {
        if (controller.signal.aborted) return;
        setAttemptError(e instanceof Error ? e.message : String(e));
        // Still show the request → result flow without attempt detail.
        setAttemptGraph(buildAttemptGraph(focused, []));
      });
    return () => controller.abort();
  }, [focused]);

  // Topology is derived from the draft so unsaved edits are visualised before applying.
  const topology = useMemo(
    () => (draft ? buildTopologyGraph(draft, status, healthSnapshots, gatewayFilter) : null),
    // Status polls every 3s; only rebuild when the parts we read change.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [draft, healthSnapshots, gatewayFilter, status?.llm.usage_24h, status?.metrics.total_requests],
  );

  const visibleRows = useMemo(
    () => (rows ?? []).filter((r) => !errorsOnly || r.status_code >= 400),
    [rows, errorsOnly],
  );
  const traffic = useMemo(() => buildTrafficGraph(visibleRows), [visibleRows]);

  const openRequest = (r: UsageLogRow) => {
    setFocused(r);
    setSelection(null);
    setMode('request');
  };

  const graph: FlowGraph | null =
    mode === 'topology' ? topology : mode === 'traffic' ? (rows ? traffic : null) : attemptGraph;

  const switchMode = (m: Mode) => {
    setSelection(null);
    setMode(m);
  };

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div>
          <h1 className="text-xl font-semibold">Flow Graph</h1>
          <p className="text-sm text-slate-500">
            Visualise gateway endpoints, routing targets and live request flow. Click a node or edge for details.
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {mode === 'topology' && draft?.gateways && Object.keys(draft.gateways).length > 0 && (
            <select
              value={gatewayFilter}
              onChange={(e) => setGatewayFilter(e.target.value)}
              className="rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs dark:border-slate-700 dark:bg-slate-900"
            >
              <option value="all">All gateways</option>
              {Object.keys(draft.gateways).map((id) => (
                <option key={id} value={id}>
                  {id} ({draft.gateways![id].kind})
                </option>
              ))}
            </select>
          )}
          <div className="flex items-center gap-1 rounded-lg border border-slate-200 bg-white p-1 dark:border-slate-700 dark:bg-slate-900">
          <button className={btn(mode === 'topology')} onClick={() => switchMode('topology')}>
            Endpoints
          </button>
          <button className={btn(mode === 'traffic')} onClick={() => switchMode('traffic')}>
            Requests
          </button>
          <button className={btn(mode === 'request')} disabled={!focused} onClick={() => switchMode('request')}
            title={focused ? undefined : 'Pick a request from the Requests view'}>
            Request trace
          </button>
        </div>
        </div>
      </div>

      {mode === 'traffic' && (
        <div className="flex flex-wrap items-center gap-3 text-xs">
          <label className="flex items-center gap-1.5">
            Last
            <select value={limit} onChange={(e) => setLimit(Number(e.target.value))}
              className="rounded-md border border-slate-300 bg-transparent px-2 py-1 dark:border-slate-700">
              {[50, 100, 200, 500].map((n) => <option key={n} value={n}>{n}</option>)}
            </select>
            requests
          </label>
          <label className="flex items-center gap-1.5">
            <input type="checkbox" checked={errorsOnly} onChange={(e) => setErrorsOnly(e.target.checked)} />
            Errors only
          </label>
          <button onClick={loadTraffic} disabled={loadingTraffic}
            className="flex items-center gap-1 rounded-md border border-slate-300 px-2 py-1 disabled:opacity-50 dark:border-slate-700">
            <RefreshCw className={`h-3.5 w-3.5 ${loadingTraffic ? 'animate-spin' : ''}`} /> Refresh
          </button>
          <span className="text-slate-500">
            Edge width = request volume · amber/red = error share · animated = has errors
          </span>
        </div>
      )}
      {mode === 'request' && focused && (
        <div className="flex flex-wrap items-center gap-3 text-xs">
          <button onClick={() => switchMode('traffic')}
            className="flex items-center gap-1 rounded-md border border-slate-300 px-2 py-1 dark:border-slate-700">
            <ArrowLeft className="h-3.5 w-3.5" /> Back to requests
          </button>
          <span className="font-mono text-slate-500">{focused.request_id}</span>
          {attemptError && <span className="text-amber-600">Attempts unavailable: {attemptError}</span>}
        </div>
      )}

      <div className="grid gap-4 lg:grid-cols-[1fr_320px]">
        <div className="h-[calc(100vh-260px)] min-h-[420px] overflow-hidden rounded-xl border border-slate-200 bg-slate-50 dark:border-slate-700 dark:bg-[#0b1220]">
          {mode === 'topology' && !draft && <Empty text="Loading configuration… (admin endpoint must be enabled)" />}
          {mode === 'traffic' && !status?.llm.enabled && <Empty text="LLM router is disabled — no request logs." />}
          {mode === 'traffic' && trafficError && <Empty text={`Failed to load logs: ${trafficError}`} />}
          {mode === 'traffic' && rows && !visibleRows.length && <Empty text="No requests in this window." />}
          {mode === 'request' && !attemptGraph && <Empty text="Loading attempts…" />}
          {graph && graph.nodes.length > 0 && !(mode === 'traffic' && trafficError) && (
            <GraphCanvas graph={graph} darkMode={darkMode} onSelect={setSelection} />
          )}
          {mode === 'topology' && graph && !graph.nodes.length && (
            <Empty text="Nothing configured yet — add providers, models or routes." />
          )}
        </div>

        <aside className="space-y-4">
          <section className="rounded-xl border border-slate-200 bg-white p-4 text-xs dark:border-slate-700 dark:bg-[#111827]">
            <h2 className="mb-2 text-sm font-semibold">{selection ? selection.title : 'Details'}</h2>
            {selection ? (
              selection.details.length ? (
                <dl className="space-y-1.5">
                  {selection.details.map(([k, v]) => (
                    <div key={k} className="grid grid-cols-[110px_1fr] gap-2">
                      <dt className="text-slate-500">{k}</dt>
                      <dd className="whitespace-pre-wrap break-all font-mono">{v}</dd>
                    </div>
                  ))}
                </dl>
              ) : (
                <p className="text-slate-500">No extra details.</p>
              )
            ) : (
              <p className="text-slate-500">Select a node or edge in the graph.</p>
            )}
          </section>

          {mode === 'traffic' && rows && (
            <section className="rounded-xl border border-slate-200 bg-white text-xs dark:border-slate-700 dark:bg-[#111827]">
              <h2 className="border-b border-slate-200 px-4 py-2 text-sm font-semibold dark:border-slate-700">
                Requests ({visibleRows.length})
              </h2>
              <ul className="max-h-[340px] overflow-y-auto">
                {visibleRows.map((r) => (
                  <li key={r.request_id}>
                    <button onClick={() => openRequest(r)}
                      className="flex w-full items-center gap-2 px-4 py-1.5 text-left hover:bg-slate-50 dark:hover:bg-slate-800">
                      <span className={`w-9 font-mono ${r.status_code >= 400 ? 'text-red-600' : 'text-green-600'}`}>
                        {r.status_code}
                      </span>
                      <span className="flex-1 truncate font-mono" title={`${r.requested_model} → ${r.resolved_provider}/${r.resolved_model}`}>
                        {r.requested_model} → {r.resolved_provider}
                      </span>
                      {r.fallback_count > 0 && <span className="text-amber-600">↻{r.fallback_count}</span>}
                      <span className="text-slate-400">{new Date(r.timestamp).toLocaleTimeString()}</span>
                    </button>
                  </li>
                ))}
              </ul>
            </section>
          )}

          {mode === 'topology' && (
            <section className="rounded-xl border border-slate-200 bg-white p-4 text-xs text-slate-500 dark:border-slate-700 dark:bg-[#111827]">
              <h2 className="mb-2 text-sm font-semibold text-slate-800 dark:text-slate-100">Legend</h2>
              <ul className="space-y-1">
                <li><span className="text-green-600">━</span> healthy target / route</li>
                <li><span className="text-red-600">━</span> target in cooldown (animated)</li>
                <li><span className="text-amber-500">┅</span> fallback / auto-routing branch</li>
                <li><span className="text-slate-400">┅</span> disabled</li>
              </ul>
              <p className="mt-2">Built from the current draft, so unsaved edits show up before you apply them.</p>
            </section>
          )}
        </aside>
      </div>
    </div>
  );
}

function Empty({ text }: { text: string }) {
  return <div className="flex h-full items-center justify-center p-6 text-sm text-slate-500">{text}</div>;
}
