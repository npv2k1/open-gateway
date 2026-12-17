import { Select, SelectItem } from '../shared/ui/Select';
import { useQueryClient } from '@tanstack/react-query';
import { catalogQuery } from '../features/providers/catalog';
import {
  CheckCircle2,
  ExternalLink,
  FlaskConical,
  Loader2,
  Search,
  Sparkles,
  XCircle,
} from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import { Modal } from './Drawer';
import { api } from '../lib/api';
import { getPresetsForKind } from '../lib/gatewayMeta';
import {
  applyWizardSelectionToDraft,
  buildProviderDraftForTest,
  effectiveUrlFields,
  getMissingUrlFields,
  pickPrimaryTestModel,
  resolveTemplatedBaseUrl,
  type WizardProviderSelection,
} from '../lib/providerWizard';
import type {
  CatalogProvider,
  GatewayConfig,
  GatewayKind,
  ProviderTestResult,
} from '../types';

const CATEGORY_ORDER: { id: CatalogProvider['category']; label: string }[] = [
  { id: 'frontier', label: 'Frontier Cloud' },
  { id: 'coding_budget', label: 'Coding, Embeddings & Budget' },
  { id: 'aggregator_fast', label: 'Aggregators & Fast Inference' },
  { id: 'local', label: 'Local / Self-Hosted' },
];

