import { useState } from 'react';
import { CheckCircle2, XCircle, ChevronDown, ChevronUp } from 'lucide-react';
import { Badge } from '../../components/Badges';
import type { ChatIngress } from './chatPayload';
export interface VerifyResult {
  ok: boolean;
  targetLabel: string;
  ingress: ChatIngress | 'gemini_decision';
  status: number;
  provider: string | null;
  model: string | null;
  keyLabel: string | null;
  fallbacks: string | null;
  autoRouting?: string | null;
  requestId: string | null;
  latencyMs: number;
  usage?: {
    prompt_tokens: number;
    completion_tokens: number;
    total_tokens: number;
  };
  replyText: string;
  rawPayload: string;
}

export function ConnectionResult({ verifyResult }: { verifyResult: VerifyResult }) {
  const [showRawVerify, setShowRawVerify] = useState(false);
  return (
    <div
      role="status"
      className={`rounded-xl border p-4 space-y-2.5 ${
        verifyResult.ok
          ? 'bg-emerald-50/70 border-emerald-200 dark:bg-emerald-950/30 dark:border-emerald-800/80'
          : 'bg-red-50/70 border-red-200 dark:bg-red-950/30 dark:border-red-800/80'
      }`}
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          {verifyResult.ok ? (
            <CheckCircle2 className="w-4 h-4 text-emerald-600 dark:text-emerald-400" />
          ) : (
            <XCircle className="w-4 h-4 text-red-600 dark:text-red-400" />
          )}
          <span className="text-xs font-semibold">
            {verifyResult.ok ? 'Connection Verified' : 'Connection Verification Failed'}
          </span>
          <span className="font-mono text-xs text-slate-500">{verifyResult.targetLabel}</span>
        </div>
        <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
          <Badge tone={verifyResult.ok ? 'emerald' : 'red'}>
            HTTP {verifyResult.status || 'ERR'}
          </Badge>
          {verifyResult.provider && (
            <Badge tone="blue">
              {verifyResult.provider}/{verifyResult.model}
            </Badge>
          )}
          {verifyResult.keyLabel && <Badge tone="purple">key: {verifyResult.keyLabel}</Badge>}
          {verifyResult.fallbacks && Number(verifyResult.fallbacks) > 0 && (
            <Badge tone="amber">fallbacks: {verifyResult.fallbacks}</Badge>
          )}
          {verifyResult.autoRouting && (
            <Badge tone="cyan">Routing: {verifyResult.autoRouting}</Badge>
          )}
          <Badge tone="neutral">{verifyResult.latencyMs.toFixed(0)} ms</Badge>
          {verifyResult.usage && <Badge tone="cyan">{verifyResult.usage.total_tokens} tok</Badge>}
        </div>
      </div>

      <div className="text-xs bg-white/80 dark:bg-slate-900/80 rounded-lg p-2.5 border border-slate-200/70 dark:border-slate-800 font-mono whitespace-pre-wrap break-words max-h-28 overflow-auto">
        {verifyResult.replyText || '(empty response)'}
      </div>

      <div className="flex items-center justify-between text-[11px] text-slate-500">
        <span>
          {verifyResult.requestId ? `req: ${verifyResult.requestId}` : ''}
          {verifyResult.usage
            ? ` · in ${verifyResult.usage.prompt_tokens} / out ${verifyResult.usage.completion_tokens}`
            : ''}
        </span>
        <button
          type="button"
          aria-expanded={showRawVerify}
          onClick={() => setShowRawVerify((v) => !v)}
          className="inline-flex items-center gap-1 text-[#1155CB] dark:text-blue-400 hover:underline"
        >
          {showRawVerify ? (
            <>
              Hide Raw JSON <ChevronUp className="w-3 h-3" />
            </>
          ) : (
            <>
              Show Raw JSON <ChevronDown className="w-3 h-3" />
            </>
          )}
        </button>
      </div>

      {showRawVerify && (
        <pre className="p-2.5 rounded-lg bg-slate-950 text-slate-100 text-[11px] font-mono overflow-x-auto max-h-56">
          {verifyResult.rawPayload}
        </pre>
      )}
    </div>
  );
}
