import { Select, SelectItem } from '../shared/ui/Select';
import { useCallback, useEffect, useState } from 'react';
import { Bell, CheckCircle2, Plus, RefreshCw, Send, Trash2, AlertTriangle } from 'lucide-react';
import { Badge } from '../components/Badges';
import { api } from '../lib/api';
import type {
  ActiveAlertState,
  AlertChannelConfig,
  AlertChannelKind,
  AlertEventRow,
  AlertRuleConfig,
  AlertRuleKind,
  AlertsConfig,
  GatewayConfig,
} from '../types';

const DEFAULT_ALERTS: AlertsConfig = {
  enabled: false,
  check_interval_secs: 60,
  cooldown_secs: 1800,
  channels: [],
  rules: [],
};

function normalizeAlerts(cfg: Partial<AlertsConfig> | null | undefined): AlertsConfig {
  return {
    ...DEFAULT_ALERTS,
    ...(cfg ?? {}),
    channels: cfg?.channels ?? [],
    rules: (cfg?.rules ?? []).map((r) => ({ ...r, channels: r.channels ?? [] })),
  };
}

const ALL_RULE_KINDS: { kind: AlertRuleKind; label: string; help: string }[] = [
  {
    kind: 'combo_slo_breach',
    label: 'Combo SLO Breach',
    help: 'Fires when compute_combo_slo marks a combo as breach; resolves on return to ok.',
  },
  {
    kind: 'provider_keys_exhausted',
    label: 'Provider Keys Exhausted',
    help: 'Fires when every enabled key of a provider is in cooldown.',
  },
  {
    kind: 'oauth_refresh_failed',
    label: 'OAuth Refresh Failed',
    help: 'Push alert when an OAuth connection fails token refresh or requires re-auth.',
  },
  {
    kind: 'quota_threshold',
    label: 'Upstream Quota Threshold',
    help: 'Fires when upstream key usage reaches >= threshold_pct % of its configured limit.',
  },
  {
    kind: 'compute_host',
    label: 'Compute Host',
    help: 'SSH disconnected, Ollama unavailable, VRAM above 95%, root disk at 95% or GPU at 85°C.',
  },
  {
    kind: 'gateway_error_rate',
    label: 'Gateway Error Rate',
    help: 'Fires when gateway 4xx/5xx ratio over window_secs meets error_rate with min_requests.',
  },
];

