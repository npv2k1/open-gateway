import { useEffect, useState } from 'react';
import { Badge } from '../components/Badges';
import { Drawer } from '../components/Drawer';
import { SandboxPlayground } from '../components/SandboxPlayground';
import { sandboxRequest } from '../lib/sandboxes';

type Session = { id: string; provider: string; state: string };
type Inventory = {
  sessions: Session[];
  next_before: number | null;
  providers: { name: string; available: boolean; key_count: number }[];
};

const button = 'rounded-lg border border-slate-300 dark:border-slate-700 px-3 py-1.5 text-xs font-medium disabled:opacity-50 hover:bg-slate-100 dark:hover:bg-slate-800';

export function SandboxesPage() {
  const [data, setData] = useState<Inventory | null>(null);
  const [pages, setPages] = useState<(number | null)[]>([null]);
  const [revision, setRevision] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [target, setTarget] = useState<Session | 'new' | null>(null);
  const before = pages[pages.length - 1];
  useEffect(() => {
    let active = true;
    setLoading(true);
    setError('');
    sandboxRequest<Inventory>(before === null ? '' : '?before=' + before)
      .then(result => { if (active) setData(result); })
      .catch(e => { if (active) { setData(null); setError(e.message); } })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [revision, before]);

  const refresh = () => setRevision(value => value + 1);
  return <div className="space-y-4">
    <header className="flex flex-wrap items-center justify-between gap-3">
      <h1 className="text-xl font-semibold">Sandboxes</h1>
      <div className="flex gap-2">
        <button className={button} disabled={loading} onClick={refresh}>Refresh list</button>
        <button className="rounded-lg bg-[#1155CB] px-3 py-1.5 text-sm font-medium text-white disabled:opacity-50"
          disabled={!data?.providers.some(p => p.available)} onClick={() => setTarget('new')}>New sandbox</button>
      </div>
    </header>
    {error && <p role="alert" className="text-sm text-red-600">{error}</p>}
    {data && <div className="flex flex-wrap gap-3">
      {data.providers.map(p => <div key={p.name} className="flex items-center gap-2 rounded-lg border border-slate-200 dark:border-slate-800 bg-white dark:bg-slate-900 px-3 py-2 text-sm">
        <strong>{p.name.toUpperCase()}</strong>
        <Badge tone={p.available ? 'emerald' : 'neutral'}>{p.available ? p.key_count + ' configured keys' : 'Unavailable'}</Badge>
      </div>)}
    </div>}
    <section className="overflow-x-auto rounded-xl border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827]" aria-busy={loading}>
      <table className="w-full text-left text-sm">
        <caption className="px-4 py-3 text-left font-semibold">Gateway sessions</caption>
        <thead className="bg-slate-50 dark:bg-slate-900 text-xs text-slate-500"><tr>
          {['Sandbox ID', 'Provider', 'Last known state', 'Actions'].map(label => <th key={label} className="px-4 py-2">{label}</th>)}
        </tr></thead>
        <tbody>{data?.sessions.map(row => <tr key={row.id} className="border-t border-slate-100 dark:border-slate-800">
          <td className="px-4 py-3 font-mono text-xs">{row.id}</td>
          <td className="px-4 py-3">{row.provider.toUpperCase()}</td>
          <td className="px-4 py-3"><Badge tone={row.state === 'running' ? 'emerald' : row.state === 'pending' ? 'amber' : 'neutral'}>{row.state}</Badge></td>
          <td className="px-4 py-3">{row.state === 'running' && <button className={button} onClick={() => setTarget(row)}>Manage</button>}</td>
        </tr>)}</tbody>
      </table>
      {loading && <p className="px-4 py-3 text-sm" role="status">Loading sessions…</p>}
      {!loading && data?.sessions.length === 0 && <p className="px-4 py-3 text-sm">No sandbox sessions.</p>}
      {(pages.length > 1 || data?.next_before != null) && <div className="flex justify-end gap-2 border-t p-3">
        <button className={button} disabled={loading || pages.length === 1} onClick={() => setPages(pages.slice(0, -1))}>Previous</button>
        <button className={button} disabled={loading || data?.next_before == null} onClick={() => {
          if (data?.next_before != null) setPages([...pages, data.next_before]);
        }}>Next</button>
      </div>}
    </section>
    <Drawer open={target !== null} title={target === 'new' ? 'New sandbox' : 'Manage sandbox'} onClose={() => setTarget(null)}>
      {target && <SandboxPlayground key={target === 'new' ? 'new' : target.id}
        target={target === 'new' ? null : target} onChange={() => { if (target === 'new') setPages([null]); refresh(); }} />}
    </Drawer>
  </div>;
}
