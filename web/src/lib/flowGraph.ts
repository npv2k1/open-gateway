import { MarkerType, type Edge, type Node } from '@xyflow/react';
import type {
  GatewayConfig,
  ProviderAttempt,
  TargetHealthSnapshot,
  UiStatus,
  UsageLogRow,
} from '../types';

/** Visual category of a node; drives icon and accent colour. */
export type FlowNodeKind =
  | 'client'
  | 'endpoint'
  | 'router'
  | 'model'
  | 'provider'
  | 'mcp'
  | 'pipeline'
  | 'route'
  | 'upstream'
  | 'request'
  | 'attempt'
  | 'result';

export type FlowHealth = 'ok' | 'warn' | 'error' | 'disabled' | 'neutral';

export interface FlowNodeData extends Record<string, unknown> {
  kind: FlowNodeKind;
  title: string;
  subtitle?: string;
  /** Short metric chips shown under the title, e.g. "12 req". */
  stats?: string[];
  health: FlowHealth;
  /** Key/value pairs for the details panel. */
  details: [string, string][];
}

export interface FlowEdgeData extends Record<string, unknown> {
  count?: number;
  errors?: number;
  details: [string, string][];
}

export type FlowNode = Node<FlowNodeData, 'gw'>;
export type FlowEdge = Edge<FlowEdgeData>;
export interface FlowGraph {
  nodes: FlowNode[];
  edges: FlowEdge[];
}

export const COLUMN_GAP = 300;
export const ROW_GAP = 96;

const COLORS = {
  ok: '#16a34a',
  warn: '#d97706',
  error: '#dc2626',
  muted: '#94a3b8',
  primary: '#1155CB',
};

/** Incrementally collects nodes/edges, deduplicating by id, then lays them out in columns. */
class GraphBuilder {
  private nodes = new Map<string, { layer: number; data: FlowNodeData }>();
  private edges = new Map<string, FlowEdge>();

  node(id: string, layer: number, data: FlowNodeData): string {
    if (!this.nodes.has(id)) this.nodes.set(id, { layer, data });
    return id;
  }

  getNode(id: string): FlowNodeData | undefined {
    return this.nodes.get(id)?.data;
  }

  edge(source: string, target: string, opts: Partial<FlowEdge> & { data?: FlowEdgeData } = {}): FlowEdge {
    const id = opts.id ?? `${source}->${target}`;
    let e = this.edges.get(id);
    if (!e) {
      e = {
        id,
        source,
        target,
        type: 'smoothstep',
        markerEnd: { type: MarkerType.ArrowClosed, width: 16, height: 16 },
        data: { details: [] },
        ...opts,
      };
      this.edges.set(id, e);
    }
    return e;
  }

  build(): FlowGraph {
    const columns = new Map<number, string[]>();
    for (const [id, { layer }] of this.nodes) {
      const col = columns.get(layer) ?? [];
      col.push(id);
      columns.set(layer, col);
    }
    const tallest = Math.max(0, ...[...columns.values()].map((c) => c.length));
    const nodes: FlowNode[] = [];
    for (const [layer, ids] of columns) {
      // Centre each column against the tallest one so edges stay readable.
      const offset = ((tallest - ids.length) * ROW_GAP) / 2;
      ids.forEach((id, i) => {
        nodes.push({
          id,
          type: 'gw',
          position: { x: layer * COLUMN_GAP, y: offset + i * ROW_GAP },
          data: this.nodes.get(id)!.data,
        });
      });
    }
    return { nodes, edges: [...this.edges.values()] };
  }
}

const fmtInt = (n: number) => n.toLocaleString();
const fmtUsd = (n: number) => `$${n < 0.01 && n > 0 ? n.toFixed(4) : n.toFixed(2)}`;
const fmtMs = (n: number) => (n >= 1000 ? `${(n / 1000).toFixed(1)}s` : `${Math.round(n)}ms`);

function hostOf(url: string): string {
  try {
    return new URL(url).host || url;
  } catch {
    return url;
  }
}

