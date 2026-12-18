import { useEffect, useRef, useState } from 'react';
import { api, getAuthHeaders } from '../lib/api';
import { buildParticle, type FlowFilters, type FlowSnapshot, type FlowSpan, type ParticleSegment } from '../lib/liveFlow';
import { createEventStreamParser } from '../lib/liveLogsParser';

export function useLiveFlow(filters: FlowFilters, paused: boolean, animate: boolean) {
  const [snapshot, setSnapshot] = useState<FlowSnapshot>();
  const [connected, setConnected] = useState(false);
  const [error, setError] = useState<string>();
  const inbox = useRef<ParticleSegment[][]>([]);
  const wantsParticles = useRef(animate);
  wantsParticles.current = animate;
  const url = api.buildLogsStreamUrl({ ...filters, flow: true });

  useEffect(() => {
    inbox.current = [];
    setConnected(false);
    if (paused) return;
    setSnapshot(undefined);
    setError(undefined);
    const controller = new AbortController();
    const { signal } = controller;
    let retryTimer: ReturnType<typeof setTimeout> | undefined;

    async function connect() {
      let backoff = 1000;
      while (!signal.aborted) {
        try {
          const response = await fetch(url, {
            headers: { ...getAuthHeaders(), Accept: 'text/event-stream' }, signal, cache: 'no-store',
          });
          if (!response.ok || !response.body) throw new Error(`HTTP ${response.status}`);
          if (signal.aborted) return;
          setConnected(true);
          setError(undefined);
          backoff = 1000;
          const reader = response.body.getReader();
          const decoder = new TextDecoder();
          let spans: FlowSpan[] = [];
          const parser = createEventStreamParser((event, raw) => {
            try {
              if (event === 'snapshot') {
                spans = [];
                setSnapshot(JSON.parse(raw) as FlowSnapshot);
              } else if (event === 'span' && wantsParticles.current) {
                const span = JSON.parse(raw) as FlowSpan;
                if (spans[0]?.trace_id !== span.trace_id) spans = [];
                spans.push(span);
                if (span.last && inbox.current.length < 48) inbox.current.push(buildParticle(spans));
              }
            } catch {
              // A malformed event doesn't invalidate the next snapshot.
            }
          });
          try {
            while (!signal.aborted) {
              const { done, value } = await reader.read();
              if (signal.aborted || done) break;
              parser.push(decoder.decode(value, { stream: true }));
            }
          } finally {
            reader.releaseLock();
          }
          if (!signal.aborted) setConnected(false);
        } catch (failure) {
          if (signal.aborted) return;
          setConnected(false);
          setError(failure instanceof Error ? failure.message : 'Connection failed');
        }
        if (!signal.aborted) {
          await new Promise<void>((resolve) => { retryTimer = setTimeout(resolve, backoff); });
          backoff = Math.min(backoff * 2, 10_000);
        }
      }
    }

    void connect();
    return () => {
      controller.abort();
      clearTimeout(retryTimer);
      inbox.current = [];
    };
  }, [url, paused]);

  return { snapshot, connected, error, inbox };
}
