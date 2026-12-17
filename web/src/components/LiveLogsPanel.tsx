import { useVirtualizer } from '@tanstack/react-virtual';
import { formatDurationMs } from '../shared/lib/format';
import { useEffect, useRef, useState } from 'react';
import {
  Activity,
  AlertTriangle,
  Camera,
  CheckCircle2,
  Loader2,
  Pause,
  Play,
  Split,
  Trash2,
  XCircle,
} from 'lucide-react';
import { Badge, StatusCodeBadge } from './Badges';
import { Drawer } from './Drawer';
import { useLiveLogs, type LiveRequestRow } from '../hooks/useLiveLogs';
import { api } from '../lib/api';
import { buildCaptureDetailHref, isModifiedEvent } from '../lib/router';
import type { ProviderAttempt } from '../types';

export function LiveLogsPanel({
  fixedGateway,
  initialEvent,
  onToast,
}: {
  fixedGateway?: string;
  initialEvent?: string;
  onToast?: (msg: string) => void;
}) {
  const [gateway, setGateway] = useState(fixedGateway || '');
  const [combo, setCombo] = useState('');
  const [provider, setProvider] = useState('');
  const [status, setStatus] = useState('');
  const [errorsOnly, setErrorsOnly] = useState(false);
  const [eventFilter, setEventFilter] = useState(initialEvent || '');
  const [selected, setSelected] = useState<LiveRequestRow | null>(null);
  const [dbAttempts, setDbAttempts] = useState<ProviderAttempt[] | null>(null);

  useEffect(() => {
    if (fixedGateway !== undefined) setGateway(fixedGateway);
  }, [fixedGateway]);

  useEffect(() => {
    if (initialEvent !== undefined) setEventFilter(initialEvent);
  }, [initialEvent]);

  const { rows, paused, setPaused, connected, laggedDropped, streamError, clear } = useLiveLogs({
    gateway: gateway.trim() || undefined,
    combo: combo.trim() || undefined,
    provider: provider.trim() || undefined,
    status: status || undefined,
    errors_only: errorsOnly,
    event: eventFilter || undefined,
  });

  const scrollRef = useRef<HTMLDivElement>(null);
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 42,
    overscan: 6,
  });
  const visible = virtualizer.getVirtualItems();
  const before = visible[0]?.start ?? 0;
  const after = virtualizer.getTotalSize() - (visible.at(-1)?.end ?? 0);

  useEffect(() => {
    if (!selected) {
      setDbAttempts(null);
      return;
    }
    const ctrl = new AbortController();
    api
      .getProviderAttempts(selected.request_id, ctrl.signal)
      .then((res) => {
        if (!ctrl.signal.aborted) setDbAttempts(res.attempts);
      })
      .catch((err: Error) => {
        if (!ctrl.signal.aborted && onToast) onToast(err.message);
      });
    return () => ctrl.abort();
  }, [selected, onToast]);

  return (
    <div className="space-y-3 text-xs">
      <div className="flex flex-wrap items-center justify-between gap-2.5">
        <div className="flex flex-wrap items-center gap-2">
          <span className="inline-flex items-center gap-1.5 font-semibold text-sm">
            <Activity className="w-4 h-4 text-[#1155CB]" />
            Realtime Stream
          </span>
          <Badge tone={connected ? 'emerald' : paused ? 'amber' : 'neutral'}>
            {paused ? 'paused' : connected ? 'live' : 'reconnecting'}
          </Badge>
          {laggedDropped > 0 && (
            <Badge tone="amber">
              <AlertTriangle className="w-3 h-3" /> {laggedDropped} dropped
            </Badge>
          )}
          {streamError && !paused && (
            <span className="text-[11px] text-amber-600 dark:text-amber-400">{streamError}</span>
          )}
        </div>

        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => setPaused((p) => !p)}
            className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
          >
            {paused ? <Play className="w-3.5 h-3.5" /> : <Pause className="w-3.5 h-3.5" />}
            {paused ? 'Resume' : 'Pause'}
          </button>
          <button
            type="button"
            onClick={clear}
            className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 hover:border-red-400"
          >
            <Trash2 className="w-3.5 h-3.5" /> Clear ({rows.length})
          </button>
        </div>
      </div>

      {/* Filters */}
      <div className="flex flex-wrap items-center gap-2">
        {!fixedGateway && (
          <input
            value={gateway}
            onChange={(e) => setGateway(e.target.value)}
            placeholder="gateway..."
            className="w-28 px-2.5 py-1.5 font-mono rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827]"
          />
        )}
        <input
          value={combo}
          onChange={(e) => setCombo(e.target.value)}
          placeholder="combo..."
          className="w-32 px-2.5 py-1.5 font-mono rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827]"
        />
        <input
          value={provider}
          onChange={(e) => setProvider(e.target.value)}
          placeholder="provider..."
          className="w-28 px-2.5 py-1.5 font-mono rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827]"
        />
        <select
          value={status}
          onChange={(e) => setStatus(e.target.value)}
          className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827]"
        >
          <option value="">All status</option>
          <option value="2xx">2xx</option>
          <option value="4xx">4xx</option>
          <option value="5xx">5xx</option>
        </select>
        <select
          value={eventFilter}
          onChange={(e) => setEventFilter(e.target.value)}
          className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827]"
        >
          <option value="">All events</option>
          <option value="request_started">request_started</option>
          <option value="attempt">attempt</option>
          <option value="auto_decision">auto_decision</option>
          <option value="request_finished">request_finished</option>
          <option value="oauth_refreshed">oauth_refreshed</option>
          <option value="oauth_refresh_failed">oauth_refresh_failed</option>
          <option value="oauth_needs_reauth">oauth_needs_reauth</option>
        </select>
        <label className="inline-flex items-center gap-1.5 px-2">
          <input
            type="checkbox"
            checked={errorsOnly}
            onChange={(e) => setErrorsOnly(e.target.checked)}
          />
          <span>Errors only</span>
        </label>
      </div>

      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        {rows.length === 0 ? (
          <div className="p-8 text-center text-slate-400">
            Waiting for incoming requests on stream…
          </div>
        ) : (
          <div ref={scrollRef} className="overflow-x-auto max-h-[540px] overflow-y-auto">
            <table className="w-full text-xs">
              <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500 border-b border-slate-200 dark:border-slate-800 sticky top-0">
                <tr>
                  <th className="text-left px-3 py-2">State</th>
                  <th className="text-left px-3 py-2">Time</th>
                  <th className="text-left px-3 py-2">Gateway</th>
                  <th className="text-left px-3 py-2">Combo</th>
                  <th className="text-left px-3 py-2">Provider / Model</th>
                  <th className="text-left px-3 py-2">Attempts</th>
                  <th className="text-right px-3 py-2">Latency</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                {before > 0 && <tr aria-hidden><td colSpan={7} style={{ height: before }} /></tr>}
                {visible.map(item => {
                  const r = rows[item.index];
                  return <tr
                    data-index={item.index}
                    ref={virtualizer.measureElement}
                    key={r.request_id}
                    onClick={() => setSelected(r)}
                    className="cursor-pointer hover:bg-slate-50 dark:hover:bg-slate-900/40"
                  >
                    <td className="px-3 py-2">
                      {r.state === 'running' ? (
                        <Loader2 className="w-3.5 h-3.5 animate-spin text-[#1155CB]" />
                      ) : r.state === 'error' ? (
                        <XCircle className="w-3.5 h-3.5 text-red-500" />
                      ) : (
                        <CheckCircle2 className="w-3.5 h-3.5 text-emerald-500" />
                      )}
                    </td>
                    <td className="px-3 py-2 text-slate-500 whitespace-nowrap">
                      {new Date(r.timestamp).toLocaleTimeString()}
                    </td>
                    <td className="px-3 py-2 font-mono">{r.gateway}</td>
                    <td className="px-3 py-2 font-mono">
                      <span>{r.combo}</span>
                      {r.autoDecision && (
                        <Badge tone="purple" className="ml-1.5">
                          <Split className="w-2.5 h-2.5" /> {r.autoDecision.chosen_combo}
                        </Badge>
                      )}
                      {r.oauthEvent && (
                        <Badge
                          tone={
                            r.oauthEvent === 'oauth_refreshed'
                              ? 'emerald'
                              : r.oauthEvent === 'oauth_needs_reauth'
                                ? 'red'
                                : 'amber'
                          }
                          className="ml-1.5"
                        >
                          {r.oauthEvent}
                        </Badge>
                      )}
                    </td>
                    <td className="px-3 py-2 font-mono">
                      {r.provider ? `${r.provider}/${r.model || ''}` : '—'}
                    </td>
                    <td className="px-3 py-2">
                      <span className="font-mono text-slate-500">{r.attempts.length}</span>
                      {r.status != null && (
                        <span className="ml-1.5">
                          <StatusCodeBadge code={r.status} />
                        </span>
                      )}
                      {r.capture_id && (
                        <a
                          href={buildCaptureDetailHref(r.capture_id)}
                          onClick={(e) => {
                            e.stopPropagation();
                            if (isModifiedEvent(e)) return;
                            e.preventDefault();
                            window.history.pushState(null, '', buildCaptureDetailHref(r.capture_id!));
                            window.dispatchEvent(new PopStateEvent('popstate'));
                          }}
                          title="Inspect captured payload"
                          className="ml-1.5 inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded bg-rose-50 dark:bg-rose-950/40 text-rose-600 dark:text-rose-300 border border-rose-200 dark:border-rose-800/60 hover:border-rose-400"
                        >
                          <Camera className="w-2.5 h-2.5" />
                        </a>
                      )}
                    </td>
                    <td className="px-3 py-2 text-right tabular-nums">
                      {r.latency_ms != null ? formatDurationMs(r.latency_ms) : '…'}
                    </td>
                  </tr>;
                })}
                {after > 0 && <tr aria-hidden><td colSpan={7} style={{ height: after }} /></tr>}
              </tbody>
            </table>
          </div>
        )}
      </div>

      <Drawer
        open={!!selected}
        title={selected ? `Live Request ${selected.request_id}` : ''}
        subtitle={selected ? `${selected.gateway} · ${selected.combo}` : ''}
        onClose={() => setSelected(null)}
      >
        {selected && (
          <div className="space-y-3 text-xs">
            <div className="grid grid-cols-2 gap-2">
              <div>
                <span className="text-slate-500">Client:</span>{' '}
                <span className="font-mono">{selected.client}</span>
              </div>
              <div>
                <span className="text-slate-500">Ingress:</span>{' '}
                <span className="font-mono">{selected.ingress}</span>
              </div>
              <div>
                <span className="text-slate-500">Tokens:</span>{' '}
                {selected.total_tokens.toLocaleString()}
              </div>
              <div>
                <span className="text-slate-500">Cost:</span> ${selected.cost_usd.toFixed(4)}
                {selected.saved_cost_usd != null && <> · Saved ${selected.saved_cost_usd.toFixed(6)}</>}
              </div>
              {selected.capture_id && (
                <div className="col-span-2">
                  <a
                    href={buildCaptureDetailHref(selected.capture_id)}
                    onClick={(e) => {
                      if (isModifiedEvent(e)) return;
                      e.preventDefault();
                      window.history.pushState(null, '', buildCaptureDetailHref(selected.capture_id!));
                      window.dispatchEvent(new PopStateEvent('popstate'));
                    }}
                    className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg bg-rose-50 dark:bg-rose-950/40 text-rose-700 dark:text-rose-300 border border-rose-200 dark:border-rose-800 hover:border-rose-400 font-medium"
                  >
                    <Camera className="w-3.5 h-3.5" />
                    Inspect Capture ({selected.capture_id})
                  </a>
                </div>
              )}
            </div>
            {selected.autoDecision && (
              <div className="p-2.5 rounded-lg bg-purple-50 dark:bg-purple-950/30 border border-purple-200 dark:border-purple-800 font-mono">
                Auto decision ({selected.autoDecision.mode}) → {selected.autoDecision.chosen_combo}
                {selected.autoDecision.shadow && ' [shadow]'} ·{' '}
                {selected.autoDecision.latency_ms.toFixed(0)}ms
              </div>
            )}
            {selected.error && (
              <div className="p-2.5 rounded-lg bg-red-50 dark:bg-red-950/40 text-red-700 dark:text-red-300 font-mono">
                {selected.error}
              </div>
            )}
            <div className="border-t border-slate-200 dark:border-slate-800 pt-3 space-y-2">
              <div className="font-semibold">Attempts ({dbAttempts?.length ?? selected.attempts.length})</div>
              {(dbAttempts || selected.attempts).map((a) => (
                <div
                  key={a.ordinal}
                  className="flex items-center justify-between p-2 rounded border border-slate-200 dark:border-slate-800 font-mono"
                >
                  <span>
                    #{a.ordinal} {a.provider}/{a.model} ({a.key_label || '—'})
                  </span>
                  <span>
                    {a.outcome} · {('status_code' in a ? a.status_code : a.status) ?? '—'} ·{' '}
                    {a.latency_ms.toFixed(0)}ms
                  </span>
                </div>
              ))}
            </div>
          </div>
        )}
      </Drawer>
    </div>
  );
}
