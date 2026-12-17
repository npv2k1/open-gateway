import { Suspense, lazy, useEffect, useState } from 'react';
import { BarChart3, Eye, EyeOff, FileText, Plus, Trash2 } from 'lucide-react';
import { Badge, StrategyBadge } from '../components/Badges';
import { Modal } from '../components/Drawer';
import { UpstreamQuota, quotaKeyMatches } from '../components/UpstreamQuota';
import { api } from '../lib/api';
import { keyStat, poolKeyLabel } from '../lib/keyPoolStats';
import { parseBulkKeys } from '../lib/parseBulkKeys';
import { buildHref, isModifiedEvent } from '../lib/router';
import type { ApiKeyStrategy, GatewayConfig, KeyPoolStats, ProviderKeyHealthSnapshot } from '../types';

// ECharts is large; load it only when the key pools page shows charts
const KeyPoolCharts = lazy(() =>
  import('../components/KeyPoolCharts').then((m) => ({ default: m.KeyPoolCharts })),
);

const STAT_WINDOWS = [
  { hours: 24, label: '24h' },
  { hours: 24 * 7, label: '7d' },
  { hours: 24 * 30, label: '30d' },
];

function maskKey(k: string) {
  if (k.length <= 8) return '•'.repeat(k.length || 4);
  return `${k.slice(0, 4)}…${k.slice(-4)}`;
}

