import { useCallback, useEffect, useRef, useState } from 'react';
import {
  AlertTriangle,
  ArrowLeft,
  Check,
  Columns2,
  Copy,
  Download,
  ExternalLink,
  ListTree,
  Lock,
  Play,
  RotateCcw,
  Terminal,
  Trash2,
} from 'lucide-react';
import { Badge, StatusCodeBadge } from '../components/Badges';
import { Drawer, Modal } from '../components/Drawer';
import { ApiAuthError, api } from '../lib/api';
import type {
  CaptureDetail,
  CapturePartDetail,
  CaptureReplayResponse,
} from '../types';

function JsonTreeNode({
  name,
  value,
  depth = 0,
}: {
  name?: string;
  value: unknown;
  depth?: number;
}) {
  const [open, setOpen] = useState(depth < 2);

  if (value === null || typeof value !== 'object') {
    const rendered =
      typeof value === 'string'
        ? `"${value}"`
        : String(value);
    const tone =
      typeof value === 'string'
        ? value.includes('[REDACTED')
          ? 'text-rose-500 font-semibold'
          : 'text-emerald-600 dark:text-emerald-400'
        : typeof value === 'number'
          ? 'text-sky-600 dark:text-sky-400'
          : typeof value === 'boolean'
            ? 'text-purple-600 dark:text-purple-400'
            : 'text-slate-400';
    return (
      <div className="leading-5">
        {name !== undefined && <span className="text-slate-500">{name}: </span>}
        <span className={tone}>{rendered}</span>
      </div>
    );
  }

  const isArray = Array.isArray(value);
  const entries = isArray
    ? value.map((v, i) => [String(i), v] as [string, unknown])
    : Object.entries(value as Record<string, unknown>);

  if (entries.length === 0) {
    return (
      <div className="leading-5">
        {name !== undefined && <span className="text-slate-500">{name}: </span>}
        <span className="text-slate-400">{isArray ? '[]' : '{}'}</span>
      </div>
    );
  }

  return (
    <div>
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        className="text-left leading-5 hover:underline"
      >
        <span className="text-slate-400 mr-1">{open ? '▾' : '▸'}</span>
        {name !== undefined && <span className="text-slate-700 dark:text-slate-200 font-medium">{name}: </span>}
        <span className="text-slate-400">
          {isArray ? `Array(${entries.length})` : `{${entries.length}}`}
        </span>
      </button>
      {open && (
        <div className="pl-4 border-l border-slate-200 dark:border-slate-800 ml-1">
          {entries.map(([k, v]) => (
            <JsonTreeNode key={k} name={k} value={v} depth={depth + 1} />
          ))}
        </div>
      )}
    </div>
  );
}

function partTitle(p: CapturePartDetail): string {
  switch (p.kind) {
    case 'ingress_request':
      return `Ingress Request (${p.provider || 'POST'} ${p.model || ''})`;
    case 'attempt_request':
      return `Attempt #${p.attempt_no} Request -> ${p.provider || '?'}/${p.model || '?'}`;
    case 'attempt_response':
      return `Attempt #${p.attempt_no} Response (${p.provider || '?'}/${p.model || '?'})`;
    case 'stream_chunks':
      return `Attempt #${p.attempt_no} Stream Chunks (${p.provider || '?'})`;
    case 'ws_client_frame':
      return `WebSocket Client Frame #${p.seq} (${p.body_mime})`;
    case 'ws_server_frame':
      return `WebSocket Server Frame #${p.seq} (${p.body_mime})`;
    case 'ingress_response':
      return 'Client Ingress Response';
    default:
      return p.kind;
  }
}

