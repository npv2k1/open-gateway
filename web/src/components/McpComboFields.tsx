import { MultiSelect } from '../shared/ui/Select';
import { useState } from 'react';
import { api } from '../lib/api';
import type { AggregatedToolInfo, McpToolLoopConfig } from '../types';

const defaults: McpToolLoopConfig = {
  servers: [], tools: [], max_steps: 8, step_timeout_seconds: 60, parallel_tool_calls: true, expose_trace: false,
};
const field = 'mt-1 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono dark:border-slate-700 dark:bg-slate-900';

export function McpComboFields({ value, servers, onChange }: {
  value?: McpToolLoopConfig | null;
  servers: string[];
  onChange: (value: McpToolLoopConfig | null) => void;
}) {
  const [catalog, setCatalog] = useState<AggregatedToolInfo[]>([]);
  const [catalogStatus, setCatalogStatus] = useState('');
  const settings = { ...defaults, ...value };
  const patch = (values: Partial<McpToolLoopConfig>) => onChange({ ...settings, ...values });
  const names = [...new Set([...settings.tools, ...catalog
    .filter((tool) => tool.enabled && settings.servers.includes(tool.server))
    .map((tool) => tool.name)])].sort();

  async function loadTools() {
    setCatalogStatus('Loading tools…');
    try {
      const snapshot = await api.getMcpTools();
      setCatalog(snapshot.tools);
      setCatalogStatus(snapshot.servers.some((server) => settings.servers.includes(server.name) && !server.ok)
        ? 'One or more selected servers could not be reached.' : '');
    } catch {
      setCatalogStatus('Tool discovery failed.');
    }
  }

  return (
    <fieldset className="space-y-2.5 rounded-lg border border-slate-200 p-3 text-xs dark:border-slate-700">
      <legend className="px-1 font-semibold">MCP tools</legend>
      <label className="flex items-center gap-2">
        <input type="checkbox" checked={!!value} onChange={(event) => onChange(event.target.checked ? defaults : null)} />
        Enable for this combo
      </label>
      {value && (
        <>
          <label className="block">
            Servers
            <MultiSelect
              aria-label="Servers"
              placeholder="Select servers"
              className="mt-1 w-full text-xs"
              value={settings.servers}
              options={[...new Set([...servers, ...settings.servers])].sort()}
              onValueChange={(servers) => patch({ servers })}
            />
          </label>
          <div className="flex items-center gap-2">
            <button type="button" className="rounded border border-slate-300 px-2 py-1 dark:border-slate-700" onClick={() => void loadTools()}>
              Discover tools
            </button>
            {catalogStatus && <span role="status" className="text-slate-500">{catalogStatus}</span>}
          </div>
          {names.length > 0 && (
            <label className="block">
              Allowed tools (empty selection enables the selected servers’ allowed tools)
              <MultiSelect
                aria-label="Allowed tools"
                placeholder="All allowed tools"
                className="mt-1 w-full text-xs"
                value={settings.tools}
                options={names}
                onValueChange={(tools) => patch({ tools })}
              />
            </label>
          )}
          <div className="grid grid-cols-2 gap-2">
            <label>Max model steps
              <input type="number" min={1} max={32} className={field} value={settings.max_steps}
                onChange={(event) => patch({ max_steps: Number(event.target.value) })} />
            </label>
            <label>Step timeout (seconds)
              <input type="number" min={1} max={120} className={field} value={settings.step_timeout_seconds}
                onChange={(event) => patch({ step_timeout_seconds: Number(event.target.value) })} />
            </label>
          </div>
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={settings.parallel_tool_calls} onChange={(event) => patch({ parallel_tool_calls: event.target.checked })} />
            Parallel tool calls
          </label>
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={settings.expose_trace} onChange={(event) => patch({ expose_trace: event.target.checked })} />
            Include tool trace in client responses
          </label>
        </>
      )}
    </fieldset>
  );
}
