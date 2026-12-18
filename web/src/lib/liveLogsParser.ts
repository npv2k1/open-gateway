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
  decision_calls?: number | null;
  mode?: string | null;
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
  saved_cost_usd?: number;
  latency_ms: number | null;
  error: string | null;
  captured?: boolean;
  capture_id?: string | null;
  attempts: LiveAttemptEntry[];
  autoDecision?: LiveAutoDecisionInfo;
  oauthEvent?: 'oauth_refreshed' | 'oauth_refresh_failed' | 'oauth_needs_reauth';
}

export const MAX_LIVE_LOG_ROWS = 500;

export function shouldConnectLiveLogs(enabled: boolean, paused: boolean): boolean {
  return enabled && !paused;
}

export function mergeLiveLogEvent(
  prev: LiveRequestRow[],
  ev: LiveLogEvent,
  maxRows = MAX_LIVE_LOG_ROWS,
): LiveRequestRow[] {
  if (
    ev.event === 'oauth_refreshed' ||
    ev.event === 'oauth_refresh_failed' ||
    ev.event === 'oauth_needs_reauth'
  ) {
    const isErr = ev.event !== 'oauth_refreshed';
    const msg =
      ev.event === 'oauth_refreshed'
        ? ev.expires_in != null
          ? `Refreshed (expires in ${ev.expires_in}s)`
          : 'Refreshed cleanly'
        : ev.event === 'oauth_refresh_failed'
          ? ev.error
          : ev.reason;
    const row: LiveRequestRow = {
      request_id: `${ev.event}:${ev.connection_id}:${ev.timestamp}`,
      timestamp: ev.timestamp,
      gateway: 'oauth',
      combo: ev.pool,
      client: ev.connection_id,
      ingress: ev.event,
      state: isErr ? 'error' : 'success',
      provider: 'oauth',
      model: ev.connection_id.slice(0, 12),
      status: isErr ? 401 : 200,
      total_tokens: 0,
      cost_usd: 0,
      latency_ms: null,
      error: msg,
      attempts: [],
      oauthEvent: ev.event,
    };
    return [row, ...prev].slice(0, maxRows);
  }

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
    return [row, ...list].slice(0, maxRows);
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
      decision_calls: ev.decision_calls ?? null,
      mode: ev.mode ?? null,
    };
    if (idx >= 0) {
      list[idx] = {
        ...list[idx],
        provider: ev.provider,
        model: ev.model,
        attempts: [...list[idx].attempts, attempt],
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
    return [row, ...list].slice(0, maxRows);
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
    return [row, ...list].slice(0, maxRows);
  }

  const nextState: 'success' | 'error' = ev.status >= 400 || ev.error ? 'error' : 'success';
  if (idx >= 0) {
    list[idx] = {
      ...list[idx],
      provider: ev.provider,
      model: ev.model,
      status: ev.status,
      total_tokens: ev.total_tokens,
      cost_usd: ev.cost_usd,
      saved_cost_usd: ev.saved_cost_usd,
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
    saved_cost_usd: ev.saved_cost_usd,
    latency_ms: ev.latency_ms,
    error: ev.error,
    captured: ev.captured,
    capture_id: ev.capture_id,
    attempts: [],
  };
  return [row, ...list].slice(0, maxRows);
}

export type ParsedSseMessage =
  | { kind: 'lagged'; dropped: number }
  | { kind: 'event'; event: LiveLogEvent };

export function createSseFrameParser(onMessage: (msg: ParsedSseMessage) => void) {
  return createEventStreamParser((evType, raw) => {
    if (evType === 'lagged') {
      try {
        const parsed = JSON.parse(raw) as { dropped?: number };
        onMessage({ kind: 'lagged', dropped: parsed.dropped || 1 });
      } catch {
        onMessage({ kind: 'lagged', dropped: 1 });
      }
      return;
    }
    try {
      const parsed = JSON.parse(raw) as LiveLogEvent;
      if (parsed && typeof parsed.event === 'string') {
        onMessage({ kind: 'event', event: parsed });
      }
    } catch {
      // Ignore heartbeat/malformed comments
    }
  });
}

export function createEventStreamParser(onFrame: (event: string, raw: string) => void) {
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
    onFrame(evType, raw);
  };

  return {
    push(chunk: string) {
      buffer += chunk;
      let nl = buffer.indexOf('\n');
      while (nl >= 0) {
        const line = buffer.slice(0, nl).replace(/\r$/, '');
        buffer = buffer.slice(nl + 1);
        if (line === '') {
          flushFrame();
        } else if (line.startsWith(':')) {
          // SSE comment / heartbeat
        } else if (line.startsWith('event:')) {
          curEvent = line.slice(6).trim();
        } else if (line.startsWith('data:')) {
          curData.push(line.slice(5).trimStart());
        }
        nl = buffer.indexOf('\n');
      }
    },
    finish() {
      if (buffer.length > 0) {
        const line = buffer.replace(/\r$/, '');
        buffer = '';
        if (line.startsWith('event:')) {
          curEvent = line.slice(6).trim();
        } else if (line.startsWith('data:')) {
          curData.push(line.slice(5).trimStart());
        }
      }
      flushFrame();
    },
  };
}
