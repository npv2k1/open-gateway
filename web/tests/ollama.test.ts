import { expect, test } from 'bun:test';
import { editDraft } from '../src/features/configuration/draft';
import {
  addModelRoute, compatible, embeddingOnly, memoryFit, readPull,
  type PullProgress,
} from '../src/features/hosts/ollama';
import type { GatewayConfig, HostMetrics } from '../src/types';

function fixture() {
  return {
    hosts: { gpu: { host: 'gpu.local', user: 'runner' } },
    gateways: {
      chat: { kind: 'llm', enabled: true, providers: {}, combos: [] },
      vector: { kind: 'embedding', enabled: true, providers: {}, combos: [] },
    },
  } as unknown as GatewayConfig;
}

test('draft route uses the exact installed tag and capabilities without credentials', () => {
  const config = fixture();
  const change = (d: GatewayConfig) => addModelRoute(d, 'chat', 'gpu', 'org/qwen:4b',
    { capabilities: ['completion', 'tools'] }, 'local');
  const result = editDraft(config, change);
  expect(result.gateways?.chat.providers.local).toMatchObject({
    host: 'gpu', format: 'openai', api_key: null, base_url: '',
  });
  expect(result.gateways?.chat.combos[0].targets[0]).toMatchObject({
    model: 'org/qwen:4b', provider: 'local', supports_tools: true, supports_vision: false,
  });
  expect(config.gateways?.chat.combos).toHaveLength(0);
  expect(() => editDraft(result, change)).toThrow('already exists');
});

test('embedding models require a compatible enabled group', () => {
  const d = fixture();
  const info = { capabilities: ['embedding'] };
  expect(embeddingOnly(info)).toBe(true);
  expect(compatible(d.gateways!.chat, info)).toBe(false);
  expect(compatible({ ...d.gateways!.vector, enabled: false }, info)).toBe(false);
  addModelRoute(d, 'vector', 'gpu', 'bge:latest', info, 'search');
  expect(d.gateways?.vector.providers.search.format).toBe('openai_embedding');
  expect(() => addModelRoute(d, 'chat', 'gpu', 'bge', info, 'bad')).toThrow();
});

test('memory estimates distinguish VRAM, unified memory and CPU RAM', () => {
  const fit = (gpu_kind: string, gib: number) => memoryFit(gib * 2 ** 30, {
    profile: { gpu_kind }, sample: { ram_mib: 16384, vram_mib: 8192 },
  } as HostMetrics['latest']);
  expect(fit('nvidia', 10)).toContain('Exceeds 8.0 GiB VRAM');
  expect(fit('amd', 7)).toContain('Tight fit');
  expect(fit('apple_silicon', 10)).toContain('Likely fits in 16.0 GiB unified memory');
  expect(fit('cpu', 10)).toContain('16.0 GiB RAM');
  expect(memoryFit(1024, null)).toBeNull();
});

test('SSE progress survives partial data lines, comments and multiple events', async () => {
  const events: PullProgress[] = [];
  const response = new Response(new ReadableStream({
    start(controller) {
      for (const piece of [': ping\n\nda', 'ta: {"status":"pulling","completed":4,"total":8}\r\n\r\ndata: {"status":"success"}\n\n']) {
        controller.enqueue(new TextEncoder().encode(piece));
      }
      controller.close();
    },
  }));
  await readPull(response, (event) => events.push(event));
  expect(events).toEqual([{ status: 'pulling', completed: 4, total: 8 }, { status: 'success' }]);
});

test('SSE shows the server error when Ollama cannot find a manifest', async () => {
  const response = new Response('data: {"error":"pull model manifest: file does not exist"}\n\n');
  await expect(readPull(response, () => {})).rejects.toThrow('pull model manifest: file does not exist');
});

test('pull cannot complete on premature EOF or an upstream error', async () => {
  for (const event of ['{"status":"verifying"}', '{"error":"failed"}']) {
    await expect(readPull(new Response('data: ' + event + '\n\n'), () => {})).rejects.toThrow();
  }
});
