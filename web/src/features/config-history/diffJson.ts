export type DiffKind = 'added' | 'removed' | 'changed';

export interface DiffEntry {
  path: string;
  kind: DiffKind;
  before?: unknown;
  after?: unknown;
}

export const SECRET_PREFIX = 'secret://';

export function isSecretRef(value: unknown): value is string {
  return typeof value === 'string' && value.startsWith(SECRET_PREFIX);
}

type Plain = Record<string, unknown>;

const isObject = (v: unknown): v is Plain => typeof v === 'object' && v !== null && !Array.isArray(v);

function join(path: string, key: string) {
  return path ? `${path}.${key}` : key;
}

function walk(a: unknown, b: unknown, path: string, out: DiffEntry[]) {
  // Secret refs are opaque scalars: never looked into, equal only when identical.
  if (isObject(a) && isObject(b)) {
    const keys = [...new Set([...Object.keys(a), ...Object.keys(b)])].sort();
    for (const key of keys) {
      const p = join(path, key);
      const inA = key in a;
      const inB = key in b;
      if (inA && inB) walk(a[key], b[key], p, out);
      else if (inA) out.push({ path: p, kind: 'removed', before: a[key] });
      else out.push({ path: p, kind: 'added', after: b[key] });
    }
    return;
  }
  if (Array.isArray(a) && Array.isArray(b)) {
    const len = Math.max(a.length, b.length);
    for (let i = 0; i < len; i++) {
      const p = `${path}[${i}]`;
      if (i >= a.length) out.push({ path: p, kind: 'added', after: b[i] });
      else if (i >= b.length) out.push({ path: p, kind: 'removed', before: a[i] });
      else walk(a[i], b[i], p, out);
    }
    return;
  }
  if (!Object.is(a, b)) out.push({ path, kind: 'changed', before: a, after: b });
}

/**
 * Deep JSON diff. Objects are compared key by key in sorted order, arrays by index.
 * A value that exists on one side only is reported once at its own path.
 * A change of type (object vs array vs scalar) is a single `changed` entry.
 */
export function diffJson(a: unknown, b: unknown): DiffEntry[] {
  const out: DiffEntry[] = [];
  walk(a, b, '', out);
  return out;
}
