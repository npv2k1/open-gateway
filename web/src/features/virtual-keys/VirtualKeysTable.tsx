import { DataTable } from '../../shared/ui/DataTable';
import { Camera, Edit2, RotateCcw, Trash2 } from 'lucide-react';
import { Badge } from '../../components/Badges';
import type { VirtualKeyRecord } from '../../types';

export function VirtualKeysTable({
  keys,
  roomPolicies = false,
  loading,
  loadError,
  load,
  actionId,
  performAction,
  openEdit,
}: {
  keys: VirtualKeyRecord[];
  roomPolicies?: boolean;
  loading: boolean;
  loadError: Error | null;
  load: () => void;
  actionId: string | null;
  performAction: (key: VirtualKeyRecord, action: 'delete' | 'reset') => void;
  openEdit: (key: VirtualKeyRecord) => void;
}) {
  return (
    <DataTable
      compact
      label={roomPolicies ? 'Room policies' : 'Virtual keys'}
      data={keys}
      rowId={(k) => k.id}
      loading={loading}
      error={loadError ? 'Unable to load virtual keys.' : undefined}
      retry={() => void load()}
      empty={roomPolicies ? 'No matching rooms.' : 'No virtual keys yet. Select Generate Virtual Key(s) to create one.'}
      columns={[
        {
          header: roomPolicies ? 'Room UUID' : 'Consumer / Name',
          sortValue: (k) => k.name,
          render: (k) => (
            <>
              <div className="font-semibold text-slate-900 dark:text-white">{roomPolicies ? k.id.slice('vdaily-room-'.length) : k.name}</div>
              <div className="text-[11px] text-slate-400">
                {k.last_used_at
                  ? `Last used ${new Date(k.last_used_at).toLocaleString()}`
                  : 'Never used'}
              </div>
            </>
          ),
        },
        {
          header: roomPolicies ? 'Grants' : 'Key Prefix',
          sortValue: (k) => k.key_prefix,
          className: 'whitespace-nowrap font-mono text-slate-600 dark:text-slate-300',
          render: (k) => roomPolicies ? 'Short-lived' : k.key_prefix,
        },
        {
          header: roomPolicies ? 'Agent MCP servers' : 'Allowed Gateways',
          render: (k) => roomPolicies ? (k.allowed_mcp_servers?.join(', ') || 'None') : (
            <>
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
            </>
          ),
        },
        {
          header: 'Allowed Models',
          render: (k) => (
            <>
              {k.allowed_models.length ? (
                <div className="flex flex-wrap gap-1">
                  {k.allowed_models.map((m) => (
                    <Badge key={m} tone="blue">
                      {m}
                    </Badge>
                  ))}
                </div>
              ) : (
                <span className="text-slate-400">{roomPolicies ? 'None' : 'All models (*)'}</span>
              )}
            </>
          ),
        },
        {
          header: 'Spend / Budget',
          sortValue: (k) => k.spend_usd,
          className: 'min-w-28',
          render: (k) => {
            const pct =
              k.max_budget_usd && k.max_budget_usd > 0
                ? Math.min(100, (k.spend_usd / k.max_budget_usd) * 100)
                : null;
            return (
              <>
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
              </>
            );
          },
        },
        {
          header: 'Limits',
          className: 'whitespace-nowrap text-slate-500 font-mono',
          render: (k) => (
            <>
              {k.rpm_limit ? `${k.rpm_limit} rpm` : '∞ rpm'} ·{' '}
              {k.tpm_limit ? `${k.tpm_limit.toLocaleString()} tpm` : '∞ tpm'}
            </>
          ),
        },
        {
          header: 'Capture',
          sortValue: (k) => k.capture || 'allow',
          render: (k) => (
            <>
              <Badge
                tone={k.capture === 'never' ? 'red' : k.capture === 'always' ? 'purple' : 'neutral'}
              >
                <Camera className="w-2.5 h-2.5" /> {k.capture || 'allow'}
              </Badge>
            </>
          ),
        },
        {
          header: 'Status',
          sortValue: (k) => Number(k.enabled),
          render: (k) =>
            k.enabled ? (
              <Badge tone="emerald">active</Badge>
            ) : (
              <Badge tone="neutral">{roomPolicies ? 'revoked' : 'disabled'}</Badge>
            ),
        },
        {
          header: 'Actions',
          align: 'right',
          className: 'whitespace-nowrap space-x-1',
          render: (k) => roomPolicies && !k.enabled ? null : (
            <>
              {!roomPolicies && <button
                type="button"
                aria-label={'Reset spend for ' + k.name}
                disabled={!!actionId}
                title="Reset spend"
                onClick={() => void performAction(k, 'reset')}
                className="inline-flex rounded border border-slate-300 p-2 dark:border-slate-700"
              >
                <RotateCcw className="size-3" />
              </button>}
              <button
                type="button"
                aria-label={'Edit ' + k.name}
                disabled={!!actionId}
                title={roomPolicies ? 'Edit room policy' : 'Edit key'}
                onClick={() => openEdit(k)}
                className="inline-flex rounded border border-slate-300 p-2 dark:border-slate-700"
              >
                <Edit2 className="size-3" />
              </button>
              <button
                type="button"
                aria-label={(roomPolicies ? 'Revoke ' : 'Delete ') + k.name}
                title={roomPolicies ? 'Revoke permanently' : 'Delete key'}
                disabled={!!actionId}
                onClick={() => void performAction(k, 'delete')}
                className="inline-flex rounded border border-slate-300 p-2 text-red-600 dark:border-slate-700 dark:text-red-400"
              >
                {roomPolicies ? 'Revoke' : <Trash2 className="size-3" />}
              </button>
            </>
          ),
        },
      ]}
    />
  );
}
