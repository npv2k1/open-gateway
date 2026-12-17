import { useState } from 'react';
import { useMutation, useQuery } from '@tanstack/react-query';
import { EChart, chartTheme, useDarkMode } from '../components/EChart';
import { HostReadings, historySeries } from '../features/hosts/HostReadings';
import { HostSettings } from '../features/hosts/HostSettings';
import { api } from '../lib/api';
import { Button } from '../shared/ui';
import type { GatewayConfig, HostMetrics } from '../types';

function History({ data }: { data: HostMetrics }) {
  const theme = chartTheme(useDarkMode());
  const series = historySeries(data.history, data.latest?.profile.gpu_kind === 'apple_silicon');
  if (!series.length) return null;
  return (
    <section aria-label="Memory and GPU history">
      <h3 className="mb-3 font-medium">Utilization · last hour</h3>
      <EChart option={{
        animation: false, series,
        color: ['#3b82f6', '#0d9488', '#f59e0b'],
        legend: { textStyle: { color: theme.text } },
        tooltip: { trigger: 'axis', valueFormatter: (v: number) => v == null ? '—' : v + '%' },
        grid: { left: 52, right: 22, top: 44, bottom: 36 },
        xAxis: { type: 'time', axisLabel: { color: theme.text, hideOverlap: true } },
        yAxis: { type: 'value', min: 0, max: 100, axisLabel: { formatter: '{value}%', color: theme.text },
          splitLine: { lineStyle: { color: theme.grid } } },
      }} />
    </section>
  );
}

function HostDetail({ name }: { name: string }) {
  const [since, setSince] = useState<number | null>(null);
  const metrics = useQuery({
    queryKey: ['gateway', 'hosts', name, 'metrics'],
    queryFn: ({ signal }) => api.hostMetrics(name, signal),
    refetchInterval: (query) =>
      since != null && (query.state.data?.latest?.sample.at ?? 0) <= since ? 3000 : 15000,
  });
  const data = metrics.data;
  const latest = data?.latest;
  const connected = data?.status === 'connected';
  const detect = useMutation({
    mutationFn: () => api.detectHost(name),
    onSuccess: () => setSince(latest?.sample.at ?? 0),
  });
  const waiting = connected && since != null && (latest?.sample.at ?? 0) <= since;
  return (
    <article className="min-w-0 space-y-4 rounded-xl border border-divider bg-panel p-5">
      <header className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="break-all text-lg font-semibold">{name}</h2>
        <Button size="sm" variant="secondary" disabled={!connected || detect.isPending || waiting}
          onClick={() => detect.mutate()}>
          {waiting || detect.isPending ? 'Detecting…' : 'Detect again'}
        </Button>
      </header>
      {metrics.error && <p role="alert">Could not refresh metrics. Check admin access.</p>}
      {detect.error && <p role="alert">Detection failed. Check the SSH connection.</p>}
      {metrics.isPending && <p>Loading metrics…</p>}
      {data && !connected && <p role="status">Tunnel {data.status.replaceAll('_', ' ')}. Live metrics paused.</p>}
      {connected && !latest && <p role="status">Waiting for the first sample…</p>}
      {latest && (
        <>
          <p className="text-xs text-muted-text">Last sample · {new Date(latest.sample.at).toLocaleString()}</p>
          <HostReadings latest={latest} />
        </>
      )}
      {data && <History data={data} />}
    </article>
  );
}

export default function ComputeHostsPage({ draft, update }: {
  draft: GatewayConfig;
  update: (change: (d: GatewayConfig) => void) => void;
}) {
  const [selected, setSelected] = useState('');
  const enabled = draft.master_access_token.enabled && draft.ui.enabled;
  const query = useQuery({
    queryKey: ['gateway', 'hosts'],
    queryFn: ({ signal }) => api.getHosts(signal),
    enabled, refetchInterval: 15000,
  });
  const hosts = enabled ? query.data?.hosts ?? [] : [];
  const active = hosts.find((h) => h.name === selected) ?? hosts[0];
  return (
    <div className="space-y-5 text-sm">
      <header>
        <h1 className="text-xl font-semibold">Compute Hosts</h1>
        <p className="mt-1 text-muted-text">SSH connections and resource usage · refreshes every 15 seconds</p>
      </header>
      {enabled && query.isPending && <p>Loading hosts…</p>}
      {query.error && <p role="alert">Could not load hosts. Check admin access.</p>}
      {active ? (
        <div className="grid items-start gap-4 lg:grid-cols-[16rem_minmax(0,1fr)]">
          <nav className="space-y-2" aria-label="Compute hosts">
            {hosts.map(({ name, status, config }) => (
              <button key={name} aria-pressed={active.name === name} onClick={() => setSelected(name)}
                className="block w-full break-all rounded-lg border border-divider bg-panel p-3 text-left hover:border-current aria-pressed:ring-2 aria-pressed:ring-blue-500">
                <strong>{name}</strong>
                <span className="block text-xs text-muted-text">{config.host}</span>
                <span className="mt-2 block text-xs">{status.replaceAll('_', ' ')}</span>
              </button>
            ))}
          </nav>
          <HostDetail key={active.name} name={active.name} />
        </div>
      ) : enabled && query.isSuccess && <p>No active hosts. Add a host below and apply your changes.</p>}
      <details open={!active}>
        <summary className="mb-3 cursor-pointer font-medium">Manage hosts and credentials</summary>
        <HostSettings draft={draft} update={update} />
      </details>
    </div>
  );
}
