import { useCallback, useEffect, useRef, useState } from 'react';
import {
  Camera,
  Download,
  ExternalLink,
  Lock,
  Play,
  RefreshCw,
  Search,
  Square,
  Trash2,
} from 'lucide-react';
import { Badge, StatusCodeBadge } from '../components/Badges';
import { Modal } from '../components/Drawer';
import { ApiAuthError, api } from '../lib/api';
import { buildCaptureDetailHref, isModifiedEvent } from '../lib/router';
import type {
  CaptureSession,
  CaptureSummary,
  GatewayConfig,
} from '../types';

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function formatRemaining(expiresAt: string): string {
  const diffMs = new Date(expiresAt).getTime() - Date.now();
  if (!Number.isFinite(diffMs) || diffMs <= 0) return 'expiring';
  const secs = Math.floor(diffMs / 1000);
  const mins = Math.floor(secs / 60);
  const rem = secs % 60;
  return mins > 0 ? `${mins}m ${rem}s` : `${rem}s`;
}

export function CapturesPage({
  draft,
  gatewayFilter,
  onOpenCapture,
  onAuthError,
  onToast,
}: {
  draft: GatewayConfig | null;
  gatewayFilter?: string;
  onOpenCapture: (id: string) => void;
  onAuthError?: () => void;
  onToast: (msg: string) => void;
}) {
  const [items, setItems] = useState<CaptureSummary[]>([]);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [sessions, setSessions] = useState<CaptureSession[]>([]);
  const [loading, setLoading] = useState(true);
  const [authRequired, setAuthRequired] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);

  const onToastRef = useRef(onToast);
  onToastRef.current = onToast;
  const onAuthErrorRef = useRef(onAuthError);
  onAuthErrorRef.current = onAuthError;

  // Filters
  const [gateway, setGateway] = useState(gatewayFilter || '');
  const [combo, setCombo] = useState('');
  const [vk, setVk] = useState('');
  const [status, setStatus] = useState('');
  const [fromTs, setFromTs] = useState('');
  const [toTs, setToTs] = useState('');
  const [q, setQ] = useState('');

  // Modals
  const [sessionModalOpen, setSessionModalOpen] = useState(false);
  const [sessDuration, setSessDuration] = useState(15);
  const [sessMaxReq, setSessMaxReq] = useState(50);
  const [sessGateway, setSessGateway] = useState(gatewayFilter || '');
  const [sessCombo, setSessCombo] = useState('');
  const [sessVk, setSessVk] = useState('');
  const [sessStreamChunks, setSessStreamChunks] = useState(false);
  const [sessIncludeBinary, setSessIncludeBinary] = useState(false);
  const [creatingSession, setCreatingSession] = useState(false);

  const [confirmBulkDelete, setConfirmBulkDelete] = useState(false);
  const [deletingBulk, setDeletingBulk] = useState(false);

  useEffect(() => {
    if (gatewayFilter !== undefined) {
      setGateway(gatewayFilter);
      setSessGateway(gatewayFilter);
    }
  }, [gatewayFilter]);

  const filterParams = {
    gateway: (gatewayFilter ?? gateway).trim() || undefined,
    combo: combo.trim() || undefined,
    vk: vk.trim() || undefined,
    status: status.trim() || undefined,
    from: fromTs.trim() || undefined,
    to: toTs.trim() || undefined,
    q: q.trim() || undefined,
  };

  const loadSessions = useCallback(async (signal?: AbortSignal) => {
    try {
      const res = await api.listCaptureSessions(signal);
      setSessions(res.sessions || []);
    } catch {
      // Ignore abort/transient polling error
    }
  }, []);

  const loadCaptures = useCallback(
    async (cursor?: string, signal?: AbortSignal) => {
      if (cursor) {
        setLoadingMore(true);
      } else {
        setLoading(true);
      }
      setAuthRequired(false);
      try {
        const res = await api.listCaptures(
          {
            ...filterParams,
            limit: 50,
            cursor,
          },
          signal,
        );
        if (cursor) {
          setItems((prev) => [...prev, ...res.items]);
        } else {
          setItems(res.items);
        }
        setNextCursor(res.next_cursor);
      } catch (e) {
        if ((e as Error).name === 'AbortError') return;
        if (e instanceof ApiAuthError) {
          setAuthRequired(true);
          onAuthErrorRef.current?.();
          return;
        }
        onToastRef.current('Failed to load captures: ' + (e as Error).message);
      } finally {
        setLoading(false);
        setLoadingMore(false);
      }
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [gatewayFilter, gateway, combo, vk, status, fromTs, toTs, q],
  );

  useEffect(() => {
    const ac = new AbortController();
    loadCaptures(undefined, ac.signal);
    loadSessions(ac.signal);
    return () => ac.abort();
  }, [loadCaptures, loadSessions]);

  // Refresh session timers every 5s when active sessions exist
  useEffect(() => {
    if (sessions.length === 0) return;
    const t = window.setInterval(() => {
      loadSessions();
    }, 5000);
    return () => window.clearInterval(t);
  }, [sessions.length, loadSessions]);

  const handleStartSession = async () => {
    setCreatingSession(true);
    try {
      await api.createCaptureSession({
        gateway: sessGateway.trim() || null,
        combo: sessCombo.trim() || null,
        vk: sessVk.trim() || null,
        duration_minutes: Math.max(1, Math.min(60, Number(sessDuration) || 15)),
        max_requests: Math.max(1, Number(sessMaxReq) || 50),
        include_stream_chunks: sessStreamChunks,
        include_binary: sessIncludeBinary,
      });
      setSessionModalOpen(false);
      await loadSessions();
      onToast('Capture session started.');
    } catch (e) {
      onToast('Failed to start capture session: ' + (e as Error).message);
    } finally {
      setCreatingSession(false);
    }
  };

  const handleStopSession = async (id: string) => {
    try {
      await api.deleteCaptureSession(id);
      await loadSessions();
      onToast('Capture session stopped.');
    } catch (e) {
      onToast('Failed to stop session: ' + (e as Error).message);
    }
  };

  const handleExportJsonl = async () => {
    try {
      const jsonl = await api.exportCapturesJsonl({ ...filterParams, limit: 200 });
      const blob = new Blob([jsonl], { type: 'application/x-ndjson;charset=utf-8' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `captures-${new Date().toISOString().slice(0, 19).replace(/[:T]/g, '-')}.jsonl`;
      a.click();
      URL.revokeObjectURL(url);
      onToast('Exported filtered captures as JSONL.');
    } catch (e) {
      onToast('Export failed: ' + (e as Error).message);
    }
  };

  const handleBulkDelete = async () => {
    setDeletingBulk(true);
    try {
      const res = await api.deleteCaptures(filterParams);
      setConfirmBulkDelete(false);
      await loadCaptures();
      onToast(`Deleted ${res.deleted} capture(s).`);
    } catch (e) {
      onToast('Delete failed: ' + (e as Error).message);
    } finally {
      setDeletingBulk(false);
    }
  };

  const gatewayOptions = Object.keys(draft?.gateways || {}).sort();

  return (
    <div className="space-y-4">
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-base font-semibold flex items-center gap-2">
            <Camera className="w-4 h-4 text-[#1155CB]" />
            <span>
              Request &amp; Attempt Captures
              {gatewayFilter ? ` (${gatewayFilter})` : ''}
            </span>
          </h2>
          <p className="text-xs text-slate-500">
            Opt-in zstd-compressed forensic payload traces with header/JSONPath/PII redaction and
            one-click replay.
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => setSessionModalOpen(true)}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white shadow-xs"
          >
            <Play className="w-3.5 h-3.5" />
            Start capture session
          </button>
          <button
            type="button"
            onClick={handleExportJsonl}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] hover:border-[#1155CB]"
          >
            <Download className="w-3.5 h-3.5" />
            Export JSONL
          </button>
          <button
            type="button"
            onClick={() => setConfirmBulkDelete(true)}
            disabled={items.length === 0}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium border border-red-200 dark:border-red-900/60 text-red-600 dark:text-red-400 hover:bg-red-50 dark:hover:bg-red-950/30 disabled:opacity-40"
          >
            <Trash2 className="w-3.5 h-3.5" />
            Delete filtered
          </button>
          <button
            type="button"
            onClick={() => {
              loadCaptures();
              loadSessions();
            }}
            className="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg text-xs border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] hover:border-[#1155CB]"
          >
            <RefreshCw className="w-3.5 h-3.5" />
            Refresh
          </button>
        </div>
      </div>

      {/* Active Sessions Bar */}
      {sessions.length > 0 && (
        <div className="rounded-xl border border-rose-200 dark:border-rose-900/70 bg-rose-50/70 dark:bg-rose-950/25 p-3 space-y-2">
          <div className="text-xs font-semibold text-rose-700 dark:text-rose-300 flex items-center gap-2">
            <span className="w-2 h-2 rounded-full bg-rose-500 animate-pulse" />
            Active Capture Sessions ({sessions.length})
          </div>
          <div className="flex flex-wrap gap-2">
            {sessions.map((s) => (
              <div
                key={s.id}
                className="flex items-center gap-3 px-3 py-1.5 rounded-lg bg-white dark:bg-[#111827] border border-rose-200 dark:border-rose-800/60 text-xs"
              >
                <span className="font-mono text-slate-600 dark:text-slate-300">
                  gw:<b>{s.gateway || '*'}</b> · combo:<b>{s.combo || '*'}</b>
                  {s.vk ? ` · vk:${s.vk}` : ''}
                </span>
                <Badge tone="blue">
                  {s.captured_requests}/{s.max_requests} req
                </Badge>
                <Badge tone="amber">{formatRemaining(s.expires_at)}</Badge>
                {s.include_stream_chunks && <Badge tone="purple">SSE</Badge>}
                {s.include_binary && <Badge tone="cyan">bin</Badge>}
                <button
                  type="button"
                  onClick={() => handleStopSession(s.id)}
                  className="inline-flex items-center gap-1 px-2 py-0.5 rounded text-[11px] font-medium bg-rose-600 text-white hover:bg-rose-700"
                >
                  <Square className="w-2.5 h-2.5" />
                  Stop
                </button>
              </div>
            ))}
          </div>
        </div>
      )}

      {/* Filter Bar */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-3 grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-6 gap-2.5 text-xs">
        {!gatewayFilter && (
          <select
            value={gateway}
            onChange={(e) => setGateway(e.target.value)}
            className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-900 font-mono"
          >
            <option value="">All gateways</option>
            {gatewayOptions.map((gw) => (
              <option key={gw} value={gw}>
                {gw}
              </option>
            ))}
          </select>
        )}
        <input
          value={combo}
          onChange={(e) => setCombo(e.target.value)}
          placeholder="Combo / pipeline"
          className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-900 font-mono"
        />
        <input
          value={vk}
          onChange={(e) => setVk(e.target.value)}
          placeholder="Virtual key ID"
          className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-900 font-mono"
        />
        <select
          value={status}
          onChange={(e) => setStatus(e.target.value)}
          className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-900"
        >
          <option value="">All statuses</option>
          <option value="2xx">2xx Success</option>
          <option value="4xx">4xx Client error</option>
          <option value="5xx">5xx Upstream error</option>
          <option value="errors">All errors (&gt;=400)</option>
        </select>
        <div className={`relative ${gatewayFilter ? 'lg:col-span-2' : 'lg:col-span-2'}`}>
          <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-2" />
          <input
            value={q}
            onChange={(e) => setQ(e.target.value)}
            placeholder="Full-text search in headers or body…"
            className="w-full pl-8 pr-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </div>
        <input
          value={fromTs}
          onChange={(e) => setFromTs(e.target.value)}
          placeholder="From ISO (e.g. 2026-12-05T00:00:00Z)"
          className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-900 font-mono lg:col-span-3"
        />
        <input
          value={toTs}
          onChange={(e) => setToTs(e.target.value)}
          placeholder="To ISO (optional)"
          className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-900 font-mono lg:col-span-3"
        />
      </div>

      {/* Captures Table */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        {loading ? (
          <div className="p-8 text-center text-xs text-slate-400">Loading captures…</div>
        ) : authRequired ? (
          <div className="p-8 text-center space-y-2 text-xs">
            <div className="inline-flex items-center gap-1.5 font-semibold text-slate-700 dark:text-slate-200">
              <Lock className="w-4 h-4 text-amber-500" />
              <span>Access Token required to view captures</span>
            </div>
            <p className="text-slate-400">
              Set your master access token using the button in the header and refresh.
            </p>
          </div>
        ) : items.length === 0 ? (
          <div className="p-10 text-center space-y-2">
            <div className="text-sm font-medium text-slate-600 dark:text-slate-300">
              No captured traces matching these filters.
            </div>
            <p className="text-xs text-slate-400 max-w-md mx-auto">
              Capture is opt-in. Start a temporary <b>capture session</b>, configure{' '}
              <code className="font-mono">[capture]</code> rules in Settings, or send header{' '}
              <code className="font-mono">x-og-capture: 1</code> on debug requests.
            </p>
          </div>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-xs">
              <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500 border-b border-slate-200 dark:border-slate-800">
                <tr>
                  <th className="text-left px-4 py-2.5 font-medium">Time</th>
                  <th className="text-left px-4 py-2.5 font-medium">Gateway / Combo</th>
                  <th className="text-left px-4 py-2.5 font-medium">Virtual Key</th>
                  <th className="text-left px-4 py-2.5 font-medium">Status</th>
                  <th className="text-left px-4 py-2.5 font-medium">Attempts / Fallbacks</th>
                  <th className="text-right px-4 py-2.5 font-medium">Size</th>
                  <th className="text-right px-4 py-2.5 font-medium">Latency</th>
                  <th className="text-right px-4 py-2.5 font-medium">Open</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                {items.map((item) => (
                  <tr
                    key={item.id}
                    onClick={() => onOpenCapture(item.id)}
                    className="cursor-pointer hover:bg-slate-50 dark:hover:bg-slate-900/40"
                  >
                    <td className="px-4 py-2.5 text-slate-500 whitespace-nowrap font-mono">
                      {new Date(item.created_at).toLocaleString()}
                    </td>
                    <td className="px-4 py-2.5 font-mono">
                      <span className="text-slate-400">{item.gateway}</span>
                      <span className="text-slate-400"> / </span>
                      <span className="font-semibold text-slate-900 dark:text-white">
                        {item.combo}
                      </span>
                      {item.truncated && (
                        <Badge tone="amber" className="ml-1.5">
                          truncated
                        </Badge>
                      )}
                    </td>
                    <td className="px-4 py-2.5 font-mono text-slate-500">
                      {item.virtual_key_id || 'master/anon'}
                    </td>
                    <td className="px-4 py-2.5">
                      <StatusCodeBadge code={item.status} />
                    </td>
                    <td className="px-4 py-2.5 font-mono">
                      <span>{item.attempt_count}</span>
                      {item.fallback_count > 0 && (
                        <Badge tone="amber" className="ml-1.5">
                          +{item.fallback_count} fb
                        </Badge>
                      )}
                    </td>
                    <td className="px-4 py-2.5 text-right tabular-nums text-slate-500">
                      {formatBytes(item.size_bytes)}
                    </td>
                    <td className="px-4 py-2.5 text-right tabular-nums">
                      {item.latency_ms.toFixed(0)} ms
                    </td>
                    <td
                      className="px-4 py-2.5 text-right"
                      onClick={(e) => e.stopPropagation()}
                    >
                      <a
                        href={buildCaptureDetailHref(item.id)}
                        onClick={(e) => {
                          if (isModifiedEvent(e)) return;
                          e.preventDefault();
                          onOpenCapture(item.id);
                        }}
                        className="inline-flex items-center gap-1 px-2 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-[#1155CB]"
                      >
                        Inspect <ExternalLink className="w-3 h-3" />
                      </a>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}

        {nextCursor && (
          <div className="px-4 py-3 border-t border-slate-200 dark:border-slate-800 flex justify-center">
            <button
              type="button"
              disabled={loadingMore}
              onClick={() => loadCaptures(nextCursor)}
              className="px-4 py-1.5 rounded-lg text-xs font-medium border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] disabled:opacity-40"
            >
              {loadingMore ? 'Loading…' : 'Load older captures'}
            </button>
          </div>
        )}
      </div>

      {/* Start Capture Session Modal */}
      <Modal
        open={sessionModalOpen}
        title="Start Temporary Capture Session"
        onClose={() => !creatingSession && setSessionModalOpen(false)}
        footer={
          <>
            <button
              type="button"
              disabled={creatingSession}
              onClick={() => setSessionModalOpen(false)}
              className="px-3 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              type="button"
              disabled={creatingSession}
              onClick={handleStartSession}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white disabled:opacity-50"
            >
              {creatingSession ? 'Starting…' : 'Start Session'}
            </button>
          </>
        }
      >
        <div className="space-y-3 text-xs">
          <p className="text-slate-500">
            Sessions capture matching requests temporarily in memory until expiry or request cap,
            without modifying your config file. Virtual keys with policy <code className="font-mono">never</code> are still excluded.
          </p>
          <div className="grid grid-cols-2 gap-3">
            <label className="block">
              <span className="text-slate-600 dark:text-slate-300 font-medium">
                Duration (1–60 minutes)
              </span>
              <input
                type="number"
                min={1}
                max={60}
                value={sessDuration}
                onChange={(e) => setSessDuration(Number(e.target.value) || 15)}
                className="mt-1 w-full px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block">
              <span className="text-slate-600 dark:text-slate-300 font-medium">
                Max Requests
              </span>
              <input
                type="number"
                min={1}
                value={sessMaxReq}
                onChange={(e) => setSessMaxReq(Number(e.target.value) || 50)}
                className="mt-1 w-full px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          </div>
          <div className="grid grid-cols-3 gap-2.5">
            <label className="block">
              <span className="text-slate-600 dark:text-slate-300 font-medium">Gateway</span>
              <input
                value={sessGateway}
                onChange={(e) => setSessGateway(e.target.value)}
                placeholder="* (all)"
                className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block">
              <span className="text-slate-600 dark:text-slate-300 font-medium">Combo</span>
              <input
                value={sessCombo}
                onChange={(e) => setSessCombo(e.target.value)}
                placeholder="* (all)"
                className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block">
              <span className="text-slate-600 dark:text-slate-300 font-medium">Virtual Key ID</span>
              <input
                value={sessVk}
                onChange={(e) => setSessVk(e.target.value)}
                placeholder="* (all)"
                className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          </div>
          <div className="flex flex-wrap gap-4 pt-1">
            <label className="inline-flex items-center gap-2">
              <input
                type="checkbox"
                checked={sessStreamChunks}
                onChange={(e) => setSessStreamChunks(e.target.checked)}
              />
              <span>Record raw SSE stream chunks</span>
            </label>
            <label className="inline-flex items-center gap-2">
              <input
                type="checkbox"
                checked={sessIncludeBinary}
                onChange={(e) => setSessIncludeBinary(e.target.checked)}
              />
              <span>Include small binary payloads</span>
            </label>
          </div>
        </div>
      </Modal>

      {/* Bulk Delete Confirm Modal */}
      <Modal
        open={confirmBulkDelete}
        title="Delete Filtered Captures?"
        onClose={() => !deletingBulk && setConfirmBulkDelete(false)}
        footer={
          <>
            <button
              type="button"
              disabled={deletingBulk}
              onClick={() => setConfirmBulkDelete(false)}
              className="px-3 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              type="button"
              disabled={deletingBulk}
              onClick={handleBulkDelete}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-red-600 text-white disabled:opacity-50"
            >
              {deletingBulk ? 'Deleting…' : 'Confirm Delete'}
            </button>
          </>
        }
      >
        <p className="text-xs text-slate-600 dark:text-slate-300">
          This will permanently delete all stored captures matching the current filters (and cannot
          be undone).
        </p>
      </Modal>
    </div>
  );
}
