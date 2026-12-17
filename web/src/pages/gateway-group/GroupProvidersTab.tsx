import { EditorSections } from '../../shared/ui/EditorSections';
import { useEditorGuard } from '../../hooks/useEditorGuard';
import { providerNameTaken } from '../../features/providers/credentials';
import { Button, EmptyState, ErrorState, Input } from '../../shared/ui';
import { ProviderCard } from '../../features/providers/ProviderCard';
import { DraftActions } from '../../shared/ui/DraftActions';
import { useQuery } from '@tanstack/react-query';
import { useCatalog } from '../../features/providers/catalog';
import { NativeToolsPicker } from '../../components/NativeToolsPicker';
import { useEffect, useMemo, useRef, useState } from 'react';
import { Plus, Sparkles, Wifi } from 'lucide-react';
import { Drawer } from '../../components/Drawer';
import { ProviderKeyDiagnostics } from '../../components/ProviderKeyDiagnostics';
import { ProviderSetupWizardModal } from '../../components/ProviderSetupWizardModal';
import { api } from '../../lib/api';
import {
  effectiveUrlFields,
  getMissingUrlFields,
  pickPrimaryTestModel,
  resolveTemplatedBaseUrl,
} from '../../lib/providerWizard';
import { GATEWAY_KIND_META, getPresetsForKind } from '../../lib/gatewayMeta';
import { ProviderCredentials } from '../../features/providers/ProviderCredentials';
import { type CatalogProvider, type DecisionRerankConfig, type GatewayConfig, type GatewayGroupConfig, type GatewayProviderConfig, type GatewayProviderFormat, type NativeToolCapabilities, type ProviderTestResult } from '../../types';

import { type CredMode, DEFAULT_DECISION_RERANK, GEMINI_CLI_BASE_URL, emptyProvider } from './helpers';

