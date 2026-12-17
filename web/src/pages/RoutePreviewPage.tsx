import { Select, SelectItem } from '../shared/ui/Select';
import { useState } from 'react';
import { CheckCircle2, CircleAlert, Route, Shuffle, XCircle } from 'lucide-react';
import { api } from '../lib/api';
import type { GatewayConfig, RoutePreview, RouteSampleRequest } from '../types';

const panel = 'rounded-xl border border-slate-200 bg-white p-5 dark:border-slate-700 dark:bg-[#111827]';
const field =
  'mt-1.5 w-full rounded-lg border border-slate-300 bg-transparent p-2 text-sm dark:border-slate-600 dark:bg-slate-900';

const INGRESS: { id: RouteSampleRequest['ingress']; label: string }[] = [
  { id: 'openai', label: 'OpenAI /chat/completions' },
  { id: 'anthropic', label: 'Anthropic /messages' },
  { id: 'gemini', label: 'Gemini generateContent' },
  { id: 'gemini_decision', label: 'Gemini /decisions' },
];

interface Props {
  adminPath: string | null;
  draft: GatewayConfig | null;
  dirty: boolean;
}

/** Read-only preview of how the router treats a sample request. */
export function RoutePreviewPage({ adminPath, draft, dirty }: Props) {
  const [source, setSource] = useState<'active' | 'draft'>('active');
  const gwIds = Object.entries(draft?.gateways || {})
    .filter(([, g]) => ['llm', 'embedding', 'decision'].includes(g.kind))
    .map(([id]) => id);
  const [gateway, setGateway] = useState<string>(gwIds[0] || '');
  const resolvedGateway = gateway && draft?.gateways?.[gateway] ? gateway : gwIds[0] || '';
  const gwModels = resolvedGateway && draft?.gateways?.[resolvedGateway]
    ? draft.gateways[resolvedGateway].combos
    : draft?.llm.models ?? [];
  const [sample, setSample] = useState<RouteSampleRequest>({
    model: gwModels.find((m) => m.enabled)?.id ?? '',
    ingress: 'openai',
    tools: false,
    image: false,
    audio: false,
  });
  const [result, setResult] = useState<RoutePreview | null>(null);
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(false);
  const models = gwModels;

  async function run() {
    if (!adminPath) return;
    setLoading(true);
    setError('');
    try {
      const useDraft = source === 'draft' && draft ? draft : undefined;
      setResult(
        await api.previewRoute(
          adminPath,
          { ...sample, gateway: gateway || undefined },
          useDraft,
        ),
      );
    } catch (e) {
      setResult(null);
      setError(e instanceof Error ? e.message : 'Preview failed');
    } finally {
      setLoading(false);
    }
  }

  const flag = (key: 'tools' | 'image' | 'audio', label: string) => (
    <label className="inline-flex items-center gap-1.5 text-sm">
      <input
        type="checkbox"
        checked={sample[key]}
        onChange={(e) => setSample({ ...sample, [key]: e.target.checked })}
      />
      {label}
    </label>
  );

  return (
    <section className="space-y-5">
      <header>
        <h1 className="text-2xl font-semibold tracking-tight">Routing Preview</h1>
        <p className="mt-1 text-sm text-slate-500">
          See which targets a request would use, in what order, and why other targets are skipped.
          Nothing is sent upstream, no usage is recorded, and cooldowns are not changed.
        </p>
      </header>
      {!adminPath && (
        <p role="alert" className="text-sm text-amber-600">
          Turn on the Admin API to use the routing preview.
        </p>
      )}
      <div className="grid items-start gap-4 xl:grid-cols-[minmax(280px,2fr)_minmax(380px,3fr)]">
        <form
          className={panel}
          onSubmit={(e) => {
            e.preventDefault();
            run();
          }}
        >
          <h2 className="mb-4 font-semibold">Sample request</h2>
          <fieldset className="mb-4">
            <legend className="text-sm font-medium">Configuration</legend>
            <label className="mt-2 flex items-center gap-2 text-sm">
              <input type="radio" checked={source === 'active'} onChange={() => setSource('active')} />
              Running configuration
            </label>
            <label className="mt-1 flex items-center gap-2 text-sm">
              <input
                type="radio"
                checked={source === 'draft'}
                disabled={!draft}
                onChange={() => setSource('draft')}
              />
              Unapplied draft {dirty ? '' : <span className="text-xs text-slate-500">(no changes yet)</span>}
            </label>
          </fieldset>
          {gwIds.length > 0 && (
            <label className="mb-4 block text-sm font-medium">
              Gateway Group
              <Select
                className="mt-1.5 w-full"
                value={gateway}
                onValueChange={setGateway}
              >
                {gwIds.map((id) => (
                  <SelectItem key={id} value={id}>
                    {id} ({draft?.gateways?.[id]?.kind})
                  </SelectItem>
                ))}
              </Select>
            </label>
          )}
          <label className="block text-sm font-medium">
            Model, alias or provider/model
            <input
              list="route-preview-models"
              required
              className={field}
              value={sample.model}
              onChange={(e) => setSample({ ...sample, model: e.target.value })}
            />
            <datalist id="route-preview-models">
              {models.flatMap((m) => [m.id, ...(m.aliases || [])]).map((id) => (
                <option key={id} value={id} />
              ))}
            </datalist>
          </label>
          <label className="mt-4 block text-sm font-medium">
            Endpoint
            <Select
              className="mt-1.5 w-full"
              value={sample.ingress}
              onValueChange={(nextValue) =>
                setSample({ ...sample, ingress: nextValue as RouteSampleRequest['ingress'] })
              }
            >
              {INGRESS.map((i) => (
                <SelectItem key={i.id} value={i.id}>
                  {i.label}
                </SelectItem>
              ))}
            </Select>
          </label>
          <div className="mt-4 flex flex-wrap gap-4">
            {flag('tools', 'Has tools')}
            {flag('image', 'Has images')}
            {flag('audio', 'Has audio')}
          </div>
          {error && (
            <p role="alert" className="mt-3 break-words text-sm text-red-600">
              {error}
            </p>
          )}
          <button
            type="submit"
            disabled={!adminPath || loading}
            className="mt-5 flex items-center gap-2 rounded-lg bg-[#1155CB] px-4 py-2 text-sm font-medium text-white disabled:opacity-50"
          >
            <Route size={14} />
            {loading ? 'Checking…' : 'Preview routing'}
          </button>
        </form>
        <div className={panel} aria-live="polite">
          {!result && <p className="text-sm text-slate-500">Run a preview to see the routing decision.</p>}
          {result && <Result result={result} />}
        </div>
      </div>
    </section>
  );
}

