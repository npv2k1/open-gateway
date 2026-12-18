import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Camera } from 'lucide-react';
import { api, ApiError } from '../lib/api';
import { buildCaptureDetailHref, isModifiedEvent } from '../lib/router';
import { traceTree, type TraceBranch, type TraceTimelineData } from '../lib/traceLogs';
import { formatDurationMs } from '../shared/lib/format';
import type { ProviderAttempt } from '../types';
import { Badge, StatusCodeBadge } from './Badges';

export function TraceCaptureLink({ id }: { id: string }) {
  return <a
    href={buildCaptureDetailHref(id)}
    onClick={(event) => {
      if (isModifiedEvent(event)) return;
      event.preventDefault();
      window.history.pushState(null, '', buildCaptureDetailHref(id));
      window.dispatchEvent(new PopStateEvent('popstate'));
    }}
    className="inline-flex items-center gap-1.5 text-blue-600 hover:underline dark:text-blue-400"
  ><Camera size={13} /> Capture</a>;
}

function TimelineBranch({ branch, rootCapture }: { branch: TraceBranch; rootCapture?: string | null }) {
  const { step, children } = branch;
  const stage = step.kind === 'stage';
  const send = step.kind === 'send';
  return <li className="py-2">
    <div className="rounded-md border border-slate-200 px-3 py-2 dark:border-slate-700">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span className="font-mono text-slate-500" aria-label={`Sequence ${step.seq}`}>#{step.seq}</span>
        {step.combo_path.length > 0 && <span className="font-medium">{step.combo_path.join(' › ')}</span>}
        <Badge tone={stage ? 'blue' : send ? 'neutral' : 'amber'}>
          {stage ? 'Combo stage' : send ? 'Upstream send' : step.kind.replaceAll('_', ' ')}
        </Badge>
        {step.http_status != null && <StatusCodeBadge code={step.http_status} />}
        {step.latency_ms != null && <span className="tabular-nums text-slate-500">{formatDurationMs(step.latency_ms)}</span>}
      </div>
      {(step.provider || step.key_label) && <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1">
        {step.provider && <span>{step.provider}{step.model ? ` / ${step.model}` : ''}{step.host ? ` · ${step.host}` : ''}</span>}
        {step.key_label && <span className="font-mono text-slate-600 dark:text-slate-300">Key {step.key_label}</span>}
        {step.capture_id && step.capture_id !== rootCapture && <TraceCaptureLink id={step.capture_id} />}
      </div>}
      {step.error_type && <div className="mt-1 break-words text-red-700 dark:text-red-400">
        <span className="font-medium">{step.error_type.replaceAll('_', ' ')}</span>
        {step.error_message && <p className="mt-0.5 whitespace-pre-wrap">{step.error_message}</p>}
      </div>}
    </div>
    {children.length > 0 && <ol className="ml-2 border-l border-slate-200 pl-3 dark:border-slate-700">
      {children.map((child) => <TimelineBranch key={child.step.seq} branch={child} rootCapture={rootCapture} />)}
    </ol>}
  </li>;
}

function AttemptRows({ attempts }: { attempts: (ProviderAttempt & { history?: string | null })[] }) {
  if (attempts.length === 0) return <p className="text-slate-500">No provider attempts recorded.</p>;
  return <ol className="divide-y divide-slate-200 dark:divide-slate-800">
    {attempts.map((attempt) => <li key={attempt.ordinal} className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2">
      <span className="font-mono text-slate-500">#{attempt.ordinal}</span>
      <span>{attempt.provider} / {attempt.model}</span>
      {attempt.key_label && <span className="font-mono text-slate-500">Key {attempt.key_label}</span>}
      <span>{attempt.outcome.replaceAll('_', ' ')}</span>
      {attempt.status_code != null && <StatusCodeBadge code={attempt.status_code} />}
      <span className="tabular-nums text-slate-500">{formatDurationMs(attempt.latency_ms)}</span>
      {attempt.history === 'legacy_unresolved' && <Badge tone="neutral">Partial metadata</Badge>}
    </li>)}
  </ol>;
}

const bodyLabels: Record<string, string> = {
  client_request: 'Client request',
  client_response: 'Client response',
  upstream_request: 'Upstream request',
  upstream_response: 'Upstream response',
};