function PartPayloadViewer({
  part,
  onToast,
  onReplayAttempt,
}: {
  part: CapturePartDetail;
  onToast: (msg: string) => void;
  onReplayAttempt?: (attemptNo: number) => void;
}) {
  const [subTab, setSubTab] = useState<'body' | 'headers'>('body');
  const [rawView, setRawView] = useState(false);
  const [copied, setCopied] = useState(false);

  const formattedBody =
    part.body_json != null ? JSON.stringify(part.body_json, null, 2) : part.body;
  const formattedHeaders = JSON.stringify(part.headers || {}, null, 2);

  const copyContent = async () => {
    await navigator.clipboard.writeText(subTab === 'body' ? formattedBody : formattedHeaders);
    setCopied(true);
    setTimeout(() => setCopied(false), 1500);
    onToast('Copied to clipboard.');
  };

  return (
    <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
      <div className="px-4 py-2.5 border-b border-slate-200 dark:border-slate-800 bg-slate-50/70 dark:bg-slate-900/40 flex flex-wrap items-center justify-between gap-2 text-xs">
        <div className="flex items-center gap-2 font-mono">
          <span className="font-semibold text-slate-800 dark:text-slate-100">
            #{part.seq} {partTitle(part)}
          </span>
          {part.status != null && <StatusCodeBadge code={part.status} />}
          <Badge tone="neutral">{part.body_mime}</Badge>
          {part.truncated && <Badge tone="amber">truncated</Badge>}
        </div>

        <div className="flex items-center gap-1.5">
          {part.kind === 'attempt_request' && onReplayAttempt && !part.truncated && (
            <button
              type="button"
              onClick={() => onReplayAttempt(part.attempt_no)}
              className="inline-flex items-center gap-1 px-2 py-1 rounded border border-[#1155CB]/40 text-[#1155CB] hover:bg-[#1155CB]/10 font-medium"
            >
              <Play className="w-3 h-3" />
              Replay attempt #{part.attempt_no}
            </button>
          )}
          <div className="inline-flex rounded border border-slate-200 dark:border-slate-700 overflow-hidden">
            <button
              type="button"
              onClick={() => setSubTab('body')}
              className={`px-2 py-0.5 ${
                subTab === 'body' ? 'bg-[#1155CB] text-white' : 'bg-white dark:bg-slate-900 text-slate-500'
              }`}
            >
              Body
            </button>
            <button
              type="button"
              onClick={() => setSubTab('headers')}
              className={`px-2 py-0.5 ${
                subTab === 'headers' ? 'bg-[#1155CB] text-white' : 'bg-white dark:bg-slate-900 text-slate-500'
              }`}
            >
              Headers ({Object.keys(part.headers || {}).length})
            </button>
          </div>
          {subTab === 'body' && part.body_json != null && (
            <button
              type="button"
              onClick={() => setRawView((v) => !v)}
              className="px-2 py-0.5 rounded border border-slate-200 dark:border-slate-700 text-slate-500 hover:border-[#1155CB]"
            >
              {rawView ? 'Tree' : 'Raw'}
            </button>
          )}
          <button
            type="button"
            onClick={copyContent}
            className="inline-flex items-center gap-1 px-2 py-0.5 rounded border border-slate-200 dark:border-slate-700 text-slate-600 dark:text-slate-300 hover:border-[#1155CB]"
          >
            {copied ? <Check className="w-3 h-3 text-emerald-500" /> : <Copy className="w-3 h-3" />}
            Copy
          </button>
        </div>
      </div>

      <div className="p-3 font-mono text-[11px] max-h-96 overflow-auto bg-slate-50/40 dark:bg-[#0B1120]">
        {subTab === 'headers' ? (
          <pre className="whitespace-pre-wrap break-all">{formattedHeaders}</pre>
        ) : part.body_json != null && !rawView ? (
          <JsonTreeNode value={part.body_json} />
        ) : (
          <pre className="whitespace-pre-wrap break-words">
            {formattedBody || '(empty body)'}
          </pre>
        )}
      </div>
    </div>
  );
}

