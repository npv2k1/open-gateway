import { Select, SelectItem } from '../shared/ui/Select';
import { useState, type FormEvent } from 'react';
import { ArrowDown, ArrowUp, Pencil, Plus, Trash2 } from 'lucide-react';
import { Drawer } from '../components/Drawer';
import type { GatewayConfig, RoutePlugin } from '../types';

const field = 'block mt-1 w-full rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900 px-3 py-2 text-sm';
const primary = 'inline-flex items-center gap-2 rounded-lg bg-kong-blue px-3 py-2 text-sm font-medium text-white hover:bg-kong-blue-hover';
const action = 'rounded p-2 hover:bg-slate-100 dark:hover:bg-slate-800 disabled:opacity-30';
const names = {
  'key-auth': 'Key authentication',
  'rate-limiting': 'Rate limiting',
  'request-termination': 'Request termination',
};

function summary(plugin: RoutePlugin) {
  switch (plugin.name) {
    case 'key-auth': return `${plugin.key_hashes.length} accepted key digest(s) · X-API-Key`;
    case 'rate-limiting': return `${plugin.requests} requests per ${plugin.window_seconds}s · shared across clients`;
    case 'request-termination': return `503 · ${plugin.message}`;
  }
}

function PluginEditor({ initial, route, onSave, onClose }: {
  initial?: RoutePlugin;
  route: string;
  onSave: (plugin: RoutePlugin) => void;
  onClose: () => void;
}) {
  const [name, setName] = useState<RoutePlugin['name']>(initial?.name ?? 'key-auth');
  const [hashes, setHashes] = useState(initial?.name === 'key-auth' ? initial.key_hashes.join('\n') : '');
  const [requests, setRequests] = useState(String(initial?.name === 'rate-limiting' ? initial.requests : 60));
  const [seconds, setSeconds] = useState(String(initial?.name === 'rate-limiting' ? initial.window_seconds : 60));
  const [message, setMessage] = useState(initial?.name === 'request-termination' ? initial.message : 'Temporarily closed for maintenance');
  const [error, setError] = useState('');
  function submit(event: FormEvent) {
    event.preventDefault();
    switch (name) {
      case 'key-auth': {
        const keys = hashes.split(/\s+/).filter(Boolean);
        if (!keys.length || keys.some(key => !/^[a-f0-9]{64}$/i.test(key))) {
          setError('Enter a 64-character hexadecimal SHA-256 digest for each key.');
          return;
        }
        onSave({ name, key_hashes: keys });
        break;
      }
      case 'rate-limiting': onSave({ name, requests: Number(requests), window_seconds: Number(seconds) }); break;
      case 'request-termination': onSave({ name, message }); break;
    }
  }

  return <Drawer open title={initial ? 'Edit plugin' : 'Add plugin'} subtitle={route} onClose={onClose}
    footer={<><button onClick={onClose} className={action}>Cancel</button><button form="plugin-editor" type="submit" className={primary}>Save to draft</button></>}>
    <form id="plugin-editor" onSubmit={submit} className="space-y-5 text-sm">
      <label className="block">Plugin
        <Select className="mt-1 w-full" value={name} onValueChange={(nextValue) => { setName(nextValue as RoutePlugin['name']); setError(''); }}>
          {Object.entries(names).map(([id, label]) => <SelectItem key={id} value={id}>{label}</SelectItem>)}
        </Select>
      </label>
      {name === 'key-auth' && <label className="block">SHA-256 key digests
        <textarea className={field + ' font-mono'} rows={5} required value={hashes} onChange={e => { setHashes(e.target.value); setError(''); }} />
        <span className="text-xs text-slate-500">Enter one digest per line. Clients send the original key in X-API-Key.</span>
      </label>}
      {name === 'rate-limiting' && <>
        <label className="block">Requests per window<input className={field} type="number" min="1" max="4294967295" step="1" required value={requests} onChange={e => setRequests(e.target.value)} /></label>
        <label className="block">Window in seconds<input className={field} type="number" min="1" max="4294967295" step="1" required value={seconds} onChange={e => setSeconds(e.target.value)} /></label>
      </>}
      {name === 'request-termination' && <label className="block">Response body (HTTP 503)
        <textarea className={field} rows={4} value={message} onChange={e => setMessage(e.target.value)} />
      </label>}
      {error && <p role="alert" className="text-red-600">{error}</p>}
    </form>
  </Drawer>;
}

