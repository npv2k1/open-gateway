import { SandboxProvidersPage } from './pages/SandboxProvidersPage';
import { SandboxPlayground } from './components/SandboxPlayground';
import { SandboxesPage } from './pages/SandboxesPage';
import { useCallback, useEffect, useRef, useState } from 'react';
import { AddGatewayModal } from './components/AddGatewayModal';
import { Modal } from './components/Drawer';
import { PageErrorBoundary } from './components/ErrorBoundary';
import { Layout } from './components/Layout';
import { useLiveLogs } from './hooks/useLiveLogs';
import { ApiAuthError, ConfigConflictError, api, LS_HEADER, LS_TOKEN } from './lib/api';
import { useRouter } from './lib/router';
import { ResponseCachePage } from './pages/ResponseCachePage';
import { ComboSloPage } from './pages/ComboSloPage';
import { DoctorPage } from './pages/DoctorPage';
import { CostForecastPage } from './pages/CostForecastPage';
import { FlowGraphPage } from './pages/FlowGraphPage';
import { GatewayGroupPage } from './pages/GatewayGroupPage';
import { KeyPoolsPage } from './pages/KeyPoolsPage';
import { McpGatewayPage } from './pages/McpGatewayPage';
import { OverviewPage } from './pages/OverviewPage';
import { CapturesPage } from './pages/CapturesPage';
import { CaptureDetailPage } from './pages/CaptureDetailPage';
import { RawConfigPage } from './pages/RawConfigPage';
import { AlertsPage } from './pages/AlertsPage';
import { AgentsPage } from './pages/AgentsPage';
import { OAuthPoolsPage } from './pages/OAuthPoolsPage';
import { OAuthPoolDetailPage } from './pages/OAuthPoolDetailPage';
import { TestHubPage } from './pages/TestHubPage';
import { PluginsPage } from './pages/PluginsPage';
import { RoutesPage } from './pages/RoutesPage';
import { SettingsPage } from './pages/SettingsPage';
import { UsageLogsPage } from './pages/UsageLogsPage';
import { VirtualKeysPage } from './pages/VirtualKeysPage';
import type {
  CaptureConfig,
  ConfigPreview,
  GatewayConfig,
  TargetHealthSnapshot,
  UiStatus,
} from './types';

function clone<T>(v: T): T {
  return JSON.parse(JSON.stringify(v));
}

