import { useCallback, useEffect, useState } from 'react';
import { KeyRound } from 'lucide-react';
import { Modal } from '../components/Drawer';
import {
  ConfigConflictError,
  listSecrets,
  rotateSecret,
  type SecretInfo,
} from '../lib/api';
import { formatTime, maskFingerprint } from '../features/config-history/format';
import { Button } from '../shared/ui/Button';
import { EmptyState, ErrorState, Skeleton } from '../shared/ui/Feedback';

export interface SecretsClient {
  listSecrets: () => Promise<SecretInfo[]>;
  rotateSecret: (id: string, value: string) => Promise<{ ok: boolean; fingerprint: string }>;
}

const defaultClient: SecretsClient = {
  listSecrets: () => listSecrets(),
  rotateSecret,
};

const card =
  'rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-5 space-y-3';

function RotateDialog({
  secret,
  client,
  onClose,
  onRotated,
}: {
  secret: SecretInfo | null;
  client: SecretsClient;
  onClose: () => void;
  onRotated: (id: string, fingerprint: string) => void;
}) {
  const [value, setValue] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [fingerprint, setFingerprint] = useState('');

  // Nothing typed survives closing or switching secret.
  useEffect(() => {
    setValue('');
    setError('');
    setFingerprint('');
  }, [secret?.id]);

  const submit = async () => {
    if (!secret || !value) return;
    setBusy(true);
    setError('');
    try {
      const res = await client.rotateSecret(secret.id, value);
      setFingerprint(res.fingerprint);
      onRotated(secret.id, res.fingerprint);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setValue('');
      setBusy(false);
    }
  };

  return (
    <Modal
      open={secret !== null}
      title={`Rotate ${secret?.label ?? 'secret'}`}
      onClose={onClose}
      footer={
        fingerprint ? (
          <Button size="sm" onClick={onClose}>
            Done
          </Button>
        ) : (
          <>
            <Button variant="secondary" size="sm" disabled={busy} onClick={onClose}>
              Cancel
            </Button>
            <Button size="sm" loading={busy} disabled={!value} onClick={() => void submit()}>
              Rotate
            </Button>
          </>
        )
      }
    >
      {fingerprint ? (
        <p role="status" className="text-sm">
          Secret rotated. New fingerprint:{' '}
          <code className="font-mono">{maskFingerprint(fingerprint)}</code>
        </p>
      ) : (
        <form
          className="space-y-2"
          onSubmit={(e) => {
            e.preventDefault();
            void submit();
          }}
        >
          <label className="block text-xs">
            <span className="font-medium text-slate-600 dark:text-slate-300">New value</span>
            <input
              type="password"
              autoComplete="new-password"
              autoFocus
              value={value}
              onChange={(e) => setValue(e.target.value)}
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <p className="text-xs text-slate-500">
            The value is sent once and never shown again. The gateway reloads its config after
            rotation.
          </p>
          {error && (
            <p role="alert" className="text-xs text-red-600">
              {error}
            </p>
          )}
        </form>
      )}
    </Modal>
  );
}

export function SecretsPage({
  client = defaultClient,
  onToast,
}: {
  client?: SecretsClient;
  onToast?: (msg: string) => void;
}) {
  const [secrets, setSecrets] = useState<SecretInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [needsPostgres, setNeedsPostgres] = useState(false);
  const [target, setTarget] = useState<SecretInfo | null>(null);

  const load = useCallback(async () => {
    setError('');
    try {
      setSecrets(await client.listSecrets());
      setNeedsPostgres(false);
    } catch (e) {
      if (e instanceof ConfigConflictError) setNeedsPostgres(true);
      else setError((e as Error).message);
    } finally {
      setLoading(false);
    }
  }, [client]);

  useEffect(() => {
    void load();
  }, [load]);

  if (loading) return <Skeleton className="h-40" />;
  if (needsPostgres) {
    return (
      <div className={card}>
        <EmptyState title="Secrets require the Postgres config source">
          <p className="text-xs text-slate-500">
            Set <code className="font-mono">OG_CONFIG_SOURCE=postgres</code> and{' '}
            <code className="font-mono">OPEN_GATEWAY_SECRET_KEY</code>, then restart the gateway.
          </p>
        </EmptyState>
      </div>
    );
  }
  if (error) return <ErrorState message={error} onRetry={() => void load()} />;

  return (
    <div className={card}>
      <div>
        <h2 className="text-sm font-semibold">Secrets</h2>
        <p className="text-xs text-slate-500">
          Credentials are stored encrypted. Only a fingerprint is shown; rotate to replace a value.
        </p>
      </div>
      {secrets.length === 0 ? (
        <EmptyState title="No secrets stored" />
      ) : (
        <div className="overflow-x-auto" role="region" aria-label="Secrets" tabIndex={0}>
          <table className="w-full text-xs">
            <thead className="border-b border-divider bg-row-hover text-muted-text">
              <tr>
                {['Label', 'Fingerprint', 'Used by', 'Created', 'Rotated', ''].map((h, i) => (
                  <th key={i} scope="col" className="px-3 py-2 text-left font-medium whitespace-nowrap">
                    {h}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
              {secrets.map((s) => (
                <tr key={s.id}>
                  <td className="px-3 py-2 font-medium">{s.label}</td>
                  <td className="px-3 py-2 font-mono">{maskFingerprint(s.fingerprint)}</td>
                  <td className="px-3 py-2">
                    {s.used_by.length === 0 ? (
                      <span className="text-slate-500">unused</span>
                    ) : (
                      <ul className="space-y-0.5 font-mono">
                        {s.used_by.map((u) => (
                          <li key={u} className="break-all">
                            {u}
                          </li>
                        ))}
                      </ul>
                    )}
                  </td>
                  <td className="px-3 py-2 whitespace-nowrap">{formatTime(s.created_at)}</td>
                  <td className="px-3 py-2 whitespace-nowrap">{formatTime(s.rotated_at)}</td>
                  <td className="px-3 py-2 text-right">
                    <Button variant="secondary" size="sm" onClick={() => setTarget(s)}>
                      <KeyRound className="size-3.5" aria-hidden />
                      Rotate
                    </Button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      <RotateDialog
        secret={target}
        client={client}
        onClose={() => setTarget(null)}
        onRotated={(id, fingerprint) => {
          setSecrets((list) =>
            list.map((s) =>
              s.id === id ? { ...s, fingerprint, rotated_at: new Date().toISOString() } : s,
            ),
          );
          onToast?.('Secret rotated.');
          void load();
        }}
      />
    </div>
  );
}
