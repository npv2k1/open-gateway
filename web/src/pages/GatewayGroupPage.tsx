import { useEffect, useMemo, useState } from 'react';
import { Badge } from '../components/Badges';
import { api } from '../lib/api';
import { defaultVirtualGroup, ensureDefaultGatewayGroup, ADMIN_DISABLED_MESSAGE, GATEWAY_KIND_META, gatewayIcon, isDefaultGatewayKindId } from '../lib/gatewayMeta';
import { buildCaptureDetailHref, buildGatewayHref, GATEWAY_TABS, isModifiedEvent, type GatewayTab } from '../lib/router';
import { CapturesPage } from './CapturesPage';
import { PlaygroundPage } from './PlaygroundPage';
import { type GatewayConfig, type GatewayGroupConfig, type NativeToolCapabilities, type TargetHealthSnapshot, type UiStatus } from '../types';
import { GroupCombosTab } from './gateway-group/GroupCombosTab';
import { GroupLogsTab } from './gateway-group/GroupLogsTab';
import { GroupOverviewTab } from './gateway-group/GroupOverviewTab';
import { GroupProvidersTab } from './gateway-group/GroupProvidersTab';
import { effectiveGroupPath } from './gateway-group/helpers';

export function GatewayGroupPage({
  gatewayId,
  activeTab,
  draft,
  status,
  dirty = false,
  query,
  healthSnapshots,
  onSelectGateway,
  onSelectTab,
  onEditIdChange,
  onChangeDraft,
  onOpenAutoLogs,
  onOpenCapture,
  onToast,
}: {
  gatewayId?: string;
  activeTab: GatewayTab;
  draft: GatewayConfig | null;
  status: UiStatus | null;
  dirty?: boolean;
  query: Record<string, string>;
  healthSnapshots: TargetHealthSnapshot[];
  onSelectGateway: (id: string, tab?: GatewayTab) => void;
  onSelectTab: (tab: GatewayTab) => void;
  onEditIdChange: (id: string | null) => void;
  onChangeDraft: (updater: (d: GatewayConfig) => void) => void;
  onOpenAutoLogs?: () => void;
  onOpenCapture?: (id: string) => void;
  onToast: (msg: string) => void;
}) {
  const gatewayIds = useMemo(() => Object.keys(draft?.gateways || {}), [draft?.gateways]);
  const [nativeTools, setNativeTools] = useState<NativeToolCapabilities>();
  useEffect(() => {
    api.getNativeToolCapabilities().then(setNativeTools).catch(() => undefined);
  }, []);

  useEffect(() => {
    if (!gatewayId && gatewayIds.length > 0) {
      onSelectGateway(gatewayIds[0], activeTab);
    }
  }, [gatewayId, gatewayIds, activeTab, onSelectGateway]);

  if (!draft) {
    return (
      <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-sm text-slate-500">
        {ADMIN_DISABLED_MESSAGE}
      </div>
    );
  }

  const activeGatewayId = gatewayId || gatewayIds[0] || 'llm';
  const storedGroup = draft.gateways?.[activeGatewayId];
  const virtualKind = isDefaultGatewayKindId(activeGatewayId) ? activeGatewayId : null;
  const hasExistingDefaultForVirtual = virtualKind
    ? Object.values(draft.gateways || {}).some((g) => g.kind === virtualKind && g.default)
    : false;
  const group: GatewayGroupConfig | undefined =
    storedGroup || (virtualKind ? defaultVirtualGroup(virtualKind, hasExistingDefaultForVirtual) : undefined);
  const isVirtualUnconfigured = !storedGroup && !!group;

  if (!group) {
    return (
      <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center space-y-2">
        <div className="text-sm font-semibold">
          {gatewayId ? `Gateway group "${gatewayId}" not found` : 'No gateway groups configured'}
        </div>
        {gatewayIds.length > 0 && (
          <div className="flex flex-wrap justify-center gap-2 pt-2">
            {gatewayIds.map((id) => (
              <button
                key={id}
                onClick={() => onSelectGateway(id, 'overview')}
                className="px-3 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
              >
                Open {id}
              </button>
            ))}
          </div>
        )}
      </div>
    );
  }

  const resolvedGatewayId = activeGatewayId;
  const meta = GATEWAY_KIND_META[group.kind];
  const Icon = gatewayIcon(group.kind);
  const gwStatus = status?.gateways?.find((g) => g.id === resolvedGatewayId);
  const basePath = effectiveGroupPath(resolvedGatewayId, group);

  const updateGroup = (fn: (g: GatewayGroupConfig) => void) => {
    onChangeDraft((d) => {
      const g = ensureDefaultGatewayGroup(d, resolvedGatewayId, group.kind);
      fn(g);
    });
  };

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <div className="w-10 h-10 rounded-xl bg-[#1155CB]/10 text-[#1155CB] dark:text-blue-400 flex items-center justify-center shrink-0">
            <Icon className="w-5 h-5" />
          </div>
          <div>
            <div className="flex flex-wrap items-center gap-2">
              <h2 className="text-lg font-bold tracking-tight">{resolvedGatewayId}</h2>
              <Badge tone="blue">{meta.shortLabel}</Badge>
              {isVirtualUnconfigured ? (
                <Badge tone="neutral">not set up yet</Badge>
              ) : (
                <Badge tone={group.enabled ? 'emerald' : 'neutral'}>
                  {group.enabled ? 'enabled' : 'disabled'}
                </Badge>
              )}
              {group.default && <Badge tone="purple">default /v1</Badge>}
            </div>
            <p className="text-xs text-slate-500 font-mono">
              {basePath || '/'} · {Object.keys(group.providers).length} provider(s) ·{' '}
              {group.combos.length} combo(s)
            </p>
          </div>
        </div>

        <div className="inline-flex flex-wrap rounded-xl border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] p-1 gap-1 text-xs">
          {GATEWAY_TABS.map((t) => {
            const active = activeTab === t;
            const href = buildGatewayHref(resolvedGatewayId, t);
            return (
              <a
                key={t}
                href={href}
                aria-current={active ? 'page' : undefined}
                onMouseDown={(e) => e.preventDefault()}
                onClick={(e) => {
                  if (isModifiedEvent(e)) return;
                  e.preventDefault();
                  e.currentTarget.blur();
                  onSelectTab(t);
                }}
                className={`px-3 py-1.5 rounded-lg font-medium capitalize focus:outline-none focus-visible:ring-2 focus-visible:ring-[#1155CB]/40 ${
                  active
                    ? 'bg-[#1155CB] text-white shadow-xs'
                    : 'text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-slate-800'
                }`}
              >
                {t}
              </a>
            );
          })}
        </div>
      </div>

      {activeTab === 'overview' && (
        <GroupOverviewTab
          gatewayId={resolvedGatewayId}
          group={group}
          draft={draft}
          basePath={basePath}
          isVirtualUnconfigured={isVirtualUnconfigured}
          requests24h={gwStatus?.requests_24h ?? 0}
          errors24h={gwStatus?.errors_24h ?? 0}
          onSelectTab={onSelectTab}
          onUpdateGroup={updateGroup}
          onDeleteGroup={
            isVirtualUnconfigured
              ? undefined
              : () => {
                  onChangeDraft((d) => {
                    if (d.gateways) delete d.gateways[resolvedGatewayId];
                  });
                  const remaining = gatewayIds.filter((x) => x !== resolvedGatewayId);
                  if (remaining.length > 0) onSelectGateway(remaining[0], 'overview');
                  onToast(`Removed gateway group "${resolvedGatewayId}" from draft.`);
                }
          }
        />
      )}

      {activeTab === 'providers' && (
        <GroupProvidersTab
          nativeTools={nativeTools}
          gatewayId={resolvedGatewayId}
          group={group}
          draft={draft}
          editId={query.edit || null}
          onEditIdChange={onEditIdChange}
          onUpdateGroup={updateGroup}
          onChangeDraft={onChangeDraft}
          onToast={onToast}
        />
      )}

      {activeTab === 'combos' && (
        <GroupCombosTab
          nativeTools={nativeTools}
          gatewayId={resolvedGatewayId}
          group={group}
          draft={draft}
          editId={query.edit || null}
          strategyFilterInit={query.strategy || 'all'}
          healthSnapshots={healthSnapshots}
          onEditIdChange={onEditIdChange}
          onUpdateGroup={updateGroup}
          onTestCombo={() => onSelectGateway(resolvedGatewayId, 'playground')}
          onOpenAutoLogs={onOpenAutoLogs}
          onToast={onToast}
        />
      )}

      {activeTab === 'playground' && (
        <PlaygroundPage
          draft={draft}
          status={status}
          dirty={dirty}
          lockedGatewayId={resolvedGatewayId}
          onNavigateToCombos={() => onSelectGateway(resolvedGatewayId, 'combos')}
          onToast={onToast}
        />
      )}

      {activeTab === 'logs' && (
        <GroupLogsTab gatewayId={resolvedGatewayId} onToast={onToast} />
      )}

      {activeTab === 'captures' && (
        <CapturesPage
          draft={draft}
          gatewayFilter={resolvedGatewayId}
          onOpenCapture={(id) => {
            if (onOpenCapture) {
              onOpenCapture(id);
            } else {
              window.history.pushState(null, '', buildCaptureDetailHref(id));
              window.dispatchEvent(new PopStateEvent('popstate'));
            }
          }}
          onToast={onToast}
        />
      )}
    </div>
  );
}