export function GroupProvidersTab({
  nativeTools,
  gatewayId,
  group,
  draft,
  editId,
  onEditIdChange,
  onUpdateGroup,
  onChangeDraft,
  onToast,
}: {
  nativeTools?: NativeToolCapabilities;
  gatewayId: string;
  group: GatewayGroupConfig;
  draft: GatewayConfig;
  editId: string | null;
  onEditIdChange: (id: string | null) => void;
  onUpdateGroup: (fn: (g: GatewayGroupConfig) => void) => void;
  onChangeDraft: (fn: (d: GatewayConfig) => void) => void;
  onToast: (msg: string) => void;
}) {
  const [bulkText, setBulkText] = useState('');
  const catalog = useCatalog();

  const [drawerOpen, setDrawerOpen] = useState(false);
  const [wizardOpen, setWizardOpen] = useState(false);
  const [editingKey, setEditingKey] = useState<string | null>(null);
  const [selectedPreset, setSelectedPreset] = useState<CatalogProvider | null>(null);
  const [urlValues, setUrlValues] = useState<Record<string, string>>({});
  const [nameInput, setNameInput] = useState('');
  const [credMode, setCredMode] = useState<CredMode>('single');
  const [form, setForm] = useState<GatewayProviderConfig>(() => emptyProvider(group.kind));
  const [formErr, setFormErr] = useState<string | null>(null);
  const [diagProvider, setDiagProvider] = useState<string | null>(null);
  const [testingConn, setTestingConn] = useState(false);
  const [testConnResult, setTestConnResult] = useState<ProviderTestResult | null>(null);
  const [discovering, setDiscovering] = useState(false);
  const [discoverResult, setDiscoverResult] = useState<{
    source: string;
    models: string[];
    error?: string | null;
  } | null>(null);
  const { requestClose, discardDialog } = useEditorGuard(drawerOpen, { form, nameInput, credMode, urlValues, bulkText });
  const closeEditor = () => requestClose(() => {
    setDrawerOpen(false);
    onEditIdChange(null);
  });
  const appliedRef = useRef<string | null>(null);

  const validFormats = GATEWAY_KIND_META[group.kind].validFormats;
  const kindPresets = useMemo(
    () => getPresetsForKind(catalog, group.kind),
    [catalog, group.kind],
  );
  const decisionGateways = useMemo(
    () => Object.entries(draft.gateways || {}).filter(([, g]) => g.kind === 'decision'),
    [draft.gateways],
  );

  const { data: keyHealth = [], error: healthError, refetch } = useQuery({
    queryKey: ['gateway', 'provider-keys', gatewayId],
    queryFn: ({signal}) => api.getGatewayProviderKeysHealth(gatewayId, signal),
  });

  useEffect(() => {
    if (editId && appliedRef.current !== editId && group.providers[editId]) {
      openEdit(editId);
      appliedRef.current = editId;
    } else if (!editId && appliedRef.current) {
      appliedRef.current = null;
      setDrawerOpen(false);
    }
  }, [editId, group.providers]);

  const applyPresetToForm = (preset: CatalogProvider) => {
    const fmt = preset.format as GatewayProviderFormat;
    if (!editingKey && !nameInput.trim()) {
      setNameInput(preset.id === 'cloudflare-clef' ? 'cloudflare' : preset.id);
    }
    const initUrlValues: Record<string, string> = {};
    for (const f of preset.url_fields ?? []) {
      if (f.default_value) initUrlValues[f.name] = f.default_value;
    }
    setSelectedPreset(preset);
    setUrlValues(initUrlValues);
    const presetHeaders: Record<string, string> = {};
    for (const h of preset.default_headers ?? []) {
      presetHeaders[h.name] = h.value;
    }
    setCredMode('single');
    setForm((f) => ({
      ...f,
      host: undefined,
      base_url: resolveTemplatedBaseUrl(preset.base_url, initUrlValues, preset.url_fields),
      format: validFormats.includes(fmt) ? fmt : validFormats[0],
      account_id:
        fmt === 'cloudflare_clef' ? f.account_id || '${CLOUDFLARE_ACCOUNT_ID}' : f.account_id || null,
      description: f.description || preset.description,
      api_key: f.api_key || (preset.env_var ? `\${${preset.env_var}}` : f.api_key || null),
      auth_header: preset.auth_header ?? null,
      auth_prefix: preset.auth_prefix ?? null,
      api_key_limits: preset.default_key_limits ?? f.api_key_limits,
      headers: Object.keys(presetHeaders).length > 0 ? { ...presetHeaders, ...f.headers } : f.headers,
    }));
    setTestConnResult(null);
    setDiscoverResult(null);
  };

  const openNew = (preset?: CatalogProvider) => {
    setEditingKey(null);
    const p = emptyProvider(group.kind);
    const initUrlValues: Record<string, string> = {};
    if (preset) {
      for (const f of preset.url_fields ?? []) {
        if (f.default_value) initUrlValues[f.name] = f.default_value;
      }
      setSelectedPreset(preset);
      setUrlValues(initUrlValues);
      setNameInput(preset.id === 'cloudflare-clef' ? 'cloudflare' : preset.id);
      p.base_url = resolveTemplatedBaseUrl(preset.base_url, initUrlValues, preset.url_fields);
      const fmt = preset.format as GatewayProviderFormat;
      p.format = validFormats.includes(fmt) ? fmt : validFormats[0];
      p.description = preset.description;
      p.auth_header = preset.auth_header ?? null;
      p.auth_prefix = preset.auth_prefix ?? null;
      if (preset.default_key_limits) p.api_key_limits = { ...preset.default_key_limits };
      if (preset.default_headers?.length) {
        p.headers = Object.fromEntries(preset.default_headers.map((h) => [h.name, h.value]));
      }
      if (fmt === 'cloudflare_clef') p.account_id = '${CLOUDFLARE_ACCOUNT_ID}';
      if (preset.env_var) p.api_key = `\${${preset.env_var}}`;
    } else {
      setSelectedPreset(null);
      setUrlValues({});
      setNameInput('');
    }
    setCredMode('single');
    setForm(p);
    setFormErr(null);
    setTestConnResult(null);
    setDiscoverResult(null);
    setBulkText('');
    setDrawerOpen(true);
  };

  const openEdit = (name: string) => {
    const p = JSON.parse(JSON.stringify(group.providers[name])) as GatewayProviderConfig;
    setEditingKey(name);
    setNameInput(name);
    setSelectedPreset(catalog.find((c) => c.id === name) || null);
    setUrlValues({});
    setCredMode(
      p.oauth_pool
        ? 'oauth'
        : p.api_keys && p.api_keys.length > 0
          ? 'multi'
          : p.api_key_pool
            ? 'pool'
            : 'single',
    );
    setForm(p);
    setFormErr(null);
    setTestConnResult(null);
    setDiscoverResult(null);
    setBulkText('');
    setDrawerOpen(true);
  };

  const buildDraftPayload = (): GatewayProviderConfig => {
    if (form.format === 'decision') {
      const dr = form.decision_rerank ?? DEFAULT_DECISION_RERANK;
      return {
        ...form,
        base_url: '',
        account_id: null,
        api_key: null,
        api_keys: [],
        api_key_pool: null,
        oauth_pool: null,
        decision_gateway: form.decision_gateway?.trim() || null,
        decision_rerank: {
          mode: dr.mode || 'binary',
          isolation: dr.isolation || 'per_document',
          concurrency: Math.max(1, Number(dr.concurrency) || 8),
          max_documents: Math.max(1, Number(dr.max_documents) || 1000),
          max_doc_chars: Math.max(1, Number(dr.max_doc_chars) || 8000),
          batch_max_questions: Math.max(1, Math.min(1000, Number(dr.batch_max_questions) || 32)),
          batch_max_chars: Math.max(1, Number(dr.batch_max_chars) || 48000),
          instructions:
            dr.instructions?.trim() || DEFAULT_DECISION_RERANK.instructions,
          levels:
            dr.levels && dr.levels.length >= 2
              ? dr.levels.map((l) => l.trim()).filter(Boolean)
              : DEFAULT_DECISION_RERANK.levels,
        },
      };
    }
    const cleanAccountId = form.account_id?.trim() || null;
    const cleanApiKeys =
      credMode === 'multi'
        ? (form.api_keys || []).map((entry) => {
            const acct = entry.account_id?.trim();
            return acct ? { ...entry, account_id: acct } : { ...entry, account_id: undefined };
          })
        : [];
    return {
      ...form,
      base_url:
        form.base_url.trim() ||
        (form.format === 'cloudflare_clef'
          ? 'https://api.cloudflare.com/client/v4'
          : form.format === 'gemini_cli'
            ? GEMINI_CLI_BASE_URL
            : form.format === 'edge_tts'
              ? 'https://speech.platform.bing.com'
              : form.format === 'google_tts'
                ? 'https://texttospeech.googleapis.com'
                : form.format === 'gemini_interactions'
                  ? 'https://generativelanguage.googleapis.com/v1beta'
                  : ''),
      account_id: cleanAccountId,
      chromium_version:
        form.format === 'edge_tts' ? form.chromium_version?.trim() || null : null,
      api_revision:
        form.format === 'gemini_interactions' ? form.api_revision?.trim() || null : null,
      poll_interval_ms:
        form.format === 'gemini_interactions' && form.poll_interval_ms
          ? Number(form.poll_interval_ms)
          : null,
      max_poll_timeout_seconds:
        form.format === 'gemini_interactions' && form.max_poll_timeout_seconds
          ? Number(form.max_poll_timeout_seconds)
          : null,
      api_key: credMode === 'single' ? form.api_key || null : null,
      api_keys: cleanApiKeys,
      api_key_pool: credMode === 'pool' ? form.api_key_pool || null : null,
      oauth_pool: credMode === 'oauth' ? form.oauth_pool || null : null,
      decision_gateway: null,
      decision_rerank: null,
    };
  };

  const hasValidEndpoint = () =>
    !!form.host ||
    !!form.base_url.trim() ||
    form.format === 'cloudflare_clef' ||
    form.format === 'gemini_cli' ||
    form.format === 'edge_tts' ||
    form.format === 'google_tts' ||
    form.format === 'gemini_interactions' ||
    form.format === 'decision';

  const runDraftTest = async () => {
    if (!hasValidEndpoint()) {
      setFormErr('Enter a Base URL before testing.');
      return;
    }
    setTestingConn(true);
    setFormErr(null);
    setTestConnResult(null);
    try {
      const testModel = selectedPreset ? pickPrimaryTestModel(selectedPreset, group.kind) : undefined;
      const res = await api.testGatewayProvider(
        gatewayId,
        nameInput.trim() || 'draft-provider',
        buildDraftPayload(),
        testModel,
      );
      setTestConnResult(res);
    } catch (e) {
      setTestConnResult({
        provider: nameInput.trim() || 'draft-provider',
        ok: false,
        status_code: null,
        latency_ms: 0,
        message: (e as Error).message,
      });
    } finally {
      setTestingConn(false);
    }
  };

  const runDraftDiscover = async () => {
    if (!hasValidEndpoint()) {
      setFormErr('Enter a Base URL before fetching models.');
      return;
    }
    setDiscovering(true);
    setFormErr(null);
    setDiscoverResult(null);
    try {
      const res = await api.discoverGatewayModels(
        gatewayId,
        nameInput.trim() || 'draft-provider',
        buildDraftPayload(),
      );
      setDiscoverResult({
        source: res.source,
        models: res.models,
        error: res.error,
      });
    } catch (e) {
      setDiscoverResult({
        source: 'error',
        models: [],
        error: (e as Error).message,
      });
    } finally {
      setDiscovering(false);
    }
  };

  const saveProvider = () => {
    if (bulkText.trim() && credMode === 'multi') return setFormErr('Import or clear the pasted keys before saving.');
    const cleanName = nameInput.trim();
    if (!cleanName) return setFormErr('Provider name is required.');
    if (!hasValidEndpoint()) return setFormErr('Base URL is required.');
    const missingUrlFields = getMissingUrlFields(
      form.base_url,
      urlValues,
      selectedPreset?.url_fields,
    );
    if (missingUrlFields.length > 0) {
      return setFormErr(
        `Fill templated URL field(s): ${missingUrlFields.map((f) => f.label).join(', ')}`,
      );
    }
    if (providerNameTaken(cleanName, editingKey, group.providers)) {
      return setFormErr(`Provider "${cleanName}" already exists in "${gatewayId}".`);
    }
    if (form.format !== 'decision') {
      if (credMode === 'pool' && !form.api_key_pool) return setFormErr('Select an API key pool.');
      if (credMode === 'oauth' && !form.oauth_pool) return setFormErr('Select an OAuth pool.');
      if (credMode === 'multi' && (!form.api_keys?.length || form.api_keys.some(k => !k.key.trim()))) {
        return setFormErr('Enter an API key for each row or remove empty rows.');
      }
    }
    const next = buildDraftPayload();
    onUpdateGroup((g) => {
      if (editingKey && editingKey !== cleanName) {
        delete g.providers[editingKey];
        for (const c of g.combos) {
          for (const t of c.targets) {
            if (t.provider === editingKey) t.provider = cleanName;
          }
        }
      }
      g.providers[cleanName] = next;
    });
    setDrawerOpen(false);
    onEditIdChange(null);
    onToast('Added to draft. Review changes to apply.');
  };

  const [search, setSearch] = useState('');
  const providers = Object.entries(group.providers);
  const visibleProviders = providers.filter(([name,p]) =>
    [name,p.format,p.description,p.api_key_pool,p.oauth_pool].join(' ').toLowerCase().includes(search.trim().toLowerCase()));

  const pools = Object.keys(draft.api_key_pools || {}).sort();
  const oauthPools = Object.entries(draft.oauth_pools || {})
    .filter(([, op]) => op.grant !== 'mcp_discovery')
    .map(([id]) => id)
    .sort();

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="text-xs text-slate-500">
          Providers scoped to <b>{gatewayId}</b> ({group.kind}). Combos inside this group can only target these providers.
        </p>
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => setWizardOpen(true)}
            className="inline-flex items-center gap-1.5 px-3 py-2 rounded-lg text-xs font-medium border border-[#1155CB] text-[#1155CB] dark:text-blue-400 hover:bg-blue-50/50 dark:hover:bg-blue-950/30"
          >
            <Sparkles className="w-3.5 h-3.5" /> Add common providers
          </button>
          <button
            onClick={() => openNew()}
            className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
          >
            <Plus className="w-4 h-4" /> Add Provider
          </button>
        </div>
      </div>

      {healthError && <ErrorState message="Provider health unavailable." onRetry={() => void refetch()} />}
      {providers.length > 0 && <Input type="search" aria-label="Filter providers" placeholder="Search by provider, format or pool" value={search} onChange={e => setSearch(e.target.value)} />}
      {providers.length === 0 ? (
        <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3">
          <div className="text-sm font-medium text-center text-slate-500">
            No providers in "{gatewayId}" ({group.kind}) yet.
          </div>
          <div className="flex justify-center">
            <button
              type="button"
              onClick={() => setWizardOpen(true)}
              className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
            >
              <Sparkles className="w-3.5 h-3.5" /> Setup Wizard: Add common providers
            </button>
          </div>
          {kindPresets.length > 0 && (
            <div className="flex flex-wrap justify-center gap-2">
              {kindPresets.map((c) => (
                <button
                  key={c.id}
                  onClick={() => openNew(c)}
                  className="px-2.5 py-1.5 rounded-lg text-xs border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                >
                  + {c.name}
                </button>
              ))}
            </div>
          )}
        </div>
      ) : !visibleProviders.length ? (
        <EmptyState title="No matching providers"><Button variant="secondary" onClick={() => setSearch('')}>Clear search</Button></EmptyState>
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-3.5">
          {visibleProviders.map(([name, provider]) => {
            const references = group.combos.filter(c => c.targets.some(t => t.provider === name));
            return <ProviderCard key={name} name={name} provider={provider} gatewayId={gatewayId}
              draft={draft} keyHealth={keyHealth} onToast={onToast}
              onEditIdChange={onEditIdChange} setDiagProvider={setDiagProvider}
              warning={references.length ? 'Update these combos before applying the draft: ' + references.map(c => c.id).join(', ') : undefined}
              onRemove={() => {
                onUpdateGroup(g => { delete g.providers[name]; });
                onToast('Removed provider ' + name + ' from draft.');
              }} />;
          })}
        </div>
      )}

      {diagProvider && (
        <ProviderKeyDiagnostics
          provider={diagProvider}
          gateway={gatewayId}
          onClose={() => setDiagProvider(null)}
        />
      )}

      {discardDialog}
      <Drawer
        open={drawerOpen}
        title={editingKey ? `Edit Provider: ${editingKey}` : `Add Provider to ${gatewayId}`}
        subtitle={`Valid formats for ${group.kind}: ${validFormats.join(', ')}`}
        onClose={closeEditor}
        footer={<DraftActions error={formErr} onSave={saveProvider} onCancel={closeEditor} />}
      >
        <EditorSections sections={[
          { title: 'General', content: <>
          {kindPresets.length > 0 && (
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">
                Preset ({GATEWAY_KIND_META[group.kind].shortLabel})
              </span>
              <select
                value=""
                onChange={(e) => {
                  const chosen = kindPresets.find((p) => p.id === e.target.value);
                  if (chosen) applyPresetToForm(chosen);
                }}
                className="mt-1 w-full px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                <option value="">-- Choose a {group.kind} preset to prefill --</option>
                {kindPresets.map((preset) => (
                  <option key={preset.id} value={preset.id}>
                    {preset.name} ({preset.format})
                  </option>
                ))}
              </select>
            </label>
          )}
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Provider ID</span>
              <input
                value={nameInput}
                onChange={(e) => setNameInput(e.target.value)}
                placeholder="openrouter"
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Format / Adapter</span>
              <select
                value={form.format}
                onChange={(e) => {
                  const nextFmt = e.target.value as GatewayProviderFormat;
                  // Gemini CLI only works with a Google OAuth pool.
                  if (nextFmt === 'gemini_cli') setCredMode('oauth');
                  setForm((f) => ({
                    ...f,
                    format: nextFmt,
                    host: undefined,
                    base_url:
                      nextFmt === 'cloudflare_clef' && !f.base_url.trim()
                        ? 'https://api.cloudflare.com/client/v4'
                        : nextFmt === 'gemini_cli' && !f.base_url.trim()
                          ? GEMINI_CLI_BASE_URL
                          : nextFmt === 'edge_tts' && !f.base_url.trim()
                            ? 'https://speech.platform.bing.com'
                            : nextFmt === 'google_tts' && !f.base_url.trim()
                              ? 'https://texttospeech.googleapis.com'
                              : f.base_url,
                    decision_gateway:
                      nextFmt === 'decision'
                        ? f.decision_gateway ?? decisionGateways[0]?.[0] ?? null
                        : f.decision_gateway,
                    decision_rerank:
                      nextFmt === 'decision'
                        ? f.decision_rerank ?? { ...DEFAULT_DECISION_RERANK }
                        : f.decision_rerank,
                  }));
                }}
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                {validFormats.map((fmt) => (
                  <option key={fmt} value={fmt}>
                    {fmt === 'decision'
                      ? 'decision (Decision model)'
                      : fmt === 'gemini_cli'
                        ? 'gemini_cli (Gemini CLI / Code Assist, OAuth)'
                        : fmt}
                  </option>
                ))}
              </select>
            </label>
          </div>
          <label className="inline-flex items-center gap-2">
            <input
              type="checkbox"
              checked={form.enabled}
              onChange={(e) => setForm((f) => ({ ...f, enabled: e.target.checked }))}
            />
            <span>Provider enabled</span>
          </label>
          </> },
          { title: 'Connection', content: <>
          {form.format === 'decision' ? (
            <div className="p-3 rounded-lg border border-purple-200 dark:border-purple-900/60 bg-purple-50/40 dark:bg-purple-950/20 space-y-2.5">
              <div className="font-semibold text-slate-700 dark:text-slate-200">
                Decision Rerank Settings
              </div>
              <p className="text-[11px] text-slate-500">
                Uses a combo from a Decision gateway (no API key or base URL required here).
              </p>
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Decision Gateway
                </span>
                <select
                  value={form.decision_gateway || ''}
                  onChange={(e) =>
                    setForm((f) => ({ ...f, decision_gateway: e.target.value || null }))
                  }
                  className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                >
                  <option value="">Default decision gateway</option>
                  {decisionGateways.map(([gid]) => (
                    <option key={gid} value={gid}>
                      {gid}
                    </option>
                  ))}
                </select>
              </label>

              {(() => {
                const dr = form.decision_rerank ?? DEFAULT_DECISION_RERANK;
                const patchDr = (patch: Partial<DecisionRerankConfig>) =>
                  setForm((f) => ({
                    ...f,
                    decision_rerank: { ...(f.decision_rerank ?? DEFAULT_DECISION_RERANK), ...patch },
                  }));
                return (
                  <div className="space-y-2">
                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
                      <label
                        className="block"
                        title="binary uses noul (fast, 1 probability); graded uses score expected value over levels (finer ties)"
                      >
                        <span className="text-[11px] font-medium text-slate-600 dark:text-slate-300">
                          Scoring Mode ⓘ
                        </span>
                        <select
                          value={dr.mode}
                          onChange={(e) =>
                            patchDr({ mode: e.target.value as 'binary' | 'graded' })
                          }
                          className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        >
                          <option value="binary">binary (noul, default)</option>
                          <option value="graded">graded (multi-level score)</option>
                        </select>
                      </label>
                      <label
                        className="block"
                        title="per_document eliminates cross-doc position bias; batch sends fewer requests for lower RPM usage"
                      >
                        <span className="text-[11px] font-medium text-slate-600 dark:text-slate-300">
                          Isolation ⓘ
                        </span>
                        <select
                          value={dr.isolation}
                          onChange={(e) =>
                            patchDr({ isolation: e.target.value as 'per_document' | 'batch' })
                          }
                          className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        >
                          <option value="per_document">per_document (default)</option>
                          <option value="batch">batch (lower RPM)</option>
                        </select>
                      </label>
                    </div>
                    <div className="grid grid-cols-1 sm:grid-cols-3 gap-2">
                      <label className="block">
                        <span className="text-[11px] text-slate-500">Concurrency</span>
                        <input
                          type="number"
                          min={1}
                          value={dr.concurrency}
                          onChange={(e) =>
                            patchDr({ concurrency: Number(e.target.value) || 8 })
                          }
                          className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                      <label className="block">
                        <span className="text-[11px] text-slate-500">Max Docs</span>
                        <input
                          type="number"
                          min={1}
                          value={dr.max_documents}
                          onChange={(e) =>
                            patchDr({ max_documents: Number(e.target.value) || 1000 })
                          }
                          className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                      <label className="block">
                        <span className="text-[11px] text-slate-500">Max Doc Chars</span>
                        <input
                          type="number"
                          min={1}
                          value={dr.max_doc_chars}
                          onChange={(e) =>
                            patchDr({ max_doc_chars: Number(e.target.value) || 8000 })
                          }
                          className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                    </div>
                    {dr.isolation === 'batch' && (
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                        <label className="block">
                          <span className="text-[11px] text-slate-500">
                            Batch Max Questions
                          </span>
                          <input
                            type="number"
                            min={1}
                            max={1000}
                            value={dr.batch_max_questions}
                            onChange={(e) =>
                              patchDr({ batch_max_questions: Number(e.target.value) || 32 })
                            }
                            className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                          />
                        </label>
                        <label className="block">
                          <span className="text-[11px] text-slate-500">Batch Max Chars</span>
                          <input
                            type="number"
                            min={1}
                            value={dr.batch_max_chars}
                            onChange={(e) =>
                              patchDr({ batch_max_chars: Number(e.target.value) || 48000 })
                            }
                            className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                          />
                        </label>
                      </div>
                    )}
                    <label className="block">
                      <span className="text-[11px] text-slate-500">Instructions</span>
                      <textarea
                        rows={2}
                        value={dr.instructions}
                        onChange={(e) => patchDr({ instructions: e.target.value })}
                        className="mt-0.5 w-full px-2 py-1 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                    {dr.mode === 'graded' && (
                      <label className="block">
                        <span className="text-[11px] text-slate-500">
                          Graded Levels (one per line, lowest to highest)
                        </span>
                        <textarea
                          rows={3}
                          value={dr.levels.join('\n')}
                          onChange={(e) =>
                            patchDr({
                              levels: e.target.value.split('\n'),
                            })
                          }
                          className="mt-0.5 w-full px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                    )}
                  </div>
                );
              })()}
            </div>
          ) : (
            <>
          {['llm', 'embedding'].includes(group.kind) && ['openai', 'openai_embedding'].includes(form.format)
            && Object.keys(draft.hosts ?? {}).length > 0 && (
            <fieldset className="flex flex-wrap gap-3">
              <legend className="mb-1 font-medium">Connection</legend>
              {[undefined, ...Object.keys(draft.hosts ?? {})].map((host) => (
                <label key={host ? 'ssh-' + host : 'direct'} className="flex items-center gap-1">
                  <input type="radio" name="provider-host" checked={form.host === host}
                    onChange={() => {
                      setSelectedPreset(null);
                      setTestConnResult(null);
                      setForm(f => ({ ...f, host, base_url: '' }));
                    }} />
                  {host ? `Ollama via SSH · ${host}` : 'Direct URL'}
                </label>
              ))}
            </fieldset>
          )}
          {form.host ? (
            <p className="text-xs text-muted-text">Uses the saved tunnel to {form.host}. Check provider credentials and headers before testing.</p>
          ) : (
          <label className="block">
            <span className="font-medium text-slate-600 dark:text-slate-300">Base URL</span>
            <input
              value={form.base_url}
              onChange={(e) => setForm((f) => ({ ...f, base_url: e.target.value }))}
              placeholder={
                form.format === 'cloudflare_clef'
                  ? 'https://api.cloudflare.com/client/v4'
                  : form.format === 'edge_tts'
                    ? 'https://speech.platform.bing.com'
                    : form.format === 'google_tts'
                      ? 'https://texttospeech.googleapis.com'
                      : form.format === 'gemini_interactions'
                        ? 'https://generativelanguage.googleapis.com/v1beta'
                        : 'https://api.openai.com/v1'
              }
              className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          )}

          {(() => {
            if (form.host) return null;
            const tplBase = selectedPreset?.base_url?.includes('{')
              ? selectedPreset.base_url
              : form.base_url;
            const urlFields = effectiveUrlFields(tplBase, selectedPreset?.url_fields);
            if (urlFields.length === 0) return null;
            return (
              <div className="p-2.5 rounded-lg border border-amber-200 dark:border-amber-900/60 bg-amber-50/40 dark:bg-amber-950/20 space-y-2">
                <div className="text-[11px] font-medium text-slate-700 dark:text-slate-200">
                  Templated Base URL Parameters
                </div>
                <div className="grid sm:grid-cols-2 gap-2">
                  {urlFields.map((field) => (
                    <label key={field.name} className="block">
                      <span className="text-[11px] text-slate-600 dark:text-slate-300">
                        {field.label}
                        {field.env_var ? ` (${field.env_var})` : ''}
                      </span>
                      <input
                        value={urlValues[field.name] ?? ''}
                        onChange={(e) => {
                          const nextVals = { ...urlValues, [field.name]: e.target.value };
                          setUrlValues(nextVals);
                          setForm((f) => ({
                            ...f,
                            base_url: resolveTemplatedBaseUrl(
                              tplBase,
                              nextVals,
                              selectedPreset?.url_fields,
                            ),
                          }));
                        }}
                        placeholder={field.placeholder}
                        className="mt-0.5 w-full px-2.5 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                  ))}
                </div>
              </div>
            );
          })()}

          {form.format === 'edge_tts' && (
            <div className="p-2.5 rounded-lg border border-sky-200 dark:border-sky-900/60 bg-sky-50/40 dark:bg-sky-950/20 space-y-2">
              <div className="text-[11px] text-slate-600 dark:text-slate-300">
                Microsoft Edge Read Aloud WebSocket — no API key required (unofficial / no SLA, MP3 output).
              </div>
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Chromium Version (Sec-MS-GEC-Version, optional)
                </span>
                <input
                  value={form.chromium_version || ''}
                  onChange={(e) =>
                    setForm((f) => ({ ...f, chromium_version: e.target.value || null }))
                  }
                  placeholder="130.0.2849.68"
                  className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>
          )}

          {form.format === 'gemini_interactions' && (
            <div className="p-2.5 rounded-lg border border-indigo-200 dark:border-indigo-900/60 bg-indigo-50/40 dark:bg-indigo-950/20 grid sm:grid-cols-3 gap-2">
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Api-Revision
                </span>
                <input
                  value={form.api_revision || ''}
                  onChange={(e) =>
                    setForm((f) => ({ ...f, api_revision: e.target.value || null }))
                  }
                  placeholder="2026-05-20"
                  className="mt-1 w-full px-2.5 py-1 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Poll Interval (ms)
                </span>
                <input
                  type="number"
                  min={50}
                  value={form.poll_interval_ms ?? ''}
                  onChange={(e) =>
                    setForm((f) => ({
                      ...f,
                      poll_interval_ms: e.target.value ? Number(e.target.value) : null,
                    }))
                  }
                  placeholder="3000"
                  className="mt-1 w-full px-2.5 py-1 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="font-medium text-slate-600 dark:text-slate-300">
                  Max Poll Timeout (s)
                </span>
                <input
                  type="number"
                  min={1}
                  value={form.max_poll_timeout_seconds ?? ''}
                  onChange={(e) =>
                    setForm((f) => ({
                      ...f,
                      max_poll_timeout_seconds: e.target.value ? Number(e.target.value) : null,
                    }))
                  }
                  placeholder="900"
                  className="mt-1 w-full px-2.5 py-1 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>
          )}

            </>
          )}
          </> },
          form.format !== 'decision' && { title: 'Authentication', content: <>
          {(form.format === 'openai' || !!form.auth_header) && (
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
              <label className="block">
                <span className="text-[11px] font-medium text-slate-600 dark:text-slate-300">
                  Auth Header Override
                </span>
                <input
                  value={form.auth_header || ''}
                  onChange={(e) =>
                    setForm((f) => ({ ...f, auth_header: e.target.value || null }))
                  }
                  placeholder="Authorization (or api-key for Azure)"
                  className="mt-0.5 w-full px-2.5 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="text-[11px] font-medium text-slate-600 dark:text-slate-300">
                  Auth Prefix Override
                </span>
                <input
                  value={form.auth_prefix ?? ''}
                  onChange={(e) =>
                    setForm((f) => ({
                      ...f,
                      auth_prefix: e.target.value === '' && !f.auth_header ? null : e.target.value,
                    }))
                  }
                  placeholder="Bearer  (empty string for raw key)"
                  className="mt-0.5 w-full px-2.5 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>
          )}
          {form.format === 'cloudflare_clef' && (
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">
                Default Account ID (fallback when key has no account_id)
              </span>
              <input
                value={form.account_id || ''}
                onChange={(e) =>
                  setForm((f) => ({ ...f, account_id: e.target.value || null }))
                }
                placeholder="${CLOUDFLARE_ACCOUNT_ID}"
                className="mt-1 w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          )}

          <ProviderCredentials bulkText={bulkText} setBulkText={setBulkText} form={form} setForm={setForm} credMode={credMode} setCredMode={setCredMode}
            pools={pools} oauthPools={oauthPools} />
          </> },
          { title: 'Advanced', content: <>
          {group.kind === 'llm' && (
            <NativeToolsPicker
              options={nativeTools?.formats[form.format] ?? []}
              selected={form.native_tools ?? []}
              onChange={(tools) => setForm((current) => ({ ...current, native_tools: tools }))}
            />
          )}

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Timeout (sec)</span>
              <input
                type="number"
                min={1}
                value={form.timeout_seconds ?? ''}
                onChange={(e) =>
                  setForm((f) => ({
                    ...f,
                    timeout_seconds: e.target.value ? Number(e.target.value) : null,
                  }))
                }
                className="mt-1 w-full px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
            <label className="block">
              <span className="font-medium text-slate-600 dark:text-slate-300">Description</span>
              <input
                value={form.description || ''}
                onChange={(e) => setForm((f) => ({ ...f, description: e.target.value || null }))}
                className="mt-1 w-full px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </label>
          </div>
          </> },
          form.format !== 'decision' && { title: 'Diagnostics', content: <>
          <div className="pt-2 border-t border-slate-200 dark:border-slate-800 space-y-2">
            <div className="flex flex-wrap items-center gap-2">
              <button
                type="button"
                onClick={runDraftTest}
                disabled={testingConn}
                className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] font-medium disabled:opacity-50"
              >
                <Wifi className="w-3.5 h-3.5" />
                {testingConn ? 'Testing…' : 'Test connection'}
              </button>
              <button
                type="button"
                onClick={runDraftDiscover}
                disabled={discovering}
                className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] font-medium disabled:opacity-50"
              >
                <Sparkles className="w-3.5 h-3.5" />
                {discovering ? 'Fetching…' : 'Fetch models'}
              </button>
            </div>
            {testConnResult && (
              <div
                className={`p-2 rounded-lg border text-[11px] ${
                  testConnResult.ok
                    ? 'bg-emerald-50 border-emerald-200 text-emerald-800 dark:bg-emerald-950/30 dark:border-emerald-800 dark:text-emerald-200'
                    : 'bg-red-50 border-red-200 text-red-800 dark:bg-red-950/30 dark:border-red-800 dark:text-red-200'
                }`}
              >
                <b>{testConnResult.ok ? 'Connected' : 'Failed'}</b>
                {testConnResult.status_code ? ` (HTTP ${testConnResult.status_code})` : ''} ·{' '}
                {testConnResult.latency_ms.toFixed(0)} ms — {testConnResult.message}
              </div>
            )}
            {discoverResult && (
              <div className="p-2 rounded-lg border border-slate-200 dark:border-slate-700 bg-slate-50 dark:bg-slate-900/50 text-[11px] space-y-1">
                <div className="flex items-center justify-between">
                  <span className="font-medium">
                    Models ({discoverResult.source}): {discoverResult.models.length}
                  </span>
                  {discoverResult.error && (
                    <span className="text-red-500 truncate max-w-[240px]">
                      {discoverResult.error}
                    </span>
                  )}
                </div>
                {discoverResult.models.length > 0 && (
                  <div className="font-mono text-[10px] text-slate-600 dark:text-slate-300 max-h-20 overflow-y-auto">
                    {discoverResult.models.slice(0, 25).join(', ')}
                    {discoverResult.models.length > 25
                      ? ` … (+${discoverResult.models.length - 25} more)`
                      : ''}
                  </div>
                )}
              </div>
            )}
          </div>
          </> },
        ]} />
      </Drawer>

      <ProviderSetupWizardModal
        open={wizardOpen}
        gatewayId={gatewayId}
        gatewayKind={group.kind}
        draft={draft}
        onClose={() => setWizardOpen(false)}
        onChangeDraft={onChangeDraft}
        onToast={onToast}
      />
    </div>
  );
}
