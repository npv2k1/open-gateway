import { useState, type Dispatch, type SetStateAction } from 'react';
import { Eye, EyeOff, Trash2 } from 'lucide-react';
import { keysToImport } from './credentials';
import type { CredMode } from '../../pages/gateway-group/helpers';
import type { GatewayProviderConfig, ApiKeyStrategy } from '../../types';

export function ProviderCredentials({
  form,
  setForm,
  credMode,
  setCredMode,
  pools,
  oauthPools,
}: {
  form: GatewayProviderConfig;
  setForm: Dispatch<SetStateAction<GatewayProviderConfig>>;
  credMode: CredMode;
  setCredMode: (mode: CredMode) => void;
  pools: string[];
  oauthPools: string[];
}) {
  const [bulkText, setBulkText] = useState('');
  const [showSingleKey, setShowSingleKey] = useState(false);
  const [showMultiKeys, setShowMultiKeys] = useState<Record<number, boolean>>({});
  const pending = keysToImport(bulkText, form.api_keys || []);
  return (
    <div>
      <span className="block font-medium text-slate-600 dark:text-slate-300 mb-1">
        Authentication
      </span>
      <div className="flex flex-wrap gap-1.5 mb-2">
        {(['single', 'multi', 'pool', 'oauth'] as CredMode[]).map((m) => (
          <button
            key={m}
            aria-pressed={m === credMode}
            type="button"
            onClick={() => {
              setShowSingleKey(false);
              setShowMultiKeys({});
              setCredMode(m);
            }}
            className={`px-2.5 py-1 rounded border text-[11px] font-medium ${
              credMode === m
                ? 'bg-[#1155CB] text-white border-[#1155CB]'
                : 'border-slate-200 dark:border-slate-700'
            }`}
          >
            {m === 'single'
              ? 'API Key'
              : m === 'multi'
                ? 'Multiple Keys'
                : m === 'pool'
                  ? 'Key Pool'
                  : 'OAuth Pool'}
          </button>
        ))}
      </div>

      {credMode === 'single' && (
        <div className="flex flex-wrap items-center gap-1.5">
          <input
            aria-label="API key"
            autoComplete="new-password"
            type={showSingleKey ? 'text' : 'password'}
            value={form.api_key || ''}
            onChange={(e) => setForm((f) => ({ ...f, api_key: e.target.value || null }))}
            placeholder="${OPENAI_API_KEY} or literal key"
            className="min-w-28 flex-1 px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
          <button
            type="button"
            onClick={() => setShowSingleKey((v) => !v)}
            aria-label={showSingleKey ? 'Hide API key' : 'Show API key'}
            title={showSingleKey ? 'Hide API key' : 'Show API key'}
            className="p-1.5 rounded-lg border border-slate-300 dark:border-slate-700 text-slate-500 hover:text-slate-800 dark:hover:text-slate-200"
          >
            {showSingleKey ? <EyeOff className="w-3.5 h-3.5" /> : <Eye className="w-3.5 h-3.5" />}
          </button>
        </div>
      )}

      {credMode === 'pool' && (
        <select
          aria-label="API key pool"
          value={form.api_key_pool || ''}
          onChange={(e) => setForm((f) => ({ ...f, api_key_pool: e.target.value || null }))}
          className="w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
        >
          <option value="">-- select API key pool --</option>
          {pools.map((p) => (
            <option key={p} value={p}>
              {p}
            </option>
          ))}
        </select>
      )}

      {credMode === 'oauth' && (
        <select
          aria-label="OAuth pool"
          value={form.oauth_pool || ''}
          onChange={(e) => setForm((f) => ({ ...f, oauth_pool: e.target.value || null }))}
          className="w-full px-3 py-1.5 font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
        >
          <option value="">-- select OAuth pool --</option>
          {oauthPools.map((p) => (
            <option key={p} value={p}>
              {p}
            </option>
          ))}
        </select>
      )}

      {credMode === 'multi' && (
        <div className="space-y-2">
          {(form.api_keys || []).map((k, idx) => (
            <div key={idx} className="flex flex-wrap items-center gap-1.5">
              <input
                aria-label={'Key label ' + (idx + 1)}
                value={k.label || ''}
                onChange={(e) => {
                  const arr = [...(form.api_keys || [])];
                  arr[idx] = { ...k, label: e.target.value || null };
                  setForm((f) => ({ ...f, api_keys: arr }));
                }}
                placeholder="label"
                className="w-24 px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
              {form.format === 'cloudflare_clef' && (
                <input
                  aria-label={'Account ID ' + (idx + 1)}
                  value={k.account_id || ''}
                  onChange={(e) => {
                    const arr = [...(form.api_keys || [])];
                    arr[idx] = { ...k, account_id: e.target.value || undefined };
                    setForm((f) => ({ ...f, api_keys: arr }));
                  }}
                  placeholder="account_id (or default)"
                  className="w-36 px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                />
              )}
              <input
                aria-label={'API key ' + (idx + 1)}
                autoComplete="new-password"
                type={showMultiKeys[idx] ? 'text' : 'password'}
                value={k.key}
                onChange={(e) => {
                  const arr = [...(form.api_keys || [])];
                  arr[idx] = { ...k, key: e.target.value };
                  setForm((f) => ({ ...f, api_keys: arr }));
                }}
                placeholder="${KEY_VAR}"
                className="min-w-28 flex-1 px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
              />
              {form.key_strategy === 'weight' && (
                <label className="flex gap-1 items-center">
                  Weight
                  <input
                    aria-label={'Weight for key ' + (idx + 1)}
                    type="number"
                    min={0}
                    value={k.weight}
                    className="w-16 rounded border px-1 py-1 dark:bg-slate-900"
                    onChange={(event) => {
                      const weight = Math.max(0, Math.floor(Number(event.target.value)));
                      setForm((f) => ({
                        ...f,
                        api_keys: f.api_keys?.map((key, i) =>
                          i === idx ? { ...key, weight } : key,
                        ),
                      }));
                    }}
                  />
                </label>
              )}
              <button
                type="button"
                onClick={() => setShowMultiKeys((m) => ({ ...m, [idx]: !m[idx] }))}
                aria-label={showMultiKeys[idx] ? 'Hide key' : 'Show key'}
                className="p-1 text-slate-500"
              >
                {showMultiKeys[idx] ? (
                  <EyeOff className="w-3.5 h-3.5" />
                ) : (
                  <Eye className="w-3.5 h-3.5" />
                )}
              </button>
              <button
                type="button"
                aria-label={'Remove key ' + (idx + 1)}
                onClick={() => {
                  setShowMultiKeys({});
                  setForm((f) => ({
                    ...f,
                    api_keys: (f.api_keys || []).filter((_, j) => j !== idx),
                  }));
                }}
                className="p-1 text-red-500"
              >
                <Trash2 className="w-3.5 h-3.5" />
              </button>
            </div>
          ))}
          <div className="flex gap-2">
            <button
              type="button"
              onClick={() =>
                setForm((f) => ({
                  ...f,
                  api_keys: [
                    ...(f.api_keys || []),
                    { label: null, key: '', weight: 1, enabled: true },
                  ],
                }))
              }
              className="px-2 py-1 rounded border border-slate-200 dark:border-slate-700"
            >
              {form.format === 'cloudflare_clef' ? '+ Add account' : '+ Add Key'}
            </button>
            <select
              aria-label="Key rotation strategy"
              value={form.key_strategy || 'round_robin'}
              onChange={(e) =>
                setForm((f) => ({ ...f, key_strategy: e.target.value as ApiKeyStrategy }))
              }
              className="px-2 py-1 rounded border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="round_robin">round_robin</option>
              <option value="random">random</option>
              <option value="weight">weight</option>
            </select>
          </div>
          <textarea
            rows={2}
            aria-label="Bulk API keys"
            value={bulkText}
            onChange={(e) => setBulkText(e.target.value)}
            placeholder="One key per line, optionally label,key,weight"
            className="w-full px-2 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
          {bulkText.trim() && !pending.length && (
            <p role="status">No new keys found. Check for duplicates or empty lines.</p>
          )}
          {pending.length > 0 && (
            <button
              type="button"
              onClick={() => {
                setForm((f) => ({
                  ...f,
                  api_keys: [...(f.api_keys || []).filter((k) => k.key.trim()), ...pending],
                }));
                setShowMultiKeys({});
                setBulkText('');
              }}
              className="px-2.5 py-1 rounded bg-slate-800 text-white"
            >
              Import keys ({pending.length})
            </button>
          )}
        </div>
      )}
    </div>
  );
}
