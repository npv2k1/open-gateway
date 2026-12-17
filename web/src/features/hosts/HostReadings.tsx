import type { ReactNode } from 'react';
import type { HostMetrics, HostSample } from '../../types';

type Latest = NonNullable<HostMetrics['latest']>;

const hardware = {
  nvidia: 'NVIDIA · CUDA',
  amd: 'AMD · ROCm',
  apple_silicon: 'Apple Silicon · Metal',
  cpu: 'CPU only',
};

const gib = (mib: number) => (mib / 1024).toFixed(1);

function memory(used: number | null | undefined, total: number | null | undefined) {
  if (!total) return null;
  return used == null ? gib(total) + ' GiB' : gib(used) + ' / ' + gib(total) + ' GiB';
}

export function rate(bps: number | null | undefined) {
  if (bps == null) return null;
  const units = ['B/s', 'KB/s', 'MB/s', 'GB/s'];
  let value = bps;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return (unit ? value.toFixed(1) : Math.round(value)) + ' ' + units[unit];
}

export function uptime(seconds: number | null | undefined) {
  if (seconds == null) return null;
  const d = Math.floor(seconds / 86400);
  const h = Math.floor((seconds % 86400) / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  return d ? `${d}d ${h}h` : h ? `${h}h ${m}m` : `${m}m`;
}

const pair = (a: string | null, b: string | null) =>
  a == null && b == null ? null : `${a ?? '—'} / ${b ?? '—'}`;

function Bar({ value }: { value: number | null }) {
  if (value == null) return null;
  const tone = value >= 90 ? 'bg-red-500' : value >= 75 ? 'bg-amber-500' : 'bg-blue-500';
  return (
    <div className="mt-2 h-1.5 overflow-hidden rounded bg-divider">
      <div className={'h-full ' + tone} style={{ width: Math.min(100, value) + '%' }} />
    </div>
  );
}

function share(used: number | null | undefined, total: number | null | undefined) {
  return used == null || !total ? null : Math.round((1000 * used) / total) / 10;
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="space-y-2">
      <h3 className="text-xs font-semibold uppercase tracking-wide text-muted-text">{title}</h3>
      {children}
    </section>
  );
}

