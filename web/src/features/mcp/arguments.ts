export interface SchemaProp {
  type?: string;
  description?: string;
  enum?: unknown[];
  default?: unknown;
}

export function buildInitialArgsFromSchema(
  schema: Record<string, unknown>,
): Record<string, unknown> {
  const props = (schema?.properties as Record<string, SchemaProp>) || {};
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(props)) {
    if (v.default !== undefined) {
      out[k] = v.default;
    } else if (v.enum && v.enum.length > 0) {
      out[k] = v.enum[0];
    } else if (v.type === 'number' || v.type === 'integer') {
      out[k] = 0;
    } else if (v.type === 'boolean') {
      out[k] = false;
    } else if (v.type === 'array') {
      out[k] = [];
    } else if (v.type === 'object') {
      out[k] = {};
    } else {
      out[k] = '';
    }
  }
  return out;
}

export function parseToolArguments(text: string) {
  try {
    const value: unknown = JSON.parse(text.trim() || '{}');
    if (value && typeof value === 'object' && !Array.isArray(value)) {
      return value as Record<string, unknown>;
    }
  } catch {
    return null;
  }
  return null;
}
