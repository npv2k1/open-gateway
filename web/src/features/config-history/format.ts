import type { RevisionChange, RevisionSummary } from '../../lib/api';

export function revisionChanges(rev: Pick<RevisionSummary, 'changes'>): RevisionChange[] {
  return Array.isArray(rev.changes) ? rev.changes : [];
}

export function changeCount(rev: Pick<RevisionSummary, 'changes'>): number {
  return revisionChanges(rev).length;
}

/** "a91f" -> "••••a91f" */
export function maskFingerprint(fingerprint: string): string {
  return `••••${fingerprint}`;
}

export function formatTime(iso: string | null | undefined): string {
  if (!iso) return '—';
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
}

export function formatValue(value: unknown, max = 160): string {
  const text = value === undefined ? '' : (JSON.stringify(value) ?? String(value));
  return text.length > max ? `${text.slice(0, max)}…` : text;
}
