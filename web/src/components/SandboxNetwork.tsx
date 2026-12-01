import { useEffect, useState } from 'react';
import { sandboxRequest } from '../lib/sandboxes';

type Network = { allow_internet_access: boolean | null; custom: boolean };

export function SandboxNetwork({ id, onClosed }: { id: string; onClosed: (id: string) => void }) {
  const path = '/' + encodeURIComponent(id) + '/network';
  const [network, setNetwork] = useState<Network | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    let active = true;
    setError('');
    sandboxRequest<Network>(path).then(result => { if (active) setNetwork(result); })
      .catch(e => { if (active) setError(e.message); });
    return () => { active = false; };
  }, [path, revision]);

  async function update(enabled: boolean) {
    setError('');
    setBusy(true);
    try {
      setNetwork(await sandboxRequest<Network>(path, 'PUT', { allow_internet_access: enabled }));
    } catch (e) {
      if (e instanceof Error && e.message === 'sandbox_closed') onClosed(id);
      else setError(e instanceof Error ? e.message : 'Network update failed');
    } finally { setBusy(false); }
  }
  return <div className="space-y-1">
    <label className="flex items-center gap-2 text-sm"><input type="checkbox"
      checked={network?.allow_internet_access ?? false} disabled={busy || !network || network.custom}
      onChange={e => update(e.target.checked)} />Allow outbound internet for this sandbox</label>
    {busy && <p className="text-xs text-slate-500">Applying network setting…</p>}
    {network?.custom && <p className="text-xs text-slate-500">This session uses a custom E2B egress policy.</p>}
    {error && <p role="alert">{error === 'sandbox_closed' ? 'This sandbox has ended.' : error}
      {' '}<button className="underline" onClick={() => error === 'sandbox_closed' ? onClosed(id) : setRevision(v => v + 1)}>
        {error === 'sandbox_closed' ? 'Clear session' : 'Reload network setting'}</button></p>}
  </div>;
}
