import { Select, SelectItem } from '../shared/ui/Select';
import { useCallback, useEffect, useState } from 'react';
import { Bot, RefreshCw, Square, Terminal } from 'lucide-react';
import { Badge } from '../components/Badges';
import { api } from '../lib/api';
import type { AgentInteractionRecord } from '../types';

function statusTone(status: string): 'emerald' | 'amber' | 'red' | 'cyan' | 'neutral' {
  switch (status) {
    case 'completed':
      return 'emerald';
    case 'in_progress':
      return 'cyan';
    case 'requires_action':
    case 'incomplete':
      return 'amber';
    case 'failed':
    case 'cancelled':
      return 'red';
    default:
      return 'neutral';
  }
}

export function AgentsPage({ onToast }: { onToast: (msg: string) => void }) {
  const [rows, setRows] = useState<AgentInteractionRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [statusFilter, setStatusFilter] = useState('');
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);

  const load = useCallback(() => {
    setLoading(true);
    api
      .listAgentInteractions({
        limit: 50,
        status: statusFilter || undefined,
      })
      .then((res) => {
        setRows(res.interactions || []);
        if (selectedId) {
          const updated = (res.interactions || []).find((r) => r.id === selectedId);
          if (!updated && res.interactions?.length) {
            setSelectedId(res.interactions[0].id);
          }
        } else if (res.interactions?.length) {
          setSelectedId(res.interactions[0].id);
        }
      })
      .catch((e) => onToast(`Failed loading agent interactions: ${(e as Error).message}`))
      .finally(() => setLoading(false));
  }, [statusFilter, selectedId, onToast]);

  useEffect(() => {
    load();
  }, [statusFilter]);

  const handlePoll = async (id: string) => {
    setBusyId(id);
    try {
      const res = await api.pollAgentInteraction(id);
      setRows((prev) => prev.map((r) => (r.id === id ? res.interaction : r)));
      setSelectedId(id);
      onToast(`Polled ${id}: ${res.interaction.status}`);
    } catch (e) {
      onToast(`Poll failed: ${(e as Error).message}`);
    } finally {
      setBusyId(null);
    }
  };

  const handleCancel = async (id: string) => {
    setBusyId(id);
    try {
      const res = await api.cancelAgentInteraction(id);
      setRows((prev) => prev.map((r) => (r.id === id ? res.interaction : r)));
      setSelectedId(id);
      onToast(`Cancelled ${id}`);
    } catch (e) {
      onToast(`Cancel failed: ${(e as Error).message}`);
    } finally {
      setBusyId(null);
    }
  };

  const selected = rows.find((r) => r.id === selectedId) || null;

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-lg font-bold text-slate-900 dark:text-slate-100 flex items-center gap-2">
            <Bot className="w-5 h-5 text-[#1155CB] dark:text-sky-400" />
            Agents &amp; Antigravity Interactions
          </h1>
          <p className="text-xs text-slate-500 dark:text-slate-400">
            Recent Gemini Antigravity agent sessions (`/v1beta/interactions` &amp; `/chat/completions`), bound keys, poll/cancel controls, and outputs.
          </p>
        </div>
        <div className="flex items-center gap-2">
          <Select aria-label="Status"
            value={statusFilter}
            onValueChange={setStatusFilter}
            className="text-xs"
          >
            <SelectItem value="">All statuses</SelectItem>
            <SelectItem value="in_progress">in_progress</SelectItem>
            <SelectItem value="completed">completed</SelectItem>
            <SelectItem value="requires_action">requires_action</SelectItem>
            <SelectItem value="failed">failed</SelectItem>
            <SelectItem value="incomplete">incomplete</SelectItem>
            <SelectItem value="cancelled">cancelled</SelectItem>
          </Select>
          <button
            type="button"
            onClick={load}
            disabled={loading}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900 hover:bg-slate-50 dark:hover:bg-slate-800 disabled:opacity-50"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loading ? 'animate-spin' : ''}`} />
            Refresh
          </button>
        </div>
      </div>

      <div className="grid lg:grid-cols-3 gap-4">
        <div className="lg:col-span-2 rounded-xl border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] overflow-hidden">
          <div className="overflow-x-auto">
            <table className="w-full text-xs">
              <thead className="bg-slate-50 dark:bg-slate-900/60 text-slate-500 dark:text-slate-400 text-left">
                <tr>
                  <th className="px-3 py-2 font-medium">Interaction</th>
                  <th className="px-3 py-2 font-medium">Status</th>
                  <th className="px-3 py-2 font-medium">Target / Key</th>
                  <th className="px-3 py-2 font-medium">Env</th>
                  <th className="px-3 py-2 font-medium text-right">Duration</th>
                  <th className="px-3 py-2 font-medium text-right">Tokens</th>
                  <th className="px-3 py-2 font-medium text-right">Actions</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-200 dark:divide-slate-800">
                {rows.length === 0 ? (
                  <tr>
                    <td colSpan={7} className="px-4 py-8 text-center text-slate-400">
                      {loading ? 'Loading interactions…' : 'No Antigravity agent interactions recorded yet.'}
                    </td>
                  </tr>
                ) : (
                  rows.map((r) => {
                    const active = r.id === selectedId;
                    return (
                      <tr
                        key={r.id}
                        onClick={() => setSelectedId(r.id)}
                        className={`cursor-pointer hover:bg-slate-50 dark:hover:bg-slate-800/50 ${
                          active ? 'bg-sky-50/60 dark:bg-sky-950/30' : ''
                        }`}
                      >
                        <td className="px-3 py-2 font-mono">
                          <div className="font-semibold text-slate-800 dark:text-slate-200 truncate max-w-[160px]">
                            {r.id}
                          </div>
                          <div className="text-[11px] text-slate-400">{r.updated_at}</div>
                        </td>
                        <td className="px-3 py-2">
                          <Badge tone={statusTone(r.status)}>{r.status}</Badge>
                        </td>
                        <td className="px-3 py-2 font-mono">
                          <div>{r.gateway}/{r.combo}</div>
                          <div className="text-[11px] text-slate-400">
                            {r.provider} · {r.key_id}
                          </div>
                        </td>
                        <td className="px-3 py-2 font-mono text-[11px] text-slate-500">
                          {r.environment_id || '—'}
                        </td>
                        <td className="px-3 py-2 text-right font-mono">
                          {r.duration_ms > 0 ? `${Math.round(r.duration_ms)}ms` : '—'}
                        </td>
                        <td className="px-3 py-2 text-right font-mono">
                          <div>{r.total_tokens.toLocaleString()}</div>
                          {r.cost_usd > 0 && (
                            <div className="text-[11px] text-slate-400">${r.cost_usd.toFixed(4)}</div>
                          )}
                        </td>
                        <td
                          className="px-3 py-2 text-right space-x-1 whitespace-nowrap"
                          onClick={(e) => e.stopPropagation()}
                        >
                          <button
                            type="button"
                            onClick={() => handlePoll(r.id)}
                            disabled={busyId === r.id}
                            className="inline-flex items-center gap-1 px-2 py-1 rounded border border-slate-300 dark:border-slate-700 hover:bg-slate-100 dark:hover:bg-slate-800 disabled:opacity-50"
                            title="Poll upstream status"
                          >
                            <RefreshCw className="w-3 h-3" /> Poll
                          </button>
                          <button
                            type="button"
                            onClick={() => handleCancel(r.id)}
                            disabled={busyId === r.id || r.status === 'completed' || r.status === 'cancelled'}
                            className="inline-flex items-center gap-1 px-2 py-1 rounded border border-red-300 dark:border-red-900 text-red-600 dark:text-red-400 hover:bg-red-50 dark:hover:bg-red-950/30 disabled:opacity-40"
                            title="Cancel interaction upstream"
                          >
                            <Square className="w-3 h-3" /> Cancel
                          </button>
                        </td>
                      </tr>
                    );
                  })
                )}
              </tbody>
            </table>
          </div>
        </div>

        <div className="rounded-xl border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] p-4 space-y-3 text-xs">
          <div className="font-semibold text-sm flex items-center gap-1.5">
            <Terminal className="w-4 h-4 text-slate-500" />
            Interaction Detail
          </div>
          {!selected ? (
            <div className="text-slate-400 py-8 text-center">Select an interaction to inspect output &amp; steps.</div>
          ) : (
            <div className="space-y-3">
              <div className="grid grid-cols-2 gap-2 text-[11px]">
                <div>
                  <span className="text-slate-400">ID:</span>{' '}
                  <span className="font-mono break-all">{selected.id}</span>
                </div>
                <div>
                  <span className="text-slate-400">Model:</span>{' '}
                  <span className="font-mono">{selected.model}</span>
                </div>
                <div>
                  <span className="text-slate-400">Environment:</span>{' '}
                  <span className="font-mono">{selected.environment_id || '—'}</span>
                </div>
                <div>
                  <span className="text-slate-400">Cost:</span>{' '}
                  <span className="font-mono">${selected.cost_usd.toFixed(5)}</span>
                </div>
              </div>
              {selected.error_message && (
                <div className="p-2.5 rounded-lg bg-red-50 dark:bg-red-950/30 border border-red-200 dark:border-red-900 text-red-700 dark:text-red-300 font-mono whitespace-pre-wrap">
                  {selected.error_message}
                </div>
              )}
              <div>
                <div className="font-medium text-slate-500 mb-1">Output</div>
                <pre className="p-2.5 rounded-lg bg-slate-50 dark:bg-slate-900 border border-slate-200 dark:border-slate-800 font-mono text-[11px] whitespace-pre-wrap max-h-60 overflow-y-auto">
                  {selected.output_text || '(no output_text yet)'}
                </pre>
              </div>
              {selected.last_response_json?.steps && selected.last_response_json.steps.length > 0 && (
                <div>
                  <div className="font-medium text-slate-500 mb-1">
                    Steps ({selected.last_response_json.steps.length})
                  </div>
                  <pre className="p-2.5 rounded-lg bg-slate-50 dark:bg-slate-900 border border-slate-200 dark:border-slate-800 font-mono text-[11px] whitespace-pre-wrap max-h-60 overflow-y-auto">
                    {JSON.stringify(selected.last_response_json.steps, null, 2)}
                  </pre>
                </div>
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
