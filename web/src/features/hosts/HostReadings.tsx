import type { HostMetrics, HostSample } from '../../types';

const hardware = {
  nvidia: 'NVIDIA · CUDA',
  amd: 'AMD · ROCm',
  apple_silicon: 'Apple Silicon · Metal',
  cpu: 'CPU only',
};

function memory(used: number | null, total: number | null) {
  if (!total) return null;
  const capacity = (total / 1024).toFixed(1) + ' GiB';
  return used == null ? capacity : (used / 1024).toFixed(1) + ' / ' + capacity;
}

export function HostReadings({ latest }: { latest: NonNullable<HostMetrics['latest']> }) {
  const { profile: p, sample: s, models } = latest;
  const values = [
    [p.gpu_kind === 'apple_silicon' ? 'Unified memory' : 'RAM', memory(s.ram_used_mib, s.ram_mib)],
    ['VRAM', memory(s.vram_used_mib, s.vram_mib)],
    ['GPU utilization', s.gpu_pct == null ? null : Math.round(s.gpu_pct) + '%'],
    ['GPU temperature', s.temp_c == null ? null : s.temp_c + ' °C'],
    ['GPU power', s.power_w == null ? null : s.power_w.toFixed(1) + ' W'],
    ['Load · 1 min', s.load?.toFixed(2)],
    ['Root disk', s.disk_pct == null ? null : s.disk_pct + '%'],
  ].filter(([, value]) => value != null);
  return (
    <div className="space-y-3 break-words">
      <p>{[p.distro || p.os, p.arch, p.gpu_kind && hardware[p.gpu_kind], p.chip,
        p.gpu_cores && p.gpu_cores + ' GPU cores'].filter(Boolean).join(' · ') || 'Hardware unavailable'}</p>
      <p className="text-muted-text">
        {['Ollama', p.ollama_version, p.service_manager, 'port ' + p.ollama_port,
          p.ollama_in_path === false && 'CLI unavailable in SSH PATH'].filter(Boolean).join(' · ')}
      </p>
      {models && <p>Loaded models · {models.join(', ') || 'None'}</p>}
      {values.length ? (
        <dl className="grid gap-3 sm:grid-cols-2 xl:grid-cols-3">
          {values.map(([label, value]) => (
            <div key={label} className="rounded-lg border border-divider p-3">
              <dt className="text-xs text-muted-text">{label}</dt>
              <dd className="mt-1 text-lg font-semibold tabular-nums">{value}</dd>
            </div>
          ))}
        </dl>
      ) : <p>Metrics unavailable. Check SSH command permissions and installed tools.</p>}
    </div>
  );
}

function percent(used: number | null, total: number | null) {
  return used == null || !total ? null : Math.round((1000 * used) / total) / 10;
}

export function historySeries(history: HostSample[], unified: boolean) {
  const metrics: [string, (s: HostSample) => number | null][] = [
    [unified ? 'Unified memory' : 'RAM', (s) => percent(s.ram_used_mib, s.ram_mib)],
    ['VRAM', (s) => percent(s.vram_used_mib, s.vram_mib)],
    ['GPU', (s) => s.gpu_pct],
  ];
  return metrics.map(([name, read]) => ({
    name, type: 'line', symbolSize: 4, showSymbol: history.length < 10,
    data: history.map((s) => [s.at, read(s)]),
  })).filter((line) => line.data.some(([, value]) => value != null));
}