function Result({ result }: { result: RoutePreview }) {
  const ordered = [...result.targets].sort(
    (a, b) => (a.order ?? Number.MAX_SAFE_INTEGER) - (b.order ?? Number.MAX_SAFE_INTEGER),
  );
  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center gap-2 text-sm">
        <span className="rounded bg-slate-100 px-2 py-0.5 text-xs dark:bg-slate-800">
          {result.source === 'draft' ? 'Draft' : 'Running'}
        </span>
        <span className="font-mono">{result.requested_model}</span>
        {result.resolved_model && result.resolved_model !== result.requested_model && (
          <span className="text-slate-500">→ {result.resolved_model}</span>
        )}
        {result.matched_by && <span className="text-xs text-slate-500">({result.matched_by})</span>}
        {result.strategy && <span className="text-xs text-slate-500">· {result.strategy}</span>}
        <span className="text-xs text-slate-500">· up to {result.max_attempts} attempt(s)</span>
      </div>
      {result.error && (
        <p role="alert" className="flex items-start gap-2 text-sm text-red-600">
          <XCircle size={16} className="mt-0.5 shrink-0" />
          {result.error}
        </p>
      )}
      {!result.deterministic && (
        <div className="rounded-lg border border-amber-300 bg-amber-50 p-3 text-sm text-amber-900 dark:border-amber-700 dark:bg-amber-950/40 dark:text-amber-200">
          <p className="flex items-center gap-2 font-medium">
            <Shuffle size={15} /> The result can change between requests
          </p>
        </div>
      )}
      {result.uncertainties.length > 0 && (
        <ul className="space-y-1 text-xs text-slate-600 dark:text-slate-300">
          {result.uncertainties.map((u) => (
            <li key={u.kind + u.message}>
              <span className="font-mono text-amber-700 dark:text-amber-300">[{u.kind}]</span> {u.message}
            </li>
          ))}
        </ul>
      )}
      {result.candidate_combos.length > 0 && (
        <p className="text-xs text-slate-500">
          {result.strategy === 'split' ? 'Split stage combos' : 'Combos the classifier can pick'}: {result.candidate_combos.join(', ')}
        </p>
      )}
      <ol className="space-y-2">
        {ordered.map((t, i) => (
          <li
            key={`${t.provider}/${t.model}/${i}`}
            className="flex items-start gap-3 rounded-lg border border-slate-200 p-3 dark:border-slate-700"
          >
            <span className="w-6 shrink-0 pt-0.5 text-right font-mono text-xs text-slate-500">
              {t.order ?? '–'}
            </span>
            {t.eligible ? (
              t.within_attempt_budget ? (
                <CheckCircle2 size={17} className="shrink-0 text-emerald-600" />
              ) : (
                <CircleAlert size={17} className="shrink-0 text-amber-600" />
              )
            ) : (
              <XCircle size={17} className="shrink-0 text-red-600" />
            )}
            <div className="min-w-0 text-sm">
              <div className="font-medium">
                <span className="font-mono">
                  {t.combo ? `Combo ${t.combo}` : `${t.provider}/${t.model}`}
                </span>
                <span className="ml-2 text-xs text-slate-500">
                  priority {t.priority} · weight {t.weight}
                </span>
              </div>
              {t.reasons.map((r) => (
                <div key={r.code} className="text-xs text-red-600">
                  Excluded: {r.message} <span className="font-mono">({r.code})</span>
                </div>
              ))}
              {t.notes.map((n) => (
                <div key={n} className="text-xs text-slate-500">
                  {n}
                </div>
              ))}
            </div>
          </li>
        ))}
      </ol>
    </div>
  );
}
