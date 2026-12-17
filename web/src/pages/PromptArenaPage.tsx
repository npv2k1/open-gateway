import { Select, SelectItem } from '../shared/ui/Select';
import { useEffect, useMemo, useState, type FormEvent } from 'react';
import { Play, Square, Trash2 } from 'lucide-react';
import { Drawer } from '../components/Drawer';
import { Badge } from '../components/Badges';
import { api } from '../lib/api';
import { cleanPrompts, loadPromptSets } from '../lib/promptCompare';
import type { ArenaItem, ArenaRun, ArenaRunDetail, ArenaTarget, CaptureSession, GatewayConfig, StartArenaRun } from '../types';

const panel = 'rounded-xl border border-slate-200 bg-white dark:border-slate-800 dark:bg-[#111827]';
const field = 'mt-1 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 text-sm dark:border-slate-700 dark:bg-slate-900';
const button = 'inline-flex items-center gap-1.5 rounded-lg border border-slate-300 px-3 py-1.5 text-sm font-medium hover:bg-slate-50 disabled:opacity-50 dark:border-slate-700 dark:hover:bg-slate-800';
const primary = 'inline-flex items-center gap-1.5 rounded-lg bg-[#1155CB] px-3 py-1.5 text-sm font-semibold text-white hover:bg-blue-800 disabled:opacity-50';
const time = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });
const dollars = new Intl.NumberFormat(undefined, { style: 'currency', currency: 'USD', maximumFractionDigits: 6 });
const pct = new Intl.NumberFormat(undefined, { style: 'percent', maximumFractionDigits: 1 });
const money = (n: number | null) => n == null ? '—' : dollars.format(n);
const latency = (n: number | null) => n == null ? '—' : `${Math.round(n).toLocaleString()} ms`;
const targetKey = ({ gateway, combo }: ArenaTarget) => JSON.stringify([gateway, combo]);
const targetLabel = ({ gateway, combo }: ArenaTarget) => `${gateway} / ${combo}`;
const errorText = (error: unknown) => error instanceof Error ? error.message : 'Arena request failed.';
const winnerLabel = (value: ArenaItem['winner']) =>
  value === 'candidate' ? 'Candidate wins' : value === 'baseline' ? 'Baseline wins' : value === 'tie' ? 'Tie' : 'Unjudged';

type Choice = ArenaTarget & { decision: boolean };
type Source = 'paste' | 'saved' | 'captures';

function TargetSelect({ label, value, onChange, choices }: {
  label: string; value: string; onChange: (value: string) => void; choices: Choice[];
}) {
  return (
    <label>
      {label}
      <Select required className="mt-1 w-full" value={value} onValueChange={onChange}>
        <SelectItem value="">Select combo</SelectItem>
        {choices.map((option) => (
          <SelectItem key={targetKey(option)} value={targetKey(option)}>
            {targetLabel(option)}{option.decision ? ' (Decision)' : ''}
          </SelectItem>
        ))}
      </Select>
    </label>
  );
}

type DiffLine = { baseline?: string; candidate?: string; unchanged: boolean };

