import { createRateMeter } from '../lib/rates';
import { useCallback, useEffect, useRef, useState } from 'react';
import { api, getAuthHeaders } from '../lib/api';
import {
  createSseFrameParser,
  mergeLiveLogEvent,
  shouldConnectLiveLogs,
  type LiveAttemptEntry,
  type LiveAutoDecisionInfo,
  type LiveRequestRow,
} from '../lib/liveLogsParser';

export type { LiveAttemptEntry, LiveAutoDecisionInfo, LiveRequestRow };

export interface LiveLogFilters {
  gateway?: string;
  combo?: string;
  provider?: string;
  status?: string;
  errors_only?: boolean;
  event?: string;
}

export function useLiveLogs(
  filters: LiveLogFilters,
  enabled = true,
  mode: 'rows' | 'metrics' = 'rows',
) {
  const [rows, setRows] = useState<LiveRequestRow[]>([]);
  const buffer = useRef<LiveRequestRow[]>([]);
  const [paused, setPaused] = useState(false);
  const [connected, setConnected] = useState(false);
  const [laggedDropped, setLaggedDropped] = useState(0);
  const [streamError, setStreamError] = useState<string | null>(null);
  const [meter] = useState(createRateMeter);

  const clear = useCallback(() => {
    buffer.current = [];
    setRows(buffer.current);
    setLaggedDropped(0);
  }, []);

  const getCurrentRps = useCallback(() => meter.read(Date.now()), [meter]);

  useEffect(() => {
    if (!shouldConnectLiveLogs(enabled, paused)) {
      setConnected(false);
      return;
    }

    let cancelled = false;
    let flushTimer: ReturnType<typeof setTimeout> | undefined;
    function flush() {
      flushTimer = undefined;
      setRows(buffer.current);
    }

    let ctrl: AbortController | null = null;

    const connect = async () => {
      let backoffMs = 1000;
      while (!cancelled) {
        ctrl = new AbortController();
        try {
          const url = api.buildLogsStreamUrl(filters);
          const res = await fetch(url, {
            headers: { ...getAuthHeaders(), Accept: 'text/event-stream' },
            signal: ctrl.signal,
            cache: 'no-store',
          });
          if (!res.ok || !res.body) {
            throw new Error(`HTTP ${res.status}`);
          }
          setConnected(true);
          setStreamError(null);
          backoffMs = 1000;

          const reader = res.body.getReader();
          const decoder = new TextDecoder();
          const parser = createSseFrameParser((msg) => {
            if (msg.kind === 'lagged') {
              setLaggedDropped((d) => d + msg.dropped);
              return;
            }
            const parsed = msg.event;
            if (mode === 'metrics') {
              if (parsed.event === 'request_finished') meter.record(Date.now());
              return;
            }
            buffer.current = mergeLiveLogEvent(buffer.current, parsed);
            flushTimer ??= setTimeout(flush, 100);
          });

          while (!cancelled) {
            const { value, done } = await reader.read();
            if (cancelled) break;
            if (done) {
              parser.finish();
              setConnected(false);
              break;
            }
            parser.push(decoder.decode(value, { stream: true }));
          }
        } catch (err) {
          if (cancelled) break;
          setConnected(false);
          setStreamError((err as Error).message);
        }
        if (cancelled) break;
        await new Promise((r) => setTimeout(r, backoffMs));
        backoffMs = Math.min(backoffMs * 2, 10000);
      }
    };

    connect();

    return () => {
      cancelled = true;
      if (flushTimer !== undefined) {
        clearTimeout(flushTimer);
        flush();
      }
      ctrl?.abort();
      meter.reset();
      setConnected(false);
    };
  }, [
    meter,
    mode,
    enabled,
    paused,
    filters.gateway,
    filters.combo,
    filters.provider,
    filters.status,
    filters.errors_only,
    filters.event,
  ]);

  return {
    rows,
    paused,
    setPaused,
    connected,
    laggedDropped,
    streamError,
    clear,
    getCurrentRps,
  };
}
