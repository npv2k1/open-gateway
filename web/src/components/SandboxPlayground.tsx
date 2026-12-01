import { SandboxNetwork } from './SandboxNetwork';
import { SandboxFiles } from './SandboxFiles';
import { lazy, Suspense, useRef, useState } from 'react';
import { getBasePath } from '../lib/api';
import { sandboxRequest } from '../lib/sandboxes';

const SandboxTerminal = lazy(() => import('./SandboxTerminal'));

type Session = { provider: string; requestId: string; id?: string };
type Output = { stdout: string; stderr: string; exit_code: number };
const playgroundKey = 'open-gateway.sandbox.' + getBasePath();

function requestId(): string {
  if (typeof crypto.randomUUID === 'function') return crypto.randomUUID();
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6] & 15) | 64;
  bytes[8] = (bytes[8] & 63) | 128;
  const hex = Array.from(bytes, byte => byte.toString(16).padStart(2, '0')).join('');
  return [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join('-');
}

export function SandboxPlayground({ target, onChange }: {
  target?: { id: string; provider: string } | null;
  onChange?: () => void;
} = {}) {
  const storageKey = target === undefined ? playgroundKey : playgroundKey + '.admin-create';
  const [session, setSession] = useState<Session | null>(() => {
    if (target) return { ...target, requestId: '' };
    try { return JSON.parse(sessionStorage.getItem(storageKey) || 'null'); } catch { return null; }
  });
  const [provider, setProvider] = useState(session?.provider || 'e2b');
  const [network, setNetwork] = useState('default');
  const [command, setCommand] = useState('pwd');
  const [output, setOutput] = useState<Output | null>(null);
  const [state, setState] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const save = (next: Session | null) => {
    if (!target) {
      if (next && (target === undefined || !next.id)) sessionStorage.setItem(storageKey, JSON.stringify(next));
      else sessionStorage.removeItem(storageKey);
    }
    setSession(next);
  };

  const currentId = useRef(session?.id);
  currentId.current = session?.id;
  const providerClosed = (id: string) => {
    if (id !== currentId.current) return;
    save(null);
    setState('closed');
    setError(target ? 'This sandbox has ended. Return to Sandboxes to create a new one.'
                    : 'This sandbox has ended. Create a new sandbox to continue.');
    onChange?.();
  };

  async function perform(action: 'create' | 'run' | 'status' | 'close') {
    setBusy(true);
    setError('');
    try {
      if (action === 'create') {
        const next = session?.provider === provider ? session : { provider, requestId: requestId() };
        save(next);
        setOutput(null);
        const result = await sandboxRequest<{ id: string; state: string }>('', 'POST', { provider, ...(provider === 'e2b' && network !== 'default' ? { allow_internet_access: network === 'allow' } : {}) }, next.requestId);
        save(result.state === 'closed' ? null : { ...next, id: result.id });
        setState(result.state);
        onChange?.();
      } else if (session?.id) {
        const path = '/' + encodeURIComponent(session.id);
        if (action === 'run') {
          setOutput(await sandboxRequest<Output>(path + '/commands', 'POST', { command }));
        } else {
          const result = await sandboxRequest<{ state: string }>(path, action === 'close' ? 'DELETE' : 'GET');
          setState(result.state);
          if (result.state === 'closed') save(null);
          onChange?.();
        }
      }
    } catch (e) {
      if (e instanceof Error && e.message === 'sandbox_closed' && session?.id) providerClosed(session.id);
      else setError(e instanceof Error ? e.message : 'Request failed');
    } finally { setBusy(false); }
  }

  const button = 'rounded-lg border border-slate-300 dark:border-slate-700 px-3 py-1.5 text-xs font-medium hover:bg-slate-100 dark:hover:bg-slate-800 disabled:opacity-50';
  return <section className="lg:col-span-12 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3 text-sm">
    {target === undefined && <h2 className="text-sm font-semibold">Sandbox Playground</h2>}
    <div className="flex flex-wrap items-center gap-2">
      <label>Provider <select className="ml-1 rounded-lg border border-slate-300 dark:border-slate-700 bg-transparent px-2 py-1.5 text-xs" value={provider} disabled={busy || !!session?.id}
        onChange={e => { setProvider(e.target.value); setState(''); setError(''); }}>
        <option value="e2b">E2B</option><option value="sbx">SBX</option>
      </select></label>
      {!target && !session?.id && provider === 'e2b' && <label>Outbound internet <select
        className="ml-1 rounded-lg border bg-transparent px-2 py-1.5 text-xs" disabled={busy}
        value={network} onChange={e => setNetwork(e.target.value)}>
        <option value="default">Provider default</option><option value="allow">Allow</option><option value="block">Block</option>
      </select></label>}
      {!target && <button className={button} disabled={busy || !!session?.id} onClick={() => perform('create')}>Create sandbox</button>}
      <button className={button} disabled={busy || !session?.id} onClick={() => perform('status')}>Check status</button>
      <button className={button} disabled={busy || !session?.id} onClick={() => perform('close')}>Close sandbox</button>
      <span role="status" className="break-all text-xs text-slate-500">{busy ? 'Working…' : state} {session?.id}</span>
    </div>
    {session?.id && <div key={session.id} className="space-y-4">
      {provider === 'e2b' && <SandboxNetwork id={session.id} onClosed={providerClosed} />}
      <Suspense fallback={<p>Loading terminal…</p>}><SandboxTerminal id={session.id} onClosed={providerClosed} /></Suspense>
      <SandboxFiles id={session.id} onClosed={providerClosed} />
    </div>}
    <label className="block">Shell command
      <textarea className="mt-1 block w-full rounded-lg border border-slate-300 dark:border-slate-700 bg-transparent p-2 font-mono text-xs" value={command}
        onChange={e => setCommand(e.target.value)} /></label>
    <button className={button} disabled={busy || !session?.id || !command.trim()} onClick={() => perform('run')}>Run command</button>
    {error && <p role="alert" className="text-red-700 dark:text-red-400">{error}</p>}
    {output && <div className="space-y-1"><p>Exit code {output.exit_code}</p>
      <p>stdout</p><pre className="max-h-48 overflow-auto rounded bg-slate-50 dark:bg-slate-900 px-2 py-1 text-xs">{output.stdout}</pre>
      <p>stderr</p><pre className="max-h-48 overflow-auto rounded bg-slate-50 dark:bg-slate-900 px-2 py-1 text-xs">{output.stderr}</pre></div>}
  </section>;
}
