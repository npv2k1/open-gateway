import { expect, test } from 'bun:test';
import { renderToStaticMarkup } from 'react-dom/server';
import { historySeries, HostReadings, rate, throughputSeries, uptime } from '../src/features/hosts/HostReadings';
import type { HostMetrics, HostSample } from '../src/types';

const sample: HostSample = {
  at: 1000, ram_mib: 8192, ram_used_mib: 4096, load: 0, disk_pct: 64,
  gpu_pct: null, vram_mib: null, vram_used_mib: null, temp_c: null, power_w: null,
};

test('Apple Silicon uses unified memory and hides unsupported GPU readings', () => {
  const latest: NonNullable<HostMetrics['latest']> = {
    ollama_up: true, sample, models: ['qwen:7b'],
    profile: {
      os: 'macOS', arch: 'arm64', distro: null, gpu_kind: 'apple_silicon', chip: 'Apple M2',
      gpu_cores: 10, service_manager: 'brew', ollama_version: '0.13', ollama_port: 11434,
      ollama_in_path: true,
    },
  };
  const html = renderToStaticMarkup(<HostReadings latest={latest} />);
  expect(html).toContain('Unified memory');
  expect(html).toContain('4.0 / 8.0 GiB');
  expect(html).toContain('qwen:7b');
  expect(html).not.toContain('GPU utilization');
  expect(html).not.toContain('VRAM');
  expect(historySeries([sample], true).map((line) => line.name)).toEqual(['Unified memory']);
});

test('history preserves zero utilization and gaps in GPU data', () => {
  const series = historySeries([sample, { ...sample, at: 2000, gpu_pct: 0,
    vram_mib: 4096, vram_used_mib: 1024 }], false);
  expect(series.map((line) => line.name)).toEqual(['RAM', 'VRAM', 'GPU']);
  expect(series[1].data[1]).toEqual([2000, 25]);
  expect(series[2].data).toEqual([[1000, null], [2000, 0]]);
});

test('CPU, swap, I/O, disks and processes render when reported', () => {
  const latest: NonNullable<HostMetrics['latest']> = {
    ollama_up: true, models: null,
    sample: { ...sample, cpu_pct: 42.5, load5: 0.5, load15: 0.25, swap_mib: 2048, swap_used_mib: 512,
      net_rx_bps: 1536, net_tx_bps: 0, disk_read_bps: 3 * 1024 * 1024, disk_write_bps: null, uptime_s: 90061 },
    profile: {
      os: 'Linux', arch: 'x86_64', distro: 'Ubuntu 24.04', gpu_kind: 'cpu', chip: null, gpu_cores: null,
      cpu_model: 'Intel i5-10400', cpu_cores: 12, service_manager: 'systemd', ollama_version: '0.13',
      ollama_port: 11434, ollama_in_path: true,
    },
    disks: [{ mount: '/', total_mib: 10240, used_mib: 9216 }],
    processes: [{ pid: 812, name: 'ollama', mem_pct: 41.5, rss_mib: 13312 }],
  };
  const html = renderToStaticMarkup(<HostReadings latest={latest} />);
  for (const text of ['42.5%', 'Intel i5-10400 · 12 cores', '0.00 / 0.50 / 0.25', '0.5 / 2.0 GiB',
    '1.5 KB/s / 0 B/s', '3.0 MB/s / —', '1d 1h', '9.0 / 10.0 GiB · 90%', 'ollama', '13.0 GiB']) {
    expect(html).toContain(text);
  }
  expect(html).not.toContain('CPU temperature');
  expect(rate(512)).toBe('512 B/s');
  expect(uptime(125)).toBe('2m');
  expect(throughputSeries([latest.sample]).map((line) => line.name)).toEqual(['Network in', 'Network out', 'Disk read']);
  expect(historySeries([latest.sample], false).map((line) => line.name)).toEqual(['CPU', 'RAM']);
});
