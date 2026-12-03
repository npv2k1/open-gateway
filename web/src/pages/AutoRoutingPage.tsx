import { useEffect, useState } from 'react';
import { ArrowRight, GitFork, Play, Plus, RefreshCw, Trash2 } from 'lucide-react';
import { api } from '../lib/api';
import type { AutoRoutingConfig, GatewayConfig, LlmConfig, LlmModelConfig, LlmModelTarget, UsageLogRow } from '../types';

const field = 'mt-1.5 block w-full rounded-md border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900 px-3 py-2 text-sm focus-visible:outline-2 focus-visible:outline-kong-blue';
const button = 'inline-flex items-center justify-center gap-2 rounded-md border border-slate-300 dark:border-slate-700 px-3 py-2 text-sm font-medium hover:bg-slate-50 dark:hover:bg-slate-800 disabled:opacity-50';
const panel = 'rounded-xl border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827]';

type Mode = 'off' | 'shadow' | 'active';

const comboField = { 1: 'strong_combo', 2: 'fast_combo' } as const;

function autoModel(llm?: LlmConfig) {
  return llm?.models.find((model) => model.id === 'auto');
}

function modeOf(llm?: LlmConfig): Mode {
  if (!llm?.auto_routing || !autoModel(llm)?.enabled) return 'off';
  return llm.auto_routing.shadow ? 'shadow' : 'active';
}

function newTarget(priority: 1 | 2, provider: string): LlmModelTarget {
  return {
    provider,
    model: priority === 1 ? 'gemini-3.8-flash' : 'gemini-3.5-flash-lite',
    priority,
    weight: 1,
    input_cost_per_million: 0,
    output_cost_per_million: 0,
    supports_vision: true,
    supports_audio: true,
    enabled: true,
  };
}

function setMode(llm: LlmConfig, mode: Mode, gemini: string) {
  let model = autoModel(llm);
  if (mode === 'off') {
    if (model && llm.auto_routing) model.enabled = false;
    return;
  }
  if (!llm.auto_routing) {
    llm.auto_routing = { decision_provider: gemini, fast_threshold: 0.85, timeout_ms: 750, shadow: false };
  }
  llm.auto_routing.shadow = mode === 'shadow';
  if (!model) {
    model = {
      id: 'auto', aliases: [], enabled: true, strategy: 'priority', targets: [],
      cooldown_seconds: null, max_retries: null, description: null,
    };
    llm.models.push(model);
  }
  model.enabled = true;
  for (const priority of [1, 2] as const) {
    if (!llm.auto_routing[comboField[priority]] && !primary(model, priority)) {
      model.targets.push(newTarget(priority, gemini));
    }
  }
}

function primary(model: LlmModelConfig | undefined, priority: 1 | 2) {
  return model?.targets.find((target) => target.priority === priority && target.enabled)
    ?? model?.targets.find((target) => target.priority === priority);
}

