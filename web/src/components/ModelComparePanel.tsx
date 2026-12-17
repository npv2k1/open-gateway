import { Select, SelectItem } from '../shared/ui/Select';
import { buildResponsesTurn } from '../lib/responses';
import { resolvePlaygroundEndpoint } from '../lib/gatewayMeta';
import { useEffect, useMemo, useRef, useState } from 'react';
import { Columns2, Play, Plus, Save, Trash2, X } from 'lucide-react';
import { Badge } from './Badges';
import {
  type CompareCell,
  type PromptSet,
  cleanPrompts,
  cleanTargets,
  errorMessage,
  loadPromptSets,
  maxCallCount,
  parseCompletion,
  planCells,
  runLimited,
  savePromptSets,
  upsertPromptSet,
} from '../lib/promptCompare';

const CONCURRENCY = 2;

const DEFAULT_PROMPTS = [
  'Summarize in one sentence: The gateway routes LLM requests across providers with fallbacks.',
  'Write a Python function that returns the n-th Fibonacci number.',
  'Classify the sentiment (positive/negative/neutral): "Delivery was late but support was helpful."',
];

function newId(): string {
  return typeof crypto !== 'undefined' && 'randomUUID' in crypto
    ? crypto.randomUUID()
    : `ps-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}

export function ModelComparePanel({
  llmPrefix,
  format,
  temperature,
  maxTokens,
  systemPrompt,
  targetOptions,
  currentTarget,
  buildHeaders,
  onToast,
}: {
  llmPrefix: string;
  format: 'openai' | 'anthropic' | 'responses';
  temperature: number;
  maxTokens: number | null;
  systemPrompt: string;
  targetOptions: string[];
  currentTarget: string;
  buildHeaders: () => Record<string, string>;
  onToast: (msg: string) => void;
}) {
  const [sets, setSets] = useState<PromptSet[]>(() => loadPromptSets());
  const [activeSetId, setActiveSetId] = useState<string>('');
  const [setName, setSetName] = useState('');
  const [prompts, setPrompts] = useState<string[]>(DEFAULT_PROMPTS);
  const [targets, setTargets] = useState<string[]>([currentTarget || '', '']);
  const [cells, setCells] = useState<CompareCell[]>([]);
  const [runPrompts, setRunPrompts] = useState<string[]>([]);
  const [runTargets, setRunTargets] = useState<string[]>([]);
  const [running, setRunning] = useState(false);
  const runToken = useRef(0);

  // Fill the first target once a model becomes available from the left panel.
  useEffect(() => {
    if (currentTarget && !targets[0]) setTargets((t) => [currentTarget, t[1] || '']);
  }, [currentTarget]);

  const cleanedPrompts = cleanPrompts(prompts);
  const cleanedTargets = cleanTargets(targets);
  const callCount = maxCallCount(prompts, targets);
  const duplicateTargets =
    targets[0].trim() !== '' && targets[0].trim() === targets[1].trim();

  const openSet = (id: string) => {
    setActiveSetId(id);
    const s = sets.find((x) => x.id === id);
    if (!s) {
      setSetName('');
      return;
    }
    // Opening a set only loads it into the editor; it never sends requests.
    setSetName(s.name);
    setPrompts(s.prompts.length ? [...s.prompts] : ['']);
  };

  const persist = (next: PromptSet[]) => {
    try {
      savePromptSets(next);
      setSets(next);
      return true;
    } catch (e) {
      onToast('Could not save prompt set: ' + (e as Error).message);
      return false;
    }
  };

  const saveSet = (asNew: boolean) => {
    const name = setName.trim();
    if (!name) return onToast('Give the prompt set a name first.');
    if (!cleanedPrompts.length) return onToast('Add at least one non-empty prompt.');
    const id = !asNew && activeSetId ? activeSetId : newId();
    const next = upsertPromptSet(sets, {
      id,
      name,
      prompts: cleanedPrompts,
      updatedAt: new Date().toISOString(),
    });
    if (persist(next)) {
      setActiveSetId(id);
      setPrompts(cleanedPrompts);
      onToast(`Saved prompt set "${name}" (${cleanedPrompts.length} prompts).`);
    }
  };

  const deleteSet = () => {
    const s = sets.find((x) => x.id === activeSetId);
    if (!s) return;
    if (!window.confirm(`Delete prompt set "${s.name}"?`)) return;
    if (persist(sets.filter((x) => x.id !== activeSetId))) {
      setActiveSetId('');
      setSetName('');
      onToast(`Deleted prompt set "${s.name}".`);
    }
  };

  const updateCell = (index: number, patch: Partial<CompareCell>, token: number) => {
    if (token !== runToken.current) return;
    setCells((prev) => {
      const copy = [...prev];
      copy[index] = { ...copy[index], ...patch };
      return copy;
    });
  };

  const runOne = async (cell: CompareCell, index: number, prompt: string, token: number) => {
    updateCell(index, { state: 'running' }, token);
    const sys = systemPrompt.trim();
    const url = resolvePlaygroundEndpoint('llm', llmPrefix, format);
    const body =
      format === 'responses'
        ? buildResponsesTurn(cell.target, { content: prompt }, {
          stream: false, store: false, instructions: sys, maxTokens, temperature, webSearch: false,
        })
        : format === 'openai'
        ? {
            model: cell.target,
            stream: false,
            temperature,
            ...(maxTokens ? { max_tokens: maxTokens } : {}),
            messages: [
              ...(sys ? [{ role: 'system', content: sys }] : []),
              { role: 'user', content: prompt },
            ],
          }
        : {
            model: cell.target,
            stream: false,
            temperature,
            ...(maxTokens ? { max_tokens: maxTokens } : {}),
            ...(sys ? { system: sys } : {}),
            messages: [{ role: 'user', content: prompt }],
          };
    const t0 = performance.now();
    try {
      const res = await fetch(url, {
        method: 'POST',
        headers: buildHeaders(),
        body: JSON.stringify(body),
      });
      const raw = await res.text();
      const latencyMs = performance.now() - t0;
      const meta = {
        status: res.status,
        latencyMs,
        provider: res.headers.get('x-open-gateway-provider'),
        model: res.headers.get('x-open-gateway-model'),
        requestId: res.headers.get('x-open-gateway-request-id'),
      };
      if (!res.ok) {
        updateCell(index, { ...meta, state: 'error', error: errorMessage(res.status, raw) }, token);
        return;
      }
      let parsed: unknown = null;
      try {
        parsed = JSON.parse(raw);
      } catch {
        parsed = null;
      }
      if (parsed === null) {
        updateCell(
          index,
          { ...meta, state: 'error', error: 'Response is not JSON', output: raw.slice(0, 4000) },
          token,
        );
        return;
      }
      const { output, usage } = parseCompletion(format, parsed);
      updateCell(index, { ...meta, state: 'ok', output, usage }, token);
    } catch (e) {
      updateCell(
        index,
        { state: 'error', status: 0, latencyMs: performance.now() - t0, error: (e as Error).message },
        token,
      );
    }
  };

  const run = async () => {
    if (running) return;
    if (!cleanedPrompts.length) return onToast('Add at least one prompt.');
    if (cleanedTargets.length < 2) return onToast('Pick two different targets to compare.');
    const planned = planCells(cleanedPrompts, cleanedTargets);
    const token = ++runToken.current;
    setRunPrompts(cleanedPrompts);
    setRunTargets(cleanedTargets);
    setCells(planned);
    setRunning(true);
    try {
      await runLimited(
        planned.map((cell, i) => () => runOne(cell, i, cleanedPrompts[cell.promptIndex], token)),
        CONCURRENCY,
      );
    } finally {
      if (token === runToken.current) setRunning(false);
    }
  };

  const cellAt = (p: number, t: number) =>
    cells.find((c) => c.promptIndex === p && c.targetIndex === t);

  const totals = useMemo(
    () =>
      runTargets.map((_, t) => {
        const col = cells.filter((c) => c.targetIndex === t);
        const done = col.filter((c) => c.state === 'ok' || c.state === 'error');
        const ok = col.filter((c) => c.state === 'ok');
        const withTokens = ok.filter((c) => c.usage?.total_tokens != null);
        const lat = done.filter((c) => c.latencyMs != null);
        return {
          ok: ok.length,
          errors: done.length - ok.length,
          missingUsage: ok.length - withTokens.length,
          tokens: withTokens.reduce((s, c) => s + (c.usage?.total_tokens || 0), 0),
          avgLatency: lat.length
            ? lat.reduce((s, c) => s + (c.latencyMs || 0), 0) / lat.length
            : null,
        };
      }),
    [cells, runTargets],
  );

  const inputCls =
    'px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900';

  return (
    <div className="space-y-4">
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3 text-xs">
        <div className="flex items-center justify-between gap-2">
          <span className="font-semibold flex items-center gap-1.5">
            <Columns2 className="w-4 h-4 text-[#1155CB]" />
            Compare two models on a saved prompt set
          </span>
          <Badge tone="neutral">
            POST {resolvePlaygroundEndpoint('llm', llmPrefix, format)} · non-stream
          </Badge>
        </div>

        {/* Prompt set picker */}
        <div className="grid grid-cols-1 md:grid-cols-[1fr_1fr_auto] gap-2 items-end">
          <label className="block">
            <span className="text-slate-600 dark:text-slate-300 font-medium">Saved prompt set</span>
            <Select
              value={activeSetId}
              onValueChange={openSet}
              className="mt-1 w-full text-xs"
              aria-label="Saved prompt set"
            >
              <SelectItem value="">(unsaved draft)</SelectItem>
              {sets.map((s) => (
                <SelectItem key={s.id} value={s.id}>
                  {s.name} ({s.prompts.length})
                </SelectItem>
              ))}
            </Select>
          </label>
          <label className="block">
            <span className="text-slate-600 dark:text-slate-300 font-medium">Set name</span>
            <input
              value={setName}
              onChange={(e) => setSetName(e.target.value)}
              placeholder="e.g. Synthetic eval v1"
              className={`mt-1 w-full ${inputCls}`}
            />
          </label>
          <div className="flex gap-1.5">
            <button
              type="button"
              onClick={() => saveSet(false)}
              className="inline-flex items-center gap-1 px-3 py-1.5 rounded-lg bg-[#1155CB] text-white font-medium"
            >
              <Save className="w-3.5 h-3.5" />
              {activeSetId ? 'Save' : 'Save set'}
            </button>
            {activeSetId && (
              <>
                <button
                  type="button"
                  onClick={() => saveSet(true)}
                  className="px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 font-medium"
                >
                  Save as new
                </button>
                <button
                  type="button"
                  onClick={deleteSet}
                  title="Delete prompt set"
                  className="px-2 py-1.5 rounded-lg border border-red-200 text-red-600 dark:border-red-800"
                >
                  <Trash2 className="w-3.5 h-3.5" />
                </button>
              </>
            )}
          </div>
        </div>
        <p className="text-[11px] text-slate-500">
          Saving or opening a set never sends requests. Sets are stored in this browser.
        </p>

        {/* Prompts editor */}
        <div className="space-y-2">
          {prompts.map((p, i) => (
            <div key={i} className="flex gap-2 items-start">
              <span className="mt-2 w-6 shrink-0 text-right font-mono text-slate-400">P{i + 1}</span>
              <textarea
                rows={2}
                value={p}
                onChange={(e) =>
                  setPrompts((prev) => prev.map((x, j) => (j === i ? e.target.value : x)))
                }
                placeholder="Prompt text…"
                className={`flex-1 ${inputCls}`}
              />
              <button
                type="button"
                onClick={() => setPrompts((prev) => prev.filter((_, j) => j !== i))}
                disabled={prompts.length <= 1}
                title="Remove prompt"
                className="mt-1.5 p-1 text-slate-400 hover:text-red-600 disabled:opacity-30"
              >
                <X className="w-3.5 h-3.5" />
              </button>
            </div>
          ))}
          <button
            type="button"
            onClick={() => setPrompts((prev) => [...prev, ''])}
            className="inline-flex items-center gap-1 text-[#1155CB] hover:underline"
          >
            <Plus className="w-3 h-3" /> Add prompt
          </button>
        </div>

        {/* Targets */}
        <datalist id="compare-target-options">
          {targetOptions.map((t) => (
            <option key={t} value={t} />
          ))}
        </datalist>
        <div className="grid grid-cols-1 md:grid-cols-2 gap-2">
          {[0, 1].map((i) => (
            <label key={i} className="block">
              <span className="text-slate-600 dark:text-slate-300 font-medium">
                Target {i === 0 ? 'A' : 'B'} (combo id or provider/model)
              </span>
              <input
                list="compare-target-options"
                value={targets[i]}
                onChange={(e) =>
                  setTargets((prev) => prev.map((x, j) => (j === i ? e.target.value : x)))
                }
                placeholder="e.g. smart or openai/gpt-4o-mini"
                className={`mt-1 w-full font-mono ${inputCls}`}
              />
            </label>
          ))}
        </div>
        {duplicateTargets && (
          <p className="text-[11px] text-amber-700 dark:text-amber-300">
            Target A and B are identical — choose two different targets.
          </p>
        )}

        <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
          <span className="text-slate-600 dark:text-slate-300" data-testid="compare-call-count">
            Max Gateway calls: <b>{callCount}</b>{' '}
            <span className="text-slate-500">
              ({cleanedPrompts.length} prompt{cleanedPrompts.length === 1 ? '' : 's'} ×{' '}
              {cleanedTargets.length} target{cleanedTargets.length === 1 ? '' : 's'}, no retries)
            </span>
          </span>
          <button
            type="button"
            onClick={run}
            disabled={running || cleanedTargets.length < 2 || !cleanedPrompts.length}
            className="inline-flex items-center gap-1.5 px-4 py-1.5 rounded-lg bg-[#00B887] hover:bg-[#009E73] text-white font-semibold disabled:opacity-50"
          >
            <Play className="w-3.5 h-3.5" />
            {running ? 'Running…' : `Run comparison (${callCount} calls)`}
          </button>
        </div>
      </div>

      {cells.length > 0 && (
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-x-auto">
          <table className="w-full text-xs table-fixed min-w-[640px]">
            <thead>
              <tr className="border-b border-slate-200 dark:border-slate-800 text-left">
                <th className="p-2.5 w-[24%] font-semibold">Prompt</th>
                {runTargets.map((t, i) => (
                  <th key={t} className="p-2.5 font-semibold align-top">
                    <div className="font-mono break-all">
                      {i === 0 ? 'A' : 'B'} · {t}
                    </div>
                    <div className="flex flex-wrap gap-1 mt-1 font-normal">
                      <Badge tone="emerald">{totals[i]?.ok ?? 0} ok</Badge>
                      {(totals[i]?.errors ?? 0) > 0 && (
                        <Badge tone="red">{totals[i].errors} failed</Badge>
                      )}
                      {totals[i]?.avgLatency != null && (
                        <Badge tone="neutral">avg {totals[i].avgLatency!.toFixed(0)} ms</Badge>
                      )}
                      <Badge tone="cyan">{totals[i]?.tokens ?? 0} tok</Badge>
                      {(totals[i]?.missingUsage ?? 0) > 0 && (
                        <Badge tone="amber">usage missing ×{totals[i].missingUsage}</Badge>
                      )}
                    </div>
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {runPrompts.map((prompt, p) => (
                <tr key={p} className="border-b last:border-0 border-slate-100 dark:border-slate-800 align-top">
                  <td className="p-2.5">
                    <span className="font-mono text-slate-400 mr-1">P{p + 1}</span>
                    <span className="whitespace-pre-wrap break-words">{prompt}</span>
                  </td>
                  {runTargets.map((_, t) => (
                    <td key={t} className="p-2.5">
                      <ResultCell cell={cellAt(p, t)} />
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}

function ResultCell({ cell }: { cell?: CompareCell }) {
  if (!cell) return <span className="text-slate-400">—</span>;
  const stateBadge =
    cell.state === 'pending' ? (
      <Badge tone="neutral">queued</Badge>
    ) : cell.state === 'running' ? (
      <Badge tone="blue">running…</Badge>
    ) : cell.state === 'ok' ? (
      <Badge tone="emerald">HTTP {cell.status}</Badge>
    ) : (
      <Badge tone="red">{cell.status ? `HTTP ${cell.status}` : 'network error'}</Badge>
    );
  const done = cell.state === 'ok' || cell.state === 'error';
  return (
    <div className="space-y-1.5">
      <div className="flex flex-wrap gap-1">
        {stateBadge}
        {cell.latencyMs != null && <Badge tone="neutral">{cell.latencyMs.toFixed(0)} ms</Badge>}
        {cell.state === 'ok' &&
          (cell.usage ? (
            <Badge tone="cyan">
              in {cell.usage.prompt_tokens ?? '?'} / out {cell.usage.completion_tokens ?? '?'} ·{' '}
              {cell.usage.total_tokens ?? '?'} tok
            </Badge>
          ) : (
            <Badge tone="amber">usage n/a</Badge>
          ))}
        {cell.provider && (
          <Badge tone="purple">
            {cell.provider}/{cell.model}
          </Badge>
        )}
      </div>
      {cell.error && (
        <div className="p-2 rounded bg-red-50 dark:bg-red-950/40 text-red-700 dark:text-red-300 whitespace-pre-wrap break-words max-h-32 overflow-auto">
          {cell.error}
        </div>
      )}
      {done && cell.state === 'ok' && (
        <div className="p-2 rounded bg-slate-50 dark:bg-slate-900/60 whitespace-pre-wrap break-words max-h-64 overflow-auto">
          {cell.output || <span className="text-slate-400">(empty response)</span>}
        </div>
      )}
      {cell.requestId && <div className="text-[10px] text-slate-400 font-mono">req {cell.requestId}</div>}
    </div>
  );
}
