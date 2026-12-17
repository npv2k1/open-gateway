import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { api } from '../../lib/api';
import { Button, Dialog, Input, Textarea } from '../../shared/ui';
import { RemoveFromDraft } from '../../shared/ui/DraftActions';
import type { ComputeHost, GatewayConfig } from '../../types';
import { sameConfig } from '../configuration/draft';

type Update = (change: (draft: GatewayConfig) => void) => void;

export function HostSettings({ draft, update, inlineHost }: { draft: GatewayConfig; update: Update; inlineHost?: string }) {
  const enabled = draft.master_access_token.enabled && draft.ui.enabled;
  const active = useQuery({
    queryKey: ['gateway', 'hosts'],
    queryFn: ({ signal }) => api.getHosts(signal),
    enabled,
  });
  const hosts = draft.hosts ?? {};
  const [editing, setEditing] = useState<string | null>(null);
  const [error, setError] = useState('');
  return (
    <section className="space-y-3 rounded-xl border border-divider bg-panel p-5 text-sm">
      <div className="flex items-center justify-between gap-2">
        <h2 className="font-semibold">Compute hosts</h2>
        <Button
          size="sm"
          variant="secondary"
          onClick={() => {
            setEditing('');
            setError('');
          }}
        >
          Add host
        </Button>
      </div>
      <p className="text-xs text-muted-text">
        Apply the host first, verify its SSH fingerprint, then store the credential separately. Use
        a dedicated account without sudo.
      </p>
      {!enabled && (
        <p role="status">Enable the dashboard and master access token to manage SSH credentials.</p>
      )}
      {active.error && <p role="alert">Could not load active hosts. Check admin access.</p>}
      {active.data && !active.data.secret_key_configured && (
        <p role="alert">Set OPEN_GATEWAY_SECRET_KEY on the gateway before storing credentials.</p>
      )}
      {Object.entries(hosts).map(([name, host]) => {
        const saved = active.data?.hosts.find((h) => h.name === name);
        return (
          <div key={name} className="space-y-2 border-t border-divider pt-3">
            <div className="flex flex-wrap items-center gap-2">
              <strong>{name}</strong>
              <code className="mr-auto break-all text-xs">
                {host.user}@{host.host}:{host.port} · {host.auth}
              </code>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => {
                  setEditing(name);
                  setError('');
                }}
              >
                Edit
              </Button>
              <RemoveFromDraft
                label={name}
                onRemove={() => {
                  setEditing(null);
                  update((d) => {
                    if (d.hosts) delete d.hosts[name];
                  });
                }}
                warning="Remove provider references first. Clear the stored credential separately before removing this host."
              />
            </div>
            {inlineHost === name ? null : enabled && active.data && saved && sameConfig(saved.config, host) ? (
              <HostConnection
                key={JSON.stringify(host)}
                revision={active.data.revision}
                name={name}
                host={host}
                status={saved.status}
                canStore={!!active.data?.secret_key_configured}
                update={update}
              />
            ) : (
              enabled &&
              active.data && (
                <p className="text-xs">Review and apply changes before testing this host.</p>
              )
            )}
          </div>
        );
      })}
      {editing !== null && (
        <form
          key={editing}
          className="grid gap-3 border-t border-divider pt-3 sm:grid-cols-3"
          onSubmit={(event) => {
            event.preventDefault();
            const data = new FormData(event.currentTarget);
            const name = String(data.get('name')).trim();
            if (!editing && (name in hosts || ['.', '..'].includes(name)))
              return setError('Choose a unique host name.');
            const previous = hosts[editing];
            const host = String(data.get('host')).trim();
            const port = Number(data.get('port'));
            const user = String(data.get('user')).trim();
            const auth = data.get('auth') === 'password' ? 'password' : 'key';
            const fingerprint =
              previous?.host === host && previous.port === port ? previous.fingerprint : undefined;
            update((d) => {
              d.hosts ??= {};
              d.hosts[name] = {
                host,
                port,
                user,
                auth,
                fingerprint,
                ollama: {
                  host: String(data.get('remote')).trim(),
                  port: Number(data.get('remotePort')),
                },
              };
            });
            setEditing(null);
          }}
        >
          {editing && <p className="sm:col-span-3">Changing the SSH address, port, user or authentication method clears the saved credential when applied. Re-enter it after saving.</p>}
          <label>
            Name
            <Input
              required
              readOnly={!!editing}
              name="name"
              defaultValue={editing}
              pattern="[A-Za-z0-9_.\-]+"
            />
          </label>
          <label>
            SSH host
            <Input required name="host" defaultValue={hosts[editing]?.host} />
          </label>
          <label>
            SSH port
            <Input
              required
              name="port"
              type="number"
              min={1}
              max={65535}
              defaultValue={hosts[editing]?.port ?? 22}
            />
          </label>
          <label>
            SSH user
            <Input required name="user" defaultValue={hosts[editing]?.user} />
          </label>
          <label>
            Ollama host on remote network
            <Input
              required
              name="remote"
              defaultValue={hosts[editing]?.ollama.host ?? '127.0.0.1'}
            />
          </label>
          <label>
            Ollama port
            <Input
              required
              name="remotePort"
              type="number"
              min={1}
              max={65535}
              defaultValue={hosts[editing]?.ollama.port ?? 11434}
            />
          </label>
          <fieldset className="flex flex-wrap items-center gap-3 sm:col-span-3">
            <legend>SSH authentication</legend>
            <label>
              <input
                type="radio"
                name="auth"
                value="key"
                defaultChecked={hosts[editing]?.auth !== 'password'}
              />{' '}
              Private key
            </label>
            <label>
              <input
                type="radio"
                name="auth"
                value="password"
                defaultChecked={hosts[editing]?.auth === 'password'}
              />{' '}
              Password
            </label>
            <Button
              className="ml-auto"
              variant="secondary"
              size="sm"
              onClick={() => setEditing(null)}
            >
              Cancel
            </Button>
            <Button type="submit" size="sm">
              Save to draft
            </Button>
          </fieldset>
          {error && <p role="alert">{error}</p>}
        </form>
      )}
    </section>
  );
}