export function AlertsPage({
  draft,
  onChangeDraft,
  onToast,
}: {
  draft: GatewayConfig | null;
  onChangeDraft: (fn: (d: GatewayConfig) => void) => void;
  onToast: (msg: string) => void;
}) {
  // The server omits empty `channels` / `rules`, and configs without an [alerts] block send a partial
  // object, so normalize before reading `.length`.
  const alerts: AlertsConfig = normalizeAlerts(draft?.alerts);
  const [firing, setFiring] = useState<ActiveAlertState[]>([]);
  const [runtimeEnabled, setRuntimeEnabled] = useState<boolean>(false);
  const [events, setEvents] = useState<AlertEventRow[]>([]);
  const [loading, setLoading] = useState(false);
  const [testingChannel, setTestingChannel] = useState<string | null>(null);
  const [testResults, setTestResults] = useState<Record<string, { ok: boolean; detail: string }>>(
    {},
  );

  const refreshData = useCallback(async () => {
    setLoading(true);
    try {
      const [st, ev] = await Promise.all([api.getAlertState(), api.getAlertEvents(50)]);
      setRuntimeEnabled(st.enabled);
      setFiring(st.firing);
      setEvents(ev.events);
    } catch (e) {
      onToast((e as Error).message);
    } finally {
      setLoading(false);
    }
  }, [onToast]);

  useEffect(() => {
    refreshData();
  }, [refreshData]);

  const patchAlerts = (fn: (cfg: AlertsConfig) => void) => {
    onChangeDraft((d) => {
      d.alerts = normalizeAlerts(d.alerts);
      fn(d.alerts);
    });
  };

  const addChannel = (kind: AlertChannelKind) => {
    const existingIds = new Set(alerts.channels.map((c) => c.id));
    let n = alerts.channels.length + 1;
    let candidate = `${kind === 'telegram' ? 'tg' : 'hook'}-${n}`;
    while (existingIds.has(candidate)) {
      n += 1;
      candidate = `${kind === 'telegram' ? 'tg' : 'hook'}-${n}`;
    }
    const ch: AlertChannelConfig =
      kind === 'telegram'
        ? {
            id: candidate,
            kind: 'telegram',
            bot_token: '$TELEGRAM_BOT_TOKEN',
            chat_id: '$TELEGRAM_CHAT_ID',
            enabled: true,
          }
        : {
            id: candidate,
            kind: 'webhook',
            url: '$ALERT_WEBHOOK_URL',
            enabled: true,
          };
    patchAlerts((cfg) => {
      cfg.channels.push(ch);
    });
  };

  const addRule = () => {
    const firstCh = alerts.channels[0]?.id;
    const rule: AlertRuleConfig = {
      kind: 'combo_slo_breach',
      channels: firstCh ? [firstCh] : [],
      enabled: true,
    };
    patchAlerts((cfg) => {
      cfg.rules.push(rule);
    });
  };

  const runTestChannel = async (channelId: string) => {
    setTestingChannel(channelId);
    try {
      const res = await api.testAlertChannel(channelId, alerts);
      const first = res.results[0];
      const detail = res.ok
        ? `Sent (${first?.status_code ?? 200})`
        : first?.error || 'Delivery failed';
      setTestResults((prev) => ({ ...prev, [channelId]: { ok: res.ok, detail } }));
      onToast(res.ok ? `Test alert sent to ${channelId}` : `Test alert failed: ${detail}`);
      await refreshData();
    } catch (e) {
      const msg = (e as Error).message;
      setTestResults((prev) => ({ ...prev, [channelId]: { ok: false, detail: msg } }));
      onToast(msg);
    } finally {
      setTestingChannel(null);
    }
  };

  return (
    <div className="space-y-5 text-xs">
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-lg font-semibold text-slate-900 dark:text-white flex items-center gap-2">
            <Bell className="w-5 h-5 text-[#1155CB]" />
            Alerts &amp; Notifications
          </h1>
          <p className="text-slate-500 mt-0.5">
            Telegram &amp; webhook alerting for combo SLO breaches, key exhaustion, OAuth refresh
            failures, upstream quota thresholds, and gateway error rates.
          </p>
        </div>
        <button
          type="button"
          onClick={refreshData}
          disabled={loading}
          className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-[#111827] hover:border-[#1155CB]"
        >
          <RefreshCw className={`w-3.5 h-3.5 ${loading ? 'animate-spin' : ''}`} />
          Refresh state &amp; history
        </button>
      </div>

      {/* Currently Firing Panel */}
      <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-2.5">
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-2">
            <span className="text-sm font-semibold">Currently Firing</span>
            <Badge tone={firing.length > 0 ? 'red' : 'emerald'}>
              {firing.length} active
            </Badge>
          </div>
          <Badge tone={runtimeEnabled ? 'blue' : 'neutral'}>
            Engine: {runtimeEnabled ? 'enabled' : 'disabled in active config'}
          </Badge>
        </div>
        {firing.length === 0 ? (
          <div className="flex items-center gap-2 text-emerald-700 dark:text-emerald-300 py-1">
            <CheckCircle2 className="w-4 h-4" />
            <span>No alerts currently firing.</span>
          </div>
        ) : (
          <div className="space-y-2">
            {firing.map((a) => (
              <div
                key={a.alert_key}
                className="p-3 rounded-lg border border-red-200 dark:border-red-900/60 bg-red-50/50 dark:bg-red-950/20 flex flex-wrap items-start justify-between gap-2"
              >
                <div className="space-y-0.5">
                  <div className="flex items-center gap-2">
                    <AlertTriangle className="w-3.5 h-3.5 text-red-600" />
                    <span className="font-mono font-semibold">{a.alert_key}</span>
                  </div>
                  <div className="text-slate-700 dark:text-slate-200">{a.message}</div>
                </div>
                <div className="text-[11px] font-mono text-slate-500 text-right">
                  <div>Fired: {a.fired_at}</div>
                  <div>Notified: {a.last_notified_at}</div>
                </div>
              </div>
            ))}
          </div>
        )}
      </div>

      {/* Global Settings */}
      <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3">
        <div className="text-sm font-semibold">Global Settings (Draft Config)</div>
        <div className="grid grid-cols-1 sm:grid-cols-3 gap-3 items-end">
          <label className="inline-flex items-center gap-2 py-1.5">
            <input
              type="checkbox"
              checked={alerts.enabled}
              onChange={(e) =>
                patchAlerts((cfg) => {
                  cfg.enabled = e.target.checked;
                })
              }
            />
            <span className="font-medium">Enable Alert Evaluator &amp; Delivery</span>
          </label>
          <label className="block">
            <span className="text-slate-500">Check Interval (secs)</span>
            <input
              type="number"
              min={1}
              value={alerts.check_interval_secs}
              onChange={(e) =>
                patchAlerts((cfg) => {
                  cfg.check_interval_secs = Math.max(1, Number(e.target.value) || 60);
                })
              }
              className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-slate-500">Cooldown Window (secs)</span>
            <input
              type="number"
              min={0}
              value={alerts.cooldown_secs}
              onChange={(e) =>
                patchAlerts((cfg) => {
                  cfg.cooldown_secs = Math.max(0, Number(e.target.value) || 0);
                })
              }
              className="mt-1 w-full px-2.5 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>
      </div>

      {/* Channels Editor */}
      <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <div className="text-sm font-semibold">Notification Channels ({alerts.channels.length})</div>
            <p className="text-slate-500">
              Use <code className="font-mono">$ENV_VAR</code> references for secrets so raw tokens are never saved into config.
            </p>
          </div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => addChannel('telegram')}
              className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
            >
              <Plus className="w-3.5 h-3.5" /> Add Telegram
            </button>
            <button
              type="button"
              onClick={() => addChannel('webhook')}
              className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
            >
              <Plus className="w-3.5 h-3.5" /> Add Webhook
            </button>
          </div>
        </div>

        {alerts.channels.length === 0 ? (
          <p className="text-slate-400">No channels configured yet.</p>
        ) : (
          <div className="space-y-2.5">
            {alerts.channels.map((ch, idx) => {
              const testRes = testResults[ch.id];
              return (
                <div
                  key={idx}
                  className="p-3 rounded-lg border border-slate-200 dark:border-slate-800 space-y-2"
                >
                  <div className="flex flex-wrap items-center gap-2">
                    <input
                      value={ch.id}
                      onChange={(e) =>
                        patchAlerts((cfg) => {
                          const prevId = cfg.channels[idx].id;
                          const nextId = e.target.value;
                          cfg.channels[idx].id = nextId;
                          for (const rule of cfg.rules) {
                            rule.channels = rule.channels.map((c) => (c === prevId ? nextId : c));
                          }
                        })
                      }
                      placeholder="channel id"
                      className="w-32 px-2 py-1 font-mono font-semibold rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                    <Badge tone={ch.kind === 'telegram' ? 'blue' : 'purple'}>{ch.kind}</Badge>
                    <label className="inline-flex items-center gap-1">
                      <input
                        type="checkbox"
                        checked={ch.enabled}
                        onChange={(e) =>
                          patchAlerts((cfg) => {
                            cfg.channels[idx].enabled = e.target.checked;
                          })
                        }
                      />
                      <span>Enabled</span>
                    </label>
                    <div className="ml-auto flex items-center gap-2">
                      {testRes && (
                        <Badge tone={testRes.ok ? 'emerald' : 'red'}>{testRes.detail}</Badge>
                      )}
                      <button
                        type="button"
                        disabled={testingChannel === ch.id || !ch.id.trim()}
                        onClick={() => runTestChannel(ch.id)}
                        className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-slate-300 dark:border-slate-700 hover:border-[#1155CB] disabled:opacity-40"
                      >
                        <Send className="w-3 h-3" />
                        {testingChannel === ch.id ? 'Sending…' : 'Send test'}
                      </button>
                      <button
                        type="button"
                        aria-label="Delete channel"
                        onClick={() =>
                          patchAlerts((cfg) => {
                            const removed = cfg.channels[idx].id;
                            cfg.channels.splice(idx, 1);
                            for (const rule of cfg.rules) {
                              rule.channels = rule.channels.filter((c) => c !== removed);
                            }
                          })
                        }
                        className="p-1 text-red-500"
                      >
                        <Trash2 className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  </div>

                  {ch.kind === 'telegram' ? (
                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                      <label className="block">
                        <span className="text-[11px] text-slate-500">Bot Token ($ENV recommended)</span>
                        <input
                          value={ch.bot_token || ''}
                          onChange={(e) =>
                            patchAlerts((cfg) => {
                              cfg.channels[idx].bot_token = e.target.value || null;
                            })
                          }
                          placeholder="$TELEGRAM_BOT_TOKEN"
                          className="mt-0.5 w-full px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                      <label className="block">
                        <span className="text-[11px] text-slate-500">Chat ID ($ENV recommended)</span>
                        <input
                          value={ch.chat_id || ''}
                          onChange={(e) =>
                            patchAlerts((cfg) => {
                              cfg.channels[idx].chat_id = e.target.value || null;
                            })
                          }
                          placeholder="$TELEGRAM_CHAT_ID"
                          className="mt-0.5 w-full px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                    </div>
                  ) : (
                    <label className="block">
                      <span className="text-[11px] text-slate-500">Webhook URL ($ENV or https://...)</span>
                      <input
                        value={ch.url || ''}
                        onChange={(e) =>
                          patchAlerts((cfg) => {
                            cfg.channels[idx].url = e.target.value || null;
                          })
                        }
                        placeholder="$ALERT_WEBHOOK_URL"
                        className="mt-0.5 w-full px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* Rules Editor */}
      <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-3">
        <div className="flex items-center justify-between">
          <div className="text-sm font-semibold">Alert Rules ({alerts.rules.length})</div>
          <button
            type="button"
            onClick={addRule}
            className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
          >
            <Plus className="w-3.5 h-3.5" /> Add Rule
          </button>
        </div>

        {alerts.rules.length === 0 ? (
          <p className="text-slate-400">No alert rules configured.</p>
        ) : (
          <div className="space-y-2.5">
            {alerts.rules.map((rule, idx) => {
              const meta = ALL_RULE_KINDS.find((r) => r.kind === rule.kind);
              return (
                <div
                  key={idx}
                  className="p-3 rounded-lg border border-slate-200 dark:border-slate-800 space-y-2"
                >
                  <div className="flex flex-wrap items-center gap-2.5">
                    <Select aria-label="Alert type"
                      value={rule.kind}
                      onValueChange={(nextValue) =>
                        patchAlerts((cfg) => {
                          cfg.rules[idx].kind = nextValue as AlertRuleKind;
                        })
                      }
                      className="font-mono"
                    >
                      {ALL_RULE_KINDS.map((rk) => (
                        <SelectItem key={rk.kind} value={rk.kind}>
                          {rk.kind} ({rk.label})
                        </SelectItem>
                      ))}
                    </Select>
                    <label className="inline-flex items-center gap-1">
                      <input
                        type="checkbox"
                        checked={rule.enabled}
                        onChange={(e) =>
                          patchAlerts((cfg) => {
                            cfg.rules[idx].enabled = e.target.checked;
                          })
                        }
                      />
                      <span>Enabled</span>
                    </label>
                    <button
                      type="button"
                      aria-label="Delete rule"
                      onClick={() =>
                        patchAlerts((cfg) => {
                          cfg.rules.splice(idx, 1);
                        })
                      }
                      className="ml-auto p-1 text-red-500"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </button>
                  </div>

                  {meta && <div className="text-[11px] text-slate-500">{meta.help}</div>}

                  <div className="flex flex-wrap items-center gap-3">
                    <span className="text-slate-500 font-medium">Channels:</span>
                    {alerts.channels.length === 0 ? (
                      <span className="text-amber-600">Add a channel first</span>
                    ) : (
                      alerts.channels.map((c) => {
                        const checked = rule.channels.includes(c.id);
                        return (
                          <label key={c.id} className="inline-flex items-center gap-1 font-mono">
                            <input
                              type="checkbox"
                              checked={checked}
                              onChange={(e) =>
                                patchAlerts((cfg) => {
                                  const set = new Set(cfg.rules[idx].channels);
                                  if (e.target.checked) set.add(c.id);
                                  else set.delete(c.id);
                                  cfg.rules[idx].channels = Array.from(set);
                                })
                              }
                            />
                            <span>{c.id}</span>
                          </label>
                        );
                      })
                    )}
                  </div>

                  {rule.kind === 'quota_threshold' && (
                    <label className="inline-flex items-center gap-2">
                      <span className="text-slate-500">Threshold %</span>
                      <input
                        type="number"
                        min={1}
                        max={100}
                        value={rule.threshold_pct ?? 80}
                        onChange={(e) =>
                          patchAlerts((cfg) => {
                            cfg.rules[idx].threshold_pct = Number(e.target.value) || 80;
                          })
                        }
                        className="w-20 px-2 py-0.5 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                  )}

                  {rule.kind === 'combo_slo_breach' && (
                    <label className="inline-flex items-center gap-2">
                      <span className="text-slate-500">SLO Window (secs)</span>
                      <input
                        type="number"
                        min={60}
                        value={rule.window_secs ?? 3600}
                        onChange={(e) =>
                          patchAlerts((cfg) => {
                            cfg.rules[idx].window_secs = Number(e.target.value) || 3600;
                          })
                        }
                        className="w-24 px-2 py-0.5 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    </label>
                  )}

                  {rule.kind === 'gateway_error_rate' && (
                    <div className="flex flex-wrap items-center gap-3">
                      <label className="inline-flex items-center gap-1.5">
                        <span className="text-slate-500">Error rate (0-1)</span>
                        <input
                          type="number"
                          step="0.05"
                          min={0.01}
                          max={1}
                          value={rule.error_rate ?? 0.5}
                          onChange={(e) =>
                            patchAlerts((cfg) => {
                              cfg.rules[idx].error_rate = Number(e.target.value) || 0.5;
                            })
                          }
                          className="w-20 px-2 py-0.5 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                      <label className="inline-flex items-center gap-1.5">
                        <span className="text-slate-500">Min requests</span>
                        <input
                          type="number"
                          min={1}
                          value={rule.min_requests ?? 20}
                          onChange={(e) =>
                            patchAlerts((cfg) => {
                              cfg.rules[idx].min_requests = Number(e.target.value) || 20;
                            })
                          }
                          className="w-20 px-2 py-0.5 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                      <label className="inline-flex items-center gap-1.5">
                        <span className="text-slate-500">Window (secs)</span>
                        <input
                          type="number"
                          min={1}
                          value={rule.window_secs ?? 300}
                          onChange={(e) =>
                            patchAlerts((cfg) => {
                              cfg.rules[idx].window_secs = Number(e.target.value) || 300;
                            })
                          }
                          className="w-20 px-2 py-0.5 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                        />
                      </label>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* Event History */}
      <div className="p-4 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 space-y-2.5">
        <div className="text-sm font-semibold">Alert Event History ({events.length})</div>
        {events.length === 0 ? (
          <p className="text-slate-400">No alert notifications recorded yet.</p>
        ) : (
          <div className="overflow-x-auto border border-slate-200 dark:border-slate-800 rounded-lg">
            <table className="w-full text-left">
              <thead className="bg-slate-50 dark:bg-slate-900/60 text-slate-500">
                <tr>
                  <th className="px-2.5 py-2 font-medium">Time</th>
                  <th className="px-2.5 py-2 font-medium">Kind</th>
                  <th className="px-2.5 py-2 font-medium">Subject</th>
                  <th className="px-2.5 py-2 font-medium">Status</th>
                  <th className="px-2.5 py-2 font-medium">Message</th>
                  <th className="px-2.5 py-2 font-medium">Channels</th>
                  <th className="px-2.5 py-2 font-medium">Delivery</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-200 dark:divide-slate-800">
                {events.map((ev) => {
                  const tone =
                    ev.status === 'resolved'
                      ? 'emerald'
                      : ev.status === 'test'
                        ? 'blue'
                        : 'red';
                  return (
                    <tr key={ev.id}>
                      <td className="px-2.5 py-2 font-mono whitespace-nowrap">{ev.at}</td>
                      <td className="px-2.5 py-2 font-mono">{ev.kind}</td>
                      <td className="px-2.5 py-2 font-mono">{ev.subject}</td>
                      <td className="px-2.5 py-2">
                        <Badge tone={tone}>{ev.status}</Badge>
                      </td>
                      <td className="px-2.5 py-2 max-w-xs">{ev.message}</td>
                      <td className="px-2.5 py-2 font-mono">{ev.channels.join(', ')}</td>
                      <td className="px-2.5 py-2 font-mono text-[11px] max-w-xs truncate" title={ev.delivery_result}>
                        {ev.delivery_result}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </div>
  );
}