function lineDiff(before: string, after: string): DiffLine[] {
  const a = before.split('\n');
  const b = after.split('\n');
  if (a.length * b.length > 100_000) {
    return [{ baseline: before, candidate: after, unchanged: true }];
  }
  const width = b.length + 1;
  const longest = new Uint16Array((a.length + 1) * width);
  for (let i = a.length - 1; i >= 0; i--) {
    for (let j = b.length - 1; j >= 0; j--) {
      longest[i * width + j] = a[i] === b[j]
        ? 1 + longest[(i + 1) * width + j + 1]
        : Math.max(longest[(i + 1) * width + j], longest[i * width + j + 1]);
    }
  }
  const lines: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < a.length || j < b.length) {
    if (i < a.length && j < b.length && a[i] === b[j]) {
      lines.push({ baseline: a[i++], candidate: b[j++], unchanged: true });
    } else if (i < a.length && (j === b.length || longest[(i + 1) * width + j] >= longest[i * width + j + 1])) {
      lines.push({ baseline: a[i++], unchanged: false });
    } else {
      lines.push({ candidate: b[j++], unchanged: false });
    }
  }
  const rows: DiffLine[] = [];
  for (let offset = 0; offset < lines.length;) {
    const line = lines[offset];
    if (line.unchanged) {
      rows.push(line);
      offset++;
      continue;
    }
    const removed: string[] = [];
    const added: string[] = [];
    while (offset < lines.length && !lines[offset].unchanged) {
      const change = lines[offset++];
      if (change.baseline !== undefined) removed.push(change.baseline);
      if (change.candidate !== undefined) added.push(change.candidate);
    }
    for (let row = 0; row < Math.max(removed.length, added.length); row++) {
      rows.push({ baseline: removed[row], candidate: added[row], unchanged: false });
    }
  }
  return rows;
}

function PairDrawer({ run, item, onClose }: { run: ArenaRunDetail; item: ArenaItem; onClose: () => void }) {
  const left = item.baseline_answer ?? item.baseline_error ?? '';
  const right = item.candidate_answer ?? item.candidate_error ?? '';
  const lines = useMemo(() => lineDiff(left, right), [left, right]);
  return (
    <Drawer open title={`Pair ${item.idx + 1}`} subtitle={item.prompt_preview} onClose={onClose} width="max-w-5xl">
      <section className={`${panel} space-y-1 p-3 text-sm`}>
        <p className="font-semibold">{winnerLabel(item.winner)}</p>
        <p className="whitespace-pre-wrap break-words text-slate-600 dark:text-slate-300">
          {item.reason ?? item.judge_error ?? (item.winner ? 'The judge supplied no reason.' : 'A completed answer from each combo is required for judging.')}
        </p>
        {item.judge_latency_ms != null && (
          <p className="text-xs text-slate-500">Judge · {latency(item.judge_latency_ms)} · {money(item.judge_cost_usd)}</p>
        )}
      </section>
      <div className={`${panel} overflow-hidden`}>
        <div className="grid grid-cols-2 divide-x divide-slate-200 border-b border-slate-200 dark:divide-slate-800 dark:border-slate-800">
          {[
            ['Baseline', targetLabel(run.baseline), latency(item.baseline_latency_ms), money(item.baseline_cost_usd)],
            ['Candidate', targetLabel(run.candidate), latency(item.candidate_latency_ms), money(item.candidate_cost_usd)],
          ].map(([label, target, duration, price]) => (
            <div className="min-w-0 space-y-1 p-3 text-xs" key={label}>
              <p className="font-semibold">{label}</p>
              <p className="break-words text-slate-600 dark:text-slate-400">{target} · {duration} · {price}</p>
            </div>
          ))}
        </div>
        {lines.map((line, index) => (
          <div className="grid grid-cols-2 divide-x divide-slate-200 dark:divide-slate-800" key={index}>
            <pre className={`min-h-5 whitespace-pre-wrap break-words px-3 py-0.5 font-mono text-xs ${!line.unchanged && line.baseline !== undefined ? 'bg-rose-50 dark:bg-rose-950/30' : ''}`}>
              {line.baseline}
            </pre>
            <pre className={`min-h-5 whitespace-pre-wrap break-words px-3 py-0.5 font-mono text-xs ${!line.unchanged && line.candidate !== undefined ? 'bg-emerald-50 dark:bg-emerald-950/30' : ''}`}>
              {line.candidate}
            </pre>
          </div>
        ))}
      </div>
    </Drawer>
  );
}

