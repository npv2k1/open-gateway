import { useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { useQuery } from '@tanstack/react-query';
import { ArrowUpRight, Maximize, Pause, Play } from 'lucide-react';
import { SankeyChart } from 'echarts/charts';
import { TooltipComponent } from 'echarts/components';
import * as echarts from 'echarts/core';
import { CanvasRenderer } from 'echarts/renderers';
import { chartTheme, useDarkMode, type EChartOption } from './EChart';
import { api } from '../lib/api';
import { Select, SelectItem } from '../shared/ui/Select';
import { buildHref, isModifiedEvent, type NavTab } from '../lib/router';
import { useLiveFlow } from '../hooks/useLiveFlow';
import {
  buildFlowGraph, flowEdgeId, flowLogsQuery, type FlowFilters, type FlowMetrics,
  type FlowNode, type FlowWindow, type ParticleColor, type ParticleSegment,
} from '../lib/liveFlow';

echarts.use([SankeyChart, TooltipComponent, CanvasRenderer]);

const colors: Record<ParticleColor, string> = {
  success: '#10b981', fallback: '#f59e0b', error: '#f43f5e', cancelled: '#94a3b8',
};
const columnColors = ['#818cf8', '#2563eb', '#0891b2', '#0d9488', '#4f46e5'];
const windows: { seconds: FlowWindow; label: string }[] = [
  { seconds: 60, label: '1 min' }, { seconds: 300, label: '5 min' }, { seconds: 900, label: '15 min' },
];
const MAX_ACTIVE_PARTICLES = 96;
const CHART_LEFT = 18;
const CHART_RIGHT = 116;
const NODE_WIDTH = 12;

type Point = { x: number; y: number };
type Rect = Point & { dx: number; dy: number };
type Curve = { start: Point; end: Point };
type LayoutNode = { id: string; getLayout(): Rect | undefined };
type LayoutEdge = {
  node1: LayoutNode;
  node2: LayoutNode;
  getLayout(): { sy: number; ty: number; dy: number } | undefined;
};
type SankeyLayout = {
  layoutInfo: Point;
  getGraph(): {
    eachNode(visit: (node: LayoutNode) => void): void;
    eachEdge(visit: (edge: LayoutEdge) => void): void;
  };
};
type Positioned = { nodes: Map<string, Rect>; edges: Map<string, Curve> };

function readLayout(chart: echarts.EChartsType): Positioned {
  const nodes = new Map<string, Rect>();
  const edges = new Map<string, Curve>();
  // Sankey exposes its computed node and edge geometry through its series model.
  const series = (chart as unknown as { getModel(): { getSeriesByIndex(index: number): SankeyLayout | undefined } })
    .getModel()?.getSeriesByIndex(0);
  if (!series?.layoutInfo) return { nodes, edges };
  const origin = series.layoutInfo;
  const graph = series.getGraph();
  graph.eachNode((node) => {
    const pos = node.getLayout();
    if (pos) nodes.set(node.id, { ...pos, x: pos.x + origin.x, y: pos.y + origin.y });
  });
  graph.eachEdge((edge) => {
    const start = nodes.get(edge.node1.id);
    const end = nodes.get(edge.node2.id);
    const ribbon = edge.getLayout();
    if (start && end && ribbon) {
      edges.set(flowEdgeId(edge.node1.id, edge.node2.id), {
        start: { x: start.x + start.dx, y: start.y + ribbon.sy + ribbon.dy / 2 },
        end: { x: end.x, y: end.y + ribbon.ty + ribbon.dy / 2 },
      });
    }
  });
  return { nodes, edges };
}

function pointOnRibbon(curve: Curve, t: number): Point {
  const { start, end } = curve;
  const u = 1 - t;
  const mid = (start.x + end.x) / 2;
  return {
    x: u * u * u * start.x + 3 * u * t * mid + t * t * t * end.x,
    y: (u * u * (1 + 2 * t)) * start.y + (t * t * (1 + 2 * u)) * end.y,
  };
}

function tooltip(label: string, metrics: FlowMetrics) {
  const rate = metrics.requests ? (100 * metrics.errors / metrics.requests).toFixed(1) : '0.0';
  const last = metrics.last_error;
  const recent = last
    ? `\nLast error: ${last.status ?? ''} ${last.kind} · ${new Date(last.at_ms).toLocaleTimeString()}`
    : '';
  const percentile = metrics.p95_ms >= 60_000 ? '≥60 s' : `≤${metrics.p95_ms} ms`;
  return `${label}\n${metrics.requests.toLocaleString()} requests · ${metrics.rps.toFixed(2)} req/s\n${rate}% errors · p95 ${percentile}${recent}`;
}

function FlowCanvas({
  graph, paused, reduced, inbox, onNode,
}: {
  graph: ReturnType<typeof buildFlowGraph>;
  paused: boolean;
  reduced: boolean;
  inbox: RefObject<ParticleSegment[][]>;
  onNode: (node: FlowNode) => void;
}) {
  const div = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const transition = useRef<HTMLCanvasElement>(null);
  const instance = useRef<echarts.EChartsType | null>(null);
  const layout = useRef<Positioned>({ nodes: new Map(), edges: new Map() });
  const active = useRef<{ segments: ParticleSegment[]; start: number; duration: number }[]>([]);
  const click = useRef(onNode);
  click.current = onNode;
  const dark = useDarkMode();
  const option = useMemo<EChartOption>(() => {
    const theme = chartTheme(dark);
    const nodeData = graph.nodes.map((node) => ({
      ...node, value: node.metrics.requests,
      itemStyle: {
        color: columnColors[Math.min(node.depth, columnColors.length - 1)],
        opacity: node.cooling ? 0.32 : 1,
        borderWidth: node.recentError ? 1.5 : 0,
        borderColor: colors.error,
      },
    }));
    const lastColumn = graph.columns.length - 1;
    // Keep the column positions fixed when the window has only cache hits or early rejections.
    const anchor = nodeData.some((node) => node.depth === lastColumn) ? [] : [{
      name: 'layout-anchor', depth: lastColumn, value: 0, silent: true,
      label: { show: false }, tooltip: { show: false }, itemStyle: { opacity: 0 },
    }];
    return {
      animation: !reduced,
      animationDuration: 250,
      animationDurationUpdate: 280,
      tooltip: {
        trigger: 'item', renderMode: 'richText', confine: true,
        backgroundColor: theme.tooltipBg, borderColor: theme.tooltipBorder,
        textStyle: { color: theme.tooltipText, fontSize: 12 },
        formatter: (item: { data: { label: string; metrics: FlowMetrics } }) => tooltip(item.data.label, item.data.metrics),
      },
      series: [{
        type: 'sankey', left: CHART_LEFT, right: CHART_RIGHT, top: 12, bottom: 12,
        nodeWidth: NODE_WIDTH, nodeGap: 12, nodeAlign: 'left', draggable: false,
        layoutIterations: 8,
        lineStyle: { color: 'source', opacity: dark ? 0.32 : 0.22, curveness: 0.5 },
        emphasis: { focus: 'adjacency', lineStyle: { opacity: 0.64 } },
        label: {
          color: theme.tooltipText, fontSize: 11, width: 104, overflow: 'truncate',
          formatter: (item: { data: { label: string } }) => item.data.label,
        },
        data: [...nodeData, ...anchor],
        links: graph.links,
      }],
    };
  }, [dark, graph, reduced]);

  useLayoutEffect(() => {
    if (!div.current) return;
    const chart = echarts.init(div.current, undefined, { renderer: 'canvas' });
    instance.current = chart;
    chart.on('click', (item) => {
      const data = item.data as { node?: FlowNode } | undefined;
      if (data?.node) click.current(data.node);
    });
    const observer = new ResizeObserver(() => {
      chart.resize({ animation: { duration: 0 } });
      layout.current = readLayout(chart);
      if (!canvas.current || !div.current) return;
      const ratio = Math.min(devicePixelRatio || 1, 2);
      canvas.current.width = Math.round(div.current.clientWidth * ratio);
      canvas.current.height = Math.round(div.current.clientHeight * ratio);
      canvas.current.getContext('2d')?.setTransform(ratio, 0, 0, ratio, 0, 0);
    });
    observer.observe(div.current);
    return () => {
      observer.disconnect();
      chart.dispose();
      instance.current = null;
    };
  }, []);

  useLayoutEffect(() => {
    const chart = instance.current;
    if (!chart) return;
    const previous = transition.current;
    if (!reduced && previous && layout.current.nodes.size && chart.getWidth() && chart.getHeight()) {
      // Sankey rebuilds its shapes on an update. Fade those previous shapes while
      // the new layout is immediately available for pointer hits and particles.
      const image = chart.renderToCanvas({ pixelRatio: 1 });
      previous.width = image.width;
      previous.height = image.height;
      previous.getContext('2d')?.drawImage(image, 0, 0);
      previous.getAnimations().forEach((animation) => animation.cancel());
      previous.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 210 });
    }
    chart.setOption(option);
    layout.current = readLayout(chart);
  }, [option, reduced]);

  const recent = useRef<string[]>([]);
  recent.current = graph.nodes.filter((node) => node.recentError).map((node) => node.name);
  useEffect(() => {
    const surface = canvas.current;
    const ctx = surface?.getContext('2d');
    if (!surface || !ctx) return;
    let frame = 0;
    active.current = [];
    function clear() {
      if (surface && ctx) ctx.clearRect(0, 0, surface.width, surface.height);
    }
    if (reduced) {
      clear();
      return;
    }
    if (paused) return;

    function draw(now: number) {
      if (!ctx) return;
      frame = requestAnimationFrame(draw);
      let next = 0;
      while (inbox.current.length && active.current.length < MAX_ACTIVE_PARTICLES) {
        const segments = inbox.current.shift()!;
        if (segments.length) {
          active.current.push({ segments, start: now + next * 30, duration: segments.reduce((total, step) => total + step.ms, 0) });
        }
        next++;
      }
      clear();
      const { nodes, edges } = layout.current;
      ctx.strokeStyle = colors.error;
      ctx.lineWidth = 2;
      ctx.globalAlpha = 0.20 + 0.62 * (1 + Math.sin(now / 155)) / 2;
      for (const name of recent.current) {
        const rect = nodes.get(name);
        if (rect) ctx.strokeRect(rect.x - 1, rect.y - 1, rect.dx + 2, rect.dy + 2);
      }
      ctx.globalAlpha = 1;
      active.current = active.current.filter((particle) => now - particle.start < particle.duration);
      for (const particle of active.current) {
        let elapsed = now - particle.start;
        if (elapsed < 0) continue;
        for (const segment of particle.segments) {
          if (elapsed >= segment.ms) {
            elapsed -= segment.ms;
            continue;
          }
          let position: Point | undefined;
          if ('edge' in segment) {
            const edge = edges.get(segment.edge);
            if (edge) position = pointOnRibbon(edge, segment.reverse ? 1 - elapsed / segment.ms : elapsed / segment.ms);
          } else {
            const node = nodes.get(segment.node);
            if (node) position = { x: node.x + node.dx / 2, y: node.y + node.dy / 2 };
          }
          if (position) {
            ctx.fillStyle = colors[segment.color];
            ctx.beginPath();
            const radius = 'node' in segment ? 4 + 3 * Math.sin(Math.PI * elapsed / segment.ms) : 2.8;
            ctx.arc(position.x, position.y, radius, 0, Math.PI * 2);
            ctx.fill();
          }
          break;
        }
      }
    }
    frame = requestAnimationFrame(draw);
    return () => cancelAnimationFrame(frame);
  }, [inbox, paused, reduced]);

  return (
    <div className="relative min-h-0 flex-1">
      <div ref={div} className="absolute inset-0" role="img" aria-label="Sankey chart of live request paths" />
      <canvas ref={transition} aria-hidden="true" className="pointer-events-none absolute inset-0 h-full w-full bg-white opacity-0 dark:bg-[#111827]" />
      <canvas ref={canvas} aria-hidden="true" className="pointer-events-none absolute inset-0 h-full w-full" />
    </div>
  );
}

