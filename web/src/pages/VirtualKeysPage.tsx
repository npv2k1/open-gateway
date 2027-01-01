import { Select, SelectItem, MultiSelect } from '../shared/ui/Select';
import { VirtualKeysTable } from '../features/virtual-keys/VirtualKeysTable';
import { EditorSections } from '../shared/ui/EditorSections';
import { useEditorGuard } from '../hooks/useEditorGuard';
import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Button } from '../shared/ui/Button';
import { issueKeys } from '../features/virtual-keys/batch';
import { Check, Copy, Plus, Terminal } from 'lucide-react';
import { Drawer, Modal } from '../components/Drawer';
import { api } from '../lib/api';
import { parseBulkNames } from '../lib/parseBulkKeys';
import type { CapturePolicy, GatewayConfig, VirtualKeyRecord } from '../types';

const roomPrefix = 'vdaily-room-';

export function VirtualKeysPage({
  draft,
  onToast,
}: {
  draft: GatewayConfig | null;
  onToast: (msg: string) => void;
}) {
  const {
    data: keys = [],
    isPending: loading,
    error: loadError,
    refetch: load,
  } = useQuery({
    queryKey: ['virtual-keys'],
    queryFn: ({ signal }) => api.listVirtualKeys(signal),
    gcTime: 0,
  });
  const [actionId, setActionId] = useState<string | null>(null);
  const [saveError, setSaveError] = useState('');
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editing, setEditing] = useState<VirtualKeyRecord | null>(null);
  const [roomTab, setRoomTab] = useState(false);
  const [roomFilter, setRoomFilter] = useState('');
  const roomPolicy = !!editing?.id.startsWith(roomPrefix);
  const rooms = keys.filter((k) => k.id.startsWith(roomPrefix));
  const [createdKeys, setCreatedKeys] = useState<{ name: string; raw_key: string }[]>([]);
  const [copiedId, setCopiedId] = useState<string | null>(null);

  const [batchMode, setBatchMode] = useState(false);
  const [name, setName] = useState('');
  const [batchNames, setBatchNames] = useState('');
  const [allowedModels, setAllowedModels] = useState('');
  const [allowedGateways, setAllowedGateways] = useState<string[]>([]);
  const [allowedMcpServers, setAllowedMcpServers] = useState<string[]>([]);
  const [capturePolicy, setCapturePolicy] = useState<CapturePolicy>('allow');
  const [maxBudget, setMaxBudget] = useState('');
  const [rpmLimit, setRpmLimit] = useState('');
  const [tpmLimit, setTpmLimit] = useState('');
  const [enabled, setEnabled] = useState(true);

  const [saving, setSaving] = useState(false);
  const { requestClose, discardDialog } = useEditorGuard(
    drawerOpen || createdKeys.length > 0,
    {
      batchMode,
      name,
      batchNames,
      allowedModels,
      allowedGateways,
      allowedMcpServers,
      capturePolicy,
      maxBudget,
      rpmLimit,
      tpmLimit,
      enabled,
    },
    saving || createdKeys.length > 0,
  );
  const closeEditor = () => requestClose(() => setDrawerOpen(false));

  const performAction = async (key: VirtualKeyRecord, action: 'delete' | 'reset') => {
    if (actionId) return;
    const deleting = action === 'delete';
    const revoking = key.id.startsWith(roomPrefix);
    const question = revoking
      ? 'Permanently revoke ' + key.name + '? All room chat and MCP grants will stop working. This cannot be undone.'
      : deleting
      ? 'Delete “' + key.name + '”? Clients using this key will lose access immediately.'
      : 'Reset spend for “' + key.name + '” to $0.00? This takes effect immediately.';
    if (!window.confirm(question)) return;
    setActionId(key.id);
    try {
      if (revoking) await api.updateVirtualKey(key.id, { enabled: false });
      else if (deleting) await api.deleteVirtualKey(key.id);
      else await api.resetVirtualKeySpend(key.id);
      onToast(revoking ? 'Room policy revoked.' : deleting ? 'Deleted ' + key.name : 'Spend reset for ' + key.name);
      await load();
    } catch (error) {
      onToast('Could not update ' + key.name + '. ' + (error as Error).message);
    } finally {
      setActionId(null);
    }
  };

  const openNew = () => {
    setEditing(null);
    setBatchMode(false);
    setName('');
    setBatchNames('');
    setAllowedModels('');
    setAllowedGateways([]);
    setAllowedMcpServers([]);
    setCapturePolicy('allow');
    setMaxBudget('');
    setRpmLimit('');
    setTpmLimit('');
    setEnabled(true);
    setSaveError('');
    setDrawerOpen(true);
  };

  const openEdit = (k: VirtualKeyRecord) => {
    setEditing(k);
    setBatchMode(false);
    setName(k.name);
    setBatchNames('');
    setAllowedModels(k.allowed_models.join(', '));
    setAllowedGateways(k.allowed_gateways || []);
    setAllowedMcpServers(k.allowed_mcp_servers || []);
    setCapturePolicy(k.capture || 'allow');
    setMaxBudget(k.max_budget_usd != null ? String(k.max_budget_usd) : '');
    setRpmLimit(k.rpm_limit != null ? String(k.rpm_limit) : '');
    setTpmLimit(k.tpm_limit != null ? String(k.tpm_limit) : '');
    setEnabled(k.enabled);
    setSaveError('');
    setDrawerOpen(true);
  };

  const parsedNames = parseBulkNames(batchNames);

  const saveKey = async () => {
    const models = allowedModels
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    const budget = maxBudget.trim() ? Number(maxBudget) : null;
    const rpm = rpmLimit.trim() ? Number(rpmLimit) : null;
    const tpm = tpmLimit.trim() ? Number(tpmLimit) : null;

    if (saving) return;
    const names = !editing && batchMode ? parsedNames : [name.trim()].filter(Boolean);
    if (!names.length) return setSaveError('Enter a key name.');
    if (budget !== null && (!Number.isFinite(budget) || budget < 0)) {
      return setSaveError('Budget must be a non-negative number.');
    }
    if ([rpm, tpm].some((value) => value !== null && (!Number.isSafeInteger(value) || value < 0))) {
      return setSaveError('Rate limits must be non-negative whole numbers.');
    }
    if (roomPolicy && (models.length !== 1 || models[0].includes('*') || !budget || !rpm || !tpm)) {
      return setSaveError('Enter one exact model ID and positive budget, RPM and TPM limits.');
    }
    const limits = {
      allowed_models: models,
      allowed_mcp_servers: allowedMcpServers,
      max_budget_usd: budget,
      rpm_limit: rpm,
      tpm_limit: tpm,
    };
    const settings = {
      ...limits,
      allowed_gateways: allowedGateways,
      capture: capturePolicy,
      enabled,
    };
    setSaving(true);
    setSaveError('');
    try {
      if (editing) {
        await api.updateVirtualKey(editing.id, roomPolicy ? limits : { ...settings, name: name.trim() });
        onToast(roomPolicy ? 'Room policy updated.' : 'Virtual key updated.');
      } else {
        const batch = await issueKeys(names, async (keyName) => {
          const res = await api.createVirtualKey({ ...settings, name: keyName });
          return { name: res.record.name, raw_key: res.raw_key };
        });
        setCreatedKeys(batch.issued);
        if (batch.error !== null) {
          if (batchMode) setBatchNames(batch.remaining.join('\n'));
          setSaveError(
            'Stopped at “' +
              batch.remaining[0] +
              '”. ' +
              batch.error +
              ' Check the key list before retrying.',
          );
          return;
        }
      }
      setDrawerOpen(false);
    } catch (error) {
      setSaveError((error as Error).message);
    } finally {
      setSaving(false);
      void load();
    }
  };

  const copyText = async (id: string, txt: string) => {
    try {
      await navigator.clipboard.writeText(txt);
    } catch {
      onToast('Clipboard unavailable. Select and copy the key manually.');
      return;
    }
    setCopiedId(id);
    setTimeout(() => setCopiedId((cur) => (cur === id ? null : cur)), 1800);
  };

  const gatewayEntries = Object.entries(draft?.gateways || {});
  const [quickGwId, setQuickGwId] = useState<string>(() => gatewayEntries[0]?.[0] || 'llm');
  const resolvedQuickGwId = draft?.gateways?.[quickGwId]
    ? quickGwId
    : gatewayEntries[0]?.[0] || 'llm';
  const quickGroup = draft?.gateways?.[resolvedQuickGwId];
  const quickBasePath = (quickGroup?.path || `/${resolvedQuickGwId}/v1`).replace(/\/+$/, '');
  const anthropicBasePath = quickBasePath.replace(/\/v1$/, '');
  const quickCombos = quickGroup?.combos?.filter((c) => c.enabled) || [];
  const [quickModelOverride, setQuickModelOverride] = useState('');
  const sampleModel =
    (quickModelOverride && quickCombos.some((c) => c.id === quickModelOverride)
      ? quickModelOverride
      : quickCombos[0]?.id) ||
    draft?.llm.models[0]?.id ||
    'my-combo';
  const origin = typeof window !== 'undefined' ? window.location.origin : 'http://localhost:8080';

  return (
    <div className="space-y-4">
      <div className="flex gap-2 text-sm">
        {['Virtual keys', 'Room policies (' + rooms.length + ')'].map((label, i) => (
          <button
            type="button"
            key={i}
            aria-pressed={roomTab === (i === 1)}
            className="rounded-lg px-3 py-2 font-medium aria-pressed:bg-[#1155CB] aria-pressed:text-white"
            onClick={() => setRoomTab(i === 1)}
          >
            {label}
          </button>
        ))}
      </div>
      {roomTab ? (
        <div className="flex flex-wrap items-center justify-between gap-3">
          <p className="text-xs text-slate-500">
            Web provisions rooms. PDF chat and agents share one model and budget. Only agents can use approved MCP servers.
          </p>
          <input
            type="search"
            aria-label="Filter by room UUID"
            placeholder="Filter by room UUID"
            value={roomFilter}
            onChange={(e) => setRoomFilter(e.target.value)}
            className="rounded-lg border border-divider bg-panel px-3 py-2 text-xs"
          />
        </div>
      ) : (
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-base font-semibold">Virtual API Keys (Consumers)</h2>
          <p className="text-xs text-slate-500">
            Issue SQLite-persisted <code className="font-mono">sk-og-…</code> keys with USD budgets,
            model ACLs, and RPM/TPM rate limits.
          </p>
        </div>
        <button
          disabled={!!actionId}
          onClick={openNew}
          className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white shadow-xs"
        >
          <Plus className="w-4 h-4" />
          Generate Virtual Key(s)
        </button>
      </div>
      )}

      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        <VirtualKeysTable
          roomPolicies={roomTab}
          keys={roomTab
            ? rooms.filter((k) => k.id.includes(roomFilter.trim().toLowerCase()))
            : keys.filter((k) => !k.id.startsWith(roomPrefix))}
          loading={loading}
          loadError={loadError}
          load={load}
          actionId={actionId}
          performAction={performAction}
          openEdit={openEdit}
        />
      </div>

      {/* Quick Connect Client Snippets */}
      {!roomTab && <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2 text-sm font-semibold">
            <Terminal className="w-4 h-4 text-[#1155CB]" />
            Quick Connect (OpenAI SDK &amp; Claude Code / Coding Agents)
          </div>
          <div className="flex flex-wrap items-center gap-2 text-xs">
            <Select
              value={resolvedQuickGwId}
              onValueChange={(nextValue) => {
                setQuickGwId(nextValue);
                setQuickModelOverride('');
              }}
              aria-label="Gateway Group for Quick Connect"
              className="font-mono"
            >
              {gatewayEntries.length === 0 ? (
                <SelectItem value="llm">llm (/llm/v1)</SelectItem>
              ) : (
                gatewayEntries.map(([id, g]) => (
                  <SelectItem key={id} value={id}>
                    {id} ({g.kind} · {g.path || `/${id}/v1`})
                  </SelectItem>
                ))
              )}
            </Select>
            {quickCombos.length > 0 && (
              <Select
                value={sampleModel}
                onValueChange={setQuickModelOverride}
                aria-label="Combo for Quick Connect"
                className="font-mono"
              >
                {quickCombos.map((c) => (
                  <SelectItem key={c.id} value={c.id}>
                    {c.id}
                  </SelectItem>
                ))}
              </Select>
            )}
          </div>
        </div>
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-3 text-xs">
          <pre className="p-3 rounded-lg bg-slate-950 text-slate-100 font-mono overflow-x-auto">
            {`# OpenAI / LiteLLM / Cursor / Cline (${quickBasePath})
curl ${origin}${quickBasePath}/chat/completions \\
  -H "Authorization: Bearer sk-og-YOUR_KEY" \\
  -H "Content-Type: application/json" \\
  -d '{"model":"${sampleModel}","messages":[{"role":"user","content":"Hello"}]}'`}
          </pre>
          <pre className="p-3 rounded-lg bg-slate-950 text-slate-100 font-mono overflow-x-auto">
            {`# Claude Code / Anthropic SDK (${quickBasePath}/messages)
export ANTHROPIC_BASE_URL="${origin}${anthropicBasePath}"
export ANTHROPIC_AUTH_TOKEN="sk-og-YOUR_KEY"
export ANTHROPIC_MODEL="${sampleModel}"`}
          </pre>
        </div>
      </div>}

      {discardDialog}
      <Drawer
        open={drawerOpen}
        title={roomPolicy ? `Room: ${editing?.id.slice(roomPrefix.length)}` : editing ? `Edit Key: ${editing.name}` : 'Generate Virtual API Key(s)'}
        subtitle={roomPolicy
          ? 'Changes apply on the next request. Only select trusted, room-safe MCP servers.'
          : 'Changes take effect immediately. Newly generated keys are shown only once.'}
        onClose={closeEditor}
        footer={
          <div className="w-full space-y-2">
            {saveError && (
              <p role="alert" className="text-xs text-red-600 dark:text-red-400">
                {saveError}
              </p>
            )}
            <div className="flex justify-end gap-2">
              <Button variant="secondary" disabled={saving} onClick={closeEditor}>
                Cancel
              </Button>
              <Button loading={saving} onClick={saveKey}>
                {editing
                  ? 'Save changes'
                  : batchMode
                    ? 'Create keys (' + parsedNames.length + ')'
                    : 'Create key'}
              </Button>
            </div>
          </div>
        }
      >
        <fieldset disabled={saving} className="min-w-0">
          <EditorSections
            sections={[
              !roomPolicy && {
                title: 'General',
                content: (
                  <>
                    {!editing && (
                      <div className="flex items-center justify-between">
                        <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                          Creation Mode
                        </span>
                        <div className="flex rounded-lg border border-slate-200 dark:border-slate-700 overflow-hidden text-[11px]">
                          <button
                            type="button"
                            aria-pressed={!batchMode}
                            onClick={() => setBatchMode(false)}
                            className={`px-2.5 py-1 font-medium ${
                              !batchMode
                                ? 'bg-[#1155CB] text-white'
                                : 'bg-white dark:bg-slate-900 text-slate-600 dark:text-slate-300'
                            }`}
                          >
                            Single Key
                          </button>
                          <button
                            type="button"
                            aria-pressed={batchMode}
                            onClick={() => setBatchMode(true)}
                            className={`px-2.5 py-1 font-medium ${
                              batchMode
                                ? 'bg-[#1155CB] text-white'
                                : 'bg-white dark:bg-slate-900 text-slate-600 dark:text-slate-300'
                            }`}
                          >
                            Multiple (Multi-line)
                          </button>
                        </div>
                      </div>
                    )}

                    {batchMode && !editing ? (
                      <label className="block">
                        <div className="flex items-center justify-between">
                          <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                            Consumer / Key Names (one per line)
                          </span>
                          <span className="text-[11px] text-slate-400">
                            {parsedNames.length} key(s)
                          </span>
                        </div>
                        <textarea
                          rows={5}
                          value={batchNames}
                          onChange={(e) => setBatchNames(e.target.value)}
                          placeholder={'claude-code-alice\nclaude-code-bob\ncursor-ci-runner'}
                          className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                    ) : (
                      <label className="block">
                        <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                          Key Name / Consumer
                        </span>
                        <input
                          value={name}
                          onChange={(e) => setName(e.target.value)}
                          placeholder="claude-code-dev"
                          className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                    )}
                    <label className="inline-flex items-center gap-2 text-xs">
                      <input
                        type="checkbox"
                        checked={enabled}
                        onChange={(e) => setEnabled(e.target.checked)}
                      />
                      <span>Enabled</span>
                    </label>
                  </>
                ),
              },
              {
                title: 'Access',
                content: (
                  <>
                    <fieldset hidden={roomPolicy}>
                      <legend className="text-xs font-medium text-slate-600 dark:text-slate-300">
                        Allowed Gateways (none checked = all gateways)
                      </legend>
                      <div className="mt-1.5 flex flex-wrap gap-1.5">
                        {Object.keys(draft?.gateways || {}).map((gwId) => {
                          const checked = allowedGateways.includes(gwId);
                          return (
                            <button
                              key={gwId}
                              aria-pressed={checked}
                              type="button"
                              onClick={() =>
                                setAllowedGateways((prev) =>
                                  prev.includes(gwId)
                                    ? prev.filter((x) => x !== gwId)
                                    : [...prev, gwId],
                                )
                              }
                              className={`px-2.5 py-1 rounded-lg border text-[11px] font-mono transition-colors ${
                                checked
                                  ? 'bg-[#1155CB] text-white border-[#1155CB]'
                                  : 'border-slate-200 dark:border-slate-700 text-slate-600 dark:text-slate-300'
                              }`}
                            >
                              {gwId}
                            </button>
                          );
                        })}
                        {!Object.keys(draft?.gateways || {}).length && (
                          <span className="text-[11px] text-slate-400">
                            All gateways allowed (*)
                          </span>
                        )}
                      </div>
                    </fieldset>

                    <label className="block">
                      <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                        {roomPolicy ? 'Agent MCP servers (empty = none)' : 'Allowed MCP servers (empty selection denies MCP tools)'}
                      </span>
                      <MultiSelect
                        aria-label="Allowed MCP servers"
                        placeholder="None allowed"
                        className="mt-1 w-full text-xs"
                        value={allowedMcpServers}
                        options={[...new Set([...Object.keys(draft?.mcp?.servers ?? {}), ...allowedMcpServers])].sort()}
                        onValueChange={setAllowedMcpServers}
                      />
                    </label>

                    <label className="block">
                      <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                        {roomPolicy ? 'Room model ID' : 'Allowed Models (comma-separated, blank = all models)'}
                      </span>
                      <input
                        value={allowedModels}
                        onChange={(e) => setAllowedModels(e.target.value)}
                        placeholder={roomPolicy ? 'gpt-4o' : 'my-combo, gpt-4o'}
                        className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                  </>
                ),
              },
              {
                title: 'Limits',
                content: (
                  <>
                    <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
                      <label className="block">
                        <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                          Max Budget (USD)
                        </span>
                        <input
                          type="number"
                          step="0.01"
                          min={0}
                          value={maxBudget}
                          onChange={(e) => setMaxBudget(e.target.value)}
                          placeholder="unlimited"
                          className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                      <label className="block">
                        <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                          RPM Limit
                        </span>
                        <input
                          type="number"
                          min={1}
                          value={rpmLimit}
                          onChange={(e) => setRpmLimit(e.target.value)}
                          placeholder="unlimited"
                          className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                      <label className="block">
                        <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                          TPM Limit
                        </span>
                        <input
                          type="number"
                          min={1}
                          value={tpmLimit}
                          onChange={(e) => setTpmLimit(e.target.value)}
                          placeholder="unlimited"
                          className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                    </div>
                  </>
                ),
              },
              !roomPolicy && {
                title: 'Capture',
                content: (
                  <>
                    <label className="block">
                      <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                        Capture Policy
                      </span>
                      <Select
                        value={capturePolicy}
                        onValueChange={(nextValue) => setCapturePolicy(nextValue as CapturePolicy)}
                        className="mt-1 w-full text-xs"
                      >
                        <SelectItem value="allow">
                          allow (follow rules, sessions &amp; debug header)
                        </SelectItem>
                        <SelectItem value="never">
                          never (privacy opt-out: never capture this key)
                        </SelectItem>
                        <SelectItem value="always">always (capture every request with this key)</SelectItem>
                      </Select>
                    </label>
                  </>
                ),
              },
            ]}
          />
        </fieldset>
      </Drawer>

      <Modal
        open={createdKeys.length > 0}
        title={
          createdKeys.length > 1
            ? `${createdKeys.length} Virtual API Keys Generated`
            : 'Virtual API Key Generated'
        }
        onClose={() => {
          if (window.confirm('Close this view? The secret keys cannot be displayed again.'))
            setCreatedKeys([]);
        }}
        footer={
          <div className="flex items-center gap-2">
            {createdKeys.length > 1 && (
              <button
                onClick={() =>
                  copyText('all', createdKeys.map((k) => `${k.name}: ${k.raw_key}`).join('\n'))
                }
                className="inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
              >
                {copiedId === 'all' ? (
                  <Check className="w-3.5 h-3.5" />
                ) : (
                  <Copy className="w-3.5 h-3.5" />
                )}
                {copiedId === 'all' ? 'Copied All' : 'Copy All'}
              </button>
            )}
            <button
              onClick={() => setCreatedKeys([])}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
            >
              I’ve saved the keys
            </button>
          </div>
        }
      >
        {saveError && (
          <p role="alert" className="mb-3 text-sm text-amber-700 dark:text-amber-300">
            {createdKeys.length} created. {saveError}
          </p>
        )}
        <p className="text-xs text-slate-600 dark:text-slate-300 mb-3">
          Copy these secret keys now — for security, only their SHA-256 hashes are stored and they
          cannot be shown again.
        </p>
        <div className="space-y-2">
          {createdKeys.map((item) => (
            <div
              key={item.raw_key}
              className="flex items-center gap-2 p-2.5 rounded-lg bg-slate-100 dark:bg-slate-900 border border-slate-200 dark:border-slate-700 font-mono text-xs"
            >
              <span className="text-slate-500 shrink-0">{item.name}:</span>
              <span className="flex-1 break-all">{item.raw_key}</span>
              <button
                onClick={() => copyText(item.raw_key, item.raw_key)}
                className="inline-flex items-center gap-1 px-2 py-1 rounded bg-[#1155CB] text-white shrink-0"
              >
                {copiedId === item.raw_key ? (
                  <Check className="w-3 h-3" />
                ) : (
                  <Copy className="w-3 h-3" />
                )}
                {copiedId === item.raw_key ? 'Copied' : 'Copy'}
              </button>
            </div>
          ))}
        </div>
      </Modal>
    </div>
  );
}