function StoredBodies({ traceId }: { traceId: string }) {
  const [open, setOpen] = useState(false);
  const bodies = useQuery({
    queryKey: ['trace-bodies', traceId],
    queryFn: ({ signal }) => api.getLogBodies(traceId, signal),
    enabled: open,
    retry: false,
  });
  const missing = bodies.error instanceof ApiError && bodies.error.status === 404;
  return (
    <details className="mt-3 rounded border border-slate-200 p-2 dark:border-slate-700"
      onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary className="cursor-pointer font-medium">Request and response bodies</summary>
      {open && (
        bodies.isPending ? <p role="status" className="mt-2">Loading bodies…</p> :
        missing ? <p className="mt-2 text-slate-500">No stored bodies for this trace.</p> :
        bodies.isError ? <p role="alert" className="mt-2 text-red-600">Log store unavailable.</p> :
        bodies.data?.map((part, index) => (
          <details key={`${part.kind}-${part.span_id ?? 'client'}-${index}`} className="mt-2">
            <summary className="cursor-pointer">
              {bodyLabels[part.kind] ?? part.kind}
              {part.span_id && <span className="ml-2 font-mono text-slate-500">{part.span_id}</span>}
            </summary>
            <pre className="mt-1 max-h-72 overflow-auto rounded bg-slate-50 p-2 dark:bg-slate-900">{JSON.stringify(part.body, null, 2)}</pre>
          </details>
        ))
      )}
    </details>
  );
}

export function TimelineContent({ timeline, captureId: linkedCapture }: {
  timeline: TraceTimelineData;
  captureId?: string | null;
}) {
  const { request, steps, legacy_attempts: attempts } = timeline;
  const captureId = timeline.capture_id ?? linkedCapture;
  const branches = traceTree(steps.filter((step) => step.kind !== 'key_selected'));
  return <>
    <div className="mb-2 flex flex-wrap items-center gap-2">
      {request.trace_id ? <span className="font-mono text-slate-500">Trace {request.trace_id}</span> : <Badge tone="neutral">Legacy attempts</Badge>}
      {request.fallback && <Badge tone="amber">Fallback / retry</Badge>}
      {request.blocked && <Badge tone="red">Blocked before upstream</Badge>}
      {request.http_status != null && <StatusCodeBadge code={request.http_status} />}
      {captureId && <TraceCaptureLink id={captureId} />}
    </div>
    {!request.trace_id ? <AttemptRows attempts={attempts} /> : branches.length > 0 ? (
      <ol>{branches.map((branch) => <TimelineBranch key={branch.step.seq} branch={branch} rootCapture={captureId} />)}</ol>
    ) : <p className="text-slate-500">No trace steps recorded.</p>}
    {timeline.body_store_enabled && request.trace_id && <StoredBodies traceId={request.trace_id} />}
  </>;
}

export function RequestTimeline({ traceId, requestId, liveAttempts, captureId }: {
  traceId?: string | null;
  requestId?: string | null;
  liveAttempts?: ProviderAttempt[];
  captureId?: string | null;
}) {
  const id = traceId ?? requestId;
  const query = useQuery({
    queryKey: ['request-timeline', traceId ? 'trace' : 'request', id],
    queryFn: ({ signal }) => api.getRequestTimeline(id!, !traceId, signal),
    enabled: Boolean(id),
    retry: (count, error) => !(error instanceof ApiError && error.status === 404) && count < 1,
  });
  const missing = query.error instanceof ApiError && query.error.status === 404;
  return <section className="space-y-2 border-t border-slate-200 pt-4 text-xs dark:border-slate-800" aria-label="Request timeline">
    <h4 className="font-semibold">Request timeline</h4>
    {!id ? <p className="text-slate-500">Request has no trace or usage ID.</p> :
      query.isPending ? <p role="status" className="text-slate-500">Loading timeline…</p> :
      query.data ? <TimelineContent timeline={query.data} captureId={captureId} /> :
      missing ? <>
        {liveAttempts?.length ? <><Badge tone="blue">Live attempts</Badge><AttemptRows attempts={liveAttempts} /></> :
          <p className="text-slate-500">No trace or legacy attempts available.</p>}
      </> : <p role="alert" className="text-red-600">Failed to load timeline: {query.error?.message}</p>}
  </section>;
}
