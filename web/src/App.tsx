import { lazy, Suspense, useEffect, useState } from 'react';
import { Modal } from './components/Drawer';
import { PageErrorBoundary } from './components/ErrorBoundary';
import { Layout } from './components/Layout';
import { ApiAuthError, api, LS_HEADER, LS_TOKEN } from './lib/api';
import { useRouter } from './lib/router';
import { OverviewPage } from './pages/OverviewPage';
import { Providers } from './shared/Providers';
import { ErrorState, Skeleton } from './shared/ui/Feedback';
import { useQuery } from '@tanstack/react-query';
import { gatewayQueries } from './features/overview/queries';
import { useConfigDraft } from './features/configuration/useConfigDraft';
import { toast } from 'sonner';

const AddGatewayModal = lazy(() =>
  import('./components/AddGatewayModal').then((m) => ({ default: m.AddGatewayModal })),
);
const SandboxProvidersPage = lazy(() =>
  import('./pages/SandboxProvidersPage').then((m) => ({ default: m.SandboxProvidersPage })),
);
const SandboxPlayground = lazy(() =>
  import('./components/SandboxPlayground').then((m) => ({ default: m.SandboxPlayground })),
);
const SandboxesPage = lazy(() =>
  import('./pages/SandboxesPage').then((m) => ({ default: m.SandboxesPage })),
);
const ResponseCachePage = lazy(() =>
  import('./pages/ResponseCachePage').then((m) => ({ default: m.ResponseCachePage })),
);
const ComboSloPage = lazy(() =>
  import('./pages/ComboSloPage').then((m) => ({ default: m.ComboSloPage })),
);
const ComputeHostsPage = lazy(() => import('./pages/ComputeHostsPage'));
const DoctorPage = lazy(() =>
  import('./pages/DoctorPage').then((m) => ({ default: m.DoctorPage })),
);
const CostForecastPage = lazy(() =>
  import('./pages/CostForecastPage').then((m) => ({ default: m.CostForecastPage })),
);
const LiveFlowChart = lazy(() =>
  import('./components/LiveFlowChart').then((m) => ({ default: m.LiveFlowChart })),
);
const FlowLogsPage = lazy(() =>
  import('./pages/FlowLogsPage').then((m) => ({ default: m.FlowLogsPage })),
);
const FlowGraphPage = lazy(() =>
  import('./pages/FlowGraphPage').then((m) => ({ default: m.FlowGraphPage })),
);
const GatewayGroupPage = lazy(() =>
  import('./pages/GatewayGroupPage').then((m) => ({ default: m.GatewayGroupPage })),
);
const KeyPoolsPage = lazy(() =>
  import('./pages/KeyPoolsPage').then((m) => ({ default: m.KeyPoolsPage })),
);
const McpGatewayPage = lazy(() =>
  import('./pages/McpGatewayPage').then((m) => ({ default: m.McpGatewayPage })),
);
const CapturesPage = lazy(() =>
  import('./pages/CapturesPage').then((m) => ({ default: m.CapturesPage })),
);
const CaptureDetailPage = lazy(() =>
  import('./pages/CaptureDetailPage').then((m) => ({ default: m.CaptureDetailPage })),
);
const RawConfigPage = lazy(() =>
  import('./pages/RawConfigPage').then((m) => ({ default: m.RawConfigPage })),
);
const AlertsPage = lazy(() =>
  import('./pages/AlertsPage').then((m) => ({ default: m.AlertsPage })),
);
const AgentsPage = lazy(() =>
  import('./pages/AgentsPage').then((m) => ({ default: m.AgentsPage })),
);
const OAuthPoolsPage = lazy(() =>
  import('./pages/OAuthPoolsPage').then((m) => ({ default: m.OAuthPoolsPage })),
);
const OAuthPoolDetailPage = lazy(() =>
  import('./pages/OAuthPoolDetailPage').then((m) => ({ default: m.OAuthPoolDetailPage })),
);
const TestHubPage = lazy(() =>
  import('./pages/TestHubPage').then((m) => ({ default: m.TestHubPage })),
);
const PluginsPage = lazy(() =>
  import('./pages/PluginsPage').then((m) => ({ default: m.PluginsPage })),
);
const RoutesPage = lazy(() =>
  import('./pages/RoutesPage').then((m) => ({ default: m.RoutesPage })),
);
const ConfigHistoryPage = lazy(() =>
  import('./pages/ConfigHistoryPage').then((m) => ({ default: m.ConfigHistoryPage })),
);
const SecretsPage = lazy(() =>
  import('./pages/SecretsPage').then((m) => ({ default: m.SecretsPage })),
);
const SettingsPage = lazy(() =>
  import('./pages/SettingsPage').then((m) => ({ default: m.SettingsPage })),
);
const UsageLogsPage = lazy(() =>
  import('./pages/UsageLogsPage').then((m) => ({ default: m.UsageLogsPage })),
);
const VirtualKeysPage = lazy(() =>
  import('./pages/VirtualKeysPage').then((m) => ({ default: m.VirtualKeysPage })),
);