export function PromptArenaPage({ draft, dirty, onToast }: {
  draft: GatewayConfig | null; dirty: boolean; onToast: (message: string) => void;
}) {
  const [baseline, setBaseline] = useState('');
  const [candidate, setCandidate] = useState('');
  const [judge, setJudge] = useState('');
  const [source, setSource] = useState<Source>('paste');
  const [promptText, setPromptText] = useState('');
  const [promptSets] = useState(loadPromptSets);
  const [setId, setSetId] = useState('');
  const [sessions, setSessions] = useState<CaptureSession[]>([]);
  const [sessionId, setSessionId] = useState('');
  const [captureGateway, setCaptureGateway] = useState('');
  const [captureCombo, setCaptureCombo] = useState('');
  const [captureSearch, setCaptureSearch] = useState('');
  const [from, setFrom] = useState('');
  const [to, setTo] = useState('');
  const [n, setN] = useState(20);
  const [concurrency, setConcurrency] = useState(3);
  const [runs, setRuns] = useState<ArenaRun[]>([]);
  const [selected, setSelected] = useState('');
  const [detail, setDetail] = useState<ArenaRunDetail>();
  const [pairIdx, setPairIdx] = useState<number>();
  const [revision, setRevision] = useState(0);
  const [pending, setPending] = useState(false);
  const [actionError, setActionError] = useState('');
  const [historyError, setHistoryError] = useState('');
  const [detailError, setDetailError] = useState('');
  const [sessionError, setSessionError] = useState('');

  const choices = useMemo(() => Object.entries(draft?.gateways ?? {}).flatMap(([gateway, group]) =>
    group.enabled && (group.kind === 'llm' || group.kind === 'decision')
      ? group.combos.filter((combo) => combo.enabled).map((combo) => ({
        gateway, combo: combo.id, decision: group.kind === 'decision',
      }))
      : [],
  ), [draft?.gateways]);
  const chats = choices.filter((target) => !target.decision);
  const run = detail?.id === selected ? detail : undefined;
  const pair = run?.items.find((item) => item.idx === pairIdx);
  const prompts = source === 'saved'
    ? cleanPrompts(promptSets.find((set) => set.id === setId)?.prompts ?? [])
    : cleanPrompts(promptText.split('\n'));

  useEffect(() => {
    const controller = new AbortController();
    setHistoryError('');
    api.listArenaRuns(controller.signal).then(({ runs }) => {
      if (controller.signal.aborted) return;
      setRuns(runs);
      setSelected((current) => current || runs[0]?.id || '');
    }).catch((error: unknown) => {
      if (!controller.signal.aborted) setHistoryError(errorText(error));
    });
    return () => controller.abort();
  }, [revision]);

  useEffect(() => {
    if (!selected) return;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    setDetailError('');
    async function poll() {
      try {
        const next = await api.getArenaRun(selected, controller.signal);
        if (controller.signal.aborted) return;
        setDetail(next);
        setDetailError('');
        setRuns((history) => history.map((entry) => entry.id === next.id ? next : entry));
        if (next.status === 'running') timer = setTimeout(() => void poll(), 1000);
      } catch (error) {
        if (!controller.signal.aborted) setDetailError(errorText(error));
      }
    }
    void poll();
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [selected, revision]);

  useEffect(() => {
    if (source !== 'captures') return;
    const controller = new AbortController();
    setSessionError('');
    api.listCaptureSessions(controller.signal).then(({ sessions }) => {
      if (!controller.signal.aborted) setSessions(sessions);
    }).catch((error: unknown) => {
      if (!controller.signal.aborted) setSessionError(errorText(error));
    });
    return () => controller.abort();
  }, [source]);

  async function start(event: FormEvent) {
    event.preventDefault();
    const resolve = (key: string) => choices.find((target) => targetKey(target) === key);
    const a = resolve(baseline);
    const b = resolve(candidate);
    const adjudicator = resolve(judge);
    if (!a || !b || !adjudicator || baseline === candidate) {
      setActionError('Choose different baseline and candidate combos and a judge.');
      return;
    }
    if (source !== 'captures' && !prompts.length) {
      setActionError('Add at least one prompt.');
      return;
    }
    if (from && to && from > to && source === 'captures') {
      setActionError('The capture end time must follow the start time.');
      return;
    }
    const input: StartArenaRun = {
      baseline: a, candidate: b, judge: adjudicator, n, concurrency,
      source: source === 'captures' ? {
        type: 'captures',
        filter: {
          session_id: sessionId.trim() || undefined, gateway: captureGateway || undefined,
          combo: captureCombo.trim() || undefined, q: captureSearch.trim() || undefined,
          from: from ? new Date(from).toISOString() : undefined,
          to: to ? new Date(to).toISOString() : undefined,
        },
      } : { type: 'prompts', prompts: prompts.slice(0, n) },
    };
    setPending(true);
    setActionError('');
    try {
      const { id } = await api.startArenaRun(input);
      setPairIdx(undefined);
      setSelected(id);
      setRevision((current) => current + 1);
    } catch (error) {
      setActionError(errorText(error));
    } finally {
      setPending(false);
    }
  }

  async function manage(action: 'cancel' | 'delete') {
    if (!run) return;
    if (action === 'delete' && !window.confirm('Delete this Arena run and its answers?')) return;
    setPending(true);
    try {
      if (action === 'cancel') {
        await api.cancelArenaRun(run.id);
        onToast('Arena run cancelled');
      } else {
        await api.deleteArenaRun(run.id);
        setSelected('');
        setPairIdx(undefined);
        onToast('Arena run deleted');
      }
      setRevision((current) => current + 1);
    } catch (error) {
      onToast(errorText(error));
      setRevision((current) => current + 1);
    } finally {
      setPending(false);
    }
  }

  return (
    <div className="space-y-4">
      <form onSubmit={(event) => void start(event)} className={`${panel} space-y-4 p-4 text-sm`}>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 className="font-semibold">New Arena run</h2>
          {dirty && <span className="text-xs text-amber-700 dark:text-amber-300">Runs use the saved gateway configuration.</span>}
        </div>
        <div className="grid gap-3 md:grid-cols-3">
          <TargetSelect label="Baseline combo" value={baseline} onChange={setBaseline} choices={chats} />
          <TargetSelect label="Candidate combo" value={candidate} onChange={setCandidate} choices={chats} />
          <TargetSelect label="Judge combo" value={judge} onChange={setJudge} choices={choices} />
        </div>
        <div className="grid gap-3 sm:grid-cols-3">
          <label>Source
            <Select className="mt-1 w-full" value={source} onValueChange={(nextValue) => setSource(nextValue as Source)}>
              <SelectItem value="paste">Pasted prompts</SelectItem><SelectItem value="saved">Saved prompt set</SelectItem>
              <SelectItem value="captures">Captured requests</SelectItem>
            </Select>
          </label>
          <label>Maximum pairs
            <input className={field} type="number" required min={1} max={200} value={n} onChange={(e) => setN(Number(e.target.value))} />
          </label>
          <label>Concurrent pairs
            <input className={field} type="number" required min={1} max={12} value={concurrency} onChange={(e) => setConcurrency(Number(e.target.value))} />
          </label>
        </div>
        {source === 'paste' && (
          <label className="block">Prompts, one per line
            <textarea className={field} value={promptText} onChange={(e) => setPromptText(e.target.value)} rows={5} required />
          </label>
        )}
        {source === 'saved' && (
          <label className="block">Prompt set
            <Select className="mt-1 w-full" required value={setId} onValueChange={setSetId}>
              <SelectItem value="">{promptSets.length ? 'Select a saved set' : 'No saved sets in this browser'}</SelectItem>
              {promptSets.map((set) => <SelectItem key={set.id} value={set.id}>{set.name} ({set.prompts.length})</SelectItem>)}
            </Select>
          </label>
        )}
        {source === 'captures' && (
          <>
            <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-3">
              <label>Capture session ID
                <input className={field} value={sessionId} onChange={(e) => setSessionId(e.target.value)} list="arena-capture-sessions" placeholder="Any session" />
                <datalist id="arena-capture-sessions">
                  {sessions.map((session) => <option key={session.id} value={session.id}>{session.gateway || 'Any gateway'} · {time.format(new Date(session.created_at))}</option>)}
                </datalist>
              </label>
              <label>Capture gateway
                <Select className="mt-1 w-full" value={captureGateway} onValueChange={setCaptureGateway}>
                  <SelectItem value="">Any gateway</SelectItem>
                  {Object.entries(draft?.gateways ?? {}).filter(([, group]) => group.kind === 'llm').map(([id]) => <SelectItem value={id} key={id}>{id}</SelectItem>)}
                </Select>
              </label>
              <label>Capture combo
                <input className={field} value={captureCombo} onChange={(e) => setCaptureCombo(e.target.value)} placeholder="Any combo" />
              </label>
              <label>Captured after
                <input className={field} type="datetime-local" value={from} onChange={(e) => setFrom(e.target.value)} />
              </label>
              <label>Captured before
                <input className={field} type="datetime-local" value={to} onChange={(e) => setTo(e.target.value)} />
              </label>
              <label>Search captures
                <input className={field} value={captureSearch} onChange={(e) => setCaptureSearch(e.target.value)} />
              </label>
            </div>
            <p className="text-xs text-slate-500">{sessionError ? 'Active sessions could not load. You can paste a session ID.' : 'Complete chat requests are selected newest first.'}</p>
          </>
        )}
        {actionError && <p role="alert" className="text-red-700 dark:text-red-300">{actionError}</p>}
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p className="text-xs text-slate-500">Each pair can make two chat calls and one judge call.</p>
          <button className={primary} type="submit" disabled={pending || chats.length < 2}><Play size={15} /> Start run</button>
        </div>
      </form>

      {(runs.length > 0 || selected) && (
        <section className={`${panel} flex flex-wrap items-end justify-between gap-3 p-4`}>
          <label className="min-w-0 flex-1 text-sm font-medium">
            Run history
            <Select className="mt-1 w-full" value={selected} onValueChange={(nextValue) => { setSelected(nextValue); setPairIdx(undefined); }}>
              {!runs.some((entry) => entry.id === selected) && selected && <SelectItem value={selected}>Loading current run…</SelectItem>}
              {runs.map((entry) => (
                <SelectItem key={entry.id} value={entry.id}>
                  {time.format(new Date(entry.created_at))} · {targetLabel(entry.baseline)} vs {targetLabel(entry.candidate)} · {entry.status}
                </SelectItem>
              ))}
            </Select>
          </label>
          {run && (run.status === 'running'
            ? <button className={button} type="button" disabled={pending} onClick={() => void manage('cancel')}><Square size={14} /> Cancel run</button>
            : <button className={button} type="button" disabled={pending} onClick={() => void manage('delete')}><Trash2 size={14} /> Delete run</button>)}
        </section>
      )}
      {historyError && <p role="alert" className="text-sm text-red-700 dark:text-red-300">{historyError}</p>}
      {detailError && (
        <div role="alert" className="flex items-center gap-2 text-sm text-red-700 dark:text-red-300">
          {detailError}
          <button type="button" className={button} onClick={() => setRevision((current) => current + 1)}>Retry</button>
        </div>
      )}
      {run && (
        <>
          <section className={`${panel} space-y-4 p-4`}>
            <header className="flex items-center justify-between gap-3">
              <h2 className="font-semibold">Results</h2>
              <Badge tone={run.status === 'completed' ? 'emerald' : run.status === 'running' ? 'blue' : 'amber'}>{run.status}</Badge>
            </header>
            <div className="space-y-1">
              <label htmlFor="arena-progress" className="block text-xs font-medium">
                {run.summary.completed} of {run.n} pairs processed · {run.summary.judged} judged
              </label>
              <progress id="arena-progress" className="h-2 w-full accent-[#1155CB]" value={run.summary.completed} max={run.n} />
            </div>
            {run.summary.judged > 0 && (
              <div className="space-y-2">
                <div role="img" aria-label={`Candidate wins ${pct.format(run.summary.win_rate)}, ties ${pct.format(run.summary.tie_rate)}, loses ${pct.format(run.summary.loss_rate)}`} className="flex h-3 overflow-hidden rounded-full">
                  <span className="bg-emerald-600" style={{ flex: run.summary.win_rate }} />
                  <span className="bg-slate-400" style={{ flex: run.summary.tie_rate }} />
                  <span className="bg-rose-500" style={{ flex: run.summary.loss_rate }} />
                </div>
                <div className="flex flex-wrap gap-x-4 gap-y-1 text-xs">
                  <span className="text-emerald-700 dark:text-emerald-300">{run.summary.wins} wins ({pct.format(run.summary.win_rate)})</span>
                  <span className="text-slate-600 dark:text-slate-300">{run.summary.ties} ties ({pct.format(run.summary.tie_rate)})</span>
                  <span className="text-rose-700 dark:text-rose-300">{run.summary.losses} losses ({pct.format(run.summary.loss_rate)})</span>
                  {!!run.summary.unjudged && <span>{run.summary.unjudged} unjudged</span>}
                </div>
              </div>
            )}
            <p className="text-sm">{run.summary.verdict}</p>
            <div className="grid gap-3 sm:grid-cols-3">
              {[
                ['Baseline', targetLabel(run.baseline), latency(run.summary.baseline_avg_latency_ms), money(run.summary.baseline_cost_per_request_usd)],
                ['Candidate', targetLabel(run.candidate), latency(run.summary.candidate_avg_latency_ms), money(run.summary.candidate_cost_per_request_usd)],
                ['Judge', targetLabel(run.judge), null, money(run.summary.judge_cost_usd)],
              ].map(([label, target, duration, price]) => (
                <div className="space-y-1 rounded-lg bg-slate-50 p-3 text-xs dark:bg-slate-900" key={label}>
                  <p className="font-semibold">{label}</p>
                  <p className="break-words text-slate-600 dark:text-slate-400">{target}</p>
                  <p>{duration ? `${duration} avg · ${price} per request` : `${price} total`}</p>
                </div>
              ))}
            </div>
          </section>
          {run.items.length > 0 && (
            <section className={`${panel} overflow-x-auto`}>
              <table className="w-full text-left text-sm">
                <thead className="border-b border-slate-200 text-xs text-slate-600 dark:border-slate-800 dark:text-slate-300">
                  <tr>{['Pair', 'Prompt preview', 'Verdict', 'Baseline', 'Candidate'].map((label) => <th scope="col" className="px-4 py-2" key={label}>{label}</th>)}</tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                  {run.items.map((item) => (
                    <tr key={item.idx}>
                      <td className="px-4 py-2">
                        <button className="font-semibold text-[#1155CB] hover:underline dark:text-blue-400" type="button" onClick={() => setPairIdx(item.idx)} aria-label={`Open pair ${item.idx + 1}`}>{item.idx + 1}</button>
                      </td>
                      <td className="min-w-44 break-words px-4 py-2">{item.prompt_preview}</td>
                      <td className="whitespace-nowrap px-4 py-2">{winnerLabel(item.winner)}</td>
                      <td className="whitespace-nowrap px-4 py-2 text-xs">{latency(item.baseline_latency_ms)} · {money(item.baseline_cost_usd)}</td>
                      <td className="whitespace-nowrap px-4 py-2 text-xs">{latency(item.candidate_latency_ms)} · {money(item.candidate_cost_usd)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </section>
          )}
          {pair && <PairDrawer run={run} item={pair} onClose={() => setPairIdx(undefined)} />}
        </>
      )}
    </div>
  );
}
