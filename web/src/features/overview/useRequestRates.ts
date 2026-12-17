import { useEffect, useRef, useState } from 'react';
import { useLiveLogs } from '../../hooks/useLiveLogs';

export function useRequestRates(enabled: boolean, total: number | undefined, updatedAt: number) {
  const { connected, getCurrentRps } = useLiveLogs(
    { event: 'request_finished' },
    enabled,
    'metrics',
  );
  const [rates, setRates] = useState<number[]>([]);
  const previous = useRef<{ time: number; total: number } | null>(null);
  useEffect(() => {
    if (!connected) return;
    const timer = window.setInterval(() => {
      const rate = getCurrentRps();
      setRates((old) => [...old.slice(-39), rate]);
    }, 2000);
    return () => window.clearInterval(timer);
  }, [connected, getCurrentRps]);

  useEffect(() => {
    if (!enabled || total == null) {
      previous.current = null;
      return;
    }
    const last = previous.current;
    previous.current = { time: updatedAt, total };
    if (!connected && last && updatedAt > last.time) {
      const rate = (Math.max(0, total - last.total) * 1000) / (updatedAt - last.time);
      setRates((old) => [...old.slice(-39), rate]);
    }
  }, [enabled, connected, updatedAt, total]);
  return rates;
}
