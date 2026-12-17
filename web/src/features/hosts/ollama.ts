import { emptyCombo, emptyProvider } from '../../pages/gateway-group/helpers';
import type { GatewayConfig, GatewayGroupConfig, HostMetrics } from '../../types';

export interface LocalModel {
  name: string;
  size?: number;
  size_vram?: number;
  expires_at?: string;
  details?: { family?: string; parameter_size?: string; quantization_level?: string };
}

export interface ModelInfo extends Pick<LocalModel, 'details'> {
  capabilities?: string[];
  model_info?: Record<string, unknown>;
  parameters?: string;
  license?: string;
  template?: string;
}

export interface PullProgress {
  status?: string;
  completed?: number;
  total?: number;
  digest?: string;
  error?: string;
}

// The server sends one JSON data line per SSE event, with optional heartbeat comments.
export async function readPull(response: Response, update: (progress: PullProgress) => void) {
  const reader = response.body?.getReader();
  const interrupted = new Error('Progress connection lost. Check background pulls for updates.');
  if (!reader) throw interrupted;
  const decoder = new TextDecoder();
  let pending = '';
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) throw interrupted;
      pending += decoder.decode(value, { stream: true });
      const lines = pending.split('\n');
      pending = lines.pop()!;
      for (const line of lines) {
        if (!line.startsWith('data:')) continue;
        const event: PullProgress = JSON.parse(line.slice(5));
        if (event.error) throw new Error(event.error);
        if (!event.status) throw interrupted;
        update(event);
        if (event.status === 'success') return;
      }
    }
  } finally {
    await reader.cancel().catch(() => {});
  }
}

export function memoryFit(bytes: number | undefined, latest: HostMetrics['latest']) {
  if (!bytes || !latest) return null;
  const kind = latest.profile.gpu_kind;
  if (!kind) return null;
  const dedicated = kind === 'amd' || kind === 'nvidia';
  const capacity = dedicated ? latest.sample.vram_mib : latest.sample.ram_mib;
  if (!capacity) return null;
  const label = dedicated ? 'VRAM' : kind === 'apple_silicon' ? 'unified memory' : 'RAM';
  const ratio = bytes / (capacity * 1024 * 1024);
  const fit = ratio > 1 ? 'Exceeds' : ratio > 0.8 ? 'Tight fit in' : 'Likely fits in';
  return fit + ' ' + (capacity / 1024).toFixed(1) + ' GiB ' + label;
}

export function embeddingOnly(info?: ModelInfo) {
  return !!info?.capabilities?.includes('embedding') && !info.capabilities.includes('completion');
}

export function compatible(group: GatewayGroupConfig, info: ModelInfo) {
  if (!group.enabled) return false;
  if (!info.capabilities?.length) return group.kind === 'llm' || group.kind === 'embedding';
  return group.kind === 'embedding' ? info.capabilities.includes('embedding')
    : group.kind === 'llm' && info.capabilities.includes('completion');
}

// Work on a fresh provider so unrelated upstream credentials are never inherited.
export function addModelRoute(draft: GatewayConfig, gateway: string, host: string,
  model: string, info: ModelInfo, id: string) {
  const group = draft.gateways?.[gateway];
  if (!draft.hosts?.[host] || !group || !compatible(group, info)) {
    throw new Error('Select a compatible gateway and applied host.');
  }
  if (!/^[a-zA-Z0-9][a-zA-Z0-9._-]*$/.test(id)) {
    throw new Error('Use letters, numbers, dots, underscores or hyphens. Start with a letter or number.');
  }
  if (id in group.providers || group.combos.some((c) => c.id === id || c.aliases?.includes(id))) {
    throw new Error('This provider, combo or alias already exists. Choose another name.');
  }
  const combo = emptyCombo(id, group.kind);
  combo.id = id;
  const target = combo.targets[0];
  target.model = model;
  if (group.kind === 'llm') {
    target.supports_vision = !!info.capabilities?.includes('vision');
    target.supports_tools = !!info.capabilities?.includes('tools');
  }
  group.providers[id] = { ...emptyProvider(group.kind), host };
  group.combos.push(combo);
}