export function PluginsPage({ draft, onChangeDraft }: {
  draft: GatewayConfig | null;
  onChangeDraft: (update: (draft: GatewayConfig) => void) => void;
}) {
  const [routeIndex, setRouteIndex] = useState(0);
  const [editor, setEditor] = useState<number | 'new' | null>(null);
  if (!draft) return <p>Connect to the Admin API to manage route plugins.</p>;
  if (!draft.routes.length) return <p>Add a route in Gateway Routes to configure its plugins.</p>;
  const index = routeIndex < draft.routes.length ? routeIndex : 0;
  const route = draft.routes[index];
  const plugins = route.plugins ?? [];

  function update(change: (chain: RoutePlugin[]) => void) {
    onChangeDraft(next => {
      const target = next.routes[index];
      const chain = target.plugins ?? [];
      change(chain);
      if (chain.length) target.plugins = chain;
      else delete target.plugins;
    });
  }

  function move(from: number, to: number) {
    update(chain => { [chain[from], chain[to]] = [chain[to], chain[from]]; });
  }

  return <section className="space-y-5">
    <label className="block max-w-xl text-sm font-medium">Gateway route
      <Select className="mt-1 w-full" value={index} onValueChange={(nextValue) => { setRouteIndex(Number(nextValue)); setEditor(null); }}>
        {draft.routes.map((r, i) => <SelectItem value={i} key={i}>{r.name ? r.name + ' · ' : ''}{r.path} ({r.methods.join(', ') || 'all methods'}) · {r.plugins?.length ?? 0} plugins</SelectItem>)}
      </Select>
    </label>
    <div className="rounded-xl border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827]">
      <div className="flex flex-wrap items-center justify-between gap-3 p-4">
        <div><h2 className="font-semibold">Plugin execution order</h2><p className="text-sm text-slate-500">Requests run from top to bottom until a plugin rejects them.</p></div>
        <button className={primary} onClick={() => setEditor('new')}><Plus size={16} />Add plugin</button>
      </div>
      {plugins.length === 0 && <p className="border-t border-slate-200 dark:border-slate-800 p-5 text-sm">No plugins configured for this route.</p>}
      <ol>{plugins.map((p, i) => <li key={i} className="flex flex-wrap items-center gap-3 border-t border-slate-200 dark:border-slate-800 p-4">
        <span className="font-mono text-sm text-slate-500">{i + 1}</span>
        <div className="min-w-0 flex-1"><div className="text-sm font-semibold">{names[p.name]}</div><div className="break-words text-xs text-slate-500">{summary(p)}</div></div>
        <div className="flex">
          <button className={action} title="Move up" aria-label={`Move ${names[p.name]} up`} disabled={i === 0} onClick={() => move(i, i - 1)}><ArrowUp size={16}/></button>
          <button className={action} title="Move down" aria-label={`Move ${names[p.name]} down`} disabled={i + 1 === plugins.length} onClick={() => move(i, i + 1)}><ArrowDown size={16}/></button>
          <button className={action} title="Edit plugin" aria-label={`Edit ${names[p.name]}`} onClick={() => setEditor(i)}><Pencil size={16}/></button>
          <button className={action} title="Remove from draft" aria-label={`Remove ${names[p.name]}`} onClick={() => update(chain => { chain.splice(i, 1); })}><Trash2 size={16}/></button>
        </div>
      </li>)}</ol>
    </div>
    {editor !== null && <PluginEditor initial={editor === 'new' ? undefined : plugins[editor]} route={route.path} onClose={() => setEditor(null)}
      onSave={plugin => {
        update(chain => { if (editor === 'new') chain.push(plugin); else chain[editor] = plugin; });
        setEditor(null);
      }} />}
  </section>;
}