function useReducedMotion() {
  const [reduced, setReduced] = useState(() => window.matchMedia('(prefers-reduced-motion: reduce)').matches);
  useEffect(() => {
    const media = window.matchMedia('(prefers-reduced-motion: reduce)');
    const change = () => setReduced(media.matches);
    media.addEventListener('change', change);
    return () => media.removeEventListener('change', change);
  }, []);
  return reduced;
}

export function LiveFlowChart({ compact = false, onNavigate }: {
  compact?: boolean;
  onNavigate: (tab: NavTab, query?: Record<string, string>) => void;
}) {
  const [paused, setPaused] = useState(false);
  const [filters, setFilters] = useState<FlowFilters>({ window: 60, gateway: '', combo: '', errors_only: false });
  const reduced = useReducedMotion();
  const section = useRef<HTMLElement>(null);
  const { snapshot, connected, error, inbox } = useLiveFlow(filters, paused, !reduced);
  const { data: keys } = useQuery({
    queryKey: ['virtual-keys'],
    queryFn: ({ signal }) => api.listVirtualKeys(signal),
    staleTime: 60_000,
  });
  const names = useMemo(() => new Map(keys?.map((key) => [key.id, key.name])), [keys]);
  const graph = useMemo(() => snapshot && buildFlowGraph(snapshot, names), [snapshot, names]);
  const gateways = [...new Set((snapshot?.groups ?? []).map((group) => group.gateway).filter(Boolean))];
  const combos = [...new Set((snapshot?.groups ?? [])
    .filter((group) => !filters.gateway || group.gateway === filters.gateway)
    .map((group) => group.combo).filter(Boolean))];
  if (filters.gateway && !gateways.includes(filters.gateway)) gateways.push(filters.gateway);
  if (filters.combo && !combos.includes(filters.combo)) combos.push(filters.combo);
  const columns = graph?.columns ?? ['Source', 'Gateway', 'Combo', 'Provider / host', 'Key'];
  const field = 'rounded-md border border-slate-200 bg-white px-2 py-1.5 dark:border-slate-700 dark:bg-slate-900';
  const button = `${field} inline-flex items-center gap-1.5 hover:border-blue-500`;

  return (
    <section ref={section} aria-label="Live request flow"
      className="flex flex-col rounded-xl border border-slate-200 bg-white dark:border-slate-800 dark:bg-[#111827] fullscreen:rounded-none [&:fullscreen>div:nth-child(2)]:flex-1">
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-slate-200 px-4 py-3 dark:border-slate-800">
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
          {compact ? <h2 className="font-semibold">Live flow</h2> : <h1 className="text-xl font-semibold">Live flow</h1>}
          <span role="status" className="inline-flex items-center gap-1.5 text-xs text-slate-600 dark:text-slate-300">
            <span aria-hidden="true" className={`h-2 w-2 rounded-full ${connected && !paused ? 'bg-emerald-500' : 'bg-slate-400'}`} />
            {paused ? 'Paused' : connected ? 'Live' : error ? 'Reconnecting' : 'Connecting'}
          </span>
          {snapshot && <span className="text-xs tabular-nums text-slate-500 dark:text-slate-400">
            {snapshot.requests.toLocaleString()} requests · {snapshot.errors.toLocaleString()} with errors
          </span>}
        </div>
        <div className="flex flex-wrap items-center gap-2 text-xs">
          <Select aria-label="Flow time window" className={field} disabled={paused} value={filters.window}
            onValueChange={(value) => setFilters({ ...filters, window: Number(value) as FlowWindow })}>
            {windows.map(({ seconds, label }) => <SelectItem key={seconds} value={seconds}>{label}</SelectItem>)}
          </Select>
          <Select aria-label="Flow gateway" className={field} disabled={paused} value={filters.gateway}
            onValueChange={(value) => setFilters({ ...filters, gateway: value, combo: '' })}>
            <SelectItem value="">All gateways</SelectItem>
            {gateways.map((gateway) => <SelectItem key={gateway} value={gateway ?? ''}>{gateway}</SelectItem>)}
          </Select>
          <Select aria-label="Flow combo" className={field} disabled={paused} value={filters.combo}
            onValueChange={(value) => setFilters({ ...filters, combo: value })}>
            <SelectItem value="">All combos</SelectItem>
            {combos.map((combo) => <SelectItem key={combo} value={combo ?? ''}>{combo}</SelectItem>)}
          </Select>
          <label className="inline-flex items-center gap-1.5 px-1">
            <input type="checkbox" disabled={paused} checked={filters.errors_only}
              onChange={(e) => setFilters({ ...filters, errors_only: e.target.checked })} />
            Errors only
          </label>
          <button type="button" className={button} onClick={() => setPaused((value) => !value)}>
            {paused ? <Play size={13} /> : <Pause size={13} />}{paused ? 'Resume' : 'Pause'}
          </button>
          {compact ? (
            <a className={button} href={buildHref('live-flow')} onClick={(e) => {
              if (isModifiedEvent(e)) return;
              e.preventDefault();
              onNavigate('live-flow');
            }}><ArrowUpRight size={13} /> Open Live</a>
          ) : typeof document.documentElement.requestFullscreen === 'function' && (
            <button aria-label="Toggle fullscreen" type="button" className={button} onClick={() => {
              const change = document.fullscreenElement ? document.exitFullscreen() : section.current?.requestFullscreen();
              void change?.catch(() => {});
            }}><Maximize size={14} /></button>
          )}
        </div>
      </div>

      <div className={`overflow-x-auto ${compact ? 'h-60' : 'h-[calc(100dvh-15rem)] min-h-[28rem] fullscreen:flex-1'}`}>
        <div className="flex h-full min-w-[640px] flex-col">
          <div className="relative h-8 shrink-0 border-b border-slate-100 text-[11px] font-medium text-slate-500 dark:border-slate-800/60 dark:text-slate-400">
            {columns.map((column, i) => {
              const fraction = i / (columns.length - 1);
              const offset = CHART_LEFT - fraction * (CHART_LEFT + CHART_RIGHT + NODE_WIDTH);
              return <span key={i} className="absolute top-2 truncate"
                style={{ left: `calc(${fraction * 100}% + (${offset}px))`, maxWidth: `${100 / columns.length}%` }}>
                {column}
              </span>;
            })}
          </div>
          {snapshot && graph && graph.nodes.length ? (
            <FlowCanvas graph={graph} paused={paused} reduced={reduced} inbox={inbox}
              onNode={(node) => onNavigate('usage', flowLogsQuery(snapshot, filters, node))} />
          ) : (
            <div className="grid flex-1 place-items-center px-5 text-center text-sm text-slate-500">
              {error ? `Live stream unavailable: ${error}` : snapshot ? 'No requests in this window.' : 'Waiting for the first snapshot…'}
            </div>
          )}
        </div>
      </div>
      <div className="flex flex-wrap items-center gap-4 border-t border-slate-200 px-4 py-2 text-xs text-slate-600 dark:border-slate-800 dark:text-slate-300">
        {(['success', 'fallback', 'error'] as const).map((label) => (
          <span key={label} className="inline-flex items-center gap-1.5 capitalize">
            <span aria-hidden="true" className="h-2 w-2 rounded-full" style={{ backgroundColor: colors[label] }} />{label}
          </span>
        ))}
      </div>
    </section>
  );
}