export function CaptureDetailPage({
  captureId,
  onBack,
  onOpenPlayground,
  onAuthError,
  onToast,
}: {
  captureId: string;
  onBack: () => void;
  onOpenPlayground: (gateway: string) => void;
  onAuthError?: () => void;
  onToast: (msg: string) => void;
}) {
  const [detail, setDetail] = useState<CaptureDetail | null>(null);
  const [loading, setLoading] = useState(true);
  const [authRequired, setAuthRequired] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [viewMode, setViewMode] = useState<'timeline' | 'compare'>('timeline');
  const [compareAttempt, setCompareAttempt] = useState<number | null>(null);
  const [replaying, setReplaying] = useState(false);
  const [replayResult, setReplayResult] = useState<CaptureReplayResponse | null>(null);
  const [replayError, setReplayError] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);

  const onToastRef = useRef(onToast);
  onToastRef.current = onToast;
  const onAuthErrorRef = useRef(onAuthError);
  onAuthErrorRef.current = onAuthError;

  const load = useCallback(
    async (signal?: AbortSignal) => {
      setLoading(true);
      setAuthRequired(false);
      setLoadError(null);
      try {
        const res = await api.getCapture(captureId, signal);
        setDetail(res);
        const attemptReqs = (res.parts || []).filter((p) => p.kind === 'attempt_request');
        if (attemptReqs.length > 0) {
          setCompareAttempt(attemptReqs[attemptReqs.length - 1].attempt_no);
        }
      } catch (e) {
        if ((e as Error).name === 'AbortError') return;
        if (e instanceof ApiAuthError) {
          setAuthRequired(true);
          onAuthErrorRef.current?.();
          return;
        }
        const msg = e instanceof Error ? e.message : String(e);
        setLoadError(msg);
        onToastRef.current('Failed to load capture: ' + msg);
      } finally {
        setLoading(false);
      }
    },
    [captureId],
  );

  useEffect(() => {
    const ac = new AbortController();
    load(ac.signal);
    return () => ac.abort();
  }, [load]);

  const handleReplay = async (target: 'combo' | 'attempt', attemptNo?: number) => {
    setReplaying(true);
    setReplayError(null);
    setReplayResult(null);
    try {
      const res = await api.replayCapture(captureId, { target, n: attemptNo });
      setReplayResult(res);
    } catch (e) {
      setReplayError((e as Error).message);
    } finally {
      setReplaying(false);
    }
  };

  const handleCopyCurl = async () => {
    try {
      const txt = await api.exportCaptureText(captureId, 'curl');
      await navigator.clipboard.writeText(txt);
      onToast('Copied sanitized curl command ($OPEN_GATEWAY_KEY).');
    } catch (e) {
      onToast('Failed to generate curl: ' + (e as Error).message);
    }
  };

  const handleDownload = async (format: 'json' | 'har') => {
    try {
      const txt = await api.exportCaptureText(captureId, format);
      const blob = new Blob([txt], { type: 'application/json;charset=utf-8' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = format === 'har' ? `${captureId}.har` : `${captureId}.json`;
      a.click();
      URL.revokeObjectURL(url);
    } catch (e) {
      onToast('Export failed: ' + (e as Error).message);
    }
  };

  const handleOpenPlayground = () => {
    if (!detail) return;
    const ingressReq = detail.parts.find((p) => p.kind === 'ingress_request');
    const handoff = {
      gateway: detail.gateway,
      combo: detail.combo,
      path: ingressReq?.model || '',
      body: ingressReq?.body_json ?? ingressReq?.body ?? null,
    };
    sessionStorage.setItem('og_playground_handoff', JSON.stringify(handoff));
    onOpenPlayground(detail.gateway);
  };

  const handleDelete = async () => {
    try {
      await api.deleteCapture(captureId);
      setConfirmDelete(false);
      onToast('Capture deleted.');
      onBack();
    } catch (e) {
      onToast('Delete failed: ' + (e as Error).message);
    }
  };

  if (loading) {
    return <div className="p-8 text-center text-xs text-slate-400">Loading capture detail…</div>;
  }

  if (authRequired) {
    return (
      <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3 text-xs">
        <div className="flex items-center gap-2 text-sm font-semibold text-slate-800 dark:text-slate-100">
          <Lock className="w-4 h-4 text-amber-500" />
          <span>Access Token required to inspect capture</span>
        </div>
        <p className="text-slate-500">
          Set your master access token in the top bar (Access Token button), then click Retry.
        </p>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => load()}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-[#1155CB] text-white"
          >
            <RotateCcw className="w-3.5 h-3.5" />
            Retry
          </button>
          <button
            type="button"
            onClick={onBack}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700"
          >
            <ArrowLeft className="w-3.5 h-3.5" />
            Back to Captures
          </button>
        </div>
      </div>
    );
  }

  if (!detail) {
    return (
      <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3 text-xs">
        <p className="text-slate-500">
          {loadError
            ? `Failed to load capture "${captureId}": ${loadError}`
            : `Capture "${captureId}" was not found or has been deleted.`}
        </p>
        <button
          type="button"
          onClick={onBack}
          className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700"
        >
          <ArrowLeft className="w-3.5 h-3.5" />
          Back to Captures
        </button>
      </div>
    );
  }

  const parts = Array.isArray(detail.parts) ? detail.parts : [];
  const ingressReq = parts.find((p) => p.kind === 'ingress_request');
  const ingressResp = parts.find((p) => p.kind === 'ingress_response');
  const attemptNumbers = Array.from(
    new Set(
      parts
        .filter((p) => p.kind === 'attempt_request' || p.kind === 'attempt_response')
        .map((p) => p.attempt_no),
    ),
  ).sort((a, b) => a - b);
  const selectedAttemptNo = compareAttempt ?? attemptNumbers[attemptNumbers.length - 1] ?? 1;
  const attemptReq = parts.find(
    (p) => p.kind === 'attempt_request' && p.attempt_no === selectedAttemptNo,
  );
  const attemptResp = parts.find(
    (p) => p.kind === 'attempt_response' && p.attempt_no === selectedAttemptNo,
  );

  return (
    <div className="space-y-4">
      {/* Top Bar */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <button
            type="button"
            onClick={onBack}
            className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg text-xs border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] hover:border-[#1155CB]"
          >
            <ArrowLeft className="w-3.5 h-3.5" />
            Captures
          </button>
          <div>
            <div className="flex flex-wrap items-center gap-2 text-sm font-semibold">
              <span className="font-mono">{detail.gateway} / {detail.combo}</span>
              {detail.traffic_type && <Badge tone="neutral">{detail.traffic_type}</Badge>}
              {detail.split_parent_id && (
                <Badge tone="purple">parent: {detail.split_parent_id}</Badge>
              )}
              <StatusCodeBadge code={detail.status} />
              {detail.fallback_count > 0 && (
                <Badge tone="amber">+{detail.fallback_count} fallback(s)</Badge>
              )}
              {detail.truncated && <Badge tone="amber">truncated</Badge>}
            </div>
            <div className="text-[11px] font-mono text-slate-400">
              {detail.id} · req {detail.request_id} · {new Date(detail.created_at).toLocaleString()} ·{' '}
              {(detail.latency_ms ?? 0).toFixed(1)} ms · vk: {detail.virtual_key_id || 'master/anon'}
            </div>
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-2 text-xs">
          <div className="inline-flex rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] overflow-hidden">
            <button
              type="button"
              onClick={() => setViewMode('timeline')}
              className={`inline-flex items-center gap-1 px-2.5 py-1.5 ${
                viewMode === 'timeline' ? 'bg-[#1155CB] text-white' : 'text-slate-600 dark:text-slate-300'
              }`}
            >
              <ListTree className="w-3.5 h-3.5" /> Timeline
            </button>
            <button
              type="button"
              onClick={() => setViewMode('compare')}
              className={`inline-flex items-center gap-1 px-2.5 py-1.5 ${
                viewMode === 'compare' ? 'bg-[#1155CB] text-white' : 'text-slate-600 dark:text-slate-300'
              }`}
            >
              <Columns2 className="w-3.5 h-3.5" /> Compare
            </button>
          </div>

          <button
            type="button"
            disabled={replaying || ingressReq?.truncated}
            onClick={() => handleReplay('combo')}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg font-medium bg-[#1155CB] text-white hover:bg-[#0D44A5] disabled:opacity-40"
          >
            <RotateCcw className="w-3.5 h-3.5" />
            {replaying ? 'Replaying…' : 'Replay combo'}
          </button>

          <button
            type="button"
            onClick={handleOpenPlayground}
            className="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] hover:border-[#1155CB]"
          >
            <ExternalLink className="w-3.5 h-3.5" />
            Open in Playground
          </button>

          <button
            type="button"
            onClick={handleCopyCurl}
            className="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] hover:border-[#1155CB]"
          >
            <Terminal className="w-3.5 h-3.5" />
            Copy cURL
          </button>

          <button
            type="button"
            onClick={() => handleDownload('json')}
            className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] hover:border-[#1155CB]"
          >
            <Download className="w-3.5 h-3.5" /> JSON
          </button>
          <button
            type="button"
            onClick={() => handleDownload('har')}
            className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] hover:border-[#1155CB]"
          >
            <Download className="w-3.5 h-3.5" /> HAR
          </button>
          <button
            type="button"
            onClick={() => setConfirmDelete(true)}
            className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-red-200 dark:border-red-900/60 text-red-600 dark:text-red-400 hover:bg-red-50 dark:hover:bg-red-950/30"
          >
            <Trash2 className="w-3.5 h-3.5" /> Delete
          </button>
        </div>
      </div>

      {detail.truncated && (
        <div className="p-3 rounded-xl bg-amber-50 dark:bg-amber-950/30 border border-amber-200 dark:border-amber-800/70 text-xs text-amber-800 dark:text-amber-200 flex items-center gap-2">
          <AlertTriangle className="w-4 h-4 shrink-0" />
          <span>
            One or more bodies exceeded <code className="font-mono">[capture].max_body_kb</code> and
            were truncated at capture time. Replay is disabled for truncated payloads.
          </span>
        </div>
      )}

      {viewMode === 'timeline' ? (
        <div className="space-y-3">
          {parts.map((part) => (
            <PartPayloadViewer
              key={part.seq}
              part={part}
              onToast={onToast}
              onReplayAttempt={(n) => handleReplay('attempt', n)}
            />
          ))}
        </div>
      ) : (
        <div className="space-y-4">
          {attemptNumbers.length > 1 && (
            <div className="flex items-center gap-2 text-xs">
              <span className="text-slate-500">Compare Attempt:</span>
              {attemptNumbers.map((n) => (
                <button
                  key={n}
                  type="button"
                  onClick={() => setCompareAttempt(n)}
                  className={`px-2.5 py-1 rounded-lg font-mono border ${
                    selectedAttemptNo === n
                      ? 'bg-[#1155CB] text-white border-[#1155CB]'
                      : 'border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827]'
                  }`}
                >
                  #{n}
                </button>
              ))}
            </div>
          )}

          <div className="grid grid-cols-1 xl:grid-cols-2 gap-3">
            {ingressReq ? (
              <PartPayloadViewer part={ingressReq} onToast={onToast} />
            ) : (
              <div className="p-4 rounded-xl border border-slate-200 dark:border-slate-800 text-xs text-slate-400">
                No ingress_request recorded.
              </div>
            )}
            {attemptReq ? (
              <PartPayloadViewer
                part={attemptReq}
                onToast={onToast}
                onReplayAttempt={(n) => handleReplay('attempt', n)}
              />
            ) : (
              <div className="p-4 rounded-xl border border-slate-200 dark:border-slate-800 text-xs text-slate-400">
                No attempt_request #{selectedAttemptNo} recorded.
              </div>
            )}
          </div>

          <div className="grid grid-cols-1 xl:grid-cols-2 gap-3">
            {attemptResp ? (
              <PartPayloadViewer part={attemptResp} onToast={onToast} />
            ) : (
              <div className="p-4 rounded-xl border border-slate-200 dark:border-slate-800 text-xs text-slate-400">
                No attempt_response #{selectedAttemptNo} recorded.
              </div>
            )}
            {ingressResp ? (
              <PartPayloadViewer part={ingressResp} onToast={onToast} />
            ) : (
              <div className="p-4 rounded-xl border border-slate-200 dark:border-slate-800 text-xs text-slate-400">
                No ingress_response recorded.
              </div>
            )}
          </div>
        </div>
      )}

      {/* Replay Result Drawer */}
      <Drawer
        open={replaying || replayResult != null || replayError != null}
        title={
          replayResult
            ? `Replay Result (${replayResult.target}${replayResult.attempt_no ? ` #${replayResult.attempt_no}` : ''})`
            : 'Replay Result'
        }
        subtitle={
          replayResult
            ? `${replayResult.provider || replayResult.gateway || ''} / ${replayResult.model || replayResult.combo || ''} · ${replayResult.latency_ms.toFixed(1)} ms`
            : undefined
        }
        onClose={() => {
          setReplayResult(null);
          setReplayError(null);
        }}
      >
        {replaying && (
          <div className="text-xs text-slate-500">Executing replay request…</div>
        )}
        {replayError && (
          <div className="p-3 rounded-lg bg-red-50 dark:bg-red-950/40 border border-red-200 dark:border-red-800 text-xs text-red-700 dark:text-red-300 font-mono whitespace-pre-wrap">
            {replayError}
          </div>
        )}
        {replayResult && (
          <div className="space-y-3 text-xs">
            <div className="flex items-center gap-2">
              <StatusCodeBadge code={replayResult.status} />
              <span className="font-mono text-slate-500">
                {replayResult.latency_ms.toFixed(1)} ms
              </span>
            </div>
            <pre className="p-3 rounded-lg bg-slate-950 text-slate-100 font-mono text-[11px] overflow-auto max-h-[65vh] whitespace-pre-wrap">
              {replayResult.body_json != null
                ? JSON.stringify(replayResult.body_json, null, 2)
                : replayResult.body}
            </pre>
          </div>
        )}
      </Drawer>

      {/* Delete Confirm Modal */}
      <Modal
        open={confirmDelete}
        title="Delete Capture?"
        onClose={() => setConfirmDelete(false)}
        footer={
          <>
            <button
              type="button"
              onClick={() => setConfirmDelete(false)}
              className="px-3 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              type="button"
              onClick={handleDelete}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-red-600 text-white"
            >
              Delete
            </button>
          </>
        }
      >
        <p className="text-xs text-slate-600 dark:text-slate-300">
          Delete capture <code className="font-mono">{captureId}</code> and all its stored parts?
        </p>
      </Modal>
    </div>
  );
}
