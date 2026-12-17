import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { api } from '../../lib/api';
import { Button, Dialog, Input, Textarea } from '../../shared/ui';
import type { ComputeHost, GatewayConfig } from '../../types';

type Update = (change: (draft: GatewayConfig) => void) => void;
type Mode = { name: string; host?: ComputeHost } | null;

const statusText = (status: string) => status.replaceAll('_', ' ');

export function HostSettings({ draft }: { draft: GatewayConfig; update?: Update; inlineHost?: string }) {
  const enabled = draft.master_access_token.enabled && draft.ui.enabled;
  const client = useQueryClient();
  const active = useQuery({
    queryKey: ['gateway', 'hosts'],
    queryFn: ({ signal }) => api.getHosts(signal),
    enabled,
  });
  const [mode, setMode] = useState<Mode>(null);
  const [removing, setRemoving] = useState<string | null>(null);
  const [error, setError] = useState('');
  const hosts = active.data?.hosts ?? [];
  const canStore = !!active.data?.secret_key_configured;
  return (
    <section className="space-y-3 rounded-xl border border-divider bg-panel p-5 text-sm">
      <div className="flex items-center justify-between gap-2">
        <h2 className="font-semibold">Compute hosts</h2>
        <Button size="sm" variant="secondary" disabled={!enabled || !canStore} onClick={() => setMode({ name: '' })}>
          Add host
        </Button>
      </div>
      <p className="text-xs text-muted-text">
        Enter the SSH login and connect. The gateway checks the login before saving, trusts the
        server&apos;s SSH key on first connect and encrypts the password or key. Use a dedicated
        account without sudo.
      </p>
      {!enabled && (
        <p role="status">Enable the dashboard and master access token to manage compute hosts.</p>
      )}
      {active.error && <p role="alert">Could not load hosts. Check admin access.</p>}
      {active.data && !canStore && (
        <p role="alert">Set OPEN_GATEWAY_SECRET_KEY on the gateway before adding hosts.</p>
      )}
      {error && <p role="alert">{error}</p>}
      {hosts.map(({ name, config, status }) => (
        <div key={name} className="flex flex-wrap items-center gap-2 border-t border-divider pt-3">
          <strong>{name}</strong>
          <code className="break-all text-xs">
            {config.user}@{config.host}:{config.port}
          </code>
          <span className="mr-auto text-xs text-muted-text">{statusText(status)}</span>
          <Button size="sm" variant="ghost" disabled={!canStore} onClick={() => setMode({ name, host: config })}>
            Edit
          </Button>
          <Button size="sm" variant="ghost" onClick={() => setRemoving(name)}>
            Remove
          </Button>
        </div>
      ))}
      {mode && (
        <HostForm
          key={mode.name}
          mode={mode}
          taken={hosts.map((h) => h.name)}
          onDone={() => {
            setMode(null);
            void client.invalidateQueries({ queryKey: ['gateway', 'hosts'] });
          }}
          onCancel={() => setMode(null)}
        />
      )}
      <Dialog
        open={removing != null}
        onOpenChange={(open) => !open && setRemoving(null)}
        title={`Remove ${removing}?`}
        footer={
          <>
            <Button variant="secondary" onClick={() => setRemoving(null)}>Cancel</Button>
            <Button
              variant="danger"
              onClick={async () => {
                const name = removing!;
                setRemoving(null);
                setError('');
                try {
                  await api.removeHost(name);
                } catch (e) {
                  setError(`Could not remove ${name}: ${(e as Error).message}. Remove providers that use this host first.`);
                } finally {
                  void client.invalidateQueries({ queryKey: ['gateway', 'hosts'] });
                }
              }}
            >
              Remove host
            </Button>
          </>
        }
      >
        This disconnects the host and deletes its saved SSH credential.
      </Dialog>
    </section>
  );
}

