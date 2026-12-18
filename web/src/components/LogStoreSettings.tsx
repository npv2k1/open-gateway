import { useMutation, useQuery } from '@tanstack/react-query';
import { api } from '../lib/api';
import type { GatewayConfig, LogStoreConfig } from '../types';

const defaults: LogStoreConfig = {
  enabled: false,
  gateways: [],
  url_env: 'OG_LOGS_DB_URL',
  spool_key_env: 'OPEN_GATEWAY_SECRET_KEY',
  max_body_kb: 256,
  queue_max_mb: 16,
  spool_max_mb: 256,
};

const inputClass = 'min-w-0 rounded border border-slate-300 bg-white px-2 py-1 font-mono text-xs dark:border-slate-700 dark:bg-slate-900';

export function LogStoreSettings({
  draft, onChangeDraft,
}: {
  draft: GatewayConfig;
  onChangeDraft: (updater: (draft: GatewayConfig) => void) => void;
}) {
  const config = { ...defaults, ...draft.log_store };
  const update = (patch: Partial<LogStoreConfig>) =>
    onChangeDraft((current) => { current.log_store = { ...defaults, ...current.log_store, ...patch }; });
  const status = useQuery({
    queryKey: ['log-store-status'],
    queryFn: ({ signal }) => api.getLogStoreStatus(signal),
    refetchInterval: (query) => config.enabled || query.state.data?.enabled ? 5000 : false,
    retry: false,
  });
  const verify = useMutation({ mutationFn: api.verifyLogStore, onSuccess: () => { void status.refetch(); } });

  return (
    <section className="space-y-3 rounded-xl border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-[#111827]">
      <h2 className="text-sm font-semibold">Log store</h2>
      <label className="flex items-center gap-2 text-sm">
        <input type="checkbox" checked={config.enabled} onChange={(event) => update({ enabled: event.target.checked })} />
        Store redacted JSON bodies in TimescaleDB
      </label>
      <div className="grid max-w-2xl gap-3 sm:grid-cols-2">
        <label className="grid gap-1 text-xs">
          Connection URL environment variable
          <input className={inputClass} value={config.url_env} onChange={(event) => update({ url_env: event.target.value })} />
        </label>
        <label className="grid gap-1 text-xs">
          Spool encryption key environment variable
          <input className={inputClass} value={config.spool_key_env} onChange={(event) => update({ spool_key_env: event.target.value })} />
        </label>
      </div>
      {config.enabled && (
        <fieldset>
          <legend className="text-xs font-medium">Gateways</legend>
          <div className="flex flex-wrap gap-2">
            {Object.keys(draft.gateways ?? {}).sort().map((id) => (
              <label key={id} className="flex items-center gap-1 text-xs">
                <input
                  type="checkbox"
                  checked={config.gateways.includes(id)}
                  onChange={(event) => update({
                    gateways: event.target.checked ? [...config.gateways, id] : config.gateways.filter((gateway) => gateway !== id),
                  })}
                />{id}
              </label>
            ))}
          </div>
        </fieldset>
      )}
      <details className="text-xs">
        <summary className="cursor-pointer">Body, queue and spool limits</summary>
        <div className="mt-2 grid gap-2 sm:grid-cols-4">
          {([
            ['max_body_kb', 'Maximum body (KiB)'],
            ['queue_max_mb', 'Queue budget (MiB)'],
            ['spool_max_mb', 'Spool quota (MiB)'],
          ] as const).map(([key, label]) => (
            <label key={key} className="grid gap-1">{label}
              <input type="number" min="1" className={inputClass} value={config[key]}
                onChange={(event) => update({ [key]: Number(event.target.value) })} />
            </label>
          ))}
          <label className="grid gap-1">Spool directory
            <input className={inputClass} placeholder="Next to the SQLite file" value={config.spool_dir ?? ''}
              onChange={(event) => update({ spool_dir: event.target.value || undefined })} />
          </label>
        </div>
      </details>
      {status.data?.enabled && (
        <dl className="flex flex-wrap gap-x-5 gap-y-2 text-xs">
          <div><dt>Database</dt><dd>{status.data.ready ? 'Connected' : 'Unavailable or migrating'}</dd></div>
          <div><dt>In queue</dt><dd>{status.data.queued_rows.toLocaleString()}</dd></div>
          <div><dt>In encrypted spool</dt><dd>{status.data.spool_ready ? status.data.spooled_rows.toLocaleString() : 'Unavailable'}</dd></div>
          <div><dt>Dropped traces</dt><dd>{status.data.dropped_rows.toLocaleString()}</dd></div>
          <div><dt>Omitted bodies</dt><dd>{status.data.omitted_bodies.toLocaleString()}</dd></div>
        </dl>
      )}
      <div className="flex flex-wrap items-center gap-2 text-xs">
        <button type="button" disabled={verify.isPending} onClick={() => verify.mutate()}
          className="rounded border border-slate-300 px-2 py-1 disabled:opacity-50 dark:border-slate-700">
          {verify.isPending ? 'Testing…' : 'Test connection'}
        </button>
        {verify.isError && <span role="alert" className="text-red-600">{verify.error.message}</span>}
        {verify.data && (
          <span role="status">{verify.data.migration_verified ? 'Connection, migration and write/read verified.' : 'Connection verified.'}</span>
        )}
        {!verify.data && !verify.error && <span className="text-slate-500">Tests the saved configuration.</span>}
      </div>
    </section>
  );
}
