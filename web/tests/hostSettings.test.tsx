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

function settings(active: ComputeHost, draft = active, enabled = true) {
  const client = new QueryClient();
  client.setQueryData(['gateway', 'hosts'], {
    hosts: [{ name: 'gpu', config: active, status: 'missing_secret' }],
    secret_key_configured: true,
    revision: 'test',
  });
  const config = {
    hosts: { gpu: draft },
    master_access_token: { enabled },
    ui: { enabled: true },
  } as GatewayConfig;
  const html = renderToStaticMarkup(
    <QueryClientProvider client={client}>
      <HostSettings draft={config} update={() => {}} />
    </QueryClientProvider>,
  );
  client.clear();
  return html;
}

test('SSH credentials require a matching applied host, confirmed key and admin guard', () => {
  const pinned = { ...host, fingerprint: 'SHA256:fixture' };
  expect(settings(host)).toContain('Get fingerprint');
  expect(settings(host)).not.toContain('name="private_key"');
  expect(settings(host, pinned)).not.toContain('name="private_key"');
  expect(settings(pinned, { ...pinned, user: 'other' })).not.toContain('name="private_key"');
  expect(settings(pinned, pinned, false)).not.toContain('name="private_key"');
  expect(settings(pinned)).toContain('name="private_key"');
  expect(settings(pinned)).toContain('name="passphrase"');
  expect(settings(pinned)).toContain('<details open=""');
  expect(settings(pinned)).toContain('re-enter the SSH credential');
  const password = settings({ ...pinned, auth: 'password' });
  expect(password).toContain('name="password"');
  expect(password).not.toContain('name="private_key"');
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
