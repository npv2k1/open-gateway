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

export function useLiveLogs(filters: LiveLogFilters, enabled = true) {
  const [rows, setRows] = useState<LiveRequestRow[]>([]);
  const [paused, setPaused] = useState(false);
  const [connected, setConnected] = useState(false);
  const [laggedDropped, setLaggedDropped] = useState(0);
  const [streamError, setStreamError] = useState<string | null>(null);
  const finishedTimestampsRef = useRef<number[]>([]);

  const clear = useCallback(() => {
    setRows([]);
    setLaggedDropped(0);
  }, []);

  const getCurrentRps = useCallback(() => {
    const cutoff = Date.now() - 5000;
    const arr = finishedTimestampsRef.current.filter((t) => t >= cutoff);
    finishedTimestampsRef.current = arr;
    return arr.length / 5;
  }, []);

  useEffect(() => {
    if (!shouldConnectLiveLogs(enabled, paused)) {
      setConnected(false);
      return;
    }

    let cancelled = false;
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
            if (parsed.event === 'request_finished') {
              finishedTimestampsRef.current.push(Date.now());
              if (finishedTimestampsRef.current.length > 1000) {
                finishedTimestampsRef.current.splice(0, 500);
              }
            }
            setRows((prev) => mergeLiveLogEvent(prev, parsed));
          });

          while (!cancelled) {
            const { value, done } = await reader.read();
            if (done) {
              parser.finish();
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
      ctrl?.abort();
      setConnected(false);
    };
  }, [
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
