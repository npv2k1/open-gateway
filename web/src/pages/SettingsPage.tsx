import type { GatewayConfig } from '../types';

export function SettingsPage({
  draft,
  onChangeDraft,
}: {
  draft: GatewayConfig | null;
  onChangeDraft: (updater: (d: GatewayConfig) => void) => void;
}) {
  if (!draft) {
    return (
      <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-sm text-slate-500">
        Enable <code className="font-mono">[admin] enabled = true</code> to edit gateway settings.
      </div>
    );
  }

  return (
    <div className="space-y-4">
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
        <div className="grid grid-cols-1 sm:grid-cols-4 gap-3">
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
    </div>
  );
}
