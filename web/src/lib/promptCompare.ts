import { readResponsesResult, type ResponsesResult } from './responses';
// Pure helpers for the Playground "Compare models" tab: saved prompt sets,
// run planning and response parsing. Kept free of React so it can be tested.

export interface PromptSet {
  id: string;
  name: string;
  prompts: string[];
  updatedAt: string;
}

export interface CompareUsage {
  prompt_tokens: number | null;
  completion_tokens: number | null;
  total_tokens: number | null;
}

export type CellState = 'pending' | 'running' | 'ok' | 'error';

export interface CompareCell {
  promptIndex: number;
  targetIndex: number;
  target: string;
  state: CellState;
  status: number | null;
  latencyMs: number | null;
  output: string;
  error: string | null;
  usage: CompareUsage | null;
  provider: string | null;
  model: string | null;
  requestId: string | null;
}

export const LS_PROMPT_SETS = 'open-gateway.playground.promptSets';
export const MAX_COMPARE_TARGETS = 2;

type StorageLike = Pick<Storage, 'getItem' | 'setItem'>;

function isPromptSet(value: unknown): value is PromptSet {
  if (!value || typeof value !== 'object') return false;
  const v = value as Record<string, unknown>;
  return (
    typeof v.id === 'string' &&
    typeof v.name === 'string' &&
    Array.isArray(v.prompts) &&
    v.prompts.every((p) => typeof p === 'string')
  );
}

export function loadPromptSets(storage: StorageLike = localStorage): PromptSet[] {
  try {
    const raw = storage.getItem(LS_PROMPT_SETS);
    if (!raw) return [];
    const parsed = JSON.parse(raw) as unknown;
    if (!Array.isArray(parsed)) return [];
    return parsed.filter(isPromptSet).map((s) => ({
      ...s,
      updatedAt: typeof s.updatedAt === 'string' ? s.updatedAt : '',
    }));
  } catch {
    return [];
  }
}

export function savePromptSets(sets: PromptSet[], storage: StorageLike = localStorage): void {
  storage.setItem(LS_PROMPT_SETS, JSON.stringify(sets));
}

/** Insert or replace (by id) and return the new list; does not touch storage. */
export function upsertPromptSet(sets: PromptSet[], set: PromptSet): PromptSet[] {
  const idx = sets.findIndex((s) => s.id === set.id);
  if (idx < 0) return [...sets, set];
  const copy = [...sets];
  copy[idx] = set;
  return copy;
}

export function cleanPrompts(prompts: string[]): string[] {
  return prompts.map((p) => p.trim()).filter(Boolean);
}

export function cleanTargets(targets: string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const t of targets.map((x) => x.trim())) {
    if (!t || seen.has(t)) continue;
    seen.add(t);
    out.push(t);
  }
  return out.slice(0, MAX_COMPARE_TARGETS);
}

/** Maximum number of logical Gateway calls a run makes: one per (prompt, target). */
export function maxCallCount(prompts: string[], targets: string[]): number {
  return cleanPrompts(prompts).length * cleanTargets(targets).length;
}

/** One pending cell per (prompt, target) pair, prompt-major order. */
export function planCells(prompts: string[], targets: string[]): CompareCell[] {
  const ps = cleanPrompts(prompts);
  const ts = cleanTargets(targets);
  const cells: CompareCell[] = [];
  ps.forEach((_, promptIndex) => {
    ts.forEach((target, targetIndex) => {
      cells.push({
        promptIndex,
        targetIndex,
        target,
        state: 'pending',
        status: null,
        latencyMs: null,
        output: '',
        error: null,
        usage: null,
        provider: null,
        model: null,
        requestId: null,
      });
    });
  });
  return cells;
}

function num(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

/** Extract reply text and usage from a non-streaming OpenAI or Anthropic body. */
export function parseCompletion(
  format: 'openai' | 'anthropic' | 'responses',
  body: unknown,
): { output: string; usage: CompareUsage | null } {
  if (!body || typeof body !== 'object') return { output: '', usage: null };
  if (format === 'responses') {
    const result = readResponsesResult(body as ResponsesResult);
    return { output: result.text, usage: result.usage ?? null };
  }
  const json = body as Record<string, unknown>;
  let output = '';
  let usage: CompareUsage | null = null;
  const u = json.usage && typeof json.usage === 'object'
    ? (json.usage as Record<string, unknown>)
    : null;

  if (format === 'openai') {
    const choices = json.choices as { message?: { content?: unknown } }[] | undefined;
    const content = choices?.[0]?.message?.content;
    output = typeof content === 'string' ? content : '';
    if (u) {
      const pt = num(u.prompt_tokens);
      const ct = num(u.completion_tokens);
      const tt = num(u.total_tokens) ?? (pt !== null && ct !== null ? pt + ct : null);
      if (pt !== null || ct !== null || tt !== null) {
        usage = { prompt_tokens: pt, completion_tokens: ct, total_tokens: tt };
      }
    }
  } else {
    const blocks = Array.isArray(json.content)
      ? (json.content as { type?: string; text?: unknown }[])
      : [];
    output = blocks
      .filter((b) => b.type === 'text' && typeof b.text === 'string')
      .map((b) => b.text as string)
      .join('');
    if (u) {
      const pt = num(u.input_tokens);
      const ct = num(u.output_tokens);
      if (pt !== null || ct !== null) {
        usage = {
          prompt_tokens: pt,
          completion_tokens: ct,
          total_tokens: pt !== null && ct !== null ? pt + ct : null,
        };
      }
    }
  }
  return { output, usage };
}

/** Extract a readable error message from an error body. */
export function errorMessage(status: number, rawText: string): string {
  try {
    const j = JSON.parse(rawText) as { error?: { message?: unknown } | string; message?: unknown };
    if (typeof j.error === 'string') return j.error;
    if (j.error && typeof j.error.message === 'string') return j.error.message;
    if (typeof j.message === 'string') return j.message;
  } catch {
    // not JSON
  }
  return rawText.trim() || `HTTP ${status}`;
}

/**
 * Run `tasks` with at most `limit` in flight. Each task runs exactly once;
 * a rejected task does not stop the others.
 */
export async function runLimited(
  tasks: (() => Promise<void>)[],
  limit: number,
): Promise<void> {
  let next = 0;
  const worker = async () => {
    while (next < tasks.length) {
      const i = next++;
      try {
        await tasks[i]();
      } catch {
        // individual task handles its own state
      }
    }
  };
  await Promise.all(Array.from({ length: Math.max(1, Math.min(limit, tasks.length)) }, worker));
}
