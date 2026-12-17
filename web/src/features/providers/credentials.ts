import { parseBulkKeys } from '../../lib/parseBulkKeys';
import type { ProviderApiKeyConfig } from '../../types';

export function keysToImport(text: string, existing: ProviderApiKeyConfig[]) {
  const seen = new Set(existing.map((item) => item.key.trim()));
  return parseBulkKeys(text)
    .filter((item) => !seen.has(item.key))
    .map((item) => ({ ...item, enabled: true }));
}

export function providerNameTaken(name: string, editing: string | null, providers: object) {
  return name !== editing && name in providers;
}
