import { useEffect, useRef, useState, type ComponentProps } from 'react';
import { Badge } from './Badges';
import { Drawer } from './Drawer';
import { api } from '../lib/api';
import type { ProviderKeyProbeResult, ProviderProbeKey, ProviderProbeOutcome } from '../types';

const outcomeLabels: Record<ProviderProbeOutcome, [string, ComponentProps<typeof Badge>['tone']]> = {
  connected: ['Connected', 'emerald'],
  rejected: ['Key rejected', 'red'],
  rate_limited: ['Rate limited', 'amber'],
  unavailable: ['Upstream unavailable', 'amber'],
  timeout: ['Timed out', 'amber'],
  network_error: ['Network error', 'red'],
  missing_credential: ['Missing credential', 'red'],
  request_error: ['Request failed', 'red'],
};

export function ProviderKeyDiagnostics({
  provider,
  gateway,
  onClose,
}: {
  provider: string;
  gateway?: string;
  onClose: () => void;
}) {
  const [keys, setKeys] = useState<ProviderProbeKey[] | null>(null);
  const [results, setResults] = useState<Record<number, ProviderKeyProbeResult>>({});
  const [running, setRunning] = useState<number | 'all' | null>(null);
  const [error, setError] = useState<string | null>(null);
  const activeTest = useRef<AbortController | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    const loader = gateway
      ? api.listGatewayProviderProbeKeys(gateway, provider, controller.signal)
      : api.listProviderProbeKeys(provider, controller.signal);
    loader.then(setKeys).catch((error: Error) => {
      if (!controller.signal.aborted) setError(error.message);
    });
    return () => {
      controller.abort();
      activeTest.current?.abort();
    };
  }, [provider, gateway]);

  async function runTest(keyIndex?: number) {
    if (activeTest.current) return;
    const controller = new AbortController();
    activeTest.current = controller;
    setRunning(keyIndex ?? 'all');
    setError(null);

    try {
      const tested = gateway
        ? await api.testGatewayProviderKeys(gateway, provider, keyIndex, controller.signal)
        : await api.testProviderKeys(provider, keyIndex, controller.signal);
      if (controller.signal.aborted) return;
      setResults((previous) => {
        const next = keyIndex === undefined ? {} : { ...previous };
        for (const result of tested) next[result.key_index] = result;
        return next;
      });
    } catch (error) {
      if (!controller.signal.aborted) setError((error as Error).message);
    } finally {
      if (activeTest.current === controller) activeTest.current = null;
      if (!controller.signal.aborted) setRunning(null);
    }
  }

  return (
    <Drawer
      open
      title="Test provider keys"
      subtitle={provider}
      onClose={onClose}
      footer={
        <button
          type="button"
          onClick={() => runTest()}
          disabled={!keys?.length || running !== null}
          className="rounded-md bg-[#1155CB] px-3 py-1.5 text-sm font-medium text-white hover:bg-[#0D44A5] disabled:opacity-50"
        >
          {running === 'all' ? 'Testing all keys…' : 'Test all keys'}
        </button>
      }
    >
      <p className="text-sm text-slate-500 dark:text-slate-400">
        Tests use keys in the active configuration and check access to the upstream models endpoint.
      </p>
      {error && <p role="alert" className="text-sm text-red-600 dark:text-red-400">{error}</p>}
      {!keys && !error && <p role="status" className="text-sm text-slate-500">Loading keys…</p>}
      {keys?.length === 0 && <p className="text-sm text-slate-500">No keys are configured.</p>}
      {keys && keys.length > 0 && (
        <ul className="divide-y divide-slate-200 rounded-lg border border-slate-200 dark:divide-slate-800 dark:border-slate-800">
          {keys.map((key) => {
            const result = results[key.key_index];
            const [label, tone] = result ? outcomeLabels[result.outcome] : ['Untested', 'neutral'] as const;
            const pending = running === 'all' || running === key.key_index;
            return (
              <li key={key.key_index} className="flex flex-wrap items-center justify-between gap-3 p-3 text-sm">
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="break-all font-medium">{key.label}</span>
                    {!key.enabled && <Badge>Disabled</Badge>}
                  </div>
                  <span className="break-all font-mono text-xs text-slate-500 dark:text-slate-400">{key.key_hint}</span>
                </div>
                <div className="min-w-28" role="status">
                  <Badge tone={pending ? 'blue' : tone}>{pending ? 'Testing…' : label}</Badge>
                  {!pending && result && (
                    <p title={result.message} className="mt-1 text-xs tabular-nums text-slate-500 dark:text-slate-400">
                      {[result.status_code && `HTTP ${result.status_code}`, `${Math.round(result.latency_ms)} ms`].filter(Boolean).join(' · ')}
                    </p>
                  )}
                </div>
                <button
                  type="button"
                  onClick={() => runTest(key.key_index)}
                  aria-label={`Test key ${key.key_index + 1} (${key.label})`}
                  disabled={running !== null}
                  className="rounded-md border border-slate-200 px-3 py-1 text-xs font-medium hover:border-[#1155CB] disabled:opacity-50 dark:border-slate-700"
                >
                  Test
                </button>
              </li>
            );
          })}
        </ul>
      )}
    </Drawer>
  );
}
