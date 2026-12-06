import { Activity, Play, Route, Swords } from 'lucide-react';
import { buildHref, isModifiedEvent } from '../lib/router';
import type { GatewayConfig, UiStatus } from '../types';
import { PromptArenaPage } from './PromptArenaPage';
import { PlaygroundPage } from './PlaygroundPage';
import { RequestSimulatorPage } from './RequestSimulatorPage';
import { RoutePreviewPage } from './RoutePreviewPage';

export type TestSubTab = 'chat' | 'simulate' | 'route-preview' | 'arena';

const TEST_TABS: {
  id: TestSubTab;
  label: string;
  icon: typeof Play;
}[] = [
  { id: 'chat', label: 'Playground', icon: Play },
  { id: 'simulate', label: 'Request Simulator', icon: Activity },
  { id: 'route-preview', label: 'Routing Preview', icon: Route },
  { id: 'arena', label: 'Arena', icon: Swords },
];

function parseTestSubTab(raw?: string): TestSubTab {
  if (raw === 'simulate' || raw === 'route-preview' || raw === 'arena') return raw;
  return 'chat';
}

export function TestHubPage({
  draft,
  status,
  dirty,
  query,
  onUpdateQuery,
  onToast,
}: {
  draft: GatewayConfig | null;
  status: UiStatus | null;
  dirty: boolean;
  query: Record<string, string>;
  onUpdateQuery: (
    patch: Record<string, string | null | undefined>,
    opts?: { replace?: boolean },
  ) => void;
  onToast: (msg: string) => void;
}) {
  const activeSubTab = parseTestSubTab(query.tab);

  const tabHref = (id: TestSubTab) =>
    buildHref(
      'playground',
      id === 'chat'
        ? {
            tab: 'chat',
            mode: query.mode || null,
            combo: query.combo || null,
            provider: query.provider || null,
            model: query.model || null,
          }
        : { tab: id },
    );

  const switchSubTab = (id: TestSubTab) => {
    if (id === 'chat') {
      onUpdateQuery({ tab: 'chat' }, { replace: false });
    } else {
      onUpdateQuery(
        { tab: id, mode: null, combo: null, provider: null, model: null, verify: null },
        { replace: false },
      );
    }
  };

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-slate-200 dark:border-slate-800 pb-3">
        <div className="inline-flex flex-wrap rounded-xl border border-slate-200 dark:border-slate-800 bg-white dark:bg-[#111827] p-1 gap-1 text-xs">
          {TEST_TABS.map((item) => {
            const Icon = item.icon;
            const active = activeSubTab === item.id;
            return (
              <a
                key={item.id}
                href={tabHref(item.id)}
                aria-current={active ? 'page' : undefined}
                onClick={(e) => {
                  if (isModifiedEvent(e)) return;
                  e.preventDefault();
                  switchSubTab(item.id);
                }}
                className={`inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg font-medium transition-colors ${
                  active
                    ? 'bg-[#1155CB] text-white shadow-xs'
                    : 'text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-slate-800'
                }`}
              >
                <Icon className="w-3.5 h-3.5" />
                {item.label}
              </a>
            );
          })}
        </div>
      </div>

      {activeSubTab === 'chat' && (
        <PlaygroundPage
          draft={draft}
          status={status}
          dirty={dirty}
          query={query}
          onUpdateQuery={onUpdateQuery}
          onToast={onToast}
        />
      )}
      {activeSubTab === 'arena' && <PromptArenaPage draft={draft} dirty={dirty} onToast={onToast} />}
      {activeSubTab === 'simulate' && <RequestSimulatorPage />}
      {activeSubTab === 'route-preview' && (
        <RoutePreviewPage
          adminPath={status?.endpoints.admin.enabled ? status.endpoints.admin.path : null}
          draft={draft}
          dirty={dirty}
        />
      )}
    </div>
  );
}