export function App() {
  const { route, navigate, navigateGateway, updateQuery, openEdit, closeEdit } = useRouter();
  const tab = route.tab;
  const [addGatewayOpen, setAddGatewayOpen] = useState(false);
  const [status, setStatus] = useState<UiStatus | null>(null);
  const [config, setConfig] = useState<GatewayConfig | null>(null);
  const [revision, setRevision] = useState<string | null>(null);
  const [reviewOpen, setReviewOpen] = useState(false);
  const [review, setReview] = useState<{ draft: GatewayConfig; preview: ConfigPreview } | null>(null);
  const [reviewError, setReviewError] = useState('');
  const [conflict, setConflict] = useState(false);
  const [draft, setDraft] = useState<GatewayConfig | null>(null);
  const [healthSnapshots, setHealthSnapshots] = useState<TargetHealthSnapshot[]>([]);
  const [authError, setAuthError] = useState(false);
  const [saving, setSaving] = useState(false);
  const [toast, setToast] = useState<string | null>(null);
  const [darkMode, setDarkMode] = useState(
    () => localStorage.getItem('open-gateway.theme') === 'dark',
  );

  const [tokenOpen, setTokenOpen] = useState(false);
  const [tokHeader, setTokHeader] = useState(
    () => localStorage.getItem(LS_HEADER) || 'Authorization',
  );
  const [tokValue, setTokValue] = useState(() => localStorage.getItem(LS_TOKEN) || '');

  const samplesRef = useRef<{ t: number; total: number }[]>([]);
  const [rpsSeries, setRpsSeries] = useState<number[]>([]);
  const liveOverviewStream = useLiveLogs(
    { event: 'request_finished' },
    !!status && !authError && tab === 'overview',
  );
  const liveConnectedRef = useRef(false);
  liveConnectedRef.current = liveOverviewStream.connected;
  const getLiveRpsRef = useRef(liveOverviewStream.getCurrentRps);
  getLiveRpsRef.current = liveOverviewStream.getCurrentRps;

  const showToast = useCallback((msg: string) => {
    setToast(msg);
    setTimeout(() => setToast((cur) => (cur === msg ? null : cur)), 4000);
  }, []);

  useEffect(() => {
    if (tab !== 'overview' || !liveOverviewStream.connected) return;
    const t = window.setInterval(() => {
      const rps = getLiveRpsRef.current();
      setRpsSeries((prev) => [...prev, rps].slice(-40));
    }, 2000);
    return () => window.clearInterval(t);
  }, [tab, liveOverviewStream.connected]);

  useEffect(() => {
    document.documentElement.classList.toggle('dark', darkMode);
    localStorage.setItem('open-gateway.theme', darkMode ? 'dark' : 'light');
  }, [darkMode]);

  const loadAll = async (loadCfg = false) => {
    try {
      const [st, hs] = await Promise.all([api.getStatus(), api.getLlmHealth()]);
      setStatus(st);
      setHealthSnapshots(hs);
      setAuthError(false);

      const samples = samplesRef.current;
      samples.push({ t: Date.now(), total: st.metrics.total_requests });
      if (samples.length > 40) samples.shift();
      if (!liveConnectedRef.current) {
        const rates: number[] = [];
        for (let i = 1; i < samples.length; i++) {
          const dt = (samples[i].t - samples[i - 1].t) / 1000;
          rates.push(dt > 0 ? Math.max(0, (samples[i].total - samples[i - 1].total) / dt) : 0);
        }
        setRpsSeries(rates);
      }

      if (loadCfg && st.endpoints.admin.enabled) {
        const { config: cfg, revision } = await api.getConfig(st.endpoints.admin.path);
        setConfig(cfg);
        setRevision(revision);
        setDraft(clone(cfg));
      }
    } catch (e) {
      if (e instanceof ApiAuthError) {
        setAuthError(true);
      }
    }
  };

  useEffect(() => {
    loadAll(true);
    const timer = setInterval(() => loadAll(false), 3000);
    return () => clearInterval(timer);
  }, []);

  const dirty = !!(draft && config && JSON.stringify(draft) !== JSON.stringify(config));

  useEffect(() => {
    if (!dirty) return;
    const onBeforeUnload = (e: BeforeUnloadEvent) => {
      e.preventDefault();
      e.returnValue = '';
    };
    window.addEventListener('beforeunload', onBeforeUnload);
    return () => window.removeEventListener('beforeunload', onBeforeUnload);
  }, [dirty]);

  const updateDraft = (updater: (d: GatewayConfig) => void) => {
    setDraft((prev) => {
      if (!prev) return prev;
      const next = clone(prev);
      updater(next);
      return next;
    });
  };

  const handleEditIdChange = (id: string | null) => {
    if (id) {
      openEdit(id);
    } else {
      closeEdit();
    }
  };

  const reportReviewError = (err: unknown) => {
    setReview(null);
    setConflict(err instanceof ConfigConflictError);
    setReviewError(err instanceof ConfigConflictError
      ? 'The active configuration changed. Your draft is preserved. Review its changes against the latest configuration before applying.'
      : err instanceof Error ? err.message : 'Configuration review failed.');
  };

  const previewDraft = async (useLatest = false) => {
    if (!draft || !status?.endpoints.admin.enabled || saving) return;
    setReviewOpen(true);
    setReview(null);
    setReviewError('');
    setConflict(false);
    setSaving(true);
    try {
      const path = status.endpoints.admin.path;
      let base = revision;
      if (useLatest || !base) {
        const latest = await api.getConfig(path);
        if (!latest.revision) throw new Error('The gateway did not return a configuration revision.');
        if (!base && !useLatest && JSON.stringify(latest.config) !== JSON.stringify(config)) {
          throw new ConfigConflictError();
        }
        base = latest.revision;
        setConfig(latest.config);
        setRevision(base);
      }
      const preview = await api.previewConfig(path, draft, base);
      setReview({ draft, preview });
    } catch (err) {
      reportReviewError(err);
    } finally {
      setSaving(false);
    }
  };

  const handleSave = async () => {
    if (!review || draft !== review.draft || !status?.endpoints.admin.enabled || saving) return;
    setSaving(true);
    try {
      const res = await api.saveConfig(status.endpoints.admin.path, review.draft, review.preview.revision);
      setReviewOpen(false);
      setReview(null);
      setRevision(null);
      setConfig(clone(draft));
      if (res.mode === 'listener_restart') {
        showToast('Configuration saved — restarting listener on new host/port…');
        setTimeout(() => loadAll(true), 800);
      } else {
        await loadAll(true);
        showToast(res.message || 'Configuration applied with zero downtime.');
      }
    } catch (e) {
      reportReviewError(e);
    } finally {
      setSaving(false);
    }
  };

  const handleResetCooldown = async (provider?: string, model?: string) => {
    try {
      await api.resetCooldown(provider, model);
      showToast('Cooldown reset.');
      loadAll(false);
    } catch (e) {
      showToast('Failed to reset cooldown: ' + (e as Error).message);
    }
  };

  const applyCaptureConfig = async (nextCapture: CaptureConfig) => {
    if (!status?.endpoints.admin.enabled) {
      throw new Error('Admin config endpoint is disabled');
    }
    const path = status.endpoints.admin.path;
    const latest = await api.getConfig(path);
    if (!latest.revision) {
      throw new Error('The gateway did not return a configuration revision.');
    }
    const updated = clone(latest.config);
    updated.capture = nextCapture;
    const preview = await api.previewConfig(path, updated, latest.revision);
    await api.saveConfig(path, updated, preview.revision);
    setDraft((prev) => (prev ? { ...prev, capture: nextCapture } : prev));
    await loadAll(true);
  };

  const saveToken = () => {
    if (tokValue.trim()) {
      localStorage.setItem(LS_HEADER, tokHeader.trim() || 'Authorization');
      localStorage.setItem(LS_TOKEN, tokValue.trim());
    } else {
      localStorage.removeItem(LS_TOKEN);
    }
    setTokenOpen(false);
    loadAll(true);
  };

  return (
    <Layout
      activeTab={tab}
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
      onToggleDark={() => setDarkMode((d) => !d)}
      onOpenToken={() => setTokenOpen(true)}
      onDiscard={() => config && setDraft(clone(config))}
      onSave={() => previewDraft()}
      toastMessage={toast}
      onClearToast={() => setToast(null)}
    >
      <PageErrorBoundary resetKey={`${tab}:${route.gatewayId || ''}:${route.captureId || ''}`}>
      {tab === 'overview' && (
        <OverviewPage
          status={status}
          draft={draft}
          authError={authError}
          onOpenToken={() => setTokenOpen(true)}
          healthSnapshots={healthSnapshots}
          rpsSeries={rpsSeries}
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
          onSelectGateway={(id, gTab) => navigateGateway(id, gTab || 'overview', undefined, { replace: !route.gatewayId })}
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
          onOpenOAuthPool={(poolId) => navigate('oauth-pools', undefined, { oauthPoolId: poolId })}
          onToast={showToast}
        />
      )}
      {tab === 'usage' && (
        <UsageLogsPage query={route.query} onUpdateQuery={updateQuery} onToast={showToast} />
      )}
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
        />
      )}
      {tab === 'raw' && (
        <RawConfigPage draft={draft} onReplaceDraft={(next) => setDraft(next)} onToast={showToast} />
      )}
      </PageErrorBoundary>

      <Modal
        open={reviewOpen}
        title="Review configuration changes"
        onClose={() => { if (!saving) setReviewOpen(false); }}
        footer={
          <>
            <button disabled={saving} onClick={() => setReviewOpen(false)}
              className="px-3 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700 disabled:opacity-50">
              Back to draft
            </button>
            {conflict ? (
              <button onClick={() => previewDraft(true)}
                className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white">
                Review against latest
              </button>
            ) : (
              <button disabled={saving || !review || review.draft !== draft} onClick={handleSave}
                className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white disabled:opacity-50">
                {saving && review ? 'Applying…' : 'Save & Reload'}
              </button>
            )}
          </>
        }
      >
        <div className="max-h-[60vh] overflow-y-auto space-y-4 text-sm">
          {saving && !review && <p role="status">Validating the draft…</p>}
          {reviewError && <p role="alert" className="whitespace-pre-wrap break-words text-red-600 dark:text-red-400">{reviewError}</p>}
          {review && (
            <>
              <p className="font-medium">Validation passed</p>
              <div>
                <h4 className="font-semibold">Configuration changes</h4>
                {review.preview.changes.length ? (
                  <ul className="mt-1 list-disc pl-5">
                    {review.preview.changes.map(({ action, section, name }, i) => (
                      <li key={i} className="break-words">{section}{name && ` / ${name}`} · {action}</li>
                    ))}
                  </ul>
                ) : <p>No changes.</p>}
              </div>
              <div><h4 className="font-semibold">Impacted routes</h4>
                <p className="break-words">{review.preview.impacted_routes.join(', ') || 'None'}</p></div>
              <div><h4 className="font-semibold">Impacted models</h4>
                <p className="break-words">{review.preview.impacted_models.join(', ') || 'None'}</p></div>
            </>
          )}
        </div>
      </Modal>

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

      <Modal
        open={tokenOpen}
        title="Master Access Token"
        onClose={() => setTokenOpen(false)}
        footer={
          <>
            <button
              onClick={() => {
                localStorage.removeItem(LS_TOKEN);
                setTokValue('');
                setTokenOpen(false);
                loadAll(true);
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
