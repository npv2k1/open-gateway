import { Select, SelectItem } from '../shared/ui/Select';
import { useEffect, useState } from 'react';
import { api } from '../lib/api';
import type { UsageLogRow } from '../types';
import type { ComboSplitConfig, SplitReport } from '../types';

const fieldClass = 'mt-1 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 dark:border-slate-700 dark:bg-slate-900';

export function SplitConfigFields({
  value, combos, onChange,
}: {
  value: ComboSplitConfig;
  combos: string[];
  onChange: (value: ComboSplitConfig) => void;
}) {
  return (
    <fieldset className="grid grid-cols-2 gap-3 rounded-lg border border-slate-200 p-3 dark:border-slate-700">
      <legend className="px-1 font-semibold">Split stages</legend>
      <label>
        Merge mode
        <Select className="mt-1 w-full text-xs" value={value.merge} onValueChange={(nextValue) => onChange({ ...value, merge: nextValue as ComboSplitConfig['merge'] })}>
          <SelectItem value="aggregate">Aggregate with an LLM</SelectItem>
          <SelectItem value="join">Join sections in order</SelectItem>
        </Select>
      </label>
      {(['planner', 'worker', ...(value.merge === 'aggregate' ? ['aggregator'] as const : [])] as const).map((stage) => (
        <label key={stage} className="capitalize">
          {stage}
          <Select className="mt-1 w-full text-xs" value={value[stage] ?? ''} onValueChange={(nextValue) => onChange({ ...value, [stage]: nextValue })}>
            <SelectItem value="">Select combo</SelectItem>
            {combos.map((combo) => <SelectItem key={combo} value={combo}>{combo}</SelectItem>)}
          </Select>
        </label>
      ))}
      {([
        ['max_subtasks', 'Max subtasks', 32],
        ['max_parallel', 'Max parallel workers', 32],
        ['subtask_max_tokens', 'Max tokens per subtask', 1_000_000],
        ['timeout_secs', 'Pipeline timeout (seconds)', 3600],
      ] as const).map(([key, label, max]) => (
        <label key={key}>
          {label}
          <input
            className={fieldClass}
            type="number"
            min={1}
            max={max}
            placeholder={key === 'subtask_max_tokens' ? 'Use request or model default' : undefined}
            value={value[key] ?? ''}
            onChange={(e) => onChange({
              ...value,
              [key]: key === 'subtask_max_tokens' && !e.target.value ? null : Number(e.target.value),
            })}
          />
        </label>
      ))}
    </fieldset>
  );
}

export function SplitStages({ report }: { report: SplitReport }) {
  const maxLatency = Math.max(1, ...report.subtasks.map((task) => task.latency_ms));
  const total = [report.plan_ms, report.work_ms, report.merge_ms];
  return (
    <details open className="mt-2 space-y-2 border-t border-slate-200 pt-2 text-xs dark:border-slate-700">
      <summary className="cursor-pointer font-semibold">
        {report.mode === 'direct' ? 'Split · direct fallback' : 'Split plan'}
        {report.cost_usd != null && ` · $${report.cost_usd.toFixed(5)}`}
      </summary>
      {total.every((ms) => ms != null) && (
        <p className="text-slate-500">Plan {report.plan_ms} ms · Work {report.work_ms} ms · Merge {report.merge_ms} ms</p>
      )}
      {report.subtasks.length > 0 && (
        <ol className="space-y-1.5">
          {report.subtasks.map((task, index) => (
            <li key={`${task.id}-${index}`}>
              <div className="flex flex-wrap items-baseline justify-between gap-x-2">
                <span className="font-medium">{task.title}</span>
                <span className="text-slate-500">
                  {task.status}
                  {task.status !== 'pending' && ` · ${task.latency_ms} ms · ${task.usage.total_tokens} tokens · $${task.usage.cost_usd.toFixed(5)}`}
                  {task.attempts > 1 && ` · ${task.attempts} attempts`}
                </span>
              </div>
              <div className="mt-1 h-1 rounded bg-slate-100 dark:bg-slate-800">
                <div
                  className={`h-full rounded ${task.status === 'failed' ? 'bg-rose-500' : 'bg-blue-500'}`}
                  style={{ width: `${(100 * task.latency_ms) / maxLatency}%` }}
                />
              </div>
            </li>
          ))}
        </ol>
      )}
    </details>
  );
}

export function SplitUsageGroup({ parentId }: { parentId: string }) {
  const [result, setResult] = useState<{ rows: UsageLogRow[]; total: number }>();
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    let active = true;
    api.getUsageLogs({ split_parent_id: parentId, limit: 200 })
      .then((page) => { if (active) setResult(page); })
      .catch(() => { if (active) setFailed(true); });
    return () => { active = false; };
  }, [parentId]);

  return (
    <section className="space-y-2 border-t border-slate-200 pt-3 dark:border-slate-800">
      <h3 className="font-semibold">Split stage calls</h3>
      <p className="break-all font-mono text-xs text-slate-500">{parentId}</p>
      {failed ? <p className="text-rose-600">Stage calls could not be loaded.</p>
        : !result ? <p className="text-slate-500">Loading stage calls…</p>
        : result.rows.length === 0 ? <p className="text-slate-500">No stage calls recorded.</p>
        : (
          <>
            <ul className="space-y-1 text-xs">
              {[...result.rows].reverse().map((row) => (
                <li key={row.id} className="flex flex-wrap items-center justify-between gap-1 rounded border border-slate-200 px-2 py-1.5 dark:border-slate-800">
                  <span className="font-mono">{row.requested_model} · {row.status_code}</span>
                  <span className="text-slate-500">{row.latency_ms.toFixed(0)} ms · {row.total_tokens} tokens · ${row.cost_usd.toFixed(5)}</span>
                </li>
              ))}
            </ul>
            {result.total > result.rows.length && <p className="text-slate-500">Showing {result.rows.length} of {result.total} calls.</p>}
          </>
        )}
    </section>
  );
}
