import { useMemo, useState } from 'react';
import { Check, Copy, Trash2 } from 'lucide-react';
import { Badge } from '../../components/Badges';
import { GATEWAY_KIND_META } from '../../lib/gatewayMeta';
import { type GatewayTab } from '../../lib/router';
import { type GatewayConfig, type GatewayGroupConfig } from '../../types';

export function GroupOverviewTab({
  gatewayId,
  group,
  draft,
  basePath,
  isVirtualUnconfigured = false,
  requests24h,
  errors24h,
  onSelectTab,
  onUpdateGroup,
  onDeleteGroup,
}: {
  gatewayId: string;
  group: GatewayGroupConfig;
  draft: GatewayConfig;
  basePath: string;
  isVirtualUnconfigured?: boolean;
  requests24h: number;
  errors24h: number;
  onSelectTab: (tab: GatewayTab) => void;
  onUpdateGroup: (fn: (g: GatewayGroupConfig) => void) => void;
  onDeleteGroup?: () => void;
}) {
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);

  const meta = GATEWAY_KIND_META[group.kind];
  const origin = typeof window !== 'undefined' ? window.location.origin : 'http://localhost:8080';
  const fullBase = `${origin}${basePath}`;
  const wsBase = fullBase.replace(/^https:/, 'wss:').replace(/^http:/, 'ws:');
  const displayBase = group.kind === 'live' ? `${wsBase}/realtime` : fullBase;
  const realCombo = group.combos.find((c) => c.enabled)?.id || group.combos[0]?.id || null;
  const sampleCombo = realCombo || '';
  const hasProvider = Object.keys(group.providers || {}).length > 0;
  const hasCombo = group.combos.length > 0;
  const errRate = requests24h > 0 ? ((errors24h / requests24h) * 100).toFixed(1) : '0.0';

  const copy = async (id: string, text: string) => {
    await navigator.clipboard.writeText(text);
    setCopiedKey(id);
    setTimeout(() => setCopiedKey((cur) => (cur === id ? null : cur)), 1600);
  };

  const quickStartSnippet = useMemo(() => {
    switch (group.kind) {
      case 'llm':
        return `curl ${fullBase}/chat/completions \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","messages":[{"role":"user","content":"Hello"}]}'`;
      case 'embedding':
        return `curl ${fullBase}/embeddings \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","input":"Hello Open Gateway"}'`;
      case 'decision':
        return `curl ${fullBase}/decisions \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","input":"Customer asks for a refund on order #42","questions":{"route":{"type":"choice","instructions":"Which team?","criteria":{"billing":"Payments","tech":"Technical"}},"risk":{"type":"score","instructions":"Rate churn risk","criteria":["low","medium","high"]},"urgent":{"type":"noul","instructions":"Needs immediate attention?"}}}'`;
      case 'stt':
        return `curl ${fullBase}/audio/transcriptions \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -F "model=${sampleCombo}" -F "file=@sample.wav"`;
      case 'tts':
        return `curl ${fullBase}/audio/speech \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","input":"Hello world"}' --output speech.mp3`;
      case 'image':
        return `curl ${fullBase}/images/generations \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","prompt":"A serene lake at dawn","n":1}'`;
      case 'rerank':
        return `curl ${fullBase}/rerank \\\n  -H "Authorization: Bearer YOUR_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${sampleCombo}","query":"fast gateway","documents":["doc A","doc B"]}'`;
      case 'live':
        return `const ws = new WebSocket(${JSON.stringify(`${wsBase}/realtime?model=${encodeURIComponent(sampleCombo)}`)}, [
  'realtime', 'openai-insecure-api-key.YOUR_VIRTUAL_KEY',
]);
ws.onopen = () => ws.send(JSON.stringify({
  type: 'session.update',
  session: { type: 'realtime', output_modalities: ['audio'] },
}));
ws.onmessage = ({ data }) => console.log(JSON.parse(data).type);`;
    }
  }, [group.kind, fullBase, wsBase, sampleCombo]);

  return (
    <div className="space-y-4">
      <div className="grid grid-cols-1 md:grid-cols-4 gap-3.5">
        <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 md:col-span-2">
          <div className="text-xs text-slate-500">
            {group.kind === 'live' ? 'Group WebSocket Base URL' : 'Group Base URL'}
          </div>
          <div className="mt-1.5 flex items-center justify-between gap-2">
            <code className="text-xs font-mono font-semibold text-slate-900 dark:text-white truncate">
              {displayBase}
            </code>
            <button
              onClick={() => copy('base', displayBase)}
              className="inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-slate-200 dark:border-slate-700 text-xs hover:border-[#1155CB]"
            >
              {copiedKey === 'base' ? <Check className="w-3 h-3" /> : <Copy className="w-3 h-3" />}
              Copy
            </button>
          </div>
          {group.kind === 'live' && (
            <div className="mt-1 text-[11px] font-mono text-slate-500 truncate">
              BidiGenerateContent: {wsBase}/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent
            </div>
          )}
          <div className="mt-2 flex flex-wrap gap-1.5">
            {meta.endpoints.map((ep) => (
              <Badge key={ep} tone="neutral">
                <span className="font-mono text-[11px]">{ep}</span>
              </Badge>
            ))}
          </div>
        </div>

        <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800">
          <div className="text-xs text-slate-500">24h Requests</div>
          <div className="mt-1 text-2xl font-bold tabular-nums">{requests24h.toLocaleString()}</div>
          <div className="text-[11px] text-slate-400">Scoped to {gatewayId}</div>
        </div>

        <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800">
          <div className="text-xs text-slate-500">24h Error Rate</div>
          <div className="mt-1 text-2xl font-bold tabular-nums">{errRate}%</div>
          <div className="text-[11px] text-slate-400">{errors24h} failed request(s)</div>
        </div>
      </div>

      {/* Setup Checklist or Quick Start Snippets */}
      {isVirtualUnconfigured || !realCombo ? (
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3">
          <div>
            <div className="text-sm font-semibold">
              {isVirtualUnconfigured
                ? `Set up ${gatewayId} (${meta.shortLabel})`
                : `Finish setting up ${gatewayId}`}
            </div>
            <p className="text-xs text-slate-500 mt-0.5">
              {isVirtualUnconfigured
                ? `This group is not in the config yet — adding the first provider creates [${gatewayId}] in the draft.`
                : 'Create at least one combo to use the endpoint and snippets of this group.'}
            </p>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-3 gap-2.5 text-xs">
            <div className="p-3 rounded-lg border border-slate-200 dark:border-slate-800 flex items-center justify-between gap-2">
              <div>
                <div className="font-medium">
                  {hasProvider ? '✓ ' : '1. '}Add a provider
                </div>
                <div className="text-[11px] text-slate-500">
                  {hasProvider ? `${Object.keys(group.providers).length} provider(s)` : 'Connect an upstream API'}
                </div>
              </div>
              <button
                type="button"
                onClick={() => onSelectTab('providers')}
                className="px-2.5 py-1 rounded bg-[#1155CB] text-white font-medium shrink-0"
              >
                {hasProvider ? 'Providers' : 'Add'}
              </button>
            </div>
            <div className="p-3 rounded-lg border border-slate-200 dark:border-slate-800 flex items-center justify-between gap-2">
              <div>
                <div className="font-medium">
                  {hasCombo ? '✓ ' : '2. '}Create a combo
                </div>
                <div className="text-[11px] text-slate-500">Pick models and fallback order</div>
              </div>
              <button
                type="button"
                onClick={() => onSelectTab('combos')}
                className="px-2.5 py-1 rounded border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] font-medium shrink-0"
              >
                Combos
              </button>
            </div>
            <div className="p-3 rounded-lg border border-slate-200 dark:border-slate-800 flex items-center justify-between gap-2">
              <div>
                <div className="font-medium">3. Send a test request</div>
                <div className="text-[11px] text-slate-500">Verify in the Playground</div>
              </div>
              <button
                type="button"
                onClick={() => onSelectTab('playground')}
                className="px-2.5 py-1 rounded border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] font-medium shrink-0"
              >
                Playground
              </button>
            </div>
          </div>
        </div>
      ) : (
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3">
          <div className="text-sm font-semibold">Quick Start Snippets</div>
          <div className={`grid grid-cols-1 ${group.kind === 'llm' ? 'lg:grid-cols-2' : ''} gap-3 text-xs`}>
            <div>
              <div className="flex items-center justify-between mb-1">
                <span className="text-slate-500 font-medium">{group.kind === 'live' ? 'JavaScript WebSocket' : 'cURL'}</span>
                <button
                  onClick={() => copy('curl', quickStartSnippet)}
                  className="text-[#1155CB] hover:underline"
                >
                  {copiedKey === 'curl' ? 'Copied' : 'Copy'}
                </button>
              </div>
              <pre className="p-3 rounded-lg bg-slate-950 text-slate-100 font-mono overflow-x-auto">
                {quickStartSnippet}
              </pre>
            </div>
            {group.kind === 'llm' && (
              <div className="space-y-3">
                <div>
                  <div className="text-slate-500 font-medium mb-1">OpenAI SDK</div>
                  <pre className="p-3 rounded-lg bg-slate-950 text-slate-100 font-mono overflow-x-auto">
{`import OpenAI from "openai";
const client = new OpenAI({
  baseURL: "${fullBase}",
  apiKey: "sk-og-YOUR_KEY",
});
await client.chat.completions.create({
  model: "${sampleCombo}",
  messages: [{ role: "user", content: "Hello" }],
});`}
                  </pre>
                </div>
                <div>
                  <div className="text-slate-500 font-medium mb-1">Anthropic SDK</div>
                  <pre className="p-3 rounded-lg bg-slate-950 text-slate-100 font-mono overflow-x-auto">
{`export ANTHROPIC_BASE_URL="${fullBase.replace(/\/v1$/, '')}"
export ANTHROPIC_AUTH_TOKEN="sk-og-YOUR_KEY"
export ANTHROPIC_MODEL="${sampleCombo}"`}
                  </pre>
                </div>
              </div>
            )}
          </div>
        </div>
      )}

      {/* Group Settings */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3 text-xs">
        <div className="flex items-center justify-between">
          <div className="text-sm font-semibold">Group Configuration</div>
          {onDeleteGroup && Object.keys(draft.gateways || {}).length > 1 && (
            confirmDelete ? (
              <div className="flex items-center gap-2">
                <button
                  onClick={onDeleteGroup}
                  className="px-2.5 py-1 rounded bg-red-600 text-white font-medium"
                >
                  Confirm Delete
                </button>
                <button
                  onClick={() => setConfirmDelete(false)}
                  className="px-2.5 py-1 rounded border border-slate-300 dark:border-slate-700"
                >
                  Cancel
                </button>
              </div>
            ) : (
              <button
                onClick={() => setConfirmDelete(true)}
                className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 text-red-600 hover:bg-red-50 dark:hover:bg-red-950/30"
              >
                <Trash2 className="w-3 h-3" /> Delete Group
              </button>
            )
          )}
        </div>
        <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">Mount Path</span>
            <input
              value={group.path || `/${gatewayId}/v1`}
              onChange={(e) => onUpdateGroup((g) => { g.path = e.target.value; })}
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">Description</span>
            <input
              value={group.description || ''}
              onChange={(e) => onUpdateGroup((g) => { g.description = e.target.value || null; })}
              placeholder="Optional description"
              className="mt-1 w-full px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>
        <div className="flex flex-wrap gap-5 pt-1">
          <label className="inline-flex items-center gap-2">
            <input
              type="checkbox"
              checked={group.enabled}
              onChange={(e) => onUpdateGroup((g) => { g.enabled = e.target.checked; })}
            />
            <span>Gateway group enabled</span>
          </label>
          <label className="inline-flex items-center gap-2">
            <input
              type="checkbox"
              checked={!!group.default}
              onChange={(e) => onUpdateGroup((g) => { g.default = e.target.checked; })}
            />
            <span>Default group for legacy /v1/... aliases ({group.kind})</span>
          </label>
        </div>
      </div>
    </div>
  );
}
