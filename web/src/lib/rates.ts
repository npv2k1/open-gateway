// Group events by millisecond to bound memory independently of throughput.
export function createRateMeter() {
  const buckets = new Map<number, number>();
  function prune(now: number) {
    for (const time of buckets.keys()) {
      if (time > now - 5000) break;
      buckets.delete(time);
    }
  }
  return {
    record(now: number) {
      prune(now);
      buckets.set(now, (buckets.get(now) ?? 0) + 1);
    },
    read(now: number) {
      prune(now);
      let count = 0;
      for (const n of buckets.values()) count += n;
      return count / 5;
    },
    reset() {
      buckets.clear();
    },
  };
}
