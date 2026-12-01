export interface ParsedKeyEntry {
  label: string | null;
  key: string;
  weight: number;
}

/**
 * Parse multi-line API keys with optional CSV/TSV columns:
 * - `key`
 * - `key,weight` (when 2nd column is a positive integer)
 * - `label,key`
 * - `label,key,weight`
 * Blank lines and `#` comments are skipped; duplicate keys within the batch are ignored.
 */
export function parseBulkKeys(input: string, defaultWeight = 1): ParsedKeyEntry[] {
  const safeDefault = Math.max(1, Math.floor(defaultWeight) || 1);
  const lines = input.split(/\r?\n/);
  const seen = new Set<string>();
  const out: ParsedKeyEntry[] = [];

  for (const rawLine of lines) {
    const trimmed = rawLine.trim();
    if (!trimmed || trimmed.startsWith('#')) continue;

    const parts = trimmed.includes('\t')
      ? trimmed.split('\t').map((s) => s.trim())
      : trimmed.split(',').map((s) => s.trim());

    let label: string | null = null;
    let key = '';
    let weight = safeDefault;

    if (parts.length === 1) {
      key = parts[0];
    } else if (parts.length === 2) {
      const [first, second] = parts;
      if (/^\d+$/.test(second) && Number(second) >= 0) {
        key = first;
        weight = Math.max(0, Number(second));
      } else {
        label = first || null;
        key = second;
      }
    } else {
      label = parts[0] || null;
      key = parts[1];
      const w = Number(parts[2]);
      if (parts[2] !== '' && !Number.isNaN(w) && w >= 0) {
        weight = Math.floor(w);
      }
    }

    if (!key || seen.has(key)) continue;
    seen.add(key);
    out.push({ label, key, weight });
  }

  return out;
}

/**
 * Parse multi-line consumer/key names (one per line, ignoring blank lines and `#` comments).
 */
export function parseBulkNames(input: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const rawLine of input.split(/\r?\n/)) {
    const name = rawLine.trim();
    if (!name || name.startsWith('#') || seen.has(name)) continue;
    seen.add(name);
    out.push(name);
  }
  return out;
}