export function ProviderSetupWizardModal({
  open,
  gatewayId,
  gatewayKind,
  draft,
  onClose,
  onChangeDraft,
  onToast,
}: {
  open: boolean;
  gatewayId: string;
  gatewayKind: GatewayKind;
  draft: GatewayConfig;
  onClose: () => void;
  onChangeDraft: (fn: (d: GatewayConfig) => void) => void;
  onToast: (msg: string) => void;
}) {
  const client = useQueryClient();
  const [catalog, setCatalog] = useState<CatalogProvider[]>([]);
  const [detectedEnvVars, setDetectedEnvVars] = useState<Set<string>>(new Set());
  const [detectedProviders, setDetectedProviders] = useState<Set<string>>(new Set());
  const [loading, setLoading] = useState(false);
  const [search, setSearch] = useState('');
  const [selectedIds, setSelectedIds] = useState<Record<string, boolean>>({});
  const [selections, setSelections] = useState<Record<string, WizardProviderSelection>>({});
  const [testing, setTesting] = useState<Record<string, boolean>>({});
  const [testResults, setTestResults] = useState<Record<string, ProviderTestResult>>({});
  const [err, setErr] = useState<string | null>(null);

  const kindPresets = useMemo(
    () => getPresetsForKind(catalog, gatewayKind),
    [catalog, gatewayKind],
  );

  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    setLoading(true);
    setErr(null);
    setTestResults({});
    Promise.all([
      client.fetchQuery(catalogQuery),
      api.getCatalogEnv().catch(() => ({ present_env_vars: [], providers: [] })),
    ])
      .then(([cat, envInfo]) => {
        if (cancelled) return;
        setCatalog(cat);
        const envSet = new Set(envInfo.present_env_vars || []);
        const provSet = new Set(envInfo.providers || []);
        setDetectedEnvVars(envSet);
        setDetectedProviders(provSet);

        const eligible = getPresetsForKind(cat, gatewayKind);
        const initSelected: Record<string, boolean> = {};
        const initSelections: Record<string, WizardProviderSelection> = {};
        for (const p of eligible) {
          const detected = provSet.has(p.id) || (!!p.env_var && envSet.has(p.env_var));
          if (detected) initSelected[p.id] = true;
          const urlDefaults: Record<string, string> = {};
          for (const f of p.url_fields ?? []) {
            if (f.default_value) urlDefaults[f.name] = f.default_value;
          }
          initSelections[p.id] = {
            presetId: p.id,
            keyMode: p.env_var && detected ? 'env' : p.env_var ? 'literal' : 'env',
            apiKeyInput: '',
            urlValues: urlDefaults,
          };
        }
        setSelectedIds(initSelected);
        setSelections(initSelections);
      })
      .catch((e) => {
        if (!cancelled) setErr((e as Error).message);
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [open, gatewayKind, client]);

  const filteredPresets = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return kindPresets;
    return kindPresets.filter(
      (p) =>
        p.id.toLowerCase().includes(q) ||
        p.name.toLowerCase().includes(q) ||
        p.description.toLowerCase().includes(q) ||
        (p.env_var || '').toLowerCase().includes(q),
    );
  }, [kindPresets, search]);

  const activeSelections = useMemo(
    () =>
      kindPresets
        .filter((p) => selectedIds[p.id])
        .map(
          (p) =>
            selections[p.id] || {
              presetId: p.id,
              keyMode: p.env_var && detectedProviders.has(p.id) ? 'env' : 'literal',
              apiKeyInput: '',
              urlValues: {},
            },
        ),
    [kindPresets, selectedIds, selections, detectedProviders],
  );

  const patchSelection = (
    preset: CatalogProvider,
    patch: Partial<WizardProviderSelection>,
  ) => {
    setSelections((prev) => {
      const cur = prev[preset.id] || {
        presetId: preset.id,
        keyMode: preset.env_var && detectedProviders.has(preset.id) ? 'env' : 'literal',
        apiKeyInput: '',
        urlValues: {},
      };
      return { ...prev, [preset.id]: { ...cur, ...patch } };
    });
  };

  const runTest = async (preset: CatalogProvider) => {
    const sel = selections[preset.id] || {
      presetId: preset.id,
      keyMode: preset.env_var && detectedProviders.has(preset.id) ? 'env' : 'literal',
      apiKeyInput: '',
      urlValues: {},
    };
    const missing = getMissingUrlFields(preset.base_url, sel.urlValues, preset.url_fields);
    if (missing.length > 0) {
      setTestResults((prev) => ({
        ...prev,
        [preset.id]: {
          provider: preset.id,
          ok: false,
          status_code: null,
          latency_ms: 0,
          message: `Fill templated URL field(s) first: ${missing.map((m) => m.label).join(', ')}`,
        },
      }));
      return;
    }
    setTesting((prev) => ({ ...prev, [preset.id]: true }));
    try {
      const provDraft = buildProviderDraftForTest(preset, gatewayKind, sel);
      const testModel = pickPrimaryTestModel(preset, gatewayKind);
      const res = await api.testGatewayProvider(gatewayId, preset.id, provDraft, testModel);
      setTestResults((prev) => ({ ...prev, [preset.id]: res }));
    } catch (e) {
      setTestResults((prev) => ({
        ...prev,
        [preset.id]: {
          provider: preset.id,
          ok: false,
          status_code: null,
          latency_ms: 0,
          message: (e as Error).message,
        },
      }));
    } finally {
      setTesting((prev) => ({ ...prev, [preset.id]: false }));
    }
  };

  const handleApply = () => {
    if (activeSelections.length === 0) {
      setErr('Select at least one provider to add.');
      return;
    }
    for (const sel of activeSelections) {
      const preset = kindPresets.find((p) => p.id === sel.presetId);
      if (!preset) continue;
      const missing = getMissingUrlFields(preset.base_url, sel.urlValues, preset.url_fields);
      if (missing.length > 0) {
        setErr(
          `${preset.name} requires templated URL field(s): ${missing.map((m) => m.label).join(', ')}`,
        );
        return;
      }
    }
    const result = applyWizardSelectionToDraft(
      draft,
      gatewayId,
      gatewayKind,
      activeSelections,
      catalog,
    );
    onChangeDraft((d) => {
      d.api_key_pools = result.nextDraft.api_key_pools;
      d.gateways = result.nextDraft.gateways;
    });
    onToast(
      `Added ${result.addedProviders.length} provider(s) and updated ${result.updatedCombos.length} combo(s) in draft. Review & Save to apply.`,
    );
    onClose();
  };

  return (
    <Modal
      open={open}
      title={`Add common providers → ${gatewayId} (${gatewayKind})`}
      onClose={onClose}
      footer={
        <div className="flex items-center justify-between w-full gap-3">
          <span className="text-[11px] text-slate-500">
            {activeSelections.length} selected · Changes go to draft before saving
          </span>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={onClose}
              className="px-3.5 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              type="button"
              disabled={loading || activeSelections.length === 0}
              onClick={handleApply}
              className="inline-flex items-center gap-1.5 px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white disabled:opacity-50"
            >
              <Sparkles className="w-3.5 h-3.5" /> Add {activeSelections.length || ''} to Draft
            </button>
          </div>
        </div>
      }
    >
      <div className="space-y-3 text-xs max-h-[68vh] overflow-y-auto pr-1">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="relative flex-1 min-w-[200px]">
            <Search className="w-3.5 h-3.5 text-slate-400 absolute left-2.5 top-1/2 -translate-y-1/2" />
            <input
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="Filter providers (e.g. openai, azure, bedrock, perplexity...)"
              className="w-full pl-8 pr-3 py-1.5 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </div>
          {detectedEnvVars.size > 0 && (
            <span className="text-[11px] px-2 py-1 rounded-md bg-emerald-50 dark:bg-emerald-950/40 text-emerald-700 dark:text-emerald-300 border border-emerald-200 dark:border-emerald-900">
              {detectedEnvVars.size} env var{detectedEnvVars.size === 1 ? '' : 's'} detected in gateway
            </span>
          )}
        </div>

        {err && (
          <div className="p-2.5 rounded-lg border border-red-200 dark:border-red-900/60 bg-red-50/70 dark:bg-red-950/30 text-red-700 dark:text-red-300">
            {err}
          </div>
        )}

        {loading ? (
          <div className="py-8 text-center text-slate-500">Loading provider catalog…</div>
        ) : (
          CATEGORY_ORDER.map((catGroup) => {
            const items = filteredPresets.filter((p) => p.category === catGroup.id);
            if (items.length === 0) return null;
            return (
              <div key={catGroup.id} className="space-y-2">
                <div className="text-[11px] font-semibold uppercase tracking-wide text-slate-500 dark:text-slate-400 pt-1">
                  {catGroup.label}
                </div>
                <div className="space-y-2">
                  {items.map((preset) => {
                    const checked = !!selectedIds[preset.id];
                    const envDetected =
                      detectedProviders.has(preset.id) ||
                      (!!preset.env_var && detectedEnvVars.has(preset.env_var));
                    const sel = selections[preset.id] || {
                      presetId: preset.id,
                      keyMode: envDetected ? 'env' : 'literal',
                      apiKeyInput: '',
                      urlValues: {},
                    };
                    const urlFields = effectiveUrlFields(preset.base_url, preset.url_fields);
                    const previewUrl = resolveTemplatedBaseUrl(
                      preset.base_url,
                      sel.urlValues,
                      preset.url_fields,
                    );
                    const testRes = testResults[preset.id];
                    const isTesting = !!testing[preset.id];

                    return (
                      <div
                        key={preset.id}
                        className={`p-3 rounded-lg border transition-colors ${
                          checked
                            ? 'border-[#1155CB] bg-blue-50/30 dark:bg-blue-950/20'
                            : 'border-slate-200 dark:border-slate-800 bg-white dark:bg-slate-900/40'
                        }`}
                      >
                        <div className="flex items-start justify-between gap-2">
                          <label className="flex items-start gap-2.5 cursor-pointer flex-1 min-w-0">
                            <input
                              type="checkbox"
                              checked={checked}
                              onChange={(e) => {
                                setErr(null);
                                setSelectedIds((prev) => ({
                                  ...prev,
                                  [preset.id]: e.target.checked,
                                }));
                              }}
                              className="mt-0.5 accent-[#1155CB]"
                            />
                            <div className="min-w-0">
                              <div className="flex flex-wrap items-center gap-1.5">
                                <span className="font-semibold text-slate-900 dark:text-white">
                                  {preset.name}
                                </span>
                                <span className="font-mono text-[10px] px-1.5 py-0.5 rounded bg-slate-100 dark:bg-slate-800 text-slate-600 dark:text-slate-300">
                                  {preset.format}
                                </span>
                                {envDetected && preset.env_var && (
                                  <span className="text-[10px] px-1.5 py-0.5 rounded bg-emerald-100 dark:bg-emerald-950 text-emerald-700 dark:text-emerald-300 font-mono">
                                    env: {preset.env_var}
                                  </span>
                                )}
                                {preset.auth_header && (
                                  <span className="text-[10px] px-1.5 py-0.5 rounded bg-amber-100 dark:bg-amber-950 text-amber-700 dark:text-amber-300 font-mono">
                                    header: {preset.auth_header}
                                  </span>
                                )}
                              </div>
                              <div className="text-[11px] text-slate-500 dark:text-slate-400 mt-0.5">
                                {preset.description}
                              </div>
                            </div>
                          </label>
                          <a
                            href={preset.docs_url}
                            target="_blank"
                            rel="noreferrer"
                            className="inline-flex items-center gap-1 text-[11px] text-slate-500 hover:text-[#1155CB] shrink-0"
                            title={preset.docs_url}
                          >
                            Docs <ExternalLink className="w-3 h-3" />
                          </a>
                        </div>

                        {checked && (
                          <div className="mt-2.5 pt-2.5 border-t border-slate-200/80 dark:border-slate-800 space-y-2.5">
                            {urlFields.length > 0 && (
                              <div className="grid sm:grid-cols-2 gap-2">
                                {urlFields.map((field) => (
                                  <label key={field.name} className="block">
                                    <span className="text-[11px] font-medium text-slate-600 dark:text-slate-300">
                                      {field.label}
                                      {field.env_var ? ` (${field.env_var})` : ''}
                                    </span>
                                    <input
                                      value={sel.urlValues[field.name] ?? ''}
                                      onChange={(e) =>
                                        patchSelection(preset, {
                                          urlValues: {
                                            ...sel.urlValues,
                                            [field.name]: e.target.value,
                                          },
                                        })
                                      }
                                      placeholder={field.placeholder}
                                      className="mt-0.5 w-full px-2.5 py-1 font-mono text-[11px] rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                                    />
                                  </label>
                                ))}
                              </div>
                            )}

                            <div className="text-[10px] font-mono text-slate-500 break-all">
                              URL: {previewUrl}
                            </div>

                            <div className="flex flex-wrap items-center gap-2">
                              {preset.requires_api_key ? (
                                <>
                                  {preset.env_var && (
                                    <Select aria-label="Key source"
                                      value={sel.keyMode}
                                      onValueChange={(nextValue) =>
                                        patchSelection(preset, {
                                          keyMode: nextValue as 'env' | 'literal',
                                        })
                                      }
                                      className="text-[11px]"
                                    >
                                      <SelectItem value="env">
                                        Use env var {preset.env_var}
                                      </SelectItem>
                                      <SelectItem value="literal">Enter API key</SelectItem>
                                    </Select>
                                  )}
                                  {sel.keyMode === 'env' && preset.env_var ? (
                                    <span className="font-mono text-[11px] px-2 py-1 rounded bg-slate-100 dark:bg-slate-800 text-slate-700 dark:text-slate-300">
                                      ${`{${preset.env_var}}`}
                                      {envDetected ? ' (set)' : ' (set in env before deploy)'}
                                    </span>
                                  ) : (
                                    <input
                                      type="password"
                                      value={sel.apiKeyInput}
                                      onChange={(e) =>
                                        patchSelection(preset, {
                                          keyMode: 'literal',
                                          apiKeyInput: e.target.value,
                                        })
                                      }
                                      placeholder={preset.api_key_hint || 'API key (leave blank to configure later)'}
                                      className="flex-1 min-w-[180px] px-2.5 py-1 font-mono text-[11px] rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                                    />
                                  )}
                                </>
                              ) : (
                                <span className="text-[11px] text-slate-500">
                                  No API key required (local / public endpoint)
                                </span>
                              )}

                              <button
                                type="button"
                                disabled={isTesting}
                                onClick={() => runTest(preset)}
                                className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] text-[11px] font-medium ml-auto"
                              >
                                {isTesting ? (
                                  <Loader2 className="w-3 h-3 animate-spin" />
                                ) : (
                                  <FlaskConical className="w-3 h-3" />
                                )}
                                Test
                              </button>
                            </div>

                            {testRes && (
                              <div
                                className={`flex items-center gap-1.5 text-[11px] px-2 py-1 rounded ${
                                  testRes.ok
                                    ? 'bg-emerald-50 dark:bg-emerald-950/30 text-emerald-700 dark:text-emerald-300'
                                    : 'bg-red-50 dark:bg-red-950/30 text-red-700 dark:text-red-300'
                                }`}
                              >
                                {testRes.ok ? (
                                  <CheckCircle2 className="w-3.5 h-3.5 shrink-0" />
                                ) : (
                                  <XCircle className="w-3.5 h-3.5 shrink-0" />
                                )}
                                <span>
                                  {testRes.message}
                                  {testRes.status_code ? ` (HTTP ${testRes.status_code})` : ''}
                                  {testRes.ok ? ` · ${Math.round(testRes.latency_ms)} ms` : ''}
                                </span>
                              </div>
                            )}
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              </div>
            );
          })
        )}
      </div>
    </Modal>
  );
}
