import { expect, test } from 'bun:test';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { renderToStaticMarkup } from 'react-dom/server';
import { OllamaPanel } from '../src/features/hosts/OllamaPanel';
import { HostSettings } from '../src/features/hosts/HostSettings';
import type { ComputeHost, GatewayConfig } from '../src/types';

const host: ComputeHost = {
  host: 'gpu.local',
  user: 'runner',
  port: 22,
  auth: 'key',
  ollama: { host: '127.0.0.1', port: 11434 },
};

function settings(active: ComputeHost, enabled = true, canStore = true) {
  const client = new QueryClient();
  client.setQueryData(['gateway', 'hosts'], {
    hosts: [{ name: 'gpu', config: active, status: 'missing_secret' }],
    secret_key_configured: canStore,
    revision: 'test',
  });
  const config = {
    hosts: { gpu: active },
    master_access_token: { enabled },
    ui: { enabled: true },
  } as GatewayConfig;
  const html = renderToStaticMarkup(
    <QueryClientProvider client={client}>
      <HostSettings draft={config} />
    </QueryClientProvider>,
  );
  client.clear();
  return html;
}

test('hosts list shows the active SSH login and status without exposing credentials', () => {
  const html = settings({ ...host, fingerprint: 'SHA256:fixture' });
  expect(html).toContain('runner@gpu.local:22');
  expect(html).toContain('missing secret');
  expect(html).toContain('Add host');
  expect(html).not.toContain('name="password"');
  expect(html).not.toContain('Get fingerprint');
  expect(settings(host, true, false)).toContain('Set OPEN_GATEWAY_SECRET_KEY');
  expect(settings(host, false)).toContain('Enable the dashboard and master access token');
});

test('reopening Ollama renders background job progress and errors without starting a new pull', () => {
  const client = new QueryClient();
  client.setQueryData(['gateway', 'hosts', 'gpu', 'ollama', host, 'pulls'], {
    pulls: [
      { model: 'qwen:4b', progress: { status: 'pulling', total: 100, completed: 42 } },
      { model: 'missing', progress: { error: 'manifest not found' } },
    ],
  });
  const draft = { hosts: { gpu: host } } as GatewayConfig;
  const html = renderToStaticMarkup(
    <QueryClientProvider client={client}>
      <OllamaPanel visible name="gpu" draft={draft} update={() => {}} latest={null} />
    </QueryClientProvider>,
  );
  expect(html).toContain('qwen:4b');
  expect(html).toContain('value="42"');
  expect(html).toContain('manifest not found');
  client.clear();
});
