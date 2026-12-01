import { useEffect, useState } from 'react';
import { Badge } from '../components/Badges';
import { sandboxRequest } from '../lib/sandboxes';

type Provider = {
  name: string;
  enabled: boolean;
  supported: boolean;
  allow_internet_access: boolean;
  keys: { id: string; source: 'environment' | 'admin'; enabled: boolean }[];
};

function ProviderCard({ provider, reload }: { provider: Provider; reload: () => Promise<void> }) {
  const [key, setKey] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  async function save(path: string, method: string, body: object, message: string) {
    setError('');
    setNotice('');
    setBusy(true);
    try {
      await sandboxRequest('/providers/' + provider.name + path, method, body);
      if (method === 'POST') setKey('');
      await reload();
      setNotice(message);
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Could not save settings');
    } finally { setBusy(false); }
  }

  return <section aria-label={provider.name.toUpperCase()} className="rounded-xl border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-[#111827]">
    <header className="flex flex-wrap items-center justify-between gap-3">
      <div className="flex items-center gap-2">
        <h2 className="font-semibold">{provider.name.toUpperCase()}</h2>
        {!provider.supported && <Badge tone="amber">Adapter unavailable</Badge>}
      </div>
      <label className="flex items-center gap-2 text-sm">
        <input type="checkbox" checked={provider.enabled} disabled={busy || !provider.supported}
          onChange={e => save('', 'PUT', { enabled: e.target.checked }, 'Provider updated.')} />
        Accept new sessions
      </label>
    </header>
    {provider.name === 'e2b' && <label className="mt-3 flex items-center gap-2 text-sm">
      <input type="checkbox" checked={provider.allow_internet_access} disabled={busy}
        onChange={e => save('/network', 'PUT', { allow_internet_access: e.target.checked }, 'Network default saved.')} />
      Allow outbound internet by default for new sandboxes
    </label>}
    {provider.keys.length > 0 ? <table className="mt-4 w-full text-left text-sm">
      <thead className="text-xs text-slate-500"><tr><th>Key fingerprint</th><th>Source</th><th className="text-right">Use for new sessions</th></tr></thead>
      <tbody>{provider.keys.map(entry => <tr key={entry.id} className="border-b border-slate-100 dark:border-slate-800">
        <td className="py-2 font-mono">{entry.id.slice(0, 12)}</td>
        <td>{entry.source === 'admin' ? 'Admin' : 'Environment'}</td>
        <td className="text-right"><input type="checkbox" checked={entry.enabled} disabled={busy}
          aria-label={'Use key ' + entry.id.slice(0, 12) + ' for new sessions'}
          onChange={e => save('/keys/' + entry.id, 'PUT', { enabled: e.target.checked }, 'Key updated.')} /></td>
      </tr>)}</tbody>
    </table> : <p className="mt-4 text-sm text-slate-500">No keys configured.</p>}
    <form className="mt-5 flex flex-wrap items-end gap-2" onSubmit={e => {
      e.preventDefault();
      if (key.trim() && !busy) void save('/keys', 'POST', { key: key.trim() }, 'Key added.');
    }}>
      <label className="min-w-48 flex-1 text-sm">New API key
        <input className="mt-1 block w-full rounded-lg border border-slate-300 bg-transparent px-3 py-2 dark:border-slate-700"
          type="password" autoComplete="new-password" spellCheck={false} maxLength={4096} value={key}
          disabled={busy} onChange={e => setKey(e.target.value)} />
      </label>
      <button type="submit" disabled={busy || !key.trim()} className="rounded-lg bg-[#1155CB] px-4 py-2 text-sm font-medium text-white disabled:opacity-50">Add key</button>
    </form>
    {error && <p className="mt-2 text-sm text-red-600" role="alert">{error}</p>}
    {notice && <p className="mt-2 text-sm text-slate-500" role="status">{notice}</p>}
  </section>;
}

export function SandboxProvidersPage() {
  const [providers, setProviders] = useState<Provider[]>([]);
  const [error, setError] = useState('');
  const load = async () => {
    const result = await sandboxRequest<{ providers: Provider[] }>('/providers');
    setProviders(result.providers);
    setError('');
  };
  useEffect(() => { load().catch(e => setError(e.message)); }, []);
  return <div className="max-w-4xl space-y-4">
    <h1 className="text-xl font-semibold">Sandbox providers</h1>
    {error && <p role="alert" className="text-sm text-red-600">{error} <button className="underline" onClick={() => load().catch(e => setError(e.message))}>Retry</button></p>}
    {!error && !providers.length && <p role="status">Loading providers…</p>}
    {providers.map(provider => <ProviderCard key={provider.name} provider={provider} reload={load} />)}
  </div>;
}