export function HostReadings({ latest }: { latest: Latest }) {
  const { profile: p, sample: s, models } = latest;
  const unified = p.gpu_kind === 'apple_silicon';
  const gpus = latest.gpus ?? [];
  const cards: [string, string | null | undefined, number | null][] = [
    ['CPU', s.cpu_pct == null ? null : s.cpu_pct.toFixed(1) + '%', s.cpu_pct ?? null],
    [
      'Load · 1 / 5 / 15 min',
      s.load == null ? null : [s.load, s.load5, s.load15].map((v) => v?.toFixed(2) ?? '—').join(' / '),
      p.cpu_cores && s.load != null ? (100 * s.load) / p.cpu_cores : null,
    ],
    [unified ? 'Unified memory' : 'RAM', memory(s.ram_used_mib, s.ram_mib), share(s.ram_used_mib, s.ram_mib)],
    ['Swap', memory(s.swap_used_mib, s.swap_mib), share(s.swap_used_mib, s.swap_mib)],
    ['VRAM', memory(s.vram_used_mib, s.vram_mib), share(s.vram_used_mib, s.vram_mib)],
    ['GPU utilization', s.gpu_pct == null ? null : Math.round(s.gpu_pct) + '%', s.gpu_pct],
    ['GPU temperature', s.temp_c == null ? null : s.temp_c + ' °C', null],
    ['GPU power', s.power_w == null ? null : s.power_w.toFixed(1) + ' W', null],
    ['CPU temperature', s.cpu_temp_c == null ? null : s.cpu_temp_c.toFixed(1) + ' °C', null],
    ['Network · in / out', pair(rate(s.net_rx_bps), rate(s.net_tx_bps)), null],
    ['Disk I/O · read / write', pair(rate(s.disk_read_bps), rate(s.disk_write_bps)), null],
    ['Uptime', uptime(s.uptime_s), null],
  ];
  const values = cards.filter(([, value]) => value != null);
  const cpu = [p.cpu_model, p.cpu_cores && p.cpu_cores + ' cores'].filter(Boolean).join(' · ');
  return (
    <div className="space-y-4 break-words">
      <div className="space-y-1">
        <p>
          {[p.distro || p.os, p.arch, p.gpu_kind && hardware[p.gpu_kind], p.chip,
            p.gpu_cores && p.gpu_cores + ' GPU cores'].filter(Boolean).join(' · ') || 'Hardware unavailable'}
        </p>
        {cpu && <p className="text-muted-text">CPU · {cpu}</p>}
        <p className="text-muted-text">
          {['Ollama', p.ollama_version, p.service_manager, 'port ' + p.ollama_port,
            p.ollama_in_path === false && 'CLI unavailable in SSH PATH'].filter(Boolean).join(' · ')}
        </p>
        {models && <p>Loaded models · {models.join(', ') || 'None'}</p>}
      </div>
      {values.length ? (
        <dl className="grid gap-3 sm:grid-cols-2 xl:grid-cols-3">
          {values.map(([label, value, percent]) => (
            <div key={label} className="rounded-lg border border-divider p-3">
              <dt className="text-xs text-muted-text">{label}</dt>
              <dd className="mt-1 text-lg font-semibold tabular-nums">{value}</dd>
              <Bar value={percent} />
            </div>
          ))}
        </dl>
      ) : <p>Metrics unavailable. Check SSH command permissions and installed tools.</p>}
      {gpus.length > 1 && (
        <Section title={`GPUs · ${gpus.length}`}>
          <table className="w-full text-left text-xs tabular-nums">
            <thead className="text-muted-text">
              <tr><th className="py-1">GPU</th><th>VRAM</th><th>Util</th><th>Temp</th><th>Power</th></tr>
            </thead>
            <tbody>
              {gpus.map((g, i) => (
                <tr key={i} className="border-t border-divider">
                  <td className="py-1.5">#{i} {g.name}</td>
                  <td>{memory(g.vram_used_mib, g.vram_mib) ?? '—'}</td>
                  <td>{g.gpu_pct == null ? '—' : Math.round(g.gpu_pct) + '%'}</td>
                  <td>{g.temp_c == null ? '—' : g.temp_c + ' °C'}</td>
                  <td>{g.power_w == null ? '—' : g.power_w.toFixed(0) + ' W'}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </Section>
      )}
      {!!latest.disks?.length && (
        <Section title="Disks">
          <div className="grid gap-2 sm:grid-cols-2">
            {latest.disks.map((d) => {
              const used = share(d.used_mib, d.total_mib);
              return (
                <div key={d.mount} className="rounded-lg border border-divider p-3 text-xs">
                  <div className="flex justify-between gap-2">
                    <span className="truncate font-mono" title={d.mount}>{d.mount}</span>
                    <span className="tabular-nums">{memory(d.used_mib, d.total_mib)} · {used}%</span>
                  </div>
                  <Bar value={used} />
                </div>
              );
            })}
          </div>
        </Section>
      )}
      {!!latest.processes?.length && (
        <Section title="Top processes by memory">
          <table className="w-full text-left text-xs tabular-nums">
            <thead className="text-muted-text">
              <tr><th className="py-1">PID</th><th>Process</th><th>Memory</th><th>% RAM</th></tr>
            </thead>
            <tbody>
              {latest.processes.map((proc) => (
                <tr key={proc.pid} className="border-t border-divider">
                  <td className="py-1.5">{proc.pid}</td>
                  <td className="break-all font-mono">{proc.name}</td>
                  <td>{proc.rss_mib >= 1024 ? gib(proc.rss_mib) + ' GiB' : proc.rss_mib + ' MiB'}</td>
                  <td>{proc.mem_pct == null ? '—' : proc.mem_pct.toFixed(1) + '%'}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </Section>
      )}
    </div>
  );
}

type Read = (s: HostSample) => number | null | undefined;

function lines(history: HostSample[], metrics: [string, Read][]) {
  return metrics.map(([name, read]) => ({
    name, type: 'line', symbolSize: 4, showSymbol: history.length < 10,
    data: history.map((s) => [s.at, read(s) ?? null]),
  })).filter((line) => line.data.some(([, value]) => value != null));
}

export function historySeries(history: HostSample[], unified: boolean) {
  return lines(history, [
    ['CPU', (s) => s.cpu_pct],
    [unified ? 'Unified memory' : 'RAM', (s) => share(s.ram_used_mib, s.ram_mib)],
    ['VRAM', (s) => share(s.vram_used_mib, s.vram_mib)],
    ['GPU', (s) => s.gpu_pct],
  ]);
}

export function throughputSeries(history: HostSample[]) {
  return lines(history, [
    ['Network in', (s) => s.net_rx_bps],
    ['Network out', (s) => s.net_tx_bps],
    ['Disk read', (s) => s.disk_read_bps],
    ['Disk write', (s) => s.disk_write_bps],
  ]);
}
