import { Select, SelectItem } from '../shared/ui/Select';
import { useEffect, useState } from 'react';
import { Activity, CheckCircle2, CircleAlert, Play, Square } from 'lucide-react';

const scenarios = {
  mismatch: 'Incorrect invoice total',
  limited: 'Primary returns HTTP 429',
  healthy: 'Primary succeeds',
  offline: 'Both providers unavailable',
};
type Scenario = keyof typeof scenarios;
type TraceEvent = { at: number; title: string; detail: string; warning?: boolean };
type Run = { events: TraceEvent[]; response: object; status: number };
const money = (cents: number) => (cents / 100).toFixed(2);
const sample = JSON.stringify({ invoice_id: 'INV-1042', line_items_cents: [2400, 1650, 950] }, null, 2);

function simulate(payload: string, scenario: Scenario): Run {
  let invoice;
  try { invoice = JSON.parse(payload); } catch { throw new Error('Enter a valid JSON object.'); }
  const items = invoice?.line_items_cents;
  if (typeof invoice?.invoice_id !== 'string' || !invoice.invoice_id.trim() ||
      !Array.isArray(items) || !items.length ||
      !items.every((n: unknown) => typeof n === 'number' && Number.isSafeInteger(n) && n >= 0)) {
    throw new Error('Provide an invoice_id and a non-empty line_items_cents array of non-negative integers.');
  }
  const total = items.reduce((a: number, b: number) => a + b, 0);
  if (!Number.isSafeInteger(total + 100)) throw new Error('The invoice total is too large.');
  const events: TraceEvent[] = [
    { at: 0, title: 'Request received', detail: invoice.invoice_id },
    { at: 240, title: 'Dispatch to primary', detail: 'Invoice extraction' },
  ];
  if (scenario === 'mismatch') {
    events.push({ at: 950, title: 'Primary returned HTTP 200', detail: 'Valid response schema' },
      { at: 1200, title: 'Total check failed', detail: 'Returned $' + money(total + 100) + ' · expected $' + money(total), warning: true });
  } else if (scenario !== 'healthy') {
    events.push({ at: 950, title: scenario === 'limited' ? 'Primary rate limited' : 'Primary unavailable',
      detail: scenario === 'limited' ? 'HTTP 429' : 'HTTP 503', warning: true });
  }
  const fallback = scenario !== 'healthy';
  if (fallback) events.push({ at: 1500, title: 'Dispatch to fallback', detail: 'Retry the same invoice' });
  if (scenario === 'offline') {
    events.push({ at: 2350, title: 'Fallback unavailable', detail: 'HTTP 503 · no providers remaining', warning: true });
    return { events, status: 503, response: { error: 'providers_unavailable' } };
  }
  events.push({ at: fallback ? 2350 : 950, title: (fallback ? 'Fallback' : 'Primary') + ' returned HTTP 200', detail: 'Extracted total $' + money(total) },
    { at: fallback ? 2600 : 1200, title: 'Invoice verified', detail: items.length + ' line items · total $' + money(total) });
  return { events, status: 200, response: { invoice_id: invoice.invoice_id, total_cents: total, provider: fallback ? 'fallback' : 'primary' } };
}

const panel = 'rounded-xl border border-slate-200 bg-white p-5 dark:border-slate-700 dark:bg-[#111827]';
const field = 'mt-2 w-full rounded-lg border border-slate-300 bg-transparent p-2.5 text-sm dark:border-slate-600 dark:bg-slate-900';

export function RequestSimulatorPage() {
  const [scenario, setScenario] = useState<Scenario>('mismatch');
  const [payload, setPayload] = useState(sample);
  const [run, setRun] = useState<Run | null>(null);
  const [count, setCount] = useState(0);
  const [stopped, setStopped] = useState(false);
  const [error, setError] = useState('');
  const running = !!run && count < run.events.length && !stopped;
  const finished = !!run && count === run.events.length;
  useEffect(() => {
    if (!run || !running) return;
    const id = window.setTimeout(() => setCount(count + 1), run.events[count].at - run.events[count - 1].at);
    return () => window.clearTimeout(id);
  }, [run, running, count]);

  function start() {
    try {
      const next = simulate(payload, scenario);
      setError(''); setStopped(false); setCount(1); setRun(next);
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Invalid invoice');
      setRun(null); setCount(0);
    }
  }

  return <section className="space-y-5">
    <header>
      <h1 className="text-2xl font-semibold tracking-tight">Request Simulator</h1>
      <p className="mt-1 text-sm text-slate-500">Follow an invoice request through a simulated provider chain. All events run locally.</p>
    </header>
    <div className="grid items-start gap-4 xl:grid-cols-[minmax(270px,2fr)_minmax(360px,3fr)]">
      <form className={panel} onSubmit={e => { e.preventDefault(); start(); }}>
        <h2 className="mb-5 font-semibold">Request setup</h2>
        <label className="block text-sm font-medium">Scenario
          <Select aria-label="Scenario" className="mt-2 w-full" value={scenario} disabled={running} onValueChange={(nextValue) => setScenario(nextValue as Scenario)}>
            {Object.entries(scenarios).map(([key, label]) => <SelectItem key={key} value={key}>{label}</SelectItem>)}
          </Select>
        </label>
        <label className="mt-5 block text-sm font-medium">Invoice payload
          <textarea spellCheck={false} disabled={running} value={payload} onChange={e => setPayload(e.target.value)}
            className={field + ' min-h-48 font-mono text-xs leading-6'} />
        </label>
        {error && <p role="alert" className="mt-2 text-sm text-red-600">{error}</p>}
        {running ? <button type="button" onClick={e => { e.preventDefault(); setStopped(true); }} className="mt-4 flex items-center gap-2 rounded-lg border border-slate-400 px-4 py-2 text-sm"><Square size={14}/>Stop simulation</button>
        : <button type="submit" className="mt-4 flex items-center gap-2 rounded-lg bg-[#1155CB] px-4 py-2 text-sm font-medium text-white"><Play size={14}/>Run simulation</button>}
      </form>
      <div className={panel}>
        <div className="flex items-center justify-between gap-2">
          <h2 className="flex items-center gap-2 font-semibold"><Activity size={18}/>Request timeline</h2>
          <span role="status" className="text-xs font-mono">{running ? 'Running' : finished ? 'HTTP ' + run.status : stopped && run ? 'Stopped' : 'Ready'}</span>
        </div>
        {!run && <p className="my-8 text-sm text-slate-500">Run the simulation to see provider attempts and validation results.</p>}
        <ol aria-label="Simulated events" aria-live="polite" className="mt-5 space-y-3">
          {run?.events.slice(0, count).map(event => <li key={event.at} className="flex items-start gap-3">
            <span className="w-14 shrink-0 pt-0.5 text-right font-mono text-xs text-slate-500">{(event.at / 1000).toFixed(2)} s</span>
            {event.warning ? <CircleAlert size={17} className="shrink-0 text-amber-600"/> : <CheckCircle2 size={17} className="shrink-0 text-emerald-600"/>}
            <div className="min-w-0"><div className="text-sm font-medium">{event.title}</div><div className="break-words text-xs text-slate-500">{event.detail}</div></div>
          </li>)}
        </ol>
        {finished && <div className="mt-5 border-t border-slate-200 pt-4 dark:border-slate-700"><h3 className="mb-2 text-sm font-semibold">Response</h3><pre className="overflow-auto rounded-lg bg-[#0B172D] p-4 text-xs leading-5 text-slate-100">{JSON.stringify(run.response, null, 2)}</pre></div>}
      </div>
    </div>
  </section>;
}