export function AutoRoutingPage({
  draft, activeConfig, onChangeDraft, onOpenModels, onTest,
}: {
  draft: GatewayConfig | null;
  activeConfig: GatewayConfig | null;
  onChangeDraft: (update: (config: GatewayConfig) => void) => void;
  onOpenModels: () => void;
  onTest: () => void;
}) {
  const [logs, setLogs] = useState<{ chat: UsageLogRow[]; decisions: UsageLogRow[] } | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [refresh, setRefresh] = useState(0);

  const activeMode = modeOf(activeConfig?.llm);
  const mode = modeOf(draft?.llm);
  const auto = draft?.llm.auto_routing;
  const custom = auto?.strategy === 'custom_rules';
  const rules = auto?.rules ?? [];
  const model = autoModel(draft?.llm);
  const activeModel = autoModel(activeConfig?.llm);
  const providerEntries = Object.entries(draft?.llm.providers ?? {});
  const gemini = providerEntries.filter(([, provider]) => provider.format === 'gemini');
  const defaultGemini = gemini.find(([, provider]) => provider.enabled)?.[0] ?? '';
  const combos = (draft?.llm.models ?? []).filter((combo) => combo.id !== 'auto' && combo.enabled
    && combo.targets.some((target) => {
      const provider = draft?.llm.providers[target.provider];
      const id = target.model.replace(/^models\//, '');
      return target.enabled && provider?.enabled && provider.format !== 'jev'
        && (provider.format !== 'gemini'
          || (id !== 'gemini-decision-1' && !/^(gemini|text)-embedding/.test(id)));
    }));
  const changed = !!draft && (
    JSON.stringify(auto ?? null) !== JSON.stringify(activeConfig?.llm.auto_routing ?? null)
    || JSON.stringify(model ?? null) !== JSON.stringify(activeModel ?? null)
  );

  useEffect(() => {
    let current = true;
    setLoading(true);
    setError('');
    const modelIds = ['auto', ...(activeModel?.aliases ?? [])].filter((id, index, ids) => ids.indexOf(id) === index);
    Promise.all([
      Promise.all(modelIds.map((id) => api.getUsageLogs({ model: id, limit: 20 }))),
      api.getUsageLogs({ model: 'auto/decision', limit: 50 }),
    ]).then(([chat, decisions]) => {
      if (!current) return;
      const recentChat = chat.flatMap((page) => page.rows).sort((a, b) => b.id - a.id).slice(0, 20);
      setLogs({ chat: recentChat, decisions: decisions.rows });
    }).catch((err: Error) => {
      if (current) setError(err.message);
    }).finally(() => {
      if (current) setLoading(false);
    });
    return () => { current = false; };
  }, [activeModel, refresh]);

  const decisionLogs = new Map(logs?.decisions.map((row) => [row.request_id, row]));
  const hasRecentRequests = !!logs?.chat.length;
  const live = activeMode !== 'off' && activeConfig?.llm.enabled;

  const updateAuto = (update: (config: NonNullable<LlmConfig['auto_routing']>) => void) =>
    onChangeDraft(({ llm }) => { if (llm.auto_routing) update(llm.auto_routing); });

  const updateRules = (update: (rules: NonNullable<AutoRoutingConfig['rules']>) => void) =>
    updateAuto((config) => update(config.rules ??= []));

  function changeStrategy(strategy: NonNullable<AutoRoutingConfig['strategy']>) {
    onChangeDraft(({ llm }) => {
      const config = llm.auto_routing;
      if (!config) return;
      config.strategy = strategy;
      const model = autoModel(llm);
      if (strategy === 'difficulty' && model && !config.fast_combo && !primary(model, 2)) {
        model.targets.push(newTarget(2, defaultGemini || config.decision_provider));
      }
    });
  }

  function changeTarget(priority: 1 | 2, change: Partial<LlmModelTarget>) {
    onChangeDraft(({ llm }) => {
      const target = primary(autoModel(llm), priority);
      if (!target) return;
      Object.assign(target, change, { input_cost_per_million: 0, output_cost_per_million: 0 });
      if (change.provider) {
        target.supports_vision = llm.providers[change.provider]?.format === 'gemini';
        target.supports_audio = target.supports_vision;
      }
    });
  }

  function changeCombo(priority: 1 | 2, id: string) {
    onChangeDraft(({ llm }) => {
      if (!llm.auto_routing) return;
      const key: keyof Pick<AutoRoutingConfig, 'fast_combo' | 'strong_combo'> = comboField[priority];
      if (id) {
        llm.auto_routing[key] = id;
      } else {
        delete llm.auto_routing[key];
        const model = autoModel(llm);
        if (model && !primary(model, priority)) {
          model.targets.push(newTarget(priority, defaultGemini || llm.auto_routing.decision_provider));
        }
      }
    });
  }

  return (
    <div className="space-y-5">
      <header className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-xl font-semibold tracking-tight">Auto Routing</h1>
          <p className="mt-1 text-sm text-slate-500 dark:text-slate-400">
            Set the policy that routes chat requests to models or combos.
          </p>
        </div>
        <button type="button" className={button} onClick={onTest} disabled={!live}>
          <Play className="size-4" /> Open in Playground
        </button>
      </header>

      <section className={`${panel} overflow-hidden`} aria-label="Routing policy">
        <div className="flex flex-wrap items-center gap-3 bg-kong-navy px-5 py-3.5 text-white">
          <code className="rounded border border-slate-600 bg-white/5 px-2 py-1 text-sm">auto</code>
          <ArrowRight className="size-4 text-slate-400" aria-hidden />
          <span className="inline-flex items-center gap-2 text-sm font-medium">
            <GitFork className="size-4 text-sky-300" aria-hidden /> Gemini Decision 1
          </span>
          <ArrowRight className="size-4 text-slate-400" aria-hidden />
          <span className="text-sm">{custom ? 'Matching rule or default' : 'Fast or Strong'}</span>
          {activeConfig && (
            <span className="ml-auto rounded bg-white/10 px-2.5 py-1 text-xs text-slate-100">
              Live: {live ? activeMode === 'shadow' ? 'Shadow' : 'Active' : 'Off'}
            </span>
          )}
        </div>

        {!draft ? (
          <p className="p-5 text-sm text-slate-500 dark:text-slate-400">Connect to the Admin API to edit the routing policy.</p>
        ) : (
          <div className="space-y-5 p-5">
            <div className="grid gap-4 sm:grid-cols-2 xl:grid-cols-5">
              <label className="text-sm font-medium">Mode
                <select className={field} value={mode} onChange={(event) => {
                  const selected = event.target.value as Mode;
                  onChangeDraft(({ llm }) => setMode(llm, selected, defaultGemini || auto?.decision_provider || gemini[0]?.[0] || ''));
                }}>
                  <option value="off">Off</option>
                  <option value="shadow" disabled={!defaultGemini && !auto}>Shadow</option>
                  <option value="active" disabled={!defaultGemini && !auto}>Active</option>
                </select>
              </label>
              {auto && <>
                <label className="text-sm font-medium">Strategy
                  <select className={field} value={auto.strategy ?? 'difficulty'}
                    onChange={(event) => changeStrategy(event.target.value as NonNullable<AutoRoutingConfig['strategy']>)}>
                    <option value="difficulty">Difficulty</option>
                    <option value="custom_rules">Custom rules</option>
                  </select>
                </label>
                <label className="text-sm font-medium">Gemini provider
                  <select className={field} value={auto.decision_provider} onChange={(event) => {
                    const value = event.target.value;
                    updateAuto((config) => { config.decision_provider = value; });
                  }}>
                    {!gemini.some(([name]) => name === auto.decision_provider) && <option value={auto.decision_provider}>Unavailable</option>}
                    {gemini.map(([name, provider]) => <option key={name} value={name}>{name}{provider.enabled ? '' : ' (disabled)'}</option>)}
                  </select>
                </label>
                <label className="text-sm font-medium">
                  {custom ? 'Match threshold' : 'Fast threshold'} <span className="ml-1 tabular-nums text-kong-blue dark:text-sky-300">{Math.round(auto.fast_threshold * 100)}%</span>
                  <input type="range" min={50} max={100} step={1} className="mt-3 block w-full accent-kong-blue"
                    value={auto.fast_threshold * 100} onChange={(event) => {
                      const threshold = event.target.valueAsNumber / 100;
                      updateAuto((config) => { config.fast_threshold = threshold; });
                    }} />
                </label>
                <label className="text-sm font-medium">Classifier timeout (ms)
                  <input type="number" className={field} min={1} max={10000} step={1} value={auto.timeout_ms || ''} onChange={(event) => {
                    const timeout = Number(event.target.value);
                    updateAuto((config) => { config.timeout_ms = timeout; });
                  }} />
                </label>
              </>}
            </div>
            {!defaultGemini && <p className="text-sm text-amber-700 dark:text-amber-300">Enable a Gemini provider in LLM Providers before testing the classifier.</p>}
            {mode === 'shadow' && <p className="text-sm text-slate-500 dark:text-slate-400">Shadow classifies requests and serves the {custom ? 'default route' : 'strong route'}.</p>}

            {custom && (
              <section className="space-y-3 border-t border-slate-200 pt-4 dark:border-slate-800" aria-label="Custom routing rules">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <h2 className="text-sm font-semibold">Routing rules</h2>
                  <button type="button" className={button} disabled={!combos.length || rules.length === 20}
                    onClick={() => updateRules((items) => items.push({ condition: '', combo: '' }))}>
                    <Plus className="size-4" /> Add rule
                  </button>
                </div>
                {!rules.length && <p className="text-sm text-slate-500 dark:text-slate-400">
                  {combos.length ? 'Add a condition and choose the combo that should handle it.' : 'Create a chat combo in Models & Combos to add rules.'}
                </p>}
                {rules.map((rule, index) => (
                  <div key={index} className="grid items-start gap-3 rounded-md border border-slate-200 p-3 dark:border-slate-800 md:grid-cols-[minmax(0,2fr)_minmax(0,1fr)_auto]">
                    <label className="text-xs font-medium">Rule {index + 1} condition
                      <textarea rows={2} maxLength={1024} className={field} value={rule.condition} placeholder="The user asks to translate text"
                        onChange={(event) => {
                          const condition = event.target.value;
                          updateRules((items) => { items[index].condition = condition; });
                        }} />
                    </label>
                    <label className="text-xs font-medium">Destination combo
                      <select className={field} value={rule.combo} onChange={(event) => {
                        const combo = event.target.value;
                        updateRules((items) => { items[index].combo = combo; });
                      }}>
                        <option value="">Select combo</option>
                        {rule.combo && !combos.some((combo) => combo.id === rule.combo) && <option value={rule.combo}>{rule.combo} (unavailable)</option>}
                        {combos.map((combo) => <option key={combo.id} value={combo.id}>{combo.id}</option>)}
                      </select>
                    </label>
                    <button type="button" className={`${button} md:mt-5`} aria-label={`Remove rule ${index + 1}`}
                      onClick={() => updateRules((items) => items.splice(index, 1))}>
                      <Trash2 className="size-4" aria-hidden />
                    </button>
                  </div>
                ))}
              </section>
            )}

            {auto && model && (
              <div className="grid gap-4 border-t border-slate-200 pt-4 dark:border-slate-800 xl:grid-cols-2">
                {(custom ? [1] as const : [2, 1] as const).map((priority) => {
                  const target = primary(model, priority);
                  const title = custom ? 'Default' : priority === 2 ? 'Fast' : 'Strong';
                  const comboId = auto[comboField[priority]] ?? '';
                  const selectedCombo = combos.find((combo) => combo.id === comboId);
                  return (
                    <fieldset key={priority} className={priority === 2 ? 'border-l-2 border-sky-500 pl-3' : 'border-l-2 border-violet-500 pl-3'}>
                      <legend className="px-1 text-sm font-semibold">{title}</legend>
                      <label className="block text-xs text-slate-600 dark:text-slate-300">{title} route
                        <select className={field} value={comboId} onChange={(event) => changeCombo(priority, event.target.value)}>
                          <option value="">Direct targets</option>
                          {comboId && !selectedCombo && <option value={comboId}>{comboId} (unavailable)</option>}
                          <optgroup label="Saved combos">
                            {combos.map((combo) => <option key={combo.id} value={combo.id}>{combo.id}</option>)}
                          </optgroup>
                        </select>
                      </label>
                      {comboId ? (
                        <p className="mt-2 text-xs text-slate-500 dark:text-slate-400">
                          {selectedCombo ? `${selectedCombo.strategy.replaceAll('_', ' ')} routing with the combo’s own targets and fallback rules.` : 'Enable this combo or select another route.'}
                        </p>
                      ) : target ? (
                      <div className="mt-3 grid gap-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,2fr)]">
                        <label className="text-xs text-slate-600 dark:text-slate-300">{title} provider
                          <select className={field} value={target.provider} onChange={(event) => changeTarget(priority, { provider: event.target.value })}>
                            {providerEntries.filter(([name, provider]) => provider.format !== 'jev' || name === target.provider).map(([name]) =>
                              <option key={name} value={name}>{name}</option>)}
                          </select>
                        </label>
                        <label className="text-xs text-slate-600 dark:text-slate-300">{title} model ID
                          <input className={`${field} font-mono`} value={target.model}
                            onChange={(event) => changeTarget(priority, { model: event.target.value })} />
                        </label>
                      </div>
                      ) : <p className="mt-2 text-xs text-amber-700 dark:text-amber-300">Add a direct target in Models &amp; Combos.</p>}
                    </fieldset>
                  );
                })}
              </div>
            )}
            {auto && (
              <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-slate-500 dark:text-slate-400">
                <span>Editing a direct target resets its pricing. Manage combo targets and prices in Models &amp; Combos.</span>
                <button type="button" onClick={onOpenModels} className="font-medium text-kong-blue hover:underline dark:text-sky-300">Models &amp; Combos</button>
              </div>
            )}
            {changed && <p role="status" className="text-sm font-medium text-kong-blue dark:text-sky-300">Draft updated. Use Review changes to apply it.</p>}
          </div>
        )}
      </section>

      <section className={panel} aria-labelledby="auto-activity">
        <div className="flex items-center justify-between gap-3 border-b border-slate-200 px-5 py-3.5 dark:border-slate-800">
          <h2 id="auto-activity" className="text-sm font-semibold">Recent auto requests</h2>
          <button type="button" className={button} disabled={loading} onClick={() => setRefresh((value) => value + 1)}>
            <RefreshCw className="size-3.5" /> Refresh
          </button>
        </div>
        {error && <p role="alert" className="px-5 py-3 text-sm text-red-700 dark:text-red-300">Could not load routing activity. {error}</p>}
        {!error && !hasRecentRequests && (
          <p className="p-5 text-sm text-slate-500 dark:text-slate-400">
            {loading ? 'Loading routing activity…' : 'Send a request to auto in Playground to see its model and latency here.'}
          </p>
        )}
        {hasRecentRequests && (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-sm">
              <thead className="bg-slate-50 text-xs text-slate-600 dark:bg-slate-900/70 dark:text-slate-300">
                <tr>
                  {['Time', 'Served by', 'HTTP', 'Classifier', 'TTFT', 'Total'].map((name) =>
                    <th key={name} scope="col" className="whitespace-nowrap px-5 py-2.5 font-medium">{name}</th>)}
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                {logs?.chat.map((row) => {
                  const decision = decisionLogs.get(`${row.request_id}_decision`);
                  return (
                    <tr key={row.id} title={row.request_id}>
                      <td className="whitespace-nowrap px-5 py-3 text-xs tabular-nums">{new Date(row.timestamp).toLocaleString()}</td>
                      <td className="whitespace-nowrap px-5 py-3 font-mono text-xs">{[row.resolved_provider, row.resolved_model].filter(Boolean).join('/') || '—'}</td>
                      <td className={`px-5 py-3 tabular-nums ${row.status_code >= 400 ? 'text-red-600 dark:text-red-300' : ''}`}>{row.status_code}</td>
                      <td className="whitespace-nowrap px-5 py-3 text-xs tabular-nums">
                        {decision ? `${Math.round(decision.latency_ms)} ms / $${decision.cost_usd.toFixed(6)}` : '—'}
                      </td>
                      <td className="whitespace-nowrap px-5 py-3 text-xs tabular-nums">{row.ttft_ms === null ? '—' : `${Math.round(row.ttft_ms)} ms`}</td>
                      <td className="whitespace-nowrap px-5 py-3 text-xs tabular-nums">{Math.round(row.latency_ms)} ms</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </div>
  );
}
