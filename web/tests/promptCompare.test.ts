import { describe, expect, test } from 'bun:test';
import {
  cleanTargets, loadPromptSets, maxCallCount, parseCompletion, planCells,
  runLimited, savePromptSets, upsertPromptSet, errorMessage,
} from '../src/lib/promptCompare';

function memStorage() {
  const m = new Map<string, string>();
  return { getItem: (k: string) => m.get(k) ?? null, setItem: (k: string, v: string) => void m.set(k, v) };
}

describe('prompt sets', () => {
  test('save then load round-trips (survives reload)', () => {
    const st = memStorage();
    const sets = upsertPromptSet([], { id: 'a', name: 'Synthetic', prompts: ['p1', 'p2', 'p3'], updatedAt: 'x' });
    savePromptSets(sets, st);
    expect(loadPromptSets(st)).toEqual(sets);
  });
  test('corrupt storage yields empty list', () => {
    const st = memStorage();
    st.setItem('open-gateway.playground.promptSets', '{bad');
    expect(loadPromptSets(st)).toEqual([]);
  });
  test('upsert replaces by id', () => {
    const a = { id: 'a', name: 'A', prompts: ['x'], updatedAt: '' };
    expect(upsertPromptSet([a], { ...a, name: 'B' })).toEqual([{ ...a, name: 'B' }]);
  });
});

describe('planning', () => {
  test('3 prompts x 2 targets = 6 cells, each pair once', () => {
    const prompts = ['a', ' b ', 'c', '  '];
    const targets = ['m1', 'm2'];
    expect(maxCallCount(prompts, targets)).toBe(6);
    const cells = planCells(prompts, targets);
    expect(cells.length).toBe(6);
    const pairs = new Set(cells.map((c) => `${c.promptIndex}:${c.target}`));
    expect(pairs.size).toBe(6);
  });
  test('duplicate/blank targets collapse', () => {
    expect(cleanTargets(['m1', ' m1 ', ''])).toEqual(['m1']);
    expect(maxCallCount(['a', 'b', 'c'], ['m1', 'm1'])).toBe(3);
  });
});

describe('parsing', () => {
  test('openai with usage', () => {
    const r = parseCompletion('openai', { choices: [{ message: { content: 'hi' } }], usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 } });
    expect(r).toEqual({ output: 'hi', usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 } });
  });
  test('openai missing usage -> null', () => {
    expect(parseCompletion('openai', { choices: [{ message: { content: 'hi' } }] }).usage).toBeNull();
  });
  test('anthropic usage', () => {
    const r = parseCompletion('anthropic', { content: [{ type: 'text', text: 'a' }, { type: 'text', text: 'b' }], usage: { input_tokens: 4, output_tokens: 1 } });
    expect(r).toEqual({ output: 'ab', usage: { prompt_tokens: 4, completion_tokens: 1, total_tokens: 5 } });
  });
  test('error message extraction', () => {
    expect(errorMessage(502, '{"error":{"message":"upstream down"}}')).toBe('upstream down');
    expect(errorMessage(500, '')).toBe('HTTP 500');
  });
});

test('runLimited runs each task exactly once despite failures', async () => {
  const hits: number[] = [];
  let inflight = 0, peak = 0;
  const tasks = Array.from({ length: 6 }, (_, i) => async () => {
    inflight++; peak = Math.max(peak, inflight);
    await new Promise((r) => setTimeout(r, 5));
    hits.push(i); inflight--;
    if (i === 2) throw new Error('boom');
  });
  await runLimited(tasks, 2);
  expect(hits.sort()).toEqual([0, 1, 2, 3, 4, 5]);
  expect(peak).toBeLessThanOrEqual(2);
});