function showToast(message: string) {
  toast(message);
}

export function App() {
  const [session, setSession] = useState(0);
  const [darkMode, setDarkMode] = useState(
    () => localStorage.getItem('open-gateway.theme') === 'dark',
  );

  useEffect(() => {
    document.documentElement.classList.toggle('dark', darkMode);
    localStorage.setItem('open-gateway.theme', darkMode ? 'dark' : 'light');
  }, [darkMode]);

  return (
    <Providers key={session} darkMode={darkMode}>
      <Dashboard
        darkMode={darkMode}
        toggleDark={() => setDarkMode((d) => !d)}
        resetSession={() => setSession((n) => n + 1)}
      />
    </Providers>
  );
}

function Dashboard({
  darkMode,
  toggleDark,
  resetSession,
}: {
  darkMode: boolean;
  toggleDark: () => void;
  resetSession: () => void;
}) {
  const { route, navigate, navigateGateway, updateQuery, openEdit, closeEdit } = useRouter();
  const [addGatewayOpen, setAddGatewayOpen] = useState(false);
  const statusQuery = useQuery(gatewayQueries.status);
  const healthQuery = useQuery({
    ...gatewayQueries.health,
    enabled: ['overview', 'gateway', 'flow-graph'].includes(route.tab),
  });
  const status = statusQuery.data ?? null;
  const healthSnapshots = healthQuery.data ?? [];
  const admin = status?.endpoints.admin;
  const {
    draft,
    setDraft,
    updateDraft,
    dirty,
    saving,
    saveDraft,
    reviewOpen,
    setReviewOpen,
    reviewError,
    conflict,
    applyCaptureConfig,
    discard,
    configError,
    retryConfig,
  } = useConfigDraft(admin?.enabled ? admin.path : undefined, showToast);
  const waitingForConfig =
    !draft &&
    admin?.enabled !== false &&
    ['gateway', 'mcp', 'key-pools', 'oauth-pools', 'settings', 'raw'].includes(route.tab);
  const tab = waitingForConfig ? null : route.tab;
  const [reportedAuthError, setAuthError] = useState(false);
  const authError =
    reportedAuthError ||
    [statusQuery.error, healthQuery.error, configError].some((e) => e instanceof ApiAuthError);
  useEffect(() => {
    setAuthError(false);
  }, [route.tab]);
  const [tokenOpen, setTokenOpen] = useState(false);
  const [tokHeader, setTokHeader] = useState(
    () => localStorage.getItem(LS_HEADER) || 'Authorization',
  );
  const [tokValue, setTokValue] = useState(() => localStorage.getItem(LS_TOKEN) || '');
  const [passwordSignIn, setPasswordSignIn] = useState(false);
  const [pin, setPin] = useState('');
  const [pinError, setPinError] = useState('');
  const [signingIn, setSigningIn] = useState(false);
  useEffect(() => {
    if (!tokenOpen) return;
    setPin('');
    setPinError('');
    api
      .authInfo()
      .then((info) => setPasswordSignIn(info.password_enabled))
      .catch(() => setPasswordSignIn(false));
  }, [tokenOpen]);

  const handleEditIdChange = (id: string | null) => {
    if (id) {
      openEdit(id);
    } else {
      closeEdit();
    }
  };

  const handleResetCooldown = async (provider?: string, model?: string) => {
    try {
      await api.resetCooldown(provider, model);
      showToast('Cooldown reset.');
      void healthQuery.refetch();
    } catch (e) {
      showToast('Failed to reset cooldown: ' + (e as Error).message);
    }
  };

  const allowTokenChange = () =>
    !saving &&
    (!dirty ||
      window.confirm('Changing the token will discard unsaved configuration changes. Continue?'));
  const saveToken = () => {
    if (!allowTokenChange()) return;
    if (tokValue.trim()) {
      localStorage.setItem(LS_HEADER, tokHeader.trim() || 'Authorization');
      localStorage.setItem(LS_TOKEN, tokValue.trim());
    } else {
      localStorage.removeItem(LS_TOKEN);
    }
    setTokenOpen(false);
    resetSession();
  };
  const signIn = async () => {
    if (!pin || signingIn || !allowTokenChange()) return;
    setSigningIn(true);
    setPinError('');
    try {
      const session = await api.login(pin);
      localStorage.setItem(LS_HEADER, session.header_name);
      localStorage.setItem(LS_TOKEN, session.token);
      setTokHeader(session.header_name);
      setTokValue(session.token);
      setTokenOpen(false);
      resetSession();
    } catch (e) {
      setPinError((e as Error).message);
    } finally {
      setSigningIn(false);
    }
  };

  return (
    <Layout
      activeTab={route.tab}
      activeGatewayId={route.gatewayId}
      activeGatewayTab={route.gatewayTab}
      onNavigate={navigate}
      onOpenAddGateway={() => setAddGatewayOpen(true)}
      draft={draft}
      status={status}
      authError={authError}
      dirty={dirty}
      saving={saving}
      darkMode={darkMode}
      onToggleDark={toggleDark}
      onOpenToken={() => setTokenOpen(true)}
      onDiscard={discard}
      onSave={() => void saveDraft()}
    >
      <PageErrorBoundary resetKey={`${tab}:${route.gatewayId || ''}:${route.captureId || ''}`}>
        {statusQuery.error && !authError && (
          <ErrorState
            message="Gateway status unavailable."
            onRetry={() => void statusQuery.refetch()}
          />
        )}
        {healthQuery.isEnabled && healthQuery.error && !authError && (
          <ErrorState
            message="Provider health unavailable."
            onRetry={() => void healthQuery.refetch()}
          />
        )}
        {configError && !authError && (
          <ErrorState
            message="Could not load the active configuration."
            onRetry={() => void retryConfig()}
          />
        )}
        {waitingForConfig && !statusQuery.error && !configError && <Skeleton className="h-40" />}
        <Suspense fallback={<Skeleton className="h-40" />}>
          {tab === 'overview' && (
            <OverviewPage
              status={status}
              draft={draft}
              authError={authError}
              onOpenToken={() => setTokenOpen(true)}
              healthSnapshots={healthSnapshots}
              statusUpdatedAt={statusQuery.dataUpdatedAt}
              onNavigate={navigate}
              onChangeDraft={updateDraft}
              onToast={showToast}
              onResetAllCooldowns={() => handleResetCooldown()}
            />
          )}
          {tab === 'gateway' && (
            <GatewayGroupPage
              gatewayId={route.gatewayId}
              activeTab={route.gatewayTab || 'overview'}
              draft={draft}
              status={status}
              dirty={dirty}
              query={route.query}
              healthSnapshots={healthSnapshots}
              onSelectGateway={(id, gTab) =>
                navigateGateway(id, gTab || 'overview', undefined, { replace: !route.gatewayId })
              }
              onSelectTab={(gTab) => route.gatewayId && navigateGateway(route.gatewayId, gTab)}
              onEditIdChange={handleEditIdChange}
              onChangeDraft={updateDraft}
              onOpenAutoLogs={() => navigate('usage', { tab: 'live', event: 'auto_decision' })}
              onOpenCapture={(id) => navigate('captures', undefined, { captureId: id })}
              onToast={showToast}
            />
          )}
          {tab === 'virtual-keys' && <VirtualKeysPage draft={draft} onToast={showToast} />}
          {tab === 'sandbox-providers' && <SandboxProvidersPage />}
          {tab === 'sandboxes' && <SandboxesPage />}
          {tab === 'sandbox-playground' && <SandboxPlayground />}
          {tab === 'playground' && (
            <TestHubPage
              draft={draft}
              status={status}
              dirty={dirty}
              query={route.query}
              onUpdateQuery={updateQuery}
              onToast={showToast}
            />
          )}
          {tab === 'mcp' && (
            <McpGatewayPage
              draft={draft}
              onChangeDraft={updateDraft}
              onOpenOAuthPool={(poolId) =>
                navigate('oauth-pools', undefined, { oauthPoolId: poolId })
              }
              onToast={showToast}
            />
          )}
          {tab === 'usage' && (
            route.query.tab === 'flow'
              ? <FlowLogsPage key={JSON.stringify(route.query)} query={route.query}
                  onFilter={(query) => navigate('usage', query)} onClear={() => navigate('usage')} />
              : <UsageLogsPage query={route.query} onUpdateQuery={updateQuery} onToast={showToast} />
          )}
          {tab === 'live-flow' && <LiveFlowChart onNavigate={navigate} />}
          {tab === 'captures' &&
            (route.captureId ? (
              <CaptureDetailPage
                captureId={route.captureId}
                onBack={() => navigate('captures')}
                onOpenPlayground={(gw) =>
                  draft?.gateways?.[gw] ? navigateGateway(gw, 'playground') : navigate('playground')
                }
                onAuthError={() => setAuthError(true)}
                onToast={showToast}
              />
            ) : (
              <CapturesPage
                draft={draft}
                onOpenCapture={(id) => navigate('captures', undefined, { captureId: id })}
                onApplyCaptureConfig={applyCaptureConfig}
                onAuthError={() => setAuthError(true)}
                onToast={showToast}
              />
            ))}
          {tab === 'response-cache' && <ResponseCachePage onToast={showToast} />}
          {tab === 'compute-hosts' && draft && (
            <ComputeHostsPage draft={draft} update={updateDraft} />
          )}
          {tab === 'doctor' && (
            <DoctorPage draft={draft} onNavigate={navigate} onToast={showToast} />
          )}
          {tab === 'combo-slo' && <ComboSloPage onToast={showToast} />}
          {tab === 'forecast' && (
            <CostForecastPage draft={draft} onChangeDraft={updateDraft} onToast={showToast} />
          )}
          {tab === 'flow-graph' && (
            <FlowGraphPage draft={draft} status={status} healthSnapshots={healthSnapshots} />
          )}
          {tab === 'alerts' && (
            <AlertsPage draft={draft} onChangeDraft={updateDraft} onToast={showToast} />
          )}
          {tab === 'agents' && <AgentsPage onToast={showToast} />}
          {tab === 'plugins' && <PluginsPage draft={draft} onChangeDraft={updateDraft} />}
          {tab === 'routes' && (
            <RoutesPage draft={draft} status={status} onChangeDraft={updateDraft} />
          )}
          {tab === 'key-pools' && (
            <KeyPoolsPage
              draft={draft}
              onChangeDraft={updateDraft}
              onToast={showToast}
              onOpenLogs={(query) => navigate('usage', query)}
            />
          )}
          {tab === 'oauth-pools' &&
            (route.oauthPoolId ? (
              <OAuthPoolDetailPage
                poolId={route.oauthPoolId}
                draft={draft}
                status={status}
                dirty={dirty}
                onChangeDraft={updateDraft}
                onBack={() => navigate('oauth-pools')}
                onNavigate={navigate}
                onToast={showToast}
              />
            ) : (
              <OAuthPoolsPage
                draft={draft}
                status={status}
                onChangeDraft={updateDraft}
                onOpenPool={(poolId) => navigate('oauth-pools', undefined, { oauthPoolId: poolId })}
                onOpenSettings={() => navigate('settings')}
                onToast={showToast}
              />
            ))}
          {tab === 'settings' && (
            <SettingsPage
              draft={draft}
              status={status}
              onChangeDraft={updateDraft}
              onToast={showToast}
              onNavigate={(t) => navigate(t)}
            />
          )}
          {tab === 'config-history' && <ConfigHistoryPage onToast={showToast} />}
          {tab === 'secrets' && <SecretsPage onToast={showToast} />}
          {tab === 'raw' && (
            <RawConfigPage
              draft={draft}
              onReplaceDraft={(next) => setDraft(next)}
              onToast={showToast}
            />
          )}
        </Suspense>
      </PageErrorBoundary>

      <Modal
        open={reviewOpen}
        title="Configuration not saved"
        onClose={() => {
          if (!saving) setReviewOpen(false);
        }}
        footer={
          <>
            <button
              disabled={saving}
              onClick={() => setReviewOpen(false)}
              className="px-3 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700 disabled:opacity-50"
            >
              Back to draft
            </button>
            {conflict && (
              <button
                disabled={saving}
                onClick={() => void saveDraft(true)}
                className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white disabled:opacity-50"
              >
                {saving ? 'Saving…' : 'Save anyway'}
              </button>
            )}
          </>
        }
      >
        <p role="alert" className="whitespace-pre-wrap break-words text-sm text-red-600 dark:text-red-400">
          {reviewError}
        </p>
      </Modal>

      {addGatewayOpen && (
        <Suspense fallback={null}>
          <AddGatewayModal
            open={addGatewayOpen}
            draft={draft}
            onClose={() => setAddGatewayOpen(false)}
            onCreate={(id, group) => {
              updateDraft((d) => {
                if (!d.gateways) d.gateways = {};
                if (group.default) {
                  for (const g of Object.values(d.gateways)) {
                    if (g.kind === group.kind) g.default = false;
                  }
                }
                d.gateways[id] = group;
              });
              navigateGateway(id, 'overview');
              showToast(`Created gateway group "${id}" (${group.kind}) in draft.`);
            }}
          />
        </Suspense>
      )}

      <Modal
        open={tokenOpen}
        title="Master Access Token"
        onClose={() => setTokenOpen(false)}
        footer={
          <>
            <button
              onClick={() => {
                if (!allowTokenChange()) return;
                localStorage.removeItem(LS_TOKEN);
                setTokValue('');
                setTokenOpen(false);
                resetSession();
              }}
              className="px-3 py-1.5 rounded-lg text-xs text-red-600 border border-slate-200 dark:border-slate-700"
            >
              Clear
            </button>
            <button
              onClick={() => setTokenOpen(false)}
              className="px-3 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              onClick={saveToken}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
            >
              Save Token
            </button>
          </>
        }
      >
        <div className="space-y-3 text-xs">
          {passwordSignIn && (
            <form
              className="space-y-2 pb-3 border-b border-slate-200 dark:border-slate-800"
              onSubmit={(e) => {
                e.preventDefault();
                void signIn();
              }}
            >
              <span className="font-medium text-slate-600 dark:text-slate-300">
                Sign in with PIN or password
              </span>
              <div className="flex gap-2">
                <input
                  type="password"
                  autoFocus
                  autoComplete="current-password"
                  value={pin}
                  onChange={(e) => setPin(e.target.value)}
                  className="flex-1 px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
                <button
                  type="submit"
                  disabled={!pin || signingIn}
                  className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white disabled:opacity-50"
                >
                  {signingIn ? 'Signing in…' : 'Sign in'}
                </button>
              </div>
              {pinError && <p className="text-red-600">{pinError}</p>}
              <p className="text-slate-500">Session lasts 30 days in this browser. Or paste a master token below.</p>
            </form>
          )}
          <p className="text-slate-500">
            Stored only in this browser&apos;s <code className="font-mono">localStorage</code> and
            sent on Dashboard API calls.
          </p>
          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">Header Name</span>
            <input
              value={tokHeader}
              onChange={(e) => setTokHeader(e.target.value)}
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">
              Token Value (e.g. Bearer dev-token)
            </span>
            <input
              type="password"
              value={tokValue}
              onChange={(e) => setTokValue(e.target.value)}
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>
      </Modal>
    </Layout>
  );
}

export default App;
