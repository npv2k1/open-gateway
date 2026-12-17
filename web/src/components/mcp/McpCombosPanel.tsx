import { useMemo, useState } from 'react';
import { Copy, Layers, Plus, Trash2 } from 'lucide-react';
import { Badge } from '../Badges';
import type { AggregatedToolInfo, McpComboConfig, McpGatewayConfig } from '../../types';
import {
  comboClientSnippet,
  comboHasServer,
  isToolInCombo,
  isValidName,
  isWorkflowInCombo,
  newCombo,
  toggleComboServer,
  toggleComboTool,
  toggleComboWorkflow,
} from '../../lib/mcpCombos';

const inputCls =
  'w-full px-2.5 py-1.5 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900';

export function McpCombosPanel({
  mcp,
  tools,
  endpointUrl,
  updateMcp,
  onToast,
}: {
  mcp: McpGatewayConfig;
  tools: AggregatedToolInfo[];
  endpointUrl: string;
  updateMcp: (fn: (m: McpGatewayConfig) => void) => void;
  onToast: (msg: string) => void;
}) {
  const combos = mcp.combos || {};
  const names = Object.keys(combos).sort();
  const serverNames = Object.keys(mcp.servers || {}).sort();
  const workflowNames = Object.keys(mcp.workflows || {}).sort();
  const header = mcp.combo_header || 'x-mcp-combo';
  const [selected, setSelected] = useState<string | null>(names[0] ?? null);
  const [newName, setNewName] = useState('');
  const [toolFilter, setToolFilter] = useState('');

  const current = selected ? combos[selected] : undefined;

  const setCombo = (name: string, fn: (c: McpComboConfig) => McpComboConfig) =>
    updateMcp((m) => {
      if (!m.combos) m.combos = {};
      m.combos[name] = fn(m.combos[name] || newCombo());
    });

  const toolsByServer = useMemo(() => {
    const out: Record<string, AggregatedToolInfo[]> = {};
    const q = toolFilter.trim().toLowerCase();
    for (const t of tools) {
      if (q && !t.name.toLowerCase().includes(q)) continue;
      (out[t.server] ||= []).push(t);
    }
    return out;
  }, [tools, toolFilter]);

  const addCombo = () => {
    const name = newName.trim();
    if (!isValidName(name)) {
      onToast('Combo names may only use letters, digits, _ and -');
      return;
    }
    if (combos[name]) {
      onToast(`Combo "${name}" already exists`);
      return;
    }
    setCombo(name, () => newCombo());
    setSelected(name);
    setNewName('');
  };

  return (
    <div className="space-y-4">
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-2">
        <div className="flex items-center gap-2 text-sm font-semibold">
          <Layers className="w-4 h-4 text-[#1155CB]" /> Combos
        </div>
        <p className="text-xs text-slate-500">
          A combo is a named slice of the gateway: which upstream servers, which tools and which
          workflows a client sees. Clients pick one by sending the header{' '}
          <code className="font-mono">{header}: &lt;combo&gt;</code>. No header means everything.
        </p>
        <label className="flex items-center gap-2 text-xs max-w-md">
          <span className="text-slate-500 whitespace-nowrap">Header name</span>
          <input
            value={header}
            onChange={(e) =>
              updateMcp((m) => {
                m.combo_header = e.target.value;
              })
            }
            className={`${inputCls} font-mono`}
          />
        </label>
      </div>

      <div className="grid md:grid-cols-[220px_1fr] gap-4">
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-3 space-y-2 h-fit">
          {names.length === 0 && <div className="text-xs text-slate-500">No combos yet.</div>}
          {names.map((n) => (
            <button
              key={n}
              onClick={() => setSelected(n)}
              className={`w-full text-left px-2.5 py-1.5 rounded text-xs font-mono flex items-center justify-between ${
                selected === n
                  ? 'bg-blue-50 dark:bg-blue-950/50 text-[#1155CB]'
                  : 'hover:bg-slate-50 dark:hover:bg-slate-900'
              }`}
            >
              <span className="truncate">{n}</span>
              {!combos[n].enabled && <Badge tone="neutral">off</Badge>}
            </button>
          ))}
          <div className="flex gap-1 pt-2 border-t border-slate-100 dark:border-slate-800">
            <input
              value={newName}
              onChange={(e) => setNewName(e.target.value)}
              onKeyDown={(e) => e.key === 'Enter' && addCombo()}
              placeholder="new-combo"
              className={`${inputCls} font-mono`}
            />
            <button
              onClick={addCombo}
              className="px-2 rounded bg-[#1155CB] text-white"
              title="Add combo"
            >
              <Plus className="w-3.5 h-3.5" />
            </button>
          </div>
        </div>

        {selected && current ? (
          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-4">
            <div className="flex flex-wrap items-center gap-3">
              <h3 className="text-sm font-semibold font-mono">{selected}</h3>
              <label className="flex items-center gap-1.5 text-xs">
                <input
                  type="checkbox"
                  checked={current.enabled}
                  onChange={(e) => setCombo(selected, (c) => ({ ...c, enabled: e.target.checked }))}
                />
                Enabled
              </label>
              <button
                onClick={() => {
                  if (!window.confirm(`Delete combo "${selected}" from the draft?`)) return;
                  updateMcp((m) => {
                    if (m.combos) delete m.combos[selected];
                  });
                  setSelected(null);
                }}
                className="ml-auto inline-flex items-center gap-1 text-xs text-red-500 hover:underline"
              >
                <Trash2 className="w-3.5 h-3.5" /> Delete
              </button>
            </div>
            <input
              value={current.description || ''}
              onChange={(e) =>
                setCombo(selected, (c) => ({ ...c, description: e.target.value || null }))
              }
              placeholder="Description (optional)"
              className={inputCls}
            />

            <div>
              <div className="text-xs font-semibold mb-1.5">Upstream servers</div>
              <div className="flex flex-wrap gap-2">
                {serverNames.map((s) => (
                  <label
                    key={s}
                    className="flex items-center gap-1.5 text-xs font-mono px-2 py-1 rounded border border-slate-200 dark:border-slate-700"
                  >
                    <input
                      type="checkbox"
                      checked={comboHasServer(current, s)}
                      onChange={(e) =>
                        setCombo(selected, (c) => toggleComboServer(c, s, e.target.checked, serverNames))
                      }
                    />
                    {s}
                  </label>
                ))}
                {serverNames.length === 0 && (
                  <span className="text-xs text-slate-500">No upstream servers configured.</span>
                )}
              </div>
              <p className="text-[11px] text-slate-500 mt-1">
                {current.servers.length === 0 ? 'All servers are included.' : `${current.servers.length} selected.`}
              </p>
            </div>

            {workflowNames.length > 0 && (
              <div>
                <div className="text-xs font-semibold mb-1.5">Workflows</div>
                <div className="flex flex-wrap gap-2">
                  {workflowNames.map((w) => (
                    <label
                      key={w}
                      className="flex items-center gap-1.5 text-xs font-mono px-2 py-1 rounded border border-slate-200 dark:border-slate-700"
                    >
                      <input
                        type="checkbox"
                        checked={isWorkflowInCombo(current, w)}
                        onChange={(e) =>
                          setCombo(selected, (c) =>
                            toggleComboWorkflow(c, w, e.target.checked, workflowNames),
                          )
                        }
                      />
                      {w}
                    </label>
                  ))}
                </div>
              </div>
            )}

            <div>
              <div className="flex items-center gap-2 mb-1.5">
                <div className="text-xs font-semibold">Tools</div>
                <input
                  value={toolFilter}
                  onChange={(e) => setToolFilter(e.target.value)}
                  placeholder="Filter tools"
                  className="px-2 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900 w-48"
                />
              </div>
              {tools.length === 0 ? (
                <p className="text-xs text-slate-500">
                  No live tool list yet. Use "Discover &amp; Sync All Tools" first, or type patterns
                  below.
                </p>
              ) : (
                <div className="space-y-3 max-h-96 overflow-y-auto pr-1">
                  {Object.entries(toolsByServer)
                    .filter(([s]) => comboHasServer(current, s))
                    .map(([s, list]) => (
                      <div key={s}>
                        <div className="text-[11px] text-slate-500 font-mono mb-1">{s}</div>
                        <div className="grid sm:grid-cols-2 gap-1">
                          {list.map((t) => {
                            const on = isToolInCombo(current, s, t.name);
                            return (
                              <label
                                key={t.name}
                                className="flex items-center gap-1.5 text-[11px] font-mono"
                                title={t.description || ''}
                              >
                                <input
                                  type="checkbox"
                                  checked={on}
                                  onChange={(e) =>
                                    setCombo(selected, (c) => toggleComboTool(c, t.name, e.target.checked))
                                  }
                                />
                                <span className={on ? '' : 'line-through text-slate-400'}>{t.name}</span>
                              </label>
                            );
                          })}
                        </div>
                      </div>
                    ))}
                </div>
              )}
              <div className="grid md:grid-cols-2 gap-2 mt-3">
                <label className="text-[11px] text-slate-500">
                  Allowed tools (one per line, trailing * ok, empty = all)
                  <textarea
                    value={current.allowed_tools.join('\n')}
                    onChange={(e) =>
                      setCombo(selected, (c) => ({
                        ...c,
                        allowed_tools: e.target.value.split('\n').map((x) => x.trim()).filter(Boolean),
                      }))
                    }
                    rows={3}
                    className={`${inputCls} font-mono mt-1`}
                  />
                </label>
                <label className="text-[11px] text-slate-500">
                  Disabled tools (one per line, trailing * ok)
                  <textarea
                    value={current.disabled_tools.join('\n')}
                    onChange={(e) =>
                      setCombo(selected, (c) => ({
                        ...c,
                        disabled_tools: e.target.value.split('\n').map((x) => x.trim()).filter(Boolean),
                      }))
                    }
                    rows={3}
                    className={`${inputCls} font-mono mt-1`}
                  />
                </label>
              </div>
            </div>

            <div>
              <div className="flex items-center justify-between mb-1">
                <div className="text-xs font-semibold">Client config</div>
                <button
                  onClick={() => {
                    navigator.clipboard.writeText(comboClientSnippet(endpointUrl, header, selected));
                    onToast('Copied client config');
                  }}
                  className="inline-flex items-center gap-1 text-xs text-[#1155CB] hover:underline"
                >
                  <Copy className="w-3 h-3" /> Copy
                </button>
              </div>
              <pre className="p-2.5 rounded bg-slate-950 text-slate-100 text-[11px] font-mono overflow-x-auto">
                {comboClientSnippet(endpointUrl, header, selected)}
              </pre>
            </div>
            <p className="text-[11px] text-slate-500">Changes are in the draft. Save changes to apply.</p>
          </div>
        ) : (
          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-6 text-xs text-slate-500">
            Pick a combo on the left, or add one.
          </div>
        )}
      </div>
    </div>
  );
}
