import { useCallback, useEffect, useRef, useState } from 'react';
import { api, getAuthHeaders } from '../lib/api';
import type { LiveLogEvent } from '../types';

export interface LiveAttemptEntry {
  ordinal: number;
  provider: string;
  model: string;
  key_label: string | null;
  status: number | null;
  latency_ms: number;
  outcome: string;
  reason: string | null;
}

export interface LiveAutoDecisionInfo {
  decision_gateway: string;
  decision_combo: string;
  mode: string;
  chosen_combo: string;
  confidence: number | null;
  shadow: boolean;
  latency_ms: number;
}

export interface LiveRequestRow {
  request_id: string;
  timestamp: string;
  gateway: string;
  combo: string;
  client: string;
  ingress: string;
  state: 'running' | 'success' | 'error';
  provider: string | null;
  model: string | null;
  status: number | null;
  total_tokens: number;
  cost_usd: number;
  latency_ms: number | null;
  error: string | null;
  captured?: boolean;
  capture_id?: string | null;
  attempts: LiveAttemptEntry[];
  autoDecision?: LiveAutoDecisionInfo;
}

export interface LiveLogFilters {
  gateway?: string;
  combo?: string;
  provider?: string;
  status?: string;
  errors_only?: boolean;
  event?: string;
}

const MAX_ROWS = 500;

function mergeEvent(prev: LiveRequestRow[], ev: LiveLogEvent): LiveRequestRow[] {
  const list = [...prev];
  const idx = list.findIndex((r) => r.request_id === ev.request_id);

  if (ev.event === 'request_started') {
    if (idx >= 0) return prev;
    const row: LiveRequestRow = {
      request_id: ev.request_id,
      timestamp: ev.timestamp,
      gateway: ev.gateway,
      combo: ev.combo,
      client: ev.client,
      ingress: ev.ingress,
      state: 'running',
      provider: null,
      model: null,
      status: null,
      total_tokens: 0,
      cost_usd: 0,
      latency_ms: null,
      error: null,
      attempts: [],
    };
    return [row, ...list].slice(0, MAX_ROWS);
  }

  if (ev.event === 'attempt') {
    const attempt: LiveAttemptEntry = {
      ordinal: ev.ordinal,
      provider: ev.provider,
      model: ev.model,
      key_label: ev.key_label,
      status: ev.status,
      latency_ms: ev.latency_ms,
      outcome: ev.outcome,
      reason: ev.reason,
    };
    if (idx >= 0) {
      const target = {
        ...list[idx],
        provider: ev.provider,
        model: ev.model,
        attempts: [...list[idx].attempts, attempt],
      };
      list[idx] = target;
      return list;
    }
    const row: LiveRequestRow = {
      request_id: ev.request_id,
      timestamp: ev.timestamp,
      gateway: ev.gateway,
      combo: ev.combo,
      client: '—',
      ingress: '—',
      state: 'running',
      provider: ev.provider,
      model: ev.model,
      status: ev.status,
      total_tokens: 0,
      cost_usd: 0,
      latency_ms: null,
      error: null,
      attempts: [attempt],
    };
    return [row, ...list].slice(0, MAX_ROWS);
  }

  if (ev.event === 'auto_decision') {
    const autoDecision: LiveAutoDecisionInfo = {
      decision_gateway: ev.decision_gateway,
      decision_combo: ev.decision_combo,
      mode: ev.mode,
      chosen_combo: ev.chosen_combo,
      confidence: ev.confidence,
      shadow: ev.shadow,
      latency_ms: ev.latency_ms,
    };
    if (idx >= 0) {
      list[idx] = { ...list[idx], autoDecision };
      return list;
    }
    const row: LiveRequestRow = {
      request_id: ev.request_id,
      timestamp: ev.timestamp,
      gateway: ev.gateway,
      combo: ev.combo,
      client: '—',
      ingress: 'openai',
      state: 'running',
      provider: null,
      model: null,
      status: null,
      total_tokens: 0,
      cost_usd: 0,
      latency_ms: null,
      error: null,
      attempts: [],
      autoDecision,
    };
    return [row, ...list].slice(0, MAX_ROWS);
  }

  // request_finished
  const nextState: 'success' | 'error' = ev.status >= 400 || ev.error ? 'error' : 'success';
  if (idx >= 0) {
    list[idx] = {
      ...list[idx],
      provider: ev.provider,
      model: ev.model,
      status: ev.status,
      total_tokens: ev.total_tokens,
      cost_usd: ev.cost_usd,
      latency_ms: ev.latency_ms,
      error: ev.error,
      captured: ev.captured,
      capture_id: ev.capture_id,
      state: nextState,
    };
    return list;
  }
  const row: LiveRequestRow = {
    request_id: ev.request_id,
    timestamp: ev.timestamp,
    gateway: ev.gateway,
    combo: ev.combo,
    client: '—',
    ingress: '—',
    state: nextState,
    provider: ev.provider,
    model: ev.model,
    status: ev.status,
    total_tokens: ev.total_tokens,
    cost_usd: ev.cost_usd,
    latency_ms: ev.latency_ms,
    error: ev.error,
    captured: ev.captured,
    capture_id: ev.capture_id,
    attempts: [],
  };
  return [row, ...list].slice(0, MAX_ROWS);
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
    if (!enabled || paused) {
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
          let buffer = '';
          let curEvent = '';
          let curData: string[] = [];

          const flushFrame = () => {
            if (!curData.length) {
              curEvent = '';
              return;
            }
            const raw = curData.join('\n');
            const evType = curEvent || 'message';
            curEvent = '';
            curData = [];
            if (evType === 'lagged') {
              try {
                const parsed = JSON.parse(raw) as { dropped?: number };
                setLaggedDropped((d) => d + (parsed.dropped || 1));
              } catch {
                setLaggedDropped((d) => d + 1);
              }
              return;
            }
            try {
              const parsed = JSON.parse(raw) as LiveLogEvent;
              if (parsed.event === 'request_finished') {
                finishedTimestampsRef.current.push(Date.now());
                if (finishedTimestampsRef.current.length > 1000) {
                  finishedTimestampsRef.current.splice(0, 500);
                }
              }
              setRows((prev) => mergeEvent(prev, parsed));
            } catch {
              // Ignore heartbeat/malformed comments
            }
          };

          while (!cancelled) {
            const { value, done } = await reader.read();
            if (done) break;
            buffer += decoder.decode(value, { stream: true });
            let nl = buffer.indexOf('\n');
            while (nl >= 0) {
              const line = buffer.slice(0, nl).replace(/\r$/, '');
              buffer = buffer.slice(nl + 1);
              if (line === '') {
                flushFrame();
              } else if (line.startsWith('event:')) {
                curEvent = line.slice(6).trim();
              } else if (line.startsWith('data:')) {
                curData.push(line.slice(5).trimStart());
              }
              nl = buffer.indexOf('\n');
            }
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