export function HostConnection({
  revision,
  name,
  host,
  update,
  status,
  canStore,
}: {
  revision: string;
  name: string;
  host: ComputeHost;
  update: Update;
  status: string;
  canStore: boolean;
}) {
  const client = useQueryClient();
  const [clearing, setClearing] = useState(false);
  const [pin, setPin] = useState('');
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState('');
  async function run(secret?: FormData | null) {
    setBusy(true);
    setMessage('');
    setPin('');
    try {
      if (secret !== undefined) await api.saveHostSecret(name, secret, revision);
      if (secret === null) {
        setMessage('Credential cleared.');
        return;
      }
      const result = await api.testHost(name);
      setPin(result.fingerprint ?? '');
      setMessage(
        result.ollama_reachable
          ? 'SSH connected. Ollama responded.'
          : result.status === 'connected'
            ? 'SSH connected. Ollama did not respond.'
            : result.status.replaceAll('_', ' '),
      );
    } catch {
      setMessage('Could not complete the request. Check the active host and gateway secret key.');
    } finally {
      setBusy(false);
      void client.invalidateQueries({ queryKey: ['gateway', 'hosts'] });
    }
  }
  return (
    <div className="space-y-2 text-xs">
      <div className="flex flex-wrap items-center gap-2">
        <Button variant="secondary" size="sm" disabled={busy} onClick={() => void run()}>
          {host.fingerprint ? 'Test connection' : 'Get fingerprint'}
        </Button>
        <span role="status">{busy ? 'Checking…' : message || status.replaceAll('_', ' ')}</span>
      </div>
      {status === 'fingerprint_mismatch' && (
        <Button size="sm" variant="secondary" onClick={() => update((d) => {
          if (d.hosts?.[name]) delete d.hosts[name].fingerprint;
        })}>Clear pin in draft to verify again</Button>
      )}
      {(host.fingerprint || pin) && (
        <code className="block break-all">{host.fingerprint || pin}</code>
      )}
      {pin && !host.fingerprint && (
        <>
          <p>
            Compare this value with the server fingerprint through a trusted channel before
            confirming.
          </p>
          <Button
            size="sm"
            onClick={() =>
              update((d) => {
                if (d.hosts?.[name]) d.hosts[name].fingerprint = pin;
              })
            }
          >
            Confirm fingerprint in draft
          </Button>
        </>
      )}
      {host.fingerprint && status === 'missing_secret' && (
        <p role="status">Enter or re-enter the SSH credential for this host to connect.</p>
      )}
      {host.fingerprint && (
        <details open={status === 'missing_secret'}>
          <summary className="cursor-pointer text-action-text">Manage SSH credential</summary>
          <form
            className="mt-2 space-y-2"
            autoComplete="off"
            onSubmit={(event) => {
              event.preventDefault();
              const form = event.currentTarget;
              void run(new FormData(form));
              form.reset();
            }}
          >
            {host.auth === 'key' ? (
              <>
                <label>
                  Private key
                  <Textarea
                    required
                    name="private_key"
                    spellCheck={false}
                    autoComplete="off"
                    className="font-mono"
                  />
                </label>
                <label>
                  Passphrase (optional)
                  <Input type="password" name="passphrase" autoComplete="new-password" />
                </label>
              </>
            ) : (
              <label>
                Password
                <Input required type="password" name="password" autoComplete="new-password" />
              </label>
            )}
            <p>Changes take effect immediately and reconnect the tunnel.</p>
            <div className="flex flex-wrap gap-2">
              <Button size="sm" type="submit" disabled={busy || !canStore}>
                Save credential and test
              </Button>
              <Button
                size="sm"
                variant="secondary"
                disabled={busy}
                onClick={() => setClearing(true)}
              >
                Clear credential
              </Button>
            </div>
          </form>
          <Dialog
            open={clearing}
            onOpenChange={setClearing}
            title="Clear SSH credential?"
            footer={
              <>
                <Button variant="secondary" onClick={() => setClearing(false)}>
                  Cancel
                </Button>
                <Button
                  variant="danger"
                  onClick={() => {
                    setClearing(false);
                    void run(null);
                  }}
                >
                  Clear credential
                </Button>
              </>
            }
          >
            This disconnects {name} immediately. You will need to provide a new credential to
            reconnect.
          </Dialog>
        </details>
      )}
    </div>
  );
}
