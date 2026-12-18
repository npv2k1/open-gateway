import { Edit2, Play } from 'lucide-react';
import { Badge, StrategyBadge } from '../../components/Badges';
import type { GatewayComboConfig, TargetHealthSnapshot } from '../../types';
import { RemoveFromDraft } from '../../shared/ui/DraftActions';

export function ComboCard({
  combo: c,
  healthMap,
  onTestCombo,
  onEditIdChange,
  onRemove,
}: {
  combo: GatewayComboConfig;
  healthMap: ReadonlyMap<string, TargetHealthSnapshot>;
  onTestCombo: (id: string) => void;
  onEditIdChange: (id: string) => void;
  onRemove: () => void;
}) {
  return (
    <div className="min-w-0 break-words p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-2.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <span className="font-mono font-semibold text-sm break-all">{c.id}</span>
          <StrategyBadge strategy={c.strategy} />
          <Badge tone={c.enabled ? 'emerald' : 'neutral'}>
            {c.enabled ? 'enabled' : 'disabled'}
          </Badge>
          {(c.aliases || []).map((al) => (
            <Badge key={al} tone="neutral">
              alias: {al}
            </Badge>
          ))}
        </div>
        <div className="flex items-center gap-1">
          <button
            aria-label={'Test combo ' + c.id}
            onClick={() => onTestCombo(c.id)}
            className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-xs"
          >
            <Play className="w-3 h-3" /> Test
          </button>
          <button
            aria-label={'Edit combo ' + c.id}
            onClick={() => onEditIdChange(c.id)}
            className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB] text-xs"
          >
            <Edit2 className="w-3 h-3" /> Edit
          </button>
          <RemoveFromDraft label={'combo “' + c.id + '”'} onRemove={onRemove} />
        </div>
      </div>

      {c.strategy === 'split' && c.split && (
        <p className="text-[11px] text-slate-500">
          {c.split.planner} → {c.split.worker} ({c.split.max_parallel} parallel) →{' '}
          {c.split.merge === 'join' ? 'join' : c.split.aggregator}
        </p>
      )}
      {c.strategy === 'auto' && c.auto && (
        <div className="flex flex-wrap items-center gap-2 text-xs">
          <Badge tone="neutral">
            decision: {c.auto.decision_gateway}/{c.auto.decision_combo}
          </Badge>
          <Badge tone="neutral">mode: {c.auto.mode}</Badge>
          {c.auto.fast_combo && <Badge tone="emerald">fast: {c.auto.fast_combo}</Badge>}
          {c.auto.strong_combo && <Badge tone="blue">strong: {c.auto.strong_combo}</Badge>}
          {c.auto.rules && c.auto.rules.length > 0 && (
            <Badge tone="neutral">{c.auto.rules.length} rule(s)</Badge>
          )}
          {c.auto.shadow && <Badge tone="amber">shadow</Badge>}
        </div>
      )}

      {c.targets.length > 0 && (
        <div className="flex flex-wrap gap-2 text-xs">
          {[...c.targets]
            .sort((a, b) => a.priority - b.priority)
            .map((t, i) => {
              const h = healthMap.get(`${c.id}|${t.provider}|${t.model}`);
              return (
                <div
                  key={`${t.combo ?? `${t.provider}:${t.model}`}:${i}`}
                  className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg border font-mono ${
                    !t.enabled
                      ? 'opacity-50 border-slate-200 dark:border-slate-800'
                      : h && !h.healthy
                        ? 'border-amber-300 bg-amber-50/60 dark:border-amber-800 dark:bg-amber-950/30'
                        : 'border-slate-200 dark:border-slate-700 bg-slate-50 dark:bg-slate-900'
                  }`}
                >
                  <span className="text-slate-400">#{t.priority}</span>
                  {t.combo && <Badge tone="blue">Combo</Badge>}
                  <span>{t.combo ?? `${t.provider}/${t.model}`}</span>
                  {t.enabled && h && !h.healthy && <span>Unhealthy</span>}
                  {!t.enabled && <span className="text-[10px] text-amber-600">off</span>}
                  {t.unit_cost != null && (
                    <span className="text-[10px] text-slate-400">${t.unit_cost}/u</span>
                  )}
                </div>
              );
            })}
        </div>
      )}
    </div>
  );
}
