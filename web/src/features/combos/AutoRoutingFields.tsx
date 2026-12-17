import type { Dispatch, SetStateAction } from 'react';
import { Trash2 } from 'lucide-react';
import { buildHref, isModifiedEvent } from '../../lib/router';
import { defaultAutoConfig } from '../../pages/gateway-group/helpers';
import type {
  GatewayConfig,
  GatewayComboConfig,
  GatewayGroupConfig,
  ComboAutoMode,
} from '../../types';

export function AutoRoutingFields({
  form,
  setForm,
  draft,
  decisionGateways,
  nonAutoCombos,
  onOpenAutoLogs,
}: {
  form: GatewayComboConfig;
  setForm: Dispatch<SetStateAction<GatewayComboConfig>>;
  draft: GatewayConfig;
  decisionGateways: [string, GatewayGroupConfig][];
  nonAutoCombos: GatewayComboConfig[];
  onOpenAutoLogs?: () => void;
}) {
  return (
    <div className="p-3 rounded-lg border border-purple-200 dark:border-purple-900/60 bg-purple-50/40 dark:bg-purple-950/20 space-y-3">
      <div className="flex items-center justify-between gap-2">
        <span className="font-semibold text-purple-900 dark:text-purple-200">
          Classifier Auto Routing
        </span>
        <a
          href={buildHref('usage', { tab: 'live', event: 'auto_decision' })}
          onClick={(e) => {
            if (!isModifiedEvent(e) && onOpenAutoLogs) {
              e.preventDefault();

              onOpenAutoLogs();
            }
          }}
          className="text-[11px] font-medium text-[#1155CB] dark:text-blue-400 hover:underline"
        >
          Recent auto requests →
        </a>
      </div>

      {decisionGateways.length === 0 && (
        <p className="text-[11px] text-amber-700 dark:text-amber-300">
          No gateway group with kind &quot;decision&quot; exists yet. Add a Decision gateway group
          from the sidebar first.
        </p>
      )}

      <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
        <label className="block">
          <span className="text-slate-600 dark:text-slate-300">Decision Gateway</span>
          <select
            value={form.auto?.decision_gateway || ''}
            onChange={(e) => {
              const nextGw = e.target.value;
              const gwObj = draft.gateways?.[nextGw];
              const nextCombo = gwObj?.combos[0]?.id || '';
              setForm((f) => ({
                ...f,
                auto: {
                  ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                  decision_gateway: nextGw,
                  decision_combo: nextCombo,
                },
              }));
            }}
            className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          >
            <option value="">— select —</option>
            {decisionGateways.map(([id]) => (
              <option key={id} value={id}>
                {id}
              </option>
            ))}
          </select>
        </label>

        <label className="block">
          <span className="text-slate-600 dark:text-slate-300">Decision Combo</span>
          <select
            value={form.auto?.decision_combo || ''}
            onChange={(e) =>
              setForm((f) => ({
                ...f,
                auto: {
                  ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                  decision_combo: e.target.value,
                },
              }))
            }
            className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          >
            <option value="">— select —</option>
            {(draft.gateways?.[form.auto?.decision_gateway || '']?.combos || []).map((c) => (
              <option key={c.id} value={c.id}>
                {c.id}
              </option>
            ))}
          </select>
        </label>
      </div>

      <div className="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
        <label className="block">
          <span className="text-slate-600 dark:text-slate-300">Mode</span>
          <select
            value={form.auto?.mode || 'difficulty'}
            onChange={(e) =>
              setForm((f) => ({
                ...f,
                auto: {
                  ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                  mode: e.target.value as ComboAutoMode,
                },
              }))
            }
            className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          >
            <option value="difficulty">difficulty</option>
            <option value="rules">rules</option>
          </select>
        </label>

        <label className="block">
          <span className="text-slate-600 dark:text-slate-300">Threshold</span>
          <input
            type="number"
            min={0.5}
            max={1}
            step={0.05}
            value={form.auto?.fast_threshold ?? 0.85}
            onChange={(e) =>
              setForm((f) => ({
                ...f,
                auto: {
                  ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                  fast_threshold: Number(e.target.value) || 0.85,
                },
              }))
            }
            className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>

        <label className="block">
          <span className="text-slate-600 dark:text-slate-300">Timeout (ms)</span>
          <input
            type="number"
            min={1}
            max={10000}
            step={50}
            value={form.auto?.timeout_ms ?? 750}
            onChange={(e) =>
              setForm((f) => ({
                ...f,
                auto: {
                  ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                  timeout_ms: Number(e.target.value) || 750,
                },
              }))
            }
            className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>
      </div>

      {(form.auto?.mode || 'difficulty') === 'difficulty' ? (
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
          <label className="block">
            <span className="text-slate-600 dark:text-slate-300">Fast Combo</span>
            <select
              value={form.auto?.fast_combo || ''}
              onChange={(e) =>
                setForm((f) => ({
                  ...f,
                  auto: {
                    ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                    fast_combo: e.target.value || null,
                  },
                }))
              }
              className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="">— none —</option>
              {nonAutoCombos.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.id}
                </option>
              ))}
            </select>
          </label>
          <label className="block">
            <span className="text-slate-600 dark:text-slate-300">Strong Combo</span>
            <select
              value={form.auto?.strong_combo || ''}
              onChange={(e) =>
                setForm((f) => ({
                  ...f,
                  auto: {
                    ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                    strong_combo: e.target.value || null,
                  },
                }))
              }
              className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="">— none —</option>
              {nonAutoCombos.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.id}
                </option>
              ))}
            </select>
          </label>
        </div>
      ) : (
        <div className="space-y-2">
          <label className="block">
            <span className="text-slate-600 dark:text-slate-300">Default Fallback Combo</span>
            <select
              value={form.auto?.strong_combo || ''}
              onChange={(e) =>
                setForm((f) => ({
                  ...f,
                  auto: {
                    ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                    strong_combo: e.target.value || null,
                  },
                }))
              }
              className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="">— none —</option>
              {nonAutoCombos.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.id}
                </option>
              ))}
            </select>
          </label>

          <div className="flex items-center justify-between">
            <span className="font-medium text-slate-600 dark:text-slate-300">
              Classification Rules ({form.auto?.rules?.length || 0})
            </span>
            <button
              type="button"
              onClick={() =>
                setForm((f) => {
                  const base = f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos);
                  return {
                    ...f,
                    auto: {
                      ...base,
                      rules: [
                        ...(base.rules || []),
                        { condition: '', combo: nonAutoCombos[0]?.id || '' },
                      ],
                    },
                  };
                })
              }
              className="px-2 py-0.5 rounded border border-slate-300 dark:border-slate-700"
            >
              + Add Rule
            </button>
          </div>

          {(form.auto?.rules || []).map((rule, rIdx) => (
            <div
              key={rIdx}
              className="grid grid-cols-1 sm:grid-cols-[minmax(0,1fr)_140px_28px] gap-1.5 items-center"
            >
              <input
                value={rule.condition}
                placeholder="Condition (e.g. Write code or debug)"
                onChange={(e) =>
                  setForm((f) => {
                    const base = f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos);
                    const rules = [...(base.rules || [])];
                    rules[rIdx] = { ...rule, condition: e.target.value };
                    return { ...f, auto: { ...base, rules } };
                  })
                }
                className="px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
              <select
                value={rule.combo}
                onChange={(e) =>
                  setForm((f) => {
                    const base = f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos);
                    const rules = [...(base.rules || [])];
                    rules[rIdx] = { ...rule, combo: e.target.value };
                    return { ...f, auto: { ...base, rules } };
                  })
                }
                className="px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                {nonAutoCombos.map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.id}
                  </option>
                ))}
              </select>
              <button
                type="button"
                onClick={() =>
                  setForm((f) => {
                    const base = f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos);
                    return {
                      ...f,
                      auto: {
                        ...base,
                        rules: (base.rules || []).filter((_, j) => j !== rIdx),
                      },
                    };
                  })
                }
                aria-label={'Remove rule ' + (rIdx + 1)}
                className="p-1 text-red-500"
              >
                <Trash2 className="w-3.5 h-3.5" />
              </button>
            </div>
          ))}
        </div>
      )}

      <label className="inline-flex items-center gap-2">
        <input
          type="checkbox"
          checked={!!form.auto?.shadow}
          onChange={(e) =>
            setForm((f) => ({
              ...f,
              auto: {
                ...(f.auto ?? defaultAutoConfig(decisionGateways, nonAutoCombos)),
                shadow: e.target.checked,
              },
            }))
          }
        />
        <span>Shadow mode (classify &amp; log only, serve default combo)</span>
      </label>
    </div>
  );
}