export function KeyPoolsPage({
  draft,
  onChangeDraft,
  onToast,
  onOpenLogs,
}: {
  draft: GatewayConfig | null;
  onChangeDraft: (updater: (d: GatewayConfig) => void) => void;
  onToast: (msg: string) => void;
  /** Open the usage logs filtered by `query` (upstream_key, upstream_key_failed) */
  onOpenLogs: (query: Record<string, string>) => void;
}) {
  const [revealed, setRevealed] = useState<Record<string, boolean>>({});
  const [newKeyVal, setNewKeyVal] = useState<Record<string, string>>({});
  const [newKeyWeight, setNewKeyWeight] = useState<Record<string, number>>({});
  const [multiMode, setMultiMode] = useState<Record<string, boolean>>({});
  const [bulkVal, setBulkVal] = useState<Record<string, string>>({});

  const [modalOpen, setModalOpen] = useState(false);
  const [newPoolName, setNewPoolName] = useState('');
  const [newPoolKeysText, setNewPoolKeysText] = useState('');

  const [keyHealth, setKeyHealth] = useState<ProviderKeyHealthSnapshot[]>([]);
  const refreshKeyHealth = () => { void api.getProviderKeyHealth().then(setKeyHealth).catch(() => {}); };
  useEffect(() => {
    refreshKeyHealth();
    const interval = window.setInterval(refreshKeyHealth, 5000);
    return () => window.clearInterval(interval);
  }, []);

  const [statHours, setStatHours] = useState(24);
  const [statPool, setStatPool] = useState<string>('');
  const [stats, setStats] = useState<KeyPoolStats | null>(null);
  const [showCharts, setShowCharts] = useState(true);
  useEffect(() => {
    const load = () => { void api.getKeyPoolStats(statHours).then(setStats).catch(() => {}); };
    load();
    const interval = window.setInterval(load, 15000);
    return () => window.clearInterval(interval);
  }, [statHours]);

  if (!draft) {
    return (
      <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-sm text-slate-500">
        Enable <code className="font-mono">[admin] enabled = true</code> to manage API Key Pools.
      </div>
    );
  }

  const pools = Object.entries(draft.api_key_pools).sort(([a], [b]) => a.localeCompare(b));
  const statWindowLabel = STAT_WINDOWS.find((w) => w.hours === statHours)?.label ?? `${statHours}h`;
  // Same window as the stats; the logs page reads `from` as UTC `YYYY-MM-DDTHH:MM`
  const logsQuery = (pool: string, idx: number, errorsOnly = false): Record<string, string> => ({
    upstream_key: poolKeyLabel(pool, idx),
    from: new Date(Date.now() - statHours * 3_600_000).toISOString().slice(0, 16),
    ...(errorsOnly ? { upstream_key_failed: 'true' } : {}),
  });
  const logsLink = (query: Record<string, string>) => ({
    href: buildHref('usage', query),
    onClick: (e: React.MouseEvent) => {
      if (isModifiedEvent(e)) return;
      e.preventDefault();
      onOpenLogs(query);
    },
  });
  const keyDisplayName = (pool: string, idx: number) => {
    const k = draft.api_key_pools[pool]?.keys[idx];
    return `${pool} #${idx + 1}${k ? ` ${maskKey(k.key)}` : ' (removed)'}`;
  };
  const parsedModalKeys = parseBulkKeys(newPoolKeysText);

  const createPool = () => {
    const n = newPoolName.trim();
    if (!n) return onToast('Pool name is required.');
    if (draft.api_key_pools[n]) return onToast(`Pool "${n}" already exists.`);
    if (!parsedModalKeys.length) {
      return onToast('Enter at least one API key (one per line).');
    }
    onChangeDraft((d) => {
      d.api_key_pools[n] = {
        keys: parsedModalKeys.map((k) => ({ key: k.key, weight: k.weight, enabled: true })),
        strategy: 'round_robin',
        header_name: 'Authorization',
        query_param_name: null,
      };
    });
    onToast(`Created pool "${n}" with ${parsedModalKeys.length} key(s).`);
    setModalOpen(false);
    setNewPoolName('');
    setNewPoolKeysText('');
  };

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <div>
          <h2 className="text-base font-semibold">Upstream API Key Pools</h2>
          <p className="text-xs text-slate-500">
            Rotate multiple upstream credentials across Gateway Routes and LLM Providers.
          </p>
        </div>
        <button
          onClick={() => setModalOpen(true)}
          className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
        >
          <Plus className="w-4 h-4" /> Add Pool
        </button>
      </div>

      {pools.length > 0 && (
        <div className="space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <button
              type="button"
              onClick={() => setShowCharts((v) => !v)}
              className="inline-flex items-center gap-1.5 text-sm font-semibold"
            >
              <BarChart3 className="w-4 h-4 text-[#1155CB]" /> Traffic statistics
              <span className="text-xs font-normal text-slate-400">{showCharts ? 'hide charts' : 'show charts'}</span>
            </button>
            <div className="flex items-center gap-2">
              <select
                value={statPool}
                onChange={(e) => setStatPool(e.target.value)}
                className="px-2.5 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              >
                <option value="">All pools</option>
                {pools.map(([name]) => (
                  <option key={name} value={name}>{name}</option>
                ))}
              </select>
              <div className="flex rounded-lg border border-slate-200 dark:border-slate-700 overflow-hidden text-xs">
                {STAT_WINDOWS.map((w) => (
                  <button
                    key={w.hours}
                    type="button"
                    onClick={() => setStatHours(w.hours)}
                    className={`px-2.5 py-1.5 ${
                      statHours === w.hours
                        ? 'bg-[#1155CB] text-white'
                        : 'bg-white dark:bg-slate-900 text-slate-500'
                    }`}
                  >
                    {w.label}
                  </button>
                ))}
              </div>
            </div>
          </div>
          {showCharts && stats && (
            <Suspense fallback={<div className="h-64 rounded-xl border border-slate-200 dark:border-slate-800 animate-pulse" />}>
              <KeyPoolCharts
                stats={stats}
                pool={statPool || null}
                keyName={(k) => keyDisplayName(k.pool, k.key_index)}
                onOpenKey={(k) => onOpenLogs(logsQuery(k.pool, k.key_index))}
              />
            </Suspense>
          )}
        </div>
      )}

      {pools.length === 0 ? (
        <div className="p-10 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center text-sm text-slate-400">
          No API key pools configured.
        </div>
      ) : (
        pools.map(([name, pool]) => {
          const usedRoutes = draft.routes
            .filter((r) => r.api_key_pool === name)
            .map((r) => `route:${r.name || r.path}`);
          const usedGroupProviders = Object.entries(draft.gateways || {}).flatMap(([gwId, gw]) =>
            Object.entries(gw.providers || {})
              .filter(([, p]) => p.api_key_pool === name)
              .map(([pName]) => `${gwId}:${pName}`),
          );
          const usedLegacyProviders = Object.entries(draft.llm.providers)
            .filter(([pName, p]) => p.api_key_pool === name && !usedGroupProviders.includes(`llm:${pName}`))
            .map(([pName]) => `llm:${pName}`);
          const usedBy = [...usedRoutes, ...usedGroupProviders, ...usedLegacyProviders];
          const mode = pool.query_param_name ? 'query' : 'header';
          const isMulti = !!multiMode[name];
          const parsedBulk = parseBulkKeys(bulkVal[name] || '', newKeyWeight[name] ?? 1);

          return (
            <div
              key={name}
              className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden"
            >
              <div className="px-4 py-3 border-b border-slate-200 dark:border-slate-800 flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2 flex-wrap">
                  <span className="font-mono font-semibold text-sm">{name}</span>
                  <StrategyBadge strategy={pool.strategy} />
                  {!pool.keys.some((k) => k.enabled) && <Badge tone="red">no enabled keys</Badge>}
                  <span className="text-xs text-slate-400">
                    {usedBy.length ? `used by ${usedBy.join(', ')}` : 'unused'}
                  </span>
                </div>
                <button
                  onClick={() => {
                    if (usedBy.length) {
                      return onToast(`Pool "${name}" is still used by ${usedBy.join(', ')}.`);
                    }
                    onChangeDraft((d) => {
                      delete d.api_key_pools[name];
                    });
                  }}
                  className="inline-flex items-center gap-1 px-2.5 py-1 rounded text-xs text-red-600 border border-slate-200 dark:border-slate-700 hover:bg-red-50 dark:hover:bg-red-950/40"
                >
                  <Trash2 className="w-3 h-3" /> Delete Pool
                </button>
              </div>

              <div className="p-4 grid grid-cols-1 sm:grid-cols-3 gap-3 border-b border-slate-100 dark:border-slate-800">
                <label className="block">
                  <span className="text-xs text-slate-500">Strategy</span>
                  <select
                    value={pool.strategy}
                    onChange={(e) =>
                      onChangeDraft((d) => {
                        d.api_key_pools[name].strategy = e.target.value as ApiKeyStrategy;
                      })
                    }
                    className="mt-1 w-full px-2.5 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  >
                    <option value="round_robin">round_robin</option>
                    <option value="random">random</option>
                    <option value="weight">weight</option>
                  </select>
                </label>
                <label className="block">
                  <span className="text-xs text-slate-500">Inject As</span>
                  <select
                    value={mode}
                    onChange={(e) =>
                      onChangeDraft((d) => {
                        d.api_key_pools[name].query_param_name =
                          e.target.value === 'query'
                            ? d.api_key_pools[name].query_param_name || 'api_key'
                            : null;
                      })
                    }
                    className="mt-1 w-full px-2.5 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  >
                    <option value="header">Header</option>
                    <option value="query">Query parameter</option>
                  </select>
                </label>
                <label className="block">
                  <span className="text-xs text-slate-500">
                    {mode === 'header' ? 'Header Name' : 'Query Param Name'}
                  </span>
                  <input
                    value={mode === 'header' ? pool.header_name : pool.query_param_name || ''}
                    onChange={(e) =>
                      onChangeDraft((d) => {
                        if (mode === 'header') {
                          d.api_key_pools[name].header_name = e.target.value || 'Authorization';
                        } else {
                          d.api_key_pools[name].query_param_name = e.target.value || 'api_key';
                        }
                      })
                    }
                    className="mt-1 w-full px-2.5 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </label>
              </div>

              <table className="w-full text-xs">
                <thead className="bg-slate-50 dark:bg-slate-900/50 text-slate-500">
                  <tr>
                    <th className="text-left px-4 py-2">Key</th>
                    <th className="text-left px-4 py-2">Account ID</th>
                    <th className="text-right px-4 py-2" title={`Upstream attempts in the last ${statWindowLabel}`}>
                      Requests <span className="font-normal text-slate-400">({statWindowLabel})</span>
                    </th>
                    <th className="text-right px-4 py-2">Success</th>
                    <th className="text-right px-4 py-2">Errors</th>
                    <th className="text-right px-4 py-2">Weight</th>
                    <th className="text-center px-4 py-2">Enabled</th>
                    <th className="text-right px-4 py-2">Actions</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                  {pool.keys.map((k, idx) => {
                    const rk = `${name}|${idx}`;
                    const show = !!revealed[rk];
                    const kh = keyHealth.find((key) => key.pool === name && key.key_index === idx);
                    const ks = keyStat(stats, name, idx);
                    const successPct = ks && ks.requests ? (ks.success / ks.requests) * 100 : null;
                    const errorPct = ks && ks.requests ? (ks.errors / ks.requests) * 100 : null;
                    return (
                      <tr key={idx}>
                        <td className="space-y-2 px-4 py-2">
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="font-mono">{show ? k.key : maskKey(k.key)}</span>
                            {kh && !kh.healthy && (
                              <Badge tone="amber">
                                {kh.cooldown_remaining_secs
                                  ? `cooldown ${kh.cooldown_remaining_secs}s`
                                  : 'limit reached'}
                              </Badge>
                            )}
                            {kh?.is_most_failing && <Badge tone="red">Most errors</Badge>}
                            {kh && ((kh.attempts_24h ?? 0) > 0 || kh.total_requests > 0) && (
                              <span className="text-[11px] text-slate-400 tabular-nums">
                                24h fail: {kh.failures_24h ?? 0}/{kh.attempts_24h ?? 0} (
                                {((kh.error_rate ?? 0) * 100).toFixed(1)}%)
                              </span>
                            )}
                          </div>
                          <UpstreamQuota
                            limits={k.limits}
                            onChange={(limits) => onChangeDraft((d) => { d.api_key_pools[name].keys[idx].limits = limits; })}
                            health={kh && quotaKeyMatches(k.key, kh) ? kh : undefined}
                            onReset={refreshKeyHealth}
                            onToast={onToast}
                          />
                        </td>
                        <td className="px-4 py-2">
                          <input
                            value={k.account_id || ''}
                            placeholder="optional"
                            onChange={(e) =>
                              onChangeDraft((d) => {
                                const val = e.target.value.trim();
                                d.api_key_pools[name].keys[idx].account_id = val || undefined;
                              })
                            }
                            className="w-40 px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                          />
                        </td>
                        <td className="px-4 py-2 text-right tabular-nums font-medium">
                          {ks ? ks.requests.toLocaleString() : <span className="text-slate-300 dark:text-slate-600">0</span>}
                          {ks && ks.avg_latency_ms > 0 && (
                            <div className="text-[10px] font-normal text-slate-400">{Math.round(ks.avg_latency_ms)} ms avg</div>
                          )}
                        </td>
                        <td className="px-4 py-2 text-right tabular-nums">
                          <span className={ks?.success ? 'text-green-600 dark:text-green-400' : 'text-slate-300 dark:text-slate-600'}>
                            {(ks?.success ?? 0).toLocaleString()}
                          </span>
                          {successPct !== null && (
                            <div className="text-[10px] text-slate-400">{successPct.toFixed(1)}%</div>
                          )}
                        </td>
                        <td className="px-4 py-2 text-right tabular-nums">
                          {ks?.errors ? (
                            <a
                              {...logsLink(logsQuery(name, idx, true))}
                              className="text-red-600 dark:text-red-400 hover:underline"
                              title={[
                                ks.rate_limited ? `429: ${ks.rate_limited}` : '',
                                ks.auth_errors ? `auth: ${ks.auth_errors}` : '',
                                ks.server_errors ? `5xx: ${ks.server_errors}` : '',
                                ks.last_error_status ? `last: HTTP ${ks.last_error_status}` : '',
                              ].filter(Boolean).join(' · ') || 'Open error logs'}
                            >
                              {ks.errors.toLocaleString()}
                            </a>
                          ) : (
                            <span className="text-slate-300 dark:text-slate-600">0</span>
                          )}
                          {errorPct !== null && ks?.errors ? (
                            <div className="text-[10px] text-slate-400">{errorPct.toFixed(1)}%</div>
                          ) : null}
                        </td>
                        <td className="px-4 py-2 text-right">
                          <input
                            type="number"
                            min={0}
                            value={k.weight}
                            onChange={(e) =>
                              onChangeDraft((d) => {
                                d.api_key_pools[name].keys[idx].weight = Math.max(
                                  0,
                                  Number(e.target.value) || 0,
                                );
                              })
                            }
                            className="w-20 px-2 py-1 text-right rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                          />
                        </td>
                        <td className="px-4 py-2 text-center">
                          <input
                            type="checkbox"
                            checked={k.enabled}
                            onChange={(e) =>
                              onChangeDraft((d) => {
                                d.api_key_pools[name].keys[idx].enabled = e.target.checked;
                              })
                            }
                          />
                        </td>
                        <td className="px-4 py-2 text-right space-x-1 whitespace-nowrap">
                          <a
                            {...logsLink(logsQuery(name, idx))}
                            className="inline-flex items-center gap-1 px-1.5 py-1 rounded border border-slate-200 dark:border-slate-700 text-[#1155CB] dark:text-blue-400 align-middle"
                            title="Open this key's request logs"
                          >
                            <FileText className="w-3 h-3" /> Logs
                          </a>
                          <button
                            onClick={() => setRevealed((p) => ({ ...p, [rk]: !p[rk] }))}
                            className="p-1 rounded border border-slate-200 dark:border-slate-700"
                            title={show ? 'Hide' : 'Show'}
                          >
                            {show ? <EyeOff className="w-3 h-3" /> : <Eye className="w-3 h-3" />}
                          </button>
                          <button
                            onClick={() =>
                              onChangeDraft((d) => {
                                d.api_key_pools[name].keys.splice(idx, 1);
                              })
                            }
                            className="p-1 rounded border border-slate-200 dark:border-slate-700 text-red-600"
                          >
                            <Trash2 className="w-3 h-3" />
                          </button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>

              <div className="p-3 border-t border-slate-100 dark:border-slate-800 space-y-2">
                <div className="flex items-center justify-between text-[11px]">
                  <span className="text-slate-400">
                    {isMulti
                      ? 'Paste one key per line (optional: key,weight)'
                      : 'Add a single key or switch to multi-line paste'}
                  </span>
                  <div className="flex rounded-md border border-slate-200 dark:border-slate-700 overflow-hidden">
                    <button
                      type="button"
                      onClick={() => setMultiMode((p) => ({ ...p, [name]: false }))}
                      className={`px-2 py-0.5 ${
                        !isMulti
                          ? 'bg-[#1155CB] text-white'
                          : 'bg-white dark:bg-slate-900 text-slate-500'
                      }`}
                    >
                      Single
                    </button>
                    <button
                      type="button"
                      onClick={() => setMultiMode((p) => ({ ...p, [name]: true }))}
                      className={`px-2 py-0.5 ${
                        isMulti
                          ? 'bg-[#1155CB] text-white'
                          : 'bg-white dark:bg-slate-900 text-slate-500'
                      }`}
                    >
                      Multi-line
                    </button>
                  </div>
                </div>

                {isMulti ? (
                  <div className="space-y-2">
                    <textarea
                      rows={4}
                      placeholder={'sk-key-1\nsk-key-2,3\nBearer sk-key-3'}
                      value={bulkVal[name] || ''}
                      onChange={(e) => setBulkVal((p) => ({ ...p, [name]: e.target.value }))}
                      className="w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                    <div className="flex items-center justify-between">
                      <span className="text-[11px] text-slate-400">
                        {parsedBulk.length} key(s) detected
                      </span>
                      <button
                        onClick={() => {
                          if (!parsedBulk.length) return onToast('Enter at least one key.');
                          const existingSet = new Set(pool.keys.map((k) => k.key));
                          const toAdd = parsedBulk.filter((k) => !existingSet.has(k.key));
                          if (!toAdd.length) {
                            return onToast('All pasted keys are already in this pool.');
                          }
                          onChangeDraft((d) => {
                            for (const entry of toAdd) {
                              d.api_key_pools[name].keys.push({
                                key: entry.key,
                                weight: entry.weight,
                                enabled: true,
                              });
                            }
                          });
                          setBulkVal((p) => ({ ...p, [name]: '' }));
                          onToast(`Added ${toAdd.length} key(s) to "${name}".`);
                        }}
                        className="px-3 py-1.5 rounded-lg text-xs font-medium bg-slate-900 dark:bg-slate-700 text-white"
                      >
                        Add {parsedBulk.length || ''} Key(s)
                      </button>
                    </div>
                  </div>
                ) : (
                  <div className="flex gap-2">
                    <input
                      type="password"
                      placeholder="New API key value"
                      value={newKeyVal[name] || ''}
                      onChange={(e) => setNewKeyVal((p) => ({ ...p, [name]: e.target.value }))}
                      className="flex-1 px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                    <input
                      type="number"
                      min={0}
                      value={newKeyWeight[name] ?? 1}
                      onChange={(e) =>
                        setNewKeyWeight((p) => ({ ...p, [name]: Number(e.target.value) || 1 }))
                      }
                      className="w-24 px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                    <button
                      onClick={() => {
                        const val = (newKeyVal[name] || '').trim();
                        if (!val) return onToast('Enter a key value.');
                        if (pool.keys.some((k) => k.key === val)) {
                          return onToast('This key is already in the pool.');
                        }
                        onChangeDraft((d) => {
                          d.api_key_pools[name].keys.push({
                            key: val,
                            weight: newKeyWeight[name] ?? 1,
                            enabled: true,
                          });
                        });
                        setNewKeyVal((p) => ({ ...p, [name]: '' }));
                      }}
                      className="px-3 py-1.5 rounded-lg text-xs font-medium bg-slate-900 dark:bg-slate-700 text-white"
                    >
                      Add Key
                    </button>
                  </div>
                )}
              </div>
            </div>
          );
        })
      )}

      <Modal
        open={modalOpen}
        title="Add API Key Pool"
        onClose={() => setModalOpen(false)}
        footer={
          <>
            <button
              onClick={() => setModalOpen(false)}
              className="px-3 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              onClick={createPool}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
            >
              Create Pool ({parsedModalKeys.length} key{parsedModalKeys.length === 1 ? '' : 's'})
            </button>
          </>
        }
      >
        <div className="space-y-3">
          <label className="block">
            <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
              Pool Name
            </span>
            <input
              value={newPoolName}
              onChange={(e) => setNewPoolName(e.target.value)}
              placeholder="openai_pool"
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <div className="flex items-center justify-between">
              <span className="text-xs font-medium text-slate-600 dark:text-slate-300">
                API Keys (one per line, optional <code className="font-mono">key,weight</code>)
              </span>
              <span className="text-[11px] text-slate-400">
                {parsedModalKeys.length} detected
              </span>
            </div>
            <textarea
              rows={5}
              value={newPoolKeysText}
              onChange={(e) => setNewPoolKeysText(e.target.value)}
              placeholder={'sk-key-1\nsk-key-2,3\nBearer sk-key-3'}
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>
      </Modal>
    </div>
  );
}
