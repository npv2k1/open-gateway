import { expect, test } from 'bun:test';
import { renderToStaticMarkup } from 'react-dom/server';
import { historySeries, HostReadings } from '../src/features/hosts/HostReadings';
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