/** Colour and stroke width for an edge carrying `count` requests of which `errors` failed. */
function trafficStyle(count: number, errors: number, max: number) {
  const ratio = count ? errors / count : 0;
  const stroke = ratio >= 0.5 ? COLORS.error : ratio > 0 ? COLORS.warn : COLORS.primary;
  const width = 1.5 + (max > 0 ? (count / max) * 5 : 0);
  return { stroke, strokeWidth: width };
}

function styleEdge(e: FlowEdge, color: string, dashed = false, width = 1.5) {
  e.style = { stroke: color, strokeWidth: width, ...(dashed ? { strokeDasharray: '6 4' } : {}) };
  const m = Math.max(6, 16 / (width / 1.5));
  e.markerEnd = { type: MarkerType.ArrowClosed, width: m, height: m, color };
}

/**
 * Static topology of the gateway: ingress endpoints → models / MCP servers /
 * pipelines / routes → upstream providers. Health snapshots and 24h usage
 * decorate the nodes and edges.
 */
export function buildTopologyGraph(
  config: GatewayConfig,
  status: UiStatus | null,
  health: TargetHealthSnapshot[],
  gatewayFilter?: string,
): FlowGraph {
  const g = new GraphBuilder();
  const usage = status?.llm.usage_24h ?? null;
  const modelUsage = new Map(usage?.by_model.map((r) => [r.model, r]) ?? []);
  const providerUsage = new Map(usage?.by_provider.map((r) => [r.provider, r]) ?? []);
  const healthKey = (m: string, p: string, tm: string) => `${m}|${p}|${tm}`;
  const healthMap = new Map(health.map((h) => [healthKey(h.model_id, h.provider, h.target_model), h]));

  const gwEntries = Object.entries(config.gateways || {}).filter(
    ([id]) => !gatewayFilter || gatewayFilter === 'all' || id === gatewayFilter,
  );

  if (gwEntries.length > 0) {
    for (const [gwId, group] of gwEntries) {
      const prefix = (group.path || `/${gwId}/v1`).replace(/\/+$/, '');
      const gwStat = status?.gateways?.find((x) => x.id === gwId);
      const epNode = g.node(`ep:gw:${gwId}`, 0, {
        kind: 'endpoint',
        title: `${gwId} (${group.kind})`,
        subtitle: `${prefix || '/'} · ${Object.keys(group.providers).length} providers`,
        stats: gwStat ? [`${fmtInt(gwStat.requests_24h)} req/24h`] : [],
        health: group.enabled ? 'ok' : 'disabled',
        details: [
          ['Gateway ID', gwId],
          ['Kind', group.kind],
          ['Base path', prefix || '/'],
          ['Enabled', group.enabled ? 'yes' : 'no'],
          ['Default alias target', group.default ? 'yes' : 'no'],
          ...(gwStat
            ? ([
                ['Requests (24h)', fmtInt(gwStat.requests_24h)],
                ['Errors (24h)', fmtInt(gwStat.errors_24h)],
              ] as [string, string][])
            : []),
        ],
      });

      for (const c of group.combos) {
        const u = modelUsage.get(c.id);
        const snaps = health.filter((h) => h.model_id === c.id);
        const unhealthy = snaps.filter((h) => !h.healthy).length;
        const cHealth: FlowHealth = !group.enabled || !c.enabled
          ? 'disabled'
          : unhealthy === 0
            ? 'ok'
            : unhealthy >= c.targets.filter((t) => t.enabled).length
              ? 'error'
              : 'warn';
        const comboNode = g.node(`gw:${gwId}:combo:${c.id}`, 2, {
          kind: c.strategy === 'auto' ? 'router' : 'model',
          title: c.id,
          subtitle: `${c.strategy} · ${c.targets.length} target(s)`,
          stats: u ? [`${fmtInt(u.requests)} req`, fmtUsd(u.cost_usd)] : [],
          health: cHealth,
          details: [
            ['Gateway', gwId],
            ['Aliases', (c.aliases || []).join(', ') || '—'],
            ['Strategy', c.strategy],
            ['Enabled', c.enabled ? 'yes' : 'no'],
          ],
        });
        styleEdge(g.edge(epNode, comboNode), COLORS.muted, !group.enabled || !c.enabled);

        if (c.strategy === 'auto' && c.auto) {
          for (const branch of [c.auto.fast_combo, c.auto.strong_combo].filter(Boolean) as string[]) {
            styleEdge(
              g.edge(comboNode, `gw:${gwId}:combo:${branch}`, {
                id: `auto:${gwId}:${c.id}:${branch}`,
                label: branch === c.auto.fast_combo ? 'fast' : 'strong',
              }),
              COLORS.primary,
              true,
            );
          }
          c.auto.rules?.forEach((r, idx) => {
            styleEdge(
              g.edge(comboNode, `gw:${gwId}:combo:${r.combo}`, {
                id: `auto-rule:${gwId}:${c.id}:${idx}`,
                label: 'rule',
              }),
              COLORS.muted,
              true,
            );
          });
        }

        for (const t of c.targets) {
          const pcfg = group.providers[t.provider];
          const pNode = g.node(`gw:${gwId}:provider:${t.provider}`, 3, {
            kind: 'provider',
            title: `${gwId}/${t.provider}`,
            subtitle: pcfg ? `${pcfg.format} · ${pcfg.host ? 'SSH · ' + pcfg.host : hostOf(pcfg.base_url)}` : 'missing provider',
            health: !pcfg ? 'error' : pcfg.enabled ? 'ok' : 'disabled',
            details: pcfg
              ? [
                  ['Gateway', gwId],
                  ['Format', pcfg.format],
                  [pcfg.host ? 'Compute host' : 'Base URL', pcfg.host || pcfg.base_url],
                  ...(pcfg.api_key_pool ? ([['Key pool', pcfg.api_key_pool]] as [string, string][]) : []),
                ]
              : [['Error', 'Provider missing from group']],
          });
          const h = healthMap.get(healthKey(c.id, t.provider, t.model));
          const edge = g.edge(comboNode, pNode, {
            id: `gw-target:${gwId}:${c.id}:${t.provider}:${t.model}`,
            label: `#${t.priority} ${t.model}`,
            data: {
              count: h?.total_requests,
              errors: h?.total_failures,
              details: [
                ['Target model', t.model],
                ['Priority', String(t.priority)],
                ['Weight', String(t.weight)],
              ],
            },
          });
          const color = !t.enabled ? COLORS.muted : h && !h.healthy ? COLORS.error : COLORS.ok;
          styleEdge(edge, color, !t.enabled, 1.5);
          edge.animated = t.enabled && !!h && !h.healthy;
        }
      }
    }
  } else {
  // ---- Legacy LLM router (when config.gateways is empty) ----
  const llm = config.llm;
  if (llm.enabled) {
    const prefix = llm.path_prefix.replace(/\/+$/, '');
    const endpoints = ['chat/completions', 'messages', 'embeddings', 'models'].map((p) => `${prefix}/${p}`);
    const llmId = g.node('ep:llm', 0, {
      kind: 'endpoint',
      title: `LLM API ${prefix || '/'}`,
      subtitle: 'OpenAI · Anthropic · Gemini',
      stats: usage ? [`${fmtInt(usage.total_requests)} req/24h`, fmtUsd(usage.total_cost_usd)] : [],
      health: 'ok',
      details: [
        ['Endpoints', endpoints.join('\n')],
        ['Default timeout', `${llm.default_timeout_seconds}s`],
        ['Default retries', String(llm.default_max_retries)],
        ...(usage
          ? ([
              ['Requests (24h)', fmtInt(usage.total_requests)],
              ['Errors (24h)', fmtInt(usage.error_requests)],
              ['Fallbacks (24h)', fmtInt(usage.fallback_requests)],
              ['Avg latency', fmtMs(usage.avg_latency_ms)],
            ] as [string, string][])
          : []),
      ],
    });

    const auto = llm.auto_routing;
    if (auto) {
      const autoId = g.node('router:auto', 1, {
        kind: 'router',
        title: 'auto',
        subtitle: `Auto routing · ${auto.strategy ?? 'difficulty'}`,
        stats: auto.shadow ? ['shadow'] : [],
        health: 'neutral',
        details: [
          ['Decision provider', auto.decision_provider],
          ['Strategy', auto.strategy ?? 'difficulty'],
          ['Fast threshold', String(auto.fast_threshold)],
          ['Timeout', `${auto.timeout_ms}ms`],
        ],
      });
      styleEdge(g.edge(llmId, autoId, { label: 'model=auto' }), COLORS.primary);
      const combos = new Set<string>();
      if (auto.fast_combo) combos.add(auto.fast_combo);
      if (auto.strong_combo) combos.add(auto.strong_combo);
      auto.rules?.forEach((r) => combos.add(r.combo));
      for (const c of combos) {
        const label = c === auto.fast_combo ? 'fast' : c === auto.strong_combo ? 'strong' : 'rule';
        styleEdge(g.edge(autoId, `model:${c}`, { label }), COLORS.muted, true);
      }
    }

    for (const m of llm.models) {
      const u = modelUsage.get(m.id);
      const snaps = health.filter((h) => h.model_id === m.id);
      const unhealthy = snaps.filter((h) => !h.healthy).length;
      const modelHealth: FlowHealth = !m.enabled
        ? 'disabled'
        : unhealthy === 0
          ? 'ok'
          : unhealthy >= m.targets.filter((t) => t.enabled).length
            ? 'error'
            : 'warn';
      const modelId = g.node(`model:${m.id}`, 2, {
        kind: 'model',
        title: m.id,
        subtitle: `${m.strategy} · ${m.targets.length} target${m.targets.length === 1 ? '' : 's'}`,
        stats: u ? [`${fmtInt(u.requests)} req`, fmtUsd(u.cost_usd)] : [],
        health: modelHealth,
        details: [
          ['Aliases', m.aliases.join(', ') || '—'],
          ['Strategy', m.strategy],
          ['Enabled', m.enabled ? 'yes' : 'no'],
          ['Targets in cooldown', String(unhealthy)],
          ...(u
            ? ([
                ['Requests (24h)', fmtInt(u.requests)],
                ['Errors (24h)', fmtInt(u.errors)],
                ['Tokens (24h)', fmtInt(u.total_tokens)],
                ['Cost (24h)', fmtUsd(u.cost_usd)],
                ['Avg latency', fmtMs(u.avg_latency_ms)],
              ] as [string, string][])
            : []),
          ...(m.description ? ([['Description', m.description]] as [string, string][]) : []),
        ],
      });
      styleEdge(g.edge(llmId, modelId), COLORS.muted, !m.enabled);

      for (const t of m.targets) {
        const pcfg = llm.providers[t.provider];
        const pu = providerUsage.get(t.provider);
        const providerId = g.node(`provider:${t.provider}`, 3, {
          kind: 'provider',
          title: t.provider,
          subtitle: pcfg ? `${pcfg.format} · ${hostOf(pcfg.base_url)}` : 'missing provider',
          stats: pu ? [`${fmtInt(pu.requests)} req`, fmtUsd(pu.cost_usd)] : [],
          health: !pcfg ? 'error' : pcfg.enabled ? 'ok' : 'disabled',
          details: pcfg
            ? [
                ['Format', pcfg.format],
                ['Base URL', pcfg.base_url],
                ['Keys', `${pcfg.api_keys.filter((k) => k.enabled).length}/${pcfg.api_keys.length + (pcfg.api_key ? 1 : 0)} enabled`],
                ['Key strategy', pcfg.key_strategy],
                ...(pcfg.api_key_pool ? ([['Key pool', pcfg.api_key_pool]] as [string, string][]) : []),
                ...(pu
                  ? ([
                      ['Requests (24h)', fmtInt(pu.requests)],
                      ['Errors (24h)', fmtInt(pu.errors)],
                      ['Avg latency', fmtMs(pu.avg_latency_ms)],
                    ] as [string, string][])
                  : []),
              ]
            : [['Error', 'Provider is referenced by a model but not configured']],
        });
        const h = healthMap.get(healthKey(m.id, t.provider, t.model));
        const edge = g.edge(modelId, providerId, {
          id: `target:${m.id}:${t.provider}:${t.model}`,
          label: `#${t.priority} ${t.model}`,
          data: {
            count: h?.total_requests,
            errors: h?.total_failures,
            details: [
              ['Target model', t.model],
              ['Priority', String(t.priority)],
              ['Weight', String(t.weight)],
              ['Enabled', t.enabled ? 'yes' : 'no'],
              ...(h
                ? ([
                    ['Healthy', h.healthy ? 'yes' : `no (cooldown ${h.cooldown_remaining_secs}s)`],
                    ['Requests', fmtInt(h.total_requests)],
                    ['Failures', fmtInt(h.total_failures)],
                    ['Last status', h.last_status != null ? String(h.last_status) : '—'],
                    ['Last error', h.last_error ?? '—'],
                  ] as [string, string][])
                : []),
            ],
          },
        });
        const color = !t.enabled ? COLORS.muted : h && !h.healthy ? COLORS.error : COLORS.ok;
        styleEdge(edge, color, !t.enabled, 1.5);
        edge.animated = t.enabled && !!h && !h.healthy;
      }

      for (const [label, fb] of [
        ['vision fallback', m.vision_fallback_model],
        ['audio fallback', m.audio_fallback_model],
      ] as const) {
        if (fb && llm.models.some((x) => x.id === fb)) {
          styleEdge(g.edge(modelId, `model:${fb}`, { id: `fb:${label}:${m.id}`, label }), COLORS.warn, true);
        }
      }
    }
  }

  // ---- MCP gateway ----
  const mcp = config.mcp;
  if (mcp?.enabled) {
    const servers = Object.entries(mcp.servers);
    const mcpId = g.node('ep:mcp', 0, {
      kind: 'endpoint',
      title: `MCP ${mcp.path}`,
      subtitle: `${mcp.server_name} v${mcp.server_version}`,
      stats: [`${servers.length} servers`],
      health: 'ok',
      details: [
        ['Path', mcp.path],
        ['Default timeout', `${mcp.default_timeout_seconds}s`],
      ],
    });
    for (const [name, s] of servers) {
      const id = g.node(`mcp:${name}`, 2, {
        kind: 'mcp',
        title: name,
        subtitle: hostOf(s.url),
        stats: s.tool_prefix ? [`prefix ${s.tool_prefix}`] : [],
        health: s.enabled ? 'ok' : 'disabled',
        details: [
          ['URL', s.url],
          ['Allowed tools', s.allowed_tools.join(', ') || 'all'],
          ['Denied tools', s.denied_tools.join(', ') || '—'],
          ['Keys', String(s.api_keys.length + (s.api_key ? 1 : 0))],
          ...(s.description ? ([['Description', s.description]] as [string, string][]) : []),
        ],
      });
      styleEdge(g.edge(mcpId, id), COLORS.muted, !s.enabled);
    }
  }

  // ---- Task pipelines (only shown if legacy mode without gateways) ----
  const tasks = config.tasks;
  if (gwEntries.length === 0 && tasks?.enabled) {
    const prefix = tasks.path_prefix.replace(/\/+$/, '');
    const taskId = g.node('ep:tasks', 0, {
      kind: 'endpoint',
      title: `Tasks ${prefix || '/'}`,
      subtitle: `${tasks.pipelines.length} pipelines`,
      health: 'ok',
      details: [
        ['Path prefix', tasks.path_prefix],
        ['Default timeout', `${tasks.default_timeout_seconds}s`],
      ],
    });
    for (const p of tasks.pipelines) {
      const pid = g.node(`pipeline:${p.id}`, 2, {
        kind: 'pipeline',
        title: p.id,
        subtitle: `${p.task_type} · ${p.strategy}`,
        health: p.enabled ? 'ok' : 'disabled',
        details: [
          ['Endpoint', `${prefix}/${p.id}`],
          ['Task type', p.task_type],
          ['Targets', String(p.targets.length)],
          ...(p.description ? ([['Description', p.description]] as [string, string][]) : []),
        ],
      });
      styleEdge(g.edge(taskId, pid), COLORS.muted, !p.enabled);
      for (const t of p.targets) {
        let up: string;
        if (t.provider) {
          const pcfg = llm.providers[t.provider];
          up = g.node(`provider:${t.provider}`, 3, {
            kind: 'provider',
            title: t.provider,
            subtitle: pcfg ? `${pcfg.format} · ${hostOf(pcfg.base_url)}` : 'missing provider',
            health: !pcfg ? 'error' : pcfg.enabled ? 'ok' : 'disabled',
            details: pcfg ? [['Base URL', pcfg.base_url]] : [['Error', 'Provider not configured']],
          });
        } else {
          const url = t.url ?? '';
          up = g.node(`upstream:${hostOf(url)}`, 3, {
            kind: 'upstream',
            title: hostOf(url) || '(no url)',
            subtitle: 'HTTP upstream',
            health: url ? 'neutral' : 'error',
            details: [['URL', url || '—']],
          });
        }
        styleEdge(
          g.edge(pid, up, {
            id: `task:${p.id}:${t.provider ?? t.url}:${t.model}`,
            label: `#${t.priority} ${t.adapter}${t.model ? ` · ${t.model}` : ''}`,
          }),
          t.enabled ? COLORS.ok : COLORS.muted,
          !t.enabled,
        );
      }
    }
  }
  } // end legacy gateway fallback

  // ---- Reverse-proxy routes ----
  const pathStats = status?.metrics.paths ?? [];
  const activeRoutes = new Set(status?.routes.filter((r) => r.active).map((r) => r.name ?? r.path));
  config.routes.forEach((r, i) => {
    const hits = pathStats.filter((p) => p.path.startsWith(r.path.replace(/\*.*$/, '')));
    const req = hits.reduce((a, p) => a + p.requests, 0);
    const err = hits.reduce((a, p) => a + p.errors, 0);
    const routeId = g.node(`route:${i}`, 0, {
      kind: 'route',
      title: r.path,
      subtitle: `${r.methods.length ? r.methods.join(',') : 'ANY'} · ${r.protocol}${r.name ? ` · ${r.name}` : ''}`,
      stats: [
        ...(req ? [`${fmtInt(req)} req`] : []),
        ...(r.plugins?.length ? [`${r.plugins.length} plugins`] : []),
      ],
      health: !r.enabled ? 'disabled' : err && err / Math.max(req, 1) >= 0.5 ? 'error' : err ? 'warn' : 'ok',
      details: [
        ['Target', r.target],
        ['Strip prefix', r.strip_prefix ? 'yes' : 'no'],
        ['Active', activeRoutes.has(r.name ?? r.path) ? 'yes' : 'no'],
        ['Key pool', r.api_key_pool ?? '—'],
        ['Plugins', r.plugins?.map((p) => p.name).join(' → ') || '—'],
        ['Requests (since start)', fmtInt(req)],
        ['Errors (since start)', fmtInt(err)],
      ],
    });
    const upId = g.node(`upstream:${hostOf(r.target)}`, 3, {
      kind: 'upstream',
      title: hostOf(r.target),
      subtitle: r.protocol === 'mcp' ? 'MCP upstream' : 'HTTP upstream',
      health: 'neutral',
      details: [['URL', r.target]],
    });
    const e = g.edge(routeId, upId, {
      id: `route-edge:${i}`,
      label: r.api_key_pool ? `pool ${r.api_key_pool}` : undefined,
      data: { count: req, errors: err, details: [['Target', r.target]] },
    });
    styleEdge(e, !r.enabled ? COLORS.muted : err ? COLORS.warn : COLORS.ok, !r.enabled);
  });

  return g.build();
}