function HostForm({ mode, taken, onDone, onCancel }: {
  mode: NonNullable<Mode>;
  taken: string[];
  onDone: () => void;
  onCancel: () => void;
}) {
  const editing = !!mode.host;
  const [auth, setAuth] = useState<'password' | 'key'>(mode.host?.auth ?? 'password');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [newKey, setNewKey] = useState<string | null>(null);
  const [done, setDone] = useState('');

  async function submit(form: HTMLFormElement, trust = false) {
    const data = new FormData(form);
    const text = (key: string) => String(data.get(key) ?? '').trim();
    const name = text('name');
    if (!editing && taken.includes(name)) return setError('Choose a unique host name.');
    const config: ComputeHost = {
      host: text('host'),
      port: Number(data.get('port')),
      user: text('user'),
      auth,
      ollama: { host: text('remote') || '127.0.0.1', port: Number(data.get('remotePort')) || 11434 },
    };
    const password = String(data.get('password') ?? '');
    const privateKey = String(data.get('private_key') ?? '');
    const secret =
      auth === 'password'
        ? password && { password }
        : privateKey.trim() && { private_key: privateKey, passphrase: String(data.get('passphrase') ?? '') || undefined };
    setBusy(true);
    setError('');
    setNewKey(null);
    try {
      const result = await api.connectHost(name, { config, secret: secret || undefined, trust_new_key: trust });
      setDone(
        result.first_use
          ? `Connected. SSH key ${result.fingerprint} is now trusted for this host.`
          : 'Connected and saved.',
      );
      setTimeout(onDone, 1500);
    } catch (e) {
      const err = e as Error & { data?: { key_changed?: boolean; fingerprint?: string } };
      setError(err.message);
      if (err.data?.key_changed) setNewKey(err.data.fingerprint ?? '');
    } finally {
      setBusy(false);
    }
  }

  const keep = editing && auth === mode.host?.auth;
  return (
    <form
      className="grid gap-3 border-t border-divider pt-3 sm:grid-cols-3"
      autoComplete="off"
      onSubmit={(event) => {
        event.preventDefault();
        void submit(event.currentTarget);
      }}
    >
      <label>
        Name
        <Input required readOnly={editing} name="name" defaultValue={mode.name}
          placeholder="gpu-box" pattern="[A-Za-z0-9_.\-]+" />
      </label>
      <label>
        SSH host
        <Input required name="host" defaultValue={mode.host?.host} placeholder="192.168.1.20" />
      </label>
      <label>
        SSH port
        <Input required name="port" type="number" min={1} max={65535} defaultValue={mode.host?.port ?? 22} />
      </label>
      <label>
        SSH user
        <Input required name="user" defaultValue={mode.host?.user} />
      </label>
      <fieldset className="flex items-end gap-4 sm:col-span-2">
        <legend className="sr-only">SSH authentication</legend>
        {(['password', 'key'] as const).map((value) => (
          <label key={value} className="flex items-center gap-1.5 pb-2">
            <input type="radio" name="auth" value={value} checked={auth === value}
              onChange={() => setAuth(value)} />
            {value === 'password' ? 'Password' : 'Private key'}
          </label>
        ))}
      </fieldset>
      {auth === 'password' ? (
        <label className="sm:col-span-3">
          Password
          <Input type="password" name="password" required={!keep} autoComplete="new-password"
            placeholder={keep ? 'Leave empty to keep the saved password' : undefined} />
        </label>
      ) : (
        <>
          <label className="sm:col-span-2">
            Private key
            <Textarea name="private_key" required={!keep} spellCheck={false} className="font-mono"
              placeholder={keep ? 'Leave empty to keep the saved key' : '-----BEGIN OPENSSH PRIVATE KEY-----'} />
          </label>
          <label>
            Passphrase (optional)
            <Input type="password" name="passphrase" autoComplete="new-password" />
          </label>
        </>
      )}
      <details className="sm:col-span-3" open={editing && mode.host?.ollama.port !== 11434}>
        <summary className="cursor-pointer text-xs text-muted-text">Ollama address on the host (default 127.0.0.1:11434)</summary>
        <div className="mt-2 grid gap-3 sm:grid-cols-3">
          <label>
            Ollama host
            <Input name="remote" defaultValue={mode.host?.ollama.host ?? '127.0.0.1'} />
          </label>
          <label>
            Ollama port
            <Input name="remotePort" type="number" min={1} max={65535} defaultValue={mode.host?.ollama.port ?? 11434} />
          </label>
        </div>
      </details>
      {error && <p role="alert" className="sm:col-span-3 text-red-600 dark:text-red-400">{error}</p>}
      {newKey != null && (
        <div className="sm:col-span-3 space-y-2">
          {newKey && <code className="block break-all text-xs">New key: {newKey}</code>}
          <Button size="sm" variant="danger" disabled={busy}
            onClick={(e) => void submit(e.currentTarget.form!, true)}>
            Trust the new key and connect
          </Button>
        </div>
      )}
      {done && <p role="status" className="sm:col-span-3 text-green-700 dark:text-green-400">{done}</p>}
      <div className="flex justify-end gap-2 sm:col-span-3">
        <Button variant="secondary" size="sm" disabled={busy} onClick={onCancel}>Cancel</Button>
        <Button type="submit" size="sm" disabled={busy || !!done}>
          {busy ? 'Connecting…' : editing ? 'Save and reconnect' : 'Connect'}
        </Button>
      </div>
    </form>
  );
}

export function HostConnection({ name, host, status }: { name: string; host: ComputeHost; status: string }) {
  const client = useQueryClient();
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState('');
  async function test() {
    setBusy(true);
    setMessage('');
    try {
      const result = await api.testHost(name);
      setMessage(
        result.ollama_reachable
          ? 'SSH connected. Ollama responded.'
          : result.status === 'connected'
            ? 'SSH connected. Ollama did not respond.'
            : statusText(result.status),
      );
    } catch {
      setMessage('Could not test the connection.');
    } finally {
      setBusy(false);
      void client.invalidateQueries({ queryKey: ['gateway', 'hosts'] });
    }
  }
  return (
    <div className="space-y-1 text-xs">
      <div className="flex flex-wrap items-center gap-2">
        <Button variant="secondary" size="sm" disabled={busy} onClick={() => void test()}>
          Test connection
        </Button>
        <span role="status">{busy ? 'Checking…' : message || statusText(status)}</span>
      </div>
      {host.fingerprint && <code className="block break-all text-muted-text">SSH key {host.fingerprint}</code>}
    </div>
  );
}
