import { Select, SelectItem } from '../shared/ui/Select';
import { useState } from 'react';
import { Edit2, Plus, Send, Trash2 } from 'lucide-react';
import { Badge } from '../components/Badges';
import { Drawer } from '../components/Drawer';
import { getAuthHeaders } from '../lib/api';
import type { GatewayConfig, ProtocolType, RouteAuth, RouteConfig, UiStatus } from '../types';

const METHODS = ['GET', 'POST', 'PUT', 'DELETE', 'PATCH', 'HEAD', 'OPTIONS'];

export function RoutesPage({
  draft,
  status,
  onChangeDraft,
}: {
  draft: GatewayConfig | null;
  status: UiStatus | null;
  onChangeDraft: (updater: (d: GatewayConfig) => void) => void;
}) {
  const [editIdx, setEditIdx] = useState<number | null>(null);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [form, setForm] = useState<RouteConfig>({
    name: null,
    path: '',
    target: '',
    methods: [],
    strip_prefix: true,
    api_key_pool: null,
    headers: {},
    description: null,
    enabled: true,
    protocol: 'http',
    timeout_seconds: null,
  });
  const [headersText, setHeadersText] = useState('');
  const [formErr, setFormErr] = useState<string | null>(null);

  const [tryMethod, setTryMethod] = useState('GET');
  const [tryPath, setTryPath] = useState('/api/v1/users');
  const [tryOut, setTryOut] = useState('');

  const routes = draft ? draft.routes : status?.routes || [];
  const activeSet = new Set(
    (status?.routes || []).filter((r) => r.active).map((r) => `${r.path}|${r.target}`),
  );
  const pools = Object.keys(draft?.api_key_pools || {}).sort();

  const openNew = () => {
    setEditIdx(null);
    setForm({
      name: null,
      path: '/api/*',
      target: 'http://localhost:3001',
      methods: [],
      strip_prefix: true,
      api_key_pool: null,
      headers: {},
      description: null,
      enabled: true,
      protocol: 'http',
      timeout_seconds: null,
    });
    setHeadersText('');
    setFormErr(null);
    setDrawerOpen(true);
  };

  const openEdit = (idx: number) => {
    if (!draft) return;
    const r = draft.routes[idx];
    setEditIdx(idx);
    setForm({ ...r, methods: [...(r.methods || [])], headers: { ...(r.headers || {}) } });
    setHeadersText(
      Object.entries(r.headers || {})
        .map(([k, v]) => `${k}: ${v}`)
        .join('\n'),
    );
    setFormErr(null);
    setDrawerOpen(true);
  };

  const saveDrawer = () => {
    const path = form.path.trim();
    const target = form.target.trim();
    if (!path.startsWith('/')) return setFormErr('Path must start with "/".');
    if (!/^https?:\/\//i.test(target)) return setFormErr('Target must be http:// or https://.');

    const headers: Record<string, string> = {};
    for (const line of headersText.split('\n')) {
      if (!line.trim()) continue;
      const i = line.indexOf(':');
      if (i < 1) return setFormErr(`Invalid header line: "${line}"`);
      headers[line.slice(0, i).trim()] = line.slice(i + 1).trim();
    }

    const cleanName = form.name?.trim() || null;
    if (
      cleanName &&
      draft?.routes.some((x, i) => i !== editIdx && x.name === cleanName)
    ) {
      return setFormErr('Another route already uses this name.');
    }

    const nextRoute: RouteConfig = {
      ...form,
      name: cleanName,
      path,
      target,
      headers,
      api_key_pool: form.api_key_pool?.trim() || null,
      oauth_pool: form.oauth_pool?.trim() || null,
      description: form.description?.trim() || null,
    };

    onChangeDraft((d) => {
      if (editIdx === null) d.routes.push(nextRoute);
      else d.routes[editIdx] = nextRoute;
    });
    setDrawerOpen(false);
  };

  const sendTry = async () => {
    setTryOut('Sending…');
    const t0 = performance.now();
    try {
      const p = tryPath.trim().startsWith('/') ? tryPath.trim() : '/' + tryPath.trim();
      const res = await fetch(p, { method: tryMethod, headers: getAuthHeaders(), cache: 'no-store' });
      const ms = (performance.now() - t0).toFixed(1);
      let body = await res.text();
      if (body.length > 3000) body = body.slice(0, 3000) + '\n… (truncated)';
      setTryOut(`${res.status} ${res.statusText} · ${ms} ms\n\n${body}`);
    } catch (e) {
      setTryOut('Request failed: ' + (e as Error).message);
    }
  };

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <div>
          <h2 className="text-base font-semibold">HTTP &amp; MCP Gateway Routes</h2>
          <p className="text-xs text-slate-500">
            Reverse proxy rules with prefix stripping, method matching, and API key pool injection.
          </p>
        </div>
        <button
          onClick={openNew}
          disabled={!draft}
          className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white disabled:opacity-50"
        >
          <Plus className="w-4 h-4" /> Add Route
        </button>
      </div>

      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        {routes.length ? (
          <div className="overflow-x-auto">
            <table className="w-full text-xs">
              <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500 border-b border-slate-200 dark:border-slate-800">
                <tr>
                  <th className="text-left px-4 py-3 font-medium">Name</th>
                  <th className="text-left px-4 py-3 font-medium">Path</th>
                  <th className="text-left px-4 py-3 font-medium">Target</th>
                  <th className="text-left px-4 py-3 font-medium">Methods</th>
                  <th className="text-left px-4 py-3 font-medium">Key Pool</th>
                  <th className="text-left px-4 py-3 font-medium">Status</th>
                  <th className="text-right px-4 py-3 font-medium">Actions</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                {routes.map((r, i) => {
                  const served = activeSet.has(`${r.path}|${r.target}`);
                  return (
                    <tr key={i}>
                      <td className="px-4 py-3">
                        <div className="font-medium">{r.name || '–'}</div>
                        {r.description && (
                          <div className="text-[11px] text-slate-400">{r.description}</div>
                        )}
                      </td>
                      <td className="px-4 py-3 font-mono">
                        {r.path}{' '}
                        {r.strip_prefix && <Badge tone="neutral">strip</Badge>}{' '}
                        {r.protocol === 'mcp' && <Badge tone="purple">mcp</Badge>}{' '}
                        {r.auth === 'virtual_key' && <Badge tone="emerald">virtual key</Badge>}
                      </td>
                      <td className="px-4 py-3 font-mono text-slate-600 dark:text-slate-300">
                        {r.target}
                      </td>
                      <td className="px-4 py-3 font-mono">
                        {r.methods?.length ? r.methods.join(', ') : <span className="text-slate-400">any</span>}
                      </td>
                      <td className="px-4 py-3 font-mono text-xs">
                      {r.oauth_pool ? `oauth:${r.oauth_pool}` : r.api_key_pool || '–'}
                    </td>
                      <td className="px-4 py-3">
                        {!r.enabled ? (
                          <Badge tone="neutral">disabled</Badge>
                        ) : served ? (
                          <Badge tone="emerald">active</Badge>
                        ) : (
                          <Badge tone="amber">pending reload</Badge>
                        )}
                      </td>
                      <td className="px-4 py-3 text-right whitespace-nowrap space-x-1">
                        {draft && (
                          <>
                            <button
                              onClick={() => openEdit(i)}
                              className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                            >
                              <Edit2 className="w-3 h-3" /> Edit
                            </button>
                            <button
                              onClick={() =>
                                onChangeDraft((d) => {
                                  d.routes.splice(i, 1);
                                })
                              }
                              className="inline-flex items-center gap-1 px-2 py-1 rounded border border-slate-200 dark:border-slate-700 text-red-600"
                            >
                              <Trash2 className="w-3 h-3" />
                            </button>
                          </>
                        )}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        ) : (
          <div className="p-8 text-center text-xs text-slate-400">No gateway routes configured.</div>
        )}
      </div>

      {/* Try a Request */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3">
        <h3 className="text-sm font-semibold">Try a Gateway Request</h3>
        <div className="flex gap-2">
          <Select aria-label="HTTP method"
            value={tryMethod}
            onValueChange={setTryMethod}
            className="text-xs"
          >
            {METHODS.slice(0, 5).map((m) => (
              <SelectItem value={m} key={m}>{m}</SelectItem>
            ))}
          </Select>
          <input
            value={tryPath}
            onChange={(e) => setTryPath(e.target.value)}
            className="flex-1 px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
          <button
            onClick={sendTry}
            className="inline-flex items-center gap-1.5 px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
          >
            <Send className="w-3.5 h-3.5" /> Send
          </button>
        </div>
        {tryOut && (
          <pre className="p-3 rounded-lg bg-slate-950 text-slate-100 text-xs font-mono whitespace-pre-wrap max-h-60 overflow-auto">
            {tryOut}
          </pre>
        )}
      </div>

      <Drawer
        open={drawerOpen}
        title={editIdx === null ? 'Add Route' : 'Edit Route'}
        onClose={() => setDrawerOpen(false)}
        footer={
          <>
            <button
              onClick={() => setDrawerOpen(false)}
              className="px-3.5 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              onClick={saveDrawer}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
            >
              Apply
            </button>
          </>
        }
      >
        <div className="grid grid-cols-2 gap-3">
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">Name</span>
            <input
              value={form.name || ''}
              onChange={(e) => setForm({ ...form, name: e.target.value || null })}
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">Path</span>
            <input
              value={form.path}
              onChange={(e) => setForm({ ...form, path: e.target.value })}
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>
        <label className="block">
          <span className="text-xs font-medium text-slate-600 dark:text-slate-300">Target URL</span>
          <input
            value={form.target}
            onChange={(e) => setForm({ ...form, target: e.target.value })}
            className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>
        <div>
          <span className="text-xs font-medium text-slate-600 dark:text-slate-300 block mb-1">
            Methods (none = any)
          </span>
          <div className="flex flex-wrap gap-3 text-xs">
            {METHODS.map((m) => (
              <label key={m} className="inline-flex items-center gap-1">
                <input
                  type="checkbox"
                  checked={form.methods.includes(m)}
                  onChange={(e) =>
                    setForm({
                      ...form,
                      methods: e.target.checked
                        ? [...form.methods, m]
                        : form.methods.filter((x) => x !== m),
                    })
                  }
                />
                {m}
              </label>
            ))}
          </div>
        </div>
        <div className="grid grid-cols-2 gap-3">
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
              API Key Pool
            </span>
            <Select
              value={form.api_key_pool || ''}
              onValueChange={(nextValue) =>
                setForm({
                  ...form,
                  api_key_pool: nextValue || null,
                  oauth_pool: nextValue ? null : form.oauth_pool,
                })
              }
              className="mt-1 w-full text-xs"
            >
              <SelectItem value="">(none)</SelectItem>
              {pools.map((p) => (
                <SelectItem value={p} key={p}>{p}</SelectItem>
              ))}
            </Select>
          </label>
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
              OAuth Pool
            </span>
            <Select
              value={form.oauth_pool || ''}
              onValueChange={(nextValue) =>
                setForm({
                  ...form,
                  oauth_pool: nextValue || null,
                  api_key_pool: nextValue ? null : form.api_key_pool,
                })
              }
              className="mt-1 w-full text-xs"
            >
              <SelectItem value="">(none)</SelectItem>
              {Object.entries(draft?.oauth_pools || {})
                .filter(([, op]) => op.grant !== 'mcp_discovery')
                .map(([p]) => (
                  <SelectItem key={p} value={p}>
                    {p}
                  </SelectItem>
                ))}
            </Select>
          </label>
        </div>
        <div className="grid grid-cols-2 gap-3">
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">Protocol</span>
            <Select
              value={form.protocol}
              onValueChange={(nextValue) => setForm({ ...form, protocol: nextValue as ProtocolType })}
              className="mt-1 w-full text-xs"
            >
              <SelectItem value="http">http</SelectItem>
              <SelectItem value="mcp">mcp (SSE)</SelectItem>
            </Select>
          </label>
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
              Timeout (s)
            </span>
            <input
              type="number"
              min={1}
              value={form.timeout_seconds ?? ''}
              onChange={(e) =>
                setForm({
                  ...form,
                  timeout_seconds: e.target.value ? Number(e.target.value) : null,
                })
              }
              className="mt-1 w-full px-2.5 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>
        <label className="block">
          <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
            Authentication
          </span>
          <Select
            value={form.auth ?? 'none'}
            onValueChange={(nextValue) => setForm({ ...form, auth: nextValue as RouteAuth })}
            className="mt-1 w-full text-xs"
          >
            <SelectItem value="none">None (handled by the upstream)</SelectItem>
            <SelectItem value="virtual_key">Virtual key or master token</SelectItem>
          </Select>
        </label>
        <label className="block">
          <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
            Extra Headers
          </span>
          <textarea
            rows={2}
            value={headersText}
            onChange={(e) => setHeadersText(e.target.value)}
            className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>
        <div className="flex gap-4 text-xs">
          <label className="inline-flex items-center gap-1.5">
            <input
              type="checkbox"
              checked={form.strip_prefix}
              onChange={(e) => setForm({ ...form, strip_prefix: e.target.checked })}
            />
            Strip prefix
          </label>
          <label className="inline-flex items-center gap-1.5">
            <input
              type="checkbox"
              checked={form.enabled}
              onChange={(e) => setForm({ ...form, enabled: e.target.checked })}
            />
            Enabled
          </label>
        </div>
        {formErr && <div className="text-xs text-red-600">{formErr}</div>}
      </Drawer>
    </div>
  );
}