/**
 * Aggregated request flow over a batch of usage log rows:
 * client (virtual key) → ingress format → requested model → provider / resolved model.
 */
export function buildTrafficGraph(rows: UsageLogRow[]): FlowGraph {
  const g = new GraphBuilder();
  type Agg = { count: number; errors: number; latency: number; cost: number; tokens: number; fallbacks: number };
  const agg = new Map<string, Agg>();
  const bump = (key: string, r: UsageLogRow) => {
    const a = agg.get(key) ?? { count: 0, errors: 0, latency: 0, cost: 0, tokens: 0, fallbacks: 0 };
    a.count += 1;
    if (r.status_code >= 400) a.errors += 1;
    a.latency += r.latency_ms;
    a.cost += r.cost_usd;
    a.tokens += r.total_tokens;
    a.fallbacks += r.fallback_count > 0 ? 1 : 0;
    agg.set(key, a);
  };

  for (const r of rows) {
    const client = g.node(`client:${r.virtual_key_id ?? 'anon'}`, 0, {
      kind: 'client',
      title: r.virtual_key_name ?? (r.virtual_key_id ? r.virtual_key_id : 'Master / anonymous'),
      subtitle: r.virtual_key_id ? 'Virtual key' : 'No virtual key',
      health: 'neutral',
      details: [],
    });
    const ingress = g.node(`ingress:${r.ingress_format}`, 1, {
      kind: 'endpoint',
      title: r.ingress_format,
      subtitle: 'Ingress format',
      health: 'neutral',
      details: [],
    });
    const requested = g.node(`req-model:${r.requested_model}`, 2, {
      kind: 'model',
      title: r.requested_model || '(none)',
      subtitle: 'Requested model',
      health: 'neutral',
      details: [],
    });
    const provider = g.node(`provider:${r.resolved_provider}`, 3, {
      kind: 'provider',
      title: r.resolved_provider || '(unresolved)',
      subtitle: 'Resolved provider',
      health: 'neutral',
      details: [],
    });
    const hops: [string, string, string | undefined][] = [
      [client, ingress, undefined],
      [ingress, requested, undefined],
      [requested, provider, r.resolved_model],
    ];
    for (const [s, t, sub] of hops) {
      const key = sub !== undefined ? `${s}->${t}::${sub}` : `${s}->${t}`;
      g.edge(s, t, { id: key, data: { details: [] } });
      bump(key, r);
    }
    for (const id of [client, ingress, requested, provider]) bump(id, r);
  }

  const graph = g.build();
  const describe = (a: Agg): [string, string][] => [
    ['Requests', fmtInt(a.count)],
    ['Errors', `${fmtInt(a.errors)} (${((a.errors / a.count) * 100).toFixed(1)}%)`],
    ['With fallback', fmtInt(a.fallbacks)],
    ['Avg latency', fmtMs(a.latency / a.count)],
    ['Tokens', fmtInt(a.tokens)],
    ['Cost', fmtUsd(a.cost)],
  ];
  const maxEdge = Math.max(0, ...graph.edges.map((e) => agg.get(e.id)?.count ?? 0));

  for (const n of graph.nodes) {
    const a = agg.get(n.id);
    if (!a) continue;
    const ratio = a.errors / a.count;
    n.data = {
      ...n.data,
      stats: [`${fmtInt(a.count)} req`, ...(a.errors ? [`${fmtInt(a.errors)} err`] : []), fmtMs(a.latency / a.count)],
      health: ratio >= 0.5 ? 'error' : ratio > 0 ? 'warn' : 'ok',
      details: [...n.data.details, ...describe(a)],
    };
  }
  for (const e of graph.edges) {
    const a = agg.get(e.id);
    if (!a) continue;
    const resolvedModel = e.id.includes('::') ? e.id.split('::').slice(1).join('::') : undefined;
    const { stroke, strokeWidth } = trafficStyle(a.count, a.errors, maxEdge);
    e.label = resolvedModel ? `${resolvedModel} · ${a.count}` : String(a.count);
    e.style = { stroke, strokeWidth };
    // Markers scale with stroke width; shrink them so thick edges keep a normal arrowhead.
    const m = Math.max(6, 16 / (strokeWidth / 1.5));
    e.markerEnd = { type: MarkerType.ArrowClosed, width: m, height: m, color: stroke };
    e.animated = a.errors > 0;
    e.data = {
      count: a.count,
      errors: a.errors,
      details: [...(resolvedModel ? ([['Resolved model', resolvedModel]] as [string, string][]) : []), ...describe(a)],
    };
  }
  return graph;
}

