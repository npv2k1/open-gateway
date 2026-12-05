import { describe, expect, test } from 'bun:test';
import { sortGatewayGroups } from '../src/lib/gatewayMeta';
import {
  createSseFrameParser,
  MAX_LIVE_LOG_ROWS,
  mergeLiveLogEvent,
  shouldConnectLiveLogs,
  type LiveRequestRow,
  type ParsedSseMessage,
} from '../src/lib/liveLogsParser';

describe('liveLogs SSE parser and reducer', () => {
  test('parses chunked SSE frames, CRLF, multi-line data, lagged events, and ignores comments', () => {
    const out: ParsedSseMessage[] = [];
    const parser = createSseFrameParser((m) => out.push(m));

    parser.push(': heartbeat\r\n\r\n');
    parser.push('event: request_started\r\ndata: {"event":"request_started","request_id":"req_1",');
    parser.push('"timestamp":"2026-12-05T00:00:00Z","gateway":"llm","combo":"smart","client":"master","ingress":"openai"}\r\n\r\n');
    parser.push('event: lagged\ndata: {"dropped": 7}\n\n');
    parser.push('event: broken\ndata: {not-json\n\n');
    parser.finish();

    expect(out.length).toBe(2);
    expect(out[0]).toEqual({
      kind: 'event',
      event: {
        event: 'request_started',
        request_id: 'req_1',
        timestamp: '2026-12-05T00:00:00Z',
        gateway: 'llm',
        combo: 'smart',
        client: 'master',
        ingress: 'openai',
      },
    });
    expect(out[1]).toEqual({ kind: 'lagged', dropped: 7 });
  });

  test('merges request lifecycle including early rejections and capture_id', () => {
    let rows: LiveRequestRow[] = [];
    rows = mergeLiveLogEvent(rows, {
      event: 'request_started',
      request_id: 'r1',
      timestamp: '2026-12-05T00:00:00Z',
      gateway: 'llm',
      combo: 'smart',
      client: 'vk-1',
      ingress: 'openai',
    });
    expect(rows[0].state).toBe('running');

    rows = mergeLiveLogEvent(rows, {
      event: 'attempt',
      request_id: 'r1',
      timestamp: '2026-12-05T00:00:01Z',
      gateway: 'llm',
      combo: 'smart',
      ordinal: 1,
      provider: 'openai',
      model: 'gpt-4o',
      key_label: 'k1',
      status: 200,
      latency_ms: 42,
      outcome: 'success',
      reason: null,
    });
    expect(rows[0].attempts.length).toBe(1);

    rows = mergeLiveLogEvent(rows, {
      event: 'request_finished',
      request_id: 'r1',
      timestamp: '2026-12-05T00:00:02Z',
      gateway: 'llm',
      combo: 'smart',
      provider: 'openai',
      model: 'gpt-4o',
      status: 200,
      prompt_tokens: 10,
      completion_tokens: 5,
      total_tokens: 15,
      cost_usd: 0.001,
      latency_ms: 45,
      error: null,
      captured: true,
      capture_id: 'cap_r1',
    });
    expect(rows[0].state).toBe('success');
    expect(rows[0].capture_id).toBe('cap_r1');

    // Standalone early rejection without request_started
    rows = mergeLiveLogEvent(rows, {
      event: 'request_finished',
      request_id: 'r_err',
      timestamp: '2026-12-05T00:00:03Z',
      gateway: 'llm',
      combo: 'missing-model',
      provider: '',
      model: '',
      status: 404,
      prompt_tokens: 0,
      completion_tokens: 0,
      total_tokens: 0,
      cost_usd: 0,
      latency_ms: 1,
      error: "Unknown model 'missing-model'",
    });
    expect(rows[0].request_id).toBe('r_err');
    expect(rows[0].state).toBe('error');
    expect(rows[0].status).toBe(404);
  });

  test('enforces MAX_LIVE_LOG_ROWS (500) cap and pause gating', () => {
    expect(MAX_LIVE_LOG_ROWS).toBe(500);
    let rows: LiveRequestRow[] = [];
    for (let i = 0; i < 520; i++) {
      rows = mergeLiveLogEvent(rows, {
        event: 'request_started',
        request_id: `r_${i}`,
        timestamp: '2026-12-05T00:00:00Z',
        gateway: 'llm',
        combo: 'c',
        client: 'master',
        ingress: 'openai',
      });
    }
    expect(rows.length).toBe(500);
    expect(rows[0].request_id).toBe('r_519');

    expect(shouldConnectLiveLogs(true, false)).toBe(true);
    expect(shouldConnectLiveLogs(true, true)).toBe(false);
    expect(shouldConnectLiveLogs(false, false)).toBe(false);
  });
});

describe('sortGatewayGroups', () => {
  test('orders default LLM first, then canonical kind sequence llm -> embedding -> decision -> stt -> tts -> image -> rerank', () => {
    const input = [
      { id: 'stt', kind: 'stt' as const, default: true },
      { id: 'decision', kind: 'decision' as const, default: true },
      { id: 'llm-alt', kind: 'llm' as const, default: false },
      { id: 'rerank', kind: 'rerank' as const, default: true },
      { id: 'embedding', kind: 'embedding' as const, default: true },
      { id: 'llm', kind: 'llm' as const, default: true },
      { id: 'image', kind: 'image' as const, default: true },
      { id: 'tts', kind: 'tts' as const, default: true },
    ];
    const sorted = sortGatewayGroups(input).map((g) => g.id);
    expect(sorted).toEqual([
      'llm',
      'llm-alt',
      'embedding',
      'decision',
      'stt',
      'tts',
      'image',
      'rerank',
    ]);
  });
});

describe('Phase K OAuth live log events', () => {
  test('parses and merges oauth_refreshed, oauth_refresh_failed, and oauth_needs_reauth without tokens', () => {
    const out: ParsedSseMessage[] = [];
    const parser = createSseFrameParser((m) => out.push(m));

    parser.push(
      'event: oauth_refreshed\ndata: {"event":"oauth_refreshed","timestamp":"2026-12-05T03:00:00Z","pool":"google-stt","connection_id":"c1","expires_in":3600}\n\n',
    );
    parser.push(
      'event: oauth_refresh_failed\ndata: {"event":"oauth_refresh_failed","timestamp":"2026-12-05T03:01:00Z","pool":"github","connection_id":"c2","error":"timeout"}\n\n',
    );
    parser.push(
      'event: oauth_needs_reauth\ndata: {"event":"oauth_needs_reauth","timestamp":"2026-12-05T03:02:00Z","pool":"notion-mcp","connection_id":"c3","reason":"invalid_grant"}\n\n',
    );
    parser.finish();

    expect(out.length).toBe(3);
    let rows: LiveRequestRow[] = [];
    for (const msg of out) {
      if (msg.kind === 'event') rows = mergeLiveLogEvent(rows, msg.event);
    }
    expect(rows.map((r) => [r.oauthEvent, r.state, r.combo])).toEqual([
      ['oauth_needs_reauth', 'error', 'notion-mcp'],
      ['oauth_refresh_failed', 'error', 'github'],
      ['oauth_refreshed', 'success', 'google-stt'],
    ]);
  });
});
