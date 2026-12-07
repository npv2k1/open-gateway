import { useEffect, useState } from 'react';
import { Camera, Check, Copy, Edit2, Plus, RotateCcw, Terminal, Trash2 } from 'lucide-react';
import { Badge } from '../components/Badges';
import { Drawer, Modal } from '../components/Drawer';
import { api } from '../lib/api';
import { parseBulkNames } from '../lib/parseBulkKeys';
import type { CapturePolicy, GatewayConfig, VirtualKeyRecord } from '../types';

export function VirtualKeysPage({
  draft,
  onToast,
}: {
  draft: GatewayConfig | null;
  onToast: (msg: string) => void;
}) {
  const [keys, setKeys] = useState<VirtualKeyRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editing, setEditing] = useState<VirtualKeyRecord | null>(null);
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

  const load = async () => {
    setLoading(true);
    try {
      setKeys(await api.listVirtualKeys());
    } catch (e) {
      onToast('Failed to load virtual keys: ' + (e as Error).message);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    load();
  }, []);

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

    try {
      if (editing) {
        if (!name.trim()) return onToast('Key name is required.');
        await api.updateVirtualKey(editing.id, {
          name: name.trim(),
          allowed_models: models,
          allowed_gateways: allowedGateways,
          allowed_mcp_servers: allowedMcpServers,
          capture: capturePolicy,
          max_budget_usd: budget,
          rpm_limit: rpm,
          tpm_limit: tpm,
          enabled,
        });
        onToast('Virtual key updated.');
      } else if (batchMode) {
        if (!parsedNames.length) return onToast('Enter at least one key name (one per line).');
        const created: { name: string; raw_key: string }[] = [];
        for (const n of parsedNames) {
          const res = await api.createVirtualKey({
            name: n,
            allowed_models: models,
            allowed_gateways: allowedGateways,
          allowed_mcp_servers: allowedMcpServers,
            capture: capturePolicy,
            max_budget_usd: budget,
            rpm_limit: rpm,
            tpm_limit: tpm,
            enabled,
          });
          created.push({ name: res.record.name, raw_key: res.raw_key });
        }
        setCreatedKeys(created);
      } else {
        if (!name.trim()) return onToast('Key name is required.');
        const res = await api.createVirtualKey({
          name: name.trim(),
          allowed_models: models,
          allowed_gateways: allowedGateways,
          allowed_mcp_servers: allowedMcpServers,
          capture: capturePolicy,
          max_budget_usd: budget,
          rpm_limit: rpm,
          tpm_limit: tpm,
          enabled,
        });
        setCreatedKeys([{ name: res.record.name, raw_key: res.raw_key }]);
      }
      setDrawerOpen(false);
      await load();
    } catch (e) {
      onToast('Error: ' + (e as Error).message);
    }
  };

  const copyText = async (id: string, txt: string) => {
    await navigator.clipboard.writeText(txt);
    setCopiedId(id);
    setTimeout(() => setCopiedId((cur) => (cur === id ? null : cur)), 1800);
  };

  const gatewayEntries = Object.entries(draft?.gateways || {});
  const [quickGwId, setQuickGwId] = useState<string>(() => gatewayEntries[0]?.[0] || 'llm');
  const resolvedQuickGwId =
    draft?.gateways?.[quickGwId] ? quickGwId : gatewayEntries[0]?.[0] || 'llm';
  const quickGroup = draft?.gateways?.[resolvedQuickGwId];
  const quickBasePath = (
    quickGroup?.path || `/${resolvedQuickGwId}/v1`
  ).replace(/\/+$/, '');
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
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-base font-semibold">Virtual API Keys (Consumers)</h2>
          <p className="text-xs text-slate-500">
            Issue SQLite-persisted <code className="font-mono">sk-og-…</code> keys with USD
            budgets, model ACLs, and RPM/TPM rate limits.
          </p>
        </div>
        <button
          onClick={openNew}
          className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white shadow-xs"
        >
          <Plus className="w-4 h-4" />
          Generate Virtual Key(s)
        </button>
      </div>

      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        {loading ? (
          <div className="p-8 text-center text-xs text-slate-400">Loading virtual keys…</div>
        ) : keys.length ? (
          <div className="overflow-x-auto">
            <table className="w-full text-xs">
              <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500 border-b border-slate-200 dark:border-slate-800">
                <tr>
                  <th className="text-left px-4 py-3 font-medium">Consumer / Name</th>
                  <th className="text-left px-4 py-3 font-medium">Key Prefix</th>
                  <th className="text-left px-4 py-3 font-medium">Allowed Gateways</th>
                  <th className="text-left px-4 py-3 font-medium">Allowed Models</th>
                  <th className="text-left px-4 py-3 font-medium">Spend / Budget</th>
                  <th className="text-left px-4 py-3 font-medium">Limits</th>
                  <th className="text-left px-4 py-3 font-medium">Capture</th>
                  <th className="text-left px-4 py-3 font-medium">Status</th>
                  <th className="text-right px-4 py-3 font-medium">Actions</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                {keys.map((k) => {
                  const pct =
                    k.max_budget_usd && k.max_budget_usd > 0
                      ? Math.min(100, (k.spend_usd / k.max_budget_usd) * 100)
                      : null;
                  return (
                    <tr key={k.id}>
                      <td className="px-4 py-3">
                        <div className="font-semibold text-slate-900 dark:text-white">{k.name}</div>
                        <div className="text-[11px] text-slate-400">
                          {k.last_used_at
                            ? `Last used ${new Date(k.last_used_at).toLocaleString()}`
                            : 'Never used'}
                        </div>
                      </td>
                      <td className="px-4 py-3 font-mono text-slate-600 dark:text-slate-300">
                        {k.key_prefix}
                      </td>
                      <td className="px-4 py-3">
                        {k.allowed_gateways?.length ? (
                          <div className="flex flex-wrap gap-1">
                            {k.allowed_gateways.map((g) => (
                              <Badge key={g} tone="purple">
                                {g}
                              </Badge>
                            ))}
                          </div>
                        ) : (
                          <span className="text-slate-400">All gateways (*)</span>
                        )}
                      </td>
                      <td className="px-4 py-3">
                        {k.allowed_models.length ? (
                          <div className="flex flex-wrap gap-1">
                            {k.allowed_models.map((m) => (
                              <Badge key={m} tone="blue">
                                {m}
                              </Badge>
                            ))}
                          </div>
                        ) : (
                          <span className="text-slate-400">All models (*)</span>
                        )}
                      </td>
                      <td className="px-4 py-3 min-w-[160px]">
                        <div className="font-mono">
                          ${k.spend_usd.toFixed(4)}
                          {k.max_budget_usd != null && (
                            <span className="text-slate-400"> / ${k.max_budget_usd.toFixed(2)}</span>
                          )}
                        </div>
                        {pct !== null && (
                          <div className="w-full h-1.5 rounded-full bg-slate-100 dark:bg-slate-800 mt-1 overflow-hidden">
                            <div
                              className={`h-full rounded-full ${
                                pct >= 90 ? 'bg-red-500' : pct >= 70 ? 'bg-amber-500' : 'bg-[#00B887]'
                              }`}
                              style={{ width: `${pct}%` }}
                            />
                          </div>
                        )}
                      </td>
                      <td className="px-4 py-3 text-slate-500 font-mono">
                        {k.rpm_limit ? `${k.rpm_limit} rpm` : '∞ rpm'} ·{' '}
                        {k.tpm_limit ? `${k.tpm_limit.toLocaleString()} tpm` : '∞ tpm'}
                      </td>
                      <td className="px-4 py-3">
                        <Badge
                          tone={
                            k.capture === 'never'
                              ? 'red'
                              : k.capture === 'always'
                                ? 'purple'
                                : 'neutral'
                          }
                        >
                          <Camera className="w-2.5 h-2.5" /> {k.capture || 'allow'}
                        </Badge>
                      </td>
                      <td className="px-4 py-3">
                        {k.enabled ? (
                          <Badge tone="emerald">active</Badge>
                        ) : (
                          <Badge tone="neutral">disabled</Badge>
                        )}
                      </td>
                      <td className="px-4 py-3 text-right whitespace-nowrap space-x-1">
                        <button
                          onClick={async () => {
                            await api.resetVirtualKeySpend(k.id);
                            onToast('Spend reset to $0.00');
                            load();
                          }}
                          title="Reset spend"
                          className="inline-flex items-center gap-1 px-2 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                        >
                          <RotateCcw className="w-3 h-3" />
                        </button>
                        <button
                          onClick={() => openEdit(k)}
                          className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                        >
                          <Edit2 className="w-3 h-3" /> Edit
                        </button>
                        <button
                          onClick={async () => {
                            await api.deleteVirtualKey(k.id);
                            onToast(`Deleted key "${k.name}"`);
                            load();
                          }}
                          className="inline-flex items-center gap-1 px-2 py-1 rounded border border-slate-200 dark:border-slate-700 text-red-600 hover:bg-red-50 dark:hover:bg-red-950/40"
                        >
                          <Trash2 className="w-3 h-3" />
                        </button>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        ) : (
          <div className="p-10 text-center text-sm text-slate-400">
            No Virtual API Keys created yet. Click <b>Generate Virtual Key(s)</b> to create one or
            a batch for your apps or coding agents.
          </div>
        )}
      </div>

      {/* Quick Connect Client Snippets */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2 text-sm font-semibold">
            <Terminal className="w-4 h-4 text-[#1155CB]" />
            Quick Connect (OpenAI SDK &amp; Claude Code / Coding Agents)
          </div>
          <div className="flex flex-wrap items-center gap-2 text-xs">
            <select
              value={resolvedQuickGwId}
              onChange={(e) => {
                setQuickGwId(e.target.value);
                setQuickModelOverride('');
              }}
              aria-label="Gateway Group for Quick Connect"
              className="px-2.5 py-1 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900 font-mono"
            >
              {gatewayEntries.length === 0 ? (
                <option value="llm">llm (/llm/v1)</option>
              ) : (
                gatewayEntries.map(([id, g]) => (
                  <option key={id} value={id}>
                    {id} ({g.kind} · {g.path || `/${id}/v1`})
                  </option>
                ))
              )}
            </select>
            {quickCombos.length > 0 && (
              <select
                value={sampleModel}
                onChange={(e) => setQuickModelOverride(e.target.value)}
                aria-label="Combo for Quick Connect"
                className="px-2.5 py-1 rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900 font-mono"
              >
                {quickCombos.map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.id}
                  </option>
                ))}
              </select>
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
      </div>

      <Drawer
        open={drawerOpen}
        title={editing ? `Edit Key: ${editing.name}` : 'Generate Virtual API Key(s)'}
        subtitle="Stored securely in SQLite using SHA-256 hashing."
        onClose={() => setDrawerOpen(false)}
        footer={
          <>
            <button
              onClick={() => setDrawerOpen(false)}
              className="px-3.5 py-1.5 rounded-lg text-xs font-medium border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              onClick={saveKey}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
            >
              {editing
                ? 'Save Changes'
                : batchMode
                  ? `Create ${parsedNames.length || ''} Key(s)`
                  : 'Create Key'}
            </button>
          </>
        }
      >
        {!editing && (
          <div className="flex items-center justify-between">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
              Creation Mode
            </span>
            <div className="flex rounded-lg border border-slate-200 dark:border-slate-700 overflow-hidden text-[11px]">
              <button
                type="button"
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
              <span className="text-[11px] text-slate-400">{parsedNames.length} key(s)</span>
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

        <label className="block">
          <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
            Allowed Gateways (none checked = all gateways)
          </span>
          <div className="mt-1.5 flex flex-wrap gap-1.5">
            {Object.keys(draft?.gateways || {}).map((gwId) => {
              const checked = allowedGateways.includes(gwId);
              return (
                <button
                  key={gwId}
                  type="button"
                  onClick={() =>
                    setAllowedGateways((prev) =>
                      prev.includes(gwId) ? prev.filter((x) => x !== gwId) : [...prev, gwId],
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
              <span className="text-[11px] text-slate-400">All gateways allowed (*)</span>
            )}
          </div>
        </label>

        <label className="block">
          <span className="text-xs font-medium text-slate-600 dark:text-slate-300">Allowed MCP servers (empty selection denies MCP tools)</span>
          <select multiple value={allowedMcpServers} className="mt-1 w-full rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-xs dark:border-slate-700 dark:bg-slate-900"
            onChange={(event) => setAllowedMcpServers(Array.from(event.target.selectedOptions, (option) => option.value))}>
            {[...new Set([...Object.keys(draft?.mcp?.servers ?? {}), ...allowedMcpServers])].sort().map((server) => <option key={server}>{server}</option>)}
          </select>
        </label>

        <label className="block">
          <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
            Allowed Models (comma-separated, blank = all models)
          </span>
          <input
            value={allowedModels}
            onChange={(e) => setAllowedModels(e.target.value)}
            placeholder="my-combo, gpt-4o"
            className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>

        <div className="grid grid-cols-3 gap-3">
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

        <label className="block">
          <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
            Capture Policy
          </span>
          <select
            value={capturePolicy}
            onChange={(e) => setCapturePolicy(e.target.value as CapturePolicy)}
            className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          >
            <option value="allow">allow (follow rules, sessions &amp; debug header)</option>
            <option value="never">never (privacy opt-out: never capture this key)</option>
            <option value="always">always (capture every request with this key)</option>
          </select>
        </label>

        <label className="inline-flex items-center gap-2 text-xs">
          <input type="checkbox" checked={enabled} onChange={(e) => setEnabled(e.target.checked)} />
          <span>Enabled</span>
        </label>
      </Drawer>

      <Modal
        open={createdKeys.length > 0}
        title={
          createdKeys.length > 1
            ? `${createdKeys.length} Virtual API Keys Generated`
            : 'Virtual API Key Generated'
        }
        onClose={() => setCreatedKeys([])}
        footer={
          <div className="flex items-center gap-2">
            {createdKeys.length > 1 && (
              <button
                onClick={() =>
                  copyText(
                    'all',
                    createdKeys.map((k) => `${k.name}: ${k.raw_key}`).join('\n'),
                  )
                }
                className="inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
              >
                {copiedId === 'all' ? <Check className="w-3.5 h-3.5" /> : <Copy className="w-3.5 h-3.5" />}
                {copiedId === 'all' ? 'Copied All' : 'Copy All'}
              </button>
            )}
            <button
              onClick={() => setCreatedKeys([])}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
            >
              Done
            </button>
          </div>
        }
      >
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