function attemptHealth(outcome: string, status: number | null): FlowHealth {
  const o = outcome.toLowerCase();
  if (o === 'success' || o === 'ok' || (status != null && status < 400)) return 'ok';
  if (o.includes('skip') || o.includes('cooldown')) return 'disabled';
  return 'error';
}

/** Single request: request → each provider attempt in order → final result. */
export function buildAttemptGraph(row: UsageLogRow, attempts: ProviderAttempt[]): FlowGraph {
  const g = new GraphBuilder();
  const ok = row.status_code < 400;
  let prev = g.node('request', 0, {
    kind: 'request',
    title: row.requested_model || '(no model)',
    subtitle: `${row.ingress_format}${row.stream ? ' · stream' : ''}`,
    stats: [new Date(row.timestamp).toLocaleTimeString()],
    health: 'neutral',
    details: [
      ['Request ID', row.request_id],
      ['Time', new Date(row.timestamp).toLocaleString()],
      ['Virtual key', row.virtual_key_name ?? row.virtual_key_id ?? '—'],
      ['Ingress', row.ingress_format],
      ['Stream', row.stream ? 'yes' : 'no'],
    ],
  });

  const ordered = [...attempts].sort((a, b) => a.ordinal - b.ordinal);
  ordered.forEach((a, i) => {
    const health = attemptHealth(a.outcome, a.status_code);
    const id = g.node(`attempt:${a.ordinal}`, i + 1, {
      kind: 'attempt',
      title: `${a.provider} / ${a.model}`,
      subtitle: `Attempt ${a.ordinal}${a.key_label ? ` · key ${a.key_label}` : ''}`,
      stats: [a.outcome, ...(a.status_code != null ? [`HTTP ${a.status_code}`] : []), fmtMs(a.latency_ms)],
      health,
      details: [
        ['Provider', a.provider],
        ['Model', a.model],
        ['Key', a.key_label ?? '—'],
        ['Outcome', a.outcome],
        ['Status', a.status_code != null ? String(a.status_code) : '—'],
        ['Latency', fmtMs(a.latency_ms)],
      ],
    });
    const color = i === 0 ? COLORS.primary : COLORS.warn;
    styleEdge(g.edge(prev, id, { label: i === 0 ? 'dispatch' : 'fallback' }), color, i > 0, 2);
    prev = id;
  });

  const result = g.node('result', ordered.length + 1, {
    kind: 'result',
    title: `HTTP ${row.status_code}`,
    subtitle: ok ? `${row.resolved_provider} / ${row.resolved_model}` : 'Failed',
    stats: [fmtMs(row.latency_ms), ...(row.ttft_ms != null ? [`TTFT ${fmtMs(row.ttft_ms)}`] : []), fmtUsd(row.cost_usd)],
    health: ok ? 'ok' : 'error',
    details: [
      ['Status', String(row.status_code)],
      ['Resolved', `${row.resolved_provider} / ${row.resolved_model}`],
      ['Fallbacks', String(row.fallback_count)],
      ['Prompt tokens', fmtInt(row.prompt_tokens)],
      ['Completion tokens', fmtInt(row.completion_tokens)],
      ['Latency', fmtMs(row.latency_ms)],
      ['Cost', fmtUsd(row.cost_usd)],
      ...(row.error_message ? ([['Error', row.error_message]] as [string, string][]) : []),
    ],
  });
  styleEdge(g.edge(prev, result), ok ? COLORS.ok : COLORS.error, false, 2);
  return g.build();
}
