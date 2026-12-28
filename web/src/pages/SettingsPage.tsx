import { useEffect, useState } from 'react';
import { LogStoreSettings } from '../components/LogStoreSettings';
import { HostSettings } from '../features/hosts/HostSettings';
import { Plus, Trash2 } from 'lucide-react';
import { Modal } from '../components/Drawer';
import { api, generateAccessToken, getBasePath, getConfigSource, type ConfigSourceStatus } from '../lib/api';
import { SourceBadge } from '../features/config-history/SourceBadge';
import { buildHref, isModifiedEvent, type NavTab } from '../lib/router';
import type { CaptureConfig, CaptureRuleConfig, GatewayConfig, UiStatus } from '../types';

function PasswordSignIn({
  hash,
  onChange,
}: {
  hash?: string;
  onChange: (hash: string | undefined) => void;
}) {
  const [value, setValue] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const apply = async () => {
    setBusy(true);
    setError('');
    try {
      onChange((await api.hashPassword(value)).password_hash);
      setValue('');
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="space-y-1.5">
      <span className="text-xs text-slate-500">
        PIN / password sign-in:{' '}
        <b className="text-slate-700 dark:text-slate-200">{hash ? 'set' : 'not set'}</b>. Users
        enter it in Access Token to get a 30-day session. Stored as an Argon2 hash; changing it
        or the tokens signs every session out. Applies after you save the configuration.
      </span>
      <div className="flex flex-wrap gap-2">
        <input
          type="password"
          autoComplete="new-password"
          placeholder={hash ? 'New PIN or password' : 'PIN or password (min 6 characters)'}
          value={value}
          onChange={(e) => setValue(e.target.value)}
          className="flex-1 min-w-[12rem] px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
        />
        <button
          type="button"
          disabled={value.length < 6 || busy}
          onClick={() => void apply()}
          className="px-3 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white disabled:opacity-50"
        >
          {hash ? 'Change' : 'Set'}
        </button>
        {hash && (
          <button
            type="button"
            onClick={() => onChange(undefined)}
            className="px-3 py-1.5 rounded-lg text-xs text-red-600 border border-slate-200 dark:border-slate-700"
          >
            Remove
          </button>
        )}
      </div>
      {error && <p className="text-xs text-red-600">{error}</p>}
    </div>
  );
}

function RotateAccessToken({
  tokens,
  onChange,
}: {
  tokens: string[];
  onChange: (tokens: string[]) => void;
}) {
  const [fresh, setFresh] = useState('');
  const [copied, setCopied] = useState(false);
  const create = (replace: boolean) => {
    const token = generateAccessToken();
    setFresh(token);
    setCopied(false);
    onChange(replace ? [token] : [token, ...tokens.filter((t) => t !== token)]);
  };
  const copy = async () => {
    await navigator.clipboard.writeText(fresh);
    setCopied(true);
  };
  return (
    <div className="space-y-1.5">
      <div className="flex flex-wrap items-center gap-2">
        <button
          type="button"
          onClick={() => {
            if (
              tokens.length === 0 ||
              window.confirm(
                'Replace every accepted token with a new one? After you save, clients still using an old token (and every PIN session) stop working.',
              )
            )
              create(true);
          }}
          className="px-3 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
        >
          Rotate token
        </button>
        <button
          type="button"
          onClick={() => create(false)}
          className="px-3 py-1.5 rounded-lg text-xs border border-slate-200 dark:border-slate-700"
        >
          Add new token
        </button>
        <span className="text-xs text-slate-500">
          Rotate replaces all tokens; Add keeps the old ones so clients can move over first.
        </span>
      </div>
      {fresh && (
        <div className="rounded-lg border border-amber-300 bg-amber-50 dark:bg-amber-950/30 dark:border-amber-800 p-2 space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <code className="flex-1 min-w-[12rem] break-all text-xs font-mono">{fresh}</code>
            <button
              type="button"
              onClick={() => void copy()}
              className="px-2 py-1 rounded text-xs border border-slate-300 dark:border-slate-700"
            >
              {copied ? 'Copied' : 'Copy'}
            </button>
          </div>
          <p className="text-xs text-amber-800 dark:text-amber-300">
            Copy it now and update your clients. Takes effect after you save the configuration;
            this browser switches to the new token automatically.
          </p>
        </div>
      )}
    </div>
  );
}

function formatStorageBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function ensureCaptureConfig(d: GatewayConfig): CaptureConfig {
  if (!d.capture) {
    d.capture = {
      enabled: false,
      include_stream_chunks: false,
      include_binary: false,
      only_errors: false,
      retention_days: 7,
      max_storage_mb: 1024,
      max_body_kb: 256,
      queue_size: 1000,
      redact_headers: [],
      redact_json_paths: [],
      redact_patterns: ['email', 'phone', 'card'],
      rules: [],
    };
  }
  if (!Array.isArray(d.capture.rules)) d.capture.rules = [];
  if (!Array.isArray(d.capture.redact_headers)) d.capture.redact_headers = [];
  if (!Array.isArray(d.capture.redact_json_paths)) d.capture.redact_json_paths = [];
  if (!Array.isArray(d.capture.redact_patterns)) d.capture.redact_patterns = [];
  return d.capture;
}

const DEFAULT_CAPTURE: CaptureConfig = {
  enabled: false,
  include_stream_chunks: false,
  include_binary: false,
  only_errors: false,
  retention_days: 7,
  max_storage_mb: 1024,
  max_body_kb: 256,
  queue_size: 1000,
  redact_headers: [],
  redact_json_paths: [],
  redact_patterns: ['email', 'phone', 'card'],
  rules: [],
};

function ConfigSourceCard({ onNavigate }: { onNavigate?: (tab: NavTab) => void }) {
  const [source, setSource] = useState<ConfigSourceStatus | null>(null);
  useEffect(() => {
    getConfigSource().then(setSource).catch(() => setSource(null));
  }, []);
  if (!source) return null;
  return (
    <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 flex flex-wrap items-center justify-between gap-2">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="text-sm font-semibold">Config source</h2>
        <SourceBadge status={source} />
      </div>
      <a
        href={buildHref('config-history')}
        onClick={(e) => {
          if (!onNavigate || isModifiedEvent(e)) return;
          e.preventDefault();
          onNavigate('config-history');
        }}
        className="text-xs text-[#1155CB] hover:underline"
      >
        Config History
      </a>
    </div>
  );
}

export function SettingsPage({
  draft,
  status,
  onChangeDraft,
  onToast,
  onNavigate,
}: {
  draft: GatewayConfig | null;
  status?: UiStatus | null;
  onChangeDraft: (updater: (d: GatewayConfig) => void) => void;
  onToast?: (msg: string) => void;
  onNavigate?: (tab: NavTab) => void;
}) {
  const [captureBytes, setCaptureBytes] = useState<number>(0);
  const [captureCount, setCaptureCount] = useState<number>(0);
  const [purgeModalOpen, setPurgeModalOpen] = useState(false);
  const [purging, setPurging] = useState(false);

  const loadCaptureStats = () => {
    api
      .getCaptureStats()
      .then((s) => {
        setCaptureBytes(s.storage_bytes || 0);
        setCaptureCount(s.total_count || 0);
      })
      .catch(() => {});
  };

  useEffect(() => {
    loadCaptureStats();
  }, []);

  if (!draft) {
    return (
      <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-sm text-slate-500">
        Enable <code className="font-mono">[admin] enabled = true</code> to edit gateway settings.
      </div>
    );
  }

  return (
    <div className="space-y-4">
      <ConfigSourceCard onNavigate={onNavigate} />
      <HostSettings draft={draft} update={onChangeDraft} />
      {/* LLM Router Settings */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-5 space-y-4">
        <div className="flex items-center justify-between">
          <div>
            <h2 className="text-sm font-semibold">LLM Model Router Settings</h2>
            <p className="text-xs text-slate-500">
              Global defaults for OpenAI &amp; Anthropic endpoints, SQLite storage, and circuit
              breakers.
            </p>
          </div>
          <label className="inline-flex items-center gap-2 text-xs font-medium">
            <input
              type="checkbox"
              checked={draft.llm.enabled}
              onChange={(e) =>
                onChangeDraft((d) => {
                  d.llm.enabled = e.target.checked;
                })
              }
            />
            Enable LLM Router
          </label>
        </div>

        <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-5 gap-3">
          <label className="block">
            <span className="text-xs text-slate-500">API Path Prefix</span>
            <input
              value={draft.llm.path_prefix}
              onChange={(e) =>
                onChangeDraft((d) => {
                  d.llm.path_prefix = e.target.value;
                })
              }
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block lg:col-span-2">
            <span className="text-xs text-slate-500">SQLite Database Path</span>
            <input
              value={draft.llm.db_path}
              onChange={(e) =>
                onChangeDraft((d) => {
                  d.llm.db_path = e.target.value;
                })
              }
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs text-slate-500">Default Timeout (s)</span>
            <input
              type="number"
              min={1}
              value={draft.llm.default_timeout_seconds}
              onChange={(e) =>
                onChangeDraft((d) => {
                  d.llm.default_timeout_seconds = Math.max(1, Number(e.target.value) || 120);
                })
              }
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs text-slate-500">Cooldown / Max Retries</span>
            <div className="mt-1 flex gap-2">
              <input
                type="number"
                min={0}
                value={draft.llm.default_cooldown_seconds}
                onChange={(e) =>
                  onChangeDraft((d) => {
                    d.llm.default_cooldown_seconds = Math.max(0, Number(e.target.value) || 0);
                  })
                }
                title="Cooldown seconds"
                className="w-1/2 px-2.5 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
              <input
                type="number"
                min={0}
                value={draft.llm.default_max_retries}
                onChange={(e) =>
                  onChangeDraft((d) => {
                    d.llm.default_max_retries = Math.max(0, Number(e.target.value) || 0);
                  })
                }
                title="Max retries"
                className="w-1/2 px-2.5 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
            </div>
          </label>
        </div>
      </div>

      {/* Server Settings */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-5 space-y-4">
        <h2 className="text-sm font-semibold">Server Listener</h2>
        <div className="grid grid-cols-1 sm:grid-cols-5 gap-3">
          <label className="block">
            <span className="text-xs text-slate-500">Name</span>
            <input
              value={draft.server.name || ''}
              onChange={(e) =>
                onChangeDraft((d) => {
                  d.server.name = e.target.value || null;
                })
              }
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs text-slate-500">Host</span>
            <input
              value={draft.server.host}
              onChange={(e) =>
                onChangeDraft((d) => {
                  d.server.host = e.target.value;
                })
              }
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs text-slate-500">Port</span>
            <input
              type="number"
              min={1}
              max={65535}
              value={draft.server.port}
              onChange={(e) =>
                onChangeDraft((d) => {
                  d.server.port = Math.max(1, Number(e.target.value) || 8080);
                })
              }
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs text-slate-500">Proxy Timeout (s)</span>
            <input
              type="number"
              min={1}
              value={draft.server.timeout}
              onChange={(e) =>
                onChangeDraft((d) => {
                  d.server.timeout = Math.max(1, Number(e.target.value) || 30);
                })
              }
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs text-slate-500">Max Request Body (MB)</span>
            <input
              type="number"
              min={1}
              max={1024}
              value={draft.server.max_body_mb}
              onChange={(e) =>
                onChangeDraft((d) => {
                  d.server.max_body_mb = Math.min(1024, Math.max(1, Math.floor(Number(e.target.value)) || 32));
                })
              }
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>
      </div>

      {/* Master Access Token Guard */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-5 space-y-3">
        <div className="flex items-center justify-between">
          <h2 className="text-sm font-semibold">Master Access Token Guard</h2>
          <label className="inline-flex items-center gap-2 text-xs font-medium">
            <input
              type="checkbox"
              checked={draft.master_access_token.enabled}
              onChange={(e) =>
                onChangeDraft((d) => {
                  d.master_access_token.enabled = e.target.checked;
                })
              }
            />
            Require Token
          </label>
        </div>
        <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
          <label className="block">
            <span className="text-xs text-slate-500">Header Name</span>
            <input
              value={draft.master_access_token.header_name}
              onChange={(e) =>
                onChangeDraft((d) => {
                  d.master_access_token.header_name = e.target.value;
                })
              }
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block sm:col-span-2">
            <span className="text-xs text-slate-500">Accepted Tokens (one per line)</span>
            <textarea
              rows={3}
              value={(draft.master_access_token.tokens || []).join('\n')}
              onChange={(e) =>
                onChangeDraft((d) => {
                  d.master_access_token.tokens = e.target.value
                    .split('\n')
                    .map((s) => s.trim())
                    .filter(Boolean);
                })
              }
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </div>
        <RotateAccessToken
          tokens={draft.master_access_token.tokens || []}
          onChange={(tokens) =>
            onChangeDraft((d) => {
              d.master_access_token.tokens = tokens;
            })
          }
        />
        <PasswordSignIn
          hash={draft.master_access_token.password_hash}
          onChange={(hash) =>
            onChangeDraft((d) => {
              if (hash) d.master_access_token.password_hash = hash;
              else delete d.master_access_token.password_hash;
            })
          }
        />
      </div>

      {/* Built-in Endpoints */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-5 space-y-3">
        <h2 className="text-sm font-semibold">Built-in Endpoints</h2>
        {(
          [
            ['health', 'Health check'],
            ['metrics', 'Prometheus metrics'],
            ['admin', 'Admin API'],
            ['ui', 'Kong Web Dashboard'],
          ] as const
        ).map(([key, label]) => (
          <div key={key} className="grid grid-cols-1 sm:grid-cols-3 gap-3 items-center">
            <label className="inline-flex items-center gap-2 text-xs">
              <input
                type="checkbox"
                checked={draft[key].enabled}
                onChange={(e) =>
                  onChangeDraft((d) => {
                    d[key].enabled = e.target.checked;
                  })
                }
              />
              {label}
            </label>
            <input
              value={draft[key].path}
              onChange={(e) =>
                onChangeDraft((d) => {
                  d[key].path = e.target.value;
                })
              }
              className="sm:col-span-2 px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </div>
        ))}
      </div>

      <LogStoreSettings draft={draft} onChangeDraft={onChangeDraft} />
      {/* Request & Attempt Capture Settings */}
      {(() => {
        const cap = draft.capture || DEFAULT_CAPTURE;
        const rules: CaptureRuleConfig[] = cap.rules || [];
        return (
          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-5 space-y-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <h2 className="text-sm font-semibold">Request &amp; Attempt Capture ([capture])</h2>
                <p className="text-xs text-slate-500">
                  System-wide logging switch, payload trace rules, retention limits, and mandatory
                  header/JSONPath/PII redaction.
                </p>
              </div>
              <div className="flex flex-wrap items-center gap-3">
                <span className="text-[11px] font-mono text-slate-500">
                  Used: {formatStorageBytes(captureBytes)} ({captureCount} trace(s))
                </span>
                <button
                  type="button"
                  disabled={captureCount === 0}
                  onClick={() => setPurgeModalOpen(true)}
                  className="inline-flex items-center gap-1 px-2.5 py-1 rounded-lg text-xs border border-red-200 dark:border-red-900/60 text-red-600 dark:text-red-400 hover:bg-red-50 dark:hover:bg-red-950/30 disabled:opacity-40"
                >
                  <Trash2 className="w-3 h-3" />
                  Purge all
                </button>
                <label className="inline-flex items-center gap-2 text-xs font-medium">
                  <input
                    type="checkbox"
                    checked={cap.enabled}
                    onChange={(e) =>
                      onChangeDraft((d) => {
                        ensureCaptureConfig(d).enabled = e.target.checked;
                      })
                    }
                  />
                  Log all requests &amp; responses
                </label>
              </div>
            </div>

            <div className="flex flex-wrap gap-4 text-xs">
              <label className="inline-flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={Boolean(cap.include_stream_chunks)}
                  onChange={(e) =>
                    onChangeDraft((d) => {
                      ensureCaptureConfig(d).include_stream_chunks = e.target.checked;
                    })
                  }
                />
                <span>Include stream chunks</span>
              </label>
              <label className="inline-flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={Boolean(cap.include_binary)}
                  onChange={(e) =>
                    onChangeDraft((d) => {
                      ensureCaptureConfig(d).include_binary = e.target.checked;
                    })
                  }
                />
                <span>Include binary (audio/images, capped by max body KB)</span>
              </label>
              <label className="inline-flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={Boolean(cap.only_errors)}
                  onChange={(e) =>
                    onChangeDraft((d) => {
                      ensureCaptureConfig(d).only_errors = e.target.checked;
                    })
                  }
                />
                <span>Only errors</span>
              </label>
            </div>

            <div className="grid grid-cols-2 sm:grid-cols-4 gap-3">
              <label className="block">
                <span className="text-xs text-slate-500">Retention Days</span>
                <input
                  type="number"
                  min={1}
                  value={cap.retention_days}
                  onChange={(e) =>
                    onChangeDraft((d) => {
                      ensureCaptureConfig(d).retention_days = Math.max(
                        1,
                        Number(e.target.value) || 7,
                      );
                    })
                  }
                  className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="text-xs text-slate-500">Max Storage (MB)</span>
                <input
                  type="number"
                  min={1}
                  value={cap.max_storage_mb}
                  onChange={(e) =>
                    onChangeDraft((d) => {
                      ensureCaptureConfig(d).max_storage_mb = Math.max(
                        1,
                        Number(e.target.value) || 1024,
                      );
                    })
                  }
                  className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="text-xs text-slate-500">Max Body (KB)</span>
                <input
                  type="number"
                  min={1}
                  value={cap.max_body_kb}
                  onChange={(e) =>
                    onChangeDraft((d) => {
                      ensureCaptureConfig(d).max_body_kb = Math.max(
                        1,
                        Number(e.target.value) || 256,
                      );
                    })
                  }
                  className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="text-xs text-slate-500">Queue Size</span>
                <input
                  type="number"
                  min={10}
                  value={cap.queue_size}
                  onChange={(e) =>
                    onChangeDraft((d) => {
                      ensureCaptureConfig(d).queue_size = Math.max(
                        10,
                        Number(e.target.value) || 1000,
                      );
                    })
                  }
                  className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>

            <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
              <label className="block">
                <span className="text-xs text-slate-500">
                  Extra Redact Headers (one per line)
                </span>
                <textarea
                  rows={3}
                  value={(cap.redact_headers || []).join('\n')}
                  onChange={(e) =>
                    onChangeDraft((d) => {
                      ensureCaptureConfig(d).redact_headers = e.target.value
                        .split('\n')
                        .map((s) => s.trim())
                        .filter(Boolean);
                    })
                  }
                  placeholder="x-custom-secret"
                  className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="text-xs text-slate-500">
                  Redact JSONPaths (one per line)
                </span>
                <textarea
                  rows={3}
                  value={(cap.redact_json_paths || []).join('\n')}
                  onChange={(e) =>
                    onChangeDraft((d) => {
                      ensureCaptureConfig(d).redact_json_paths = e.target.value
                        .split('\n')
                        .map((s) => s.trim())
                        .filter(Boolean);
                    })
                  }
                  placeholder="$.metadata.secret"
                  className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
              <label className="block">
                <span className="text-xs text-slate-500">
                  Redact Patterns (email, phone, card, or regex)
                </span>
                <textarea
                  rows={3}
                  value={(cap.redact_patterns || []).join('\n')}
                  onChange={(e) =>
                    onChangeDraft((d) => {
                      ensureCaptureConfig(d).redact_patterns = e.target.value
                        .split('\n')
                        .map((s) => s.trim())
                        .filter(Boolean);
                    })
                  }
                  className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              </label>
            </div>

            <div className="space-y-2 border-t border-slate-200 dark:border-slate-800 pt-3">
              <div className="flex items-center justify-between">
                <span className="text-xs font-semibold text-slate-700 dark:text-slate-200">
                  Capture Rules ({rules.length})
                </span>
                <button
                  type="button"
                  onClick={() =>
                    onChangeDraft((d) => {
                      ensureCaptureConfig(d).rules.push({
                        gateway: null,
                        combo: null,
                        virtual_key: null,
                        sample_rate: 1.0,
                        status: null,
                        only_errors: false,
                        include_stream_chunks: false,
                        include_binary: false,
                      });
                    })
                  }
                  className="inline-flex items-center gap-1 px-2.5 py-1 rounded-lg text-xs border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                >
                  <Plus className="w-3.5 h-3.5" /> Add rule
                </button>
              </div>
              {rules.length === 0 ? (
                <p className="text-[11px] text-slate-400">
                  When rules list is empty and capture is enabled, 100% of allowed traffic is
                  captured.
                </p>
              ) : (
                <div className="space-y-2">
                  {rules.map((r, idx) => (
                    <div
                      key={idx}
                      className="p-2.5 rounded-lg border border-slate-200 dark:border-slate-800 grid grid-cols-2 sm:grid-cols-6 gap-2 items-center text-xs"
                    >
                      <input
                        value={r.gateway || ''}
                        onChange={(e) =>
                          onChangeDraft((d) => {
                            ensureCaptureConfig(d).rules[idx].gateway = e.target.value || null;
                          })
                        }
                        placeholder="gateway (*)"
                        className="px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                      <input
                        value={r.combo || ''}
                        onChange={(e) =>
                          onChangeDraft((d) => {
                            ensureCaptureConfig(d).rules[idx].combo = e.target.value || null;
                          })
                        }
                        placeholder="combo (*)"
                        className="px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                      <input
                        value={r.virtual_key || ''}
                        onChange={(e) =>
                          onChangeDraft((d) => {
                            ensureCaptureConfig(d).rules[idx].virtual_key =
                              e.target.value || null;
                          })
                        }
                        placeholder="vk_id (*)"
                        className="px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                      <input
                        type="number"
                        step="0.1"
                        min={0}
                        max={1}
                        value={r.sample_rate}
                        onChange={(e) =>
                          onChangeDraft((d) => {
                            ensureCaptureConfig(d).rules[idx].sample_rate = Math.max(
                              0,
                              Math.min(1, Number(e.target.value) || 0),
                            );
                          })
                        }
                        title="Sample rate (0.0 - 1.0)"
                        className="px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                      <label className="inline-flex items-center gap-1.5 text-[11px]">
                        <input
                          type="checkbox"
                          checked={r.only_errors}
                          onChange={(e) =>
                            onChangeDraft((d) => {
                              ensureCaptureConfig(d).rules[idx].only_errors = e.target.checked;
                            })
                          }
                        />
                        Errors only
                      </label>
                      <div className="flex items-center justify-end gap-2">
                        <label className="inline-flex items-center gap-1 text-[11px]">
                          <input
                            type="checkbox"
                            checked={r.include_stream_chunks}
                            onChange={(e) =>
                              onChangeDraft((d) => {
                                ensureCaptureConfig(d).rules[idx].include_stream_chunks =
                                  e.target.checked;
                              })
                            }
                          />
                          SSE
                        </label>
                        <button
                          type="button"
                          onClick={() =>
                            onChangeDraft((d) => {
                              ensureCaptureConfig(d).rules.splice(idx, 1);
                            })
                          }
                          className="p-1 rounded text-red-600 hover:bg-red-50 dark:hover:bg-red-950/40"
                        >
                          <Trash2 className="w-3.5 h-3.5" />
                        </button>
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </div>
          </div>
        );
      })()}

      {/* OAuth Settings */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-5 space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h2 className="text-sm font-semibold">OAuth &amp; Callback Settings</h2>
            <p className="text-xs text-slate-500">
              Public URL used to build the <code className="font-mono">redirect_uri</code> of browser OAuth2 / MCP Discovery flows.
            </p>
          </div>
          <span
            className={`px-2.5 py-1 rounded-full text-[11px] font-medium border ${
              status?.oauth_secret_key_configured
                ? 'bg-emerald-50 text-emerald-700 border-emerald-200 dark:bg-emerald-950/40 dark:text-emerald-300 dark:border-emerald-800'
                : 'bg-red-50 text-red-700 border-red-200 dark:bg-red-950/40 dark:text-red-300 dark:border-red-800'
            }`}
          >
            OPEN_GATEWAY_SECRET_KEY:{' '}
            {status?.oauth_secret_key_configured ? 'configured' : 'missing'}
          </span>
        </div>

        <label className="block">
          <span className="text-xs text-slate-500">
            oauth.public_base_url (Google/GitHub usually require https or localhost)
          </span>
          <input
            value={draft.oauth?.public_base_url || ''}
            onChange={(e) =>
              onChangeDraft((d) => {
                if (!d.oauth) d.oauth = {};
                d.oauth.public_base_url = e.target.value.trim() || null;
              })
            }
            placeholder="https://gateway.example.com or http://localhost:28080"
            className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>

        {draft.oauth?.public_base_url && (
          <div className="text-[11px] text-slate-500">
            Callback URI:{' '}
            <code className="font-mono text-slate-700 dark:text-slate-300">
              {draft.oauth.public_base_url.replace(/\/+$/, '')}
              {getBasePath() || ''}/oauth/callback
            </code>
          </div>
        )}
      </div>
      <Modal
        open={purgeModalOpen}
        title="Purge All Stored Captures?"
        onClose={() => !purging && setPurgeModalOpen(false)}
        footer={
          <>
            <button
              type="button"
              disabled={purging}
              onClick={() => setPurgeModalOpen(false)}
              className="px-3 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              type="button"
              disabled={purging}
              onClick={async () => {
                setPurging(true);
                try {
                  const res = await api.deleteCaptures({});
                  setPurgeModalOpen(false);
                  loadCaptureStats();
                  onToast?.(`Purged ${res.deleted} stored capture(s).`);
                } catch (e) {
                  onToast?.('Purge failed: ' + (e as Error).message);
                } finally {
                  setPurging(false);
                }
              }}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-red-600 text-white disabled:opacity-50"
            >
              {purging ? 'Purging…' : 'Confirm Purge All'}
            </button>
          </>
        }
      >
        <p className="text-xs text-slate-600 dark:text-slate-300">
          This will permanently delete all {captureCount} stored captures ({formatStorageBytes(captureBytes)}).
        </p>
      </Modal>
    </div>
  );
}
