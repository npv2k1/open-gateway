import {
  defaultCapabilityFlags,
  isCatalogModelForKind,
  presetForKind,
} from './gatewayMeta';
import type {
  ApiKeyPool,
  CatalogModel,
  CatalogProvider,
  CatalogUrlField,
  GatewayComboConfig,
  GatewayConfig,
  GatewayKind,
  GatewayProviderConfig,
  GatewayProviderFormat,
  GatewayTargetConfig,
} from '../types';

export interface WizardProviderSelection {
  presetId: string;
  keyMode: 'env' | 'literal';
  apiKeyInput: string;
  urlValues: Record<string, string>;
}

export interface WizardApplyResult {
  nextDraft: GatewayConfig;
  addedProviders: string[];
  addedPools: string[];
  updatedCombos: string[];
}

export function extractUrlPlaceholders(baseUrl: string): string[] {
  const out: string[] = [];
  const re = /\{([A-Za-z0-9_]+)\}/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(baseUrl)) !== null) {
    if (!out.includes(m[1])) out.push(m[1]);
  }
  return out;
}

export function resolveTemplatedBaseUrl(
  baseUrl: string,
  urlValues: Record<string, string>,
  urlFields?: CatalogUrlField[],
): string {
  const defaultMap = new Map<string, string>();
  for (const field of urlFields ?? []) {
    if (field.default_value) defaultMap.set(field.name, field.default_value);
  }
  return baseUrl.replace(/\{([A-Za-z0-9_]+)\}/g, (whole, key: string) => {
    const raw = urlValues[key]?.trim();
    if (raw) return raw;
    const def = defaultMap.get(key)?.trim();
    return def || whole;
  });
}

export function effectiveUrlFields(
  baseUrl: string,
  declared?: CatalogUrlField[],
): CatalogUrlField[] {
  const map = new Map<string, CatalogUrlField>();
  for (const f of declared ?? []) map.set(f.name, f);
  for (const name of extractUrlPlaceholders(baseUrl)) {
    if (!map.has(name)) {
      map.set(name, {
        name,
        label: name.replace(/_/g, ' '),
        placeholder: name,
      });
    }
  }
  return Array.from(map.values());
}

export function getMissingUrlFields(
  baseUrl: string,
  urlValues: Record<string, string>,
  declared?: CatalogUrlField[],
): CatalogUrlField[] {
  const resolved = resolveTemplatedBaseUrl(baseUrl, urlValues, declared);
  const unresolved = new Set(extractUrlPlaceholders(resolved));
  return effectiveUrlFields(baseUrl, declared).filter((f) => unresolved.has(f.name));
}

export function defaultAuthHeaderForFormat(
  format: GatewayProviderFormat,
  explicitHeader?: string | null,
): string {
  if (explicitHeader?.trim()) return explicitHeader.trim();
  if (format === 'anthropic') return 'x-api-key';
  if (format.startsWith('gemini') && format !== 'gemini_cli') return 'x-goog-api-key';
  return 'Authorization';
}

export function resolveCredentialValue(
  preset: CatalogProvider,
  sel: WizardProviderSelection,
): string | null {
  if (!preset.requires_api_key) return null;
  if (sel.keyMode === 'env') {
    return preset.env_var ? `\${${preset.env_var}}` : null;
  }
  const entered = sel.apiKeyInput.trim();
  return entered.length > 0 ? entered : null;
}

export function pickModelsForKind(preset: CatalogProvider, kind: GatewayKind): CatalogModel[] {
  return preset.models.filter((m) => isCatalogModelForKind(m, kind, preset.format));
}

export function pickPrimaryTestModel(
  preset: CatalogProvider,
  kind: GatewayKind,
): string | undefined {
  return pickModelsForKind(preset, kind)[0]?.id ?? preset.models[0]?.id;
}

function buildBaseProvider(
  preset: CatalogProvider,
  kind: GatewayKind,
  sel: WizardProviderSelection,
): { provider: GatewayProviderConfig; format: GatewayProviderFormat } {
  const rewritten = presetForKind(preset, kind);
  const format = rewritten.format as GatewayProviderFormat;
  const headers: Record<string, string> = {};
  for (const h of preset.default_headers ?? []) {
    headers[h.name] = h.value;
  }
  return {
    format,
    provider: {
      format,
      base_url: resolveTemplatedBaseUrl(
        rewritten.base_url || preset.base_url,
        sel.urlValues,
        preset.url_fields,
      ),
      account_id: format === 'cloudflare_clef' ? '${CLOUDFLARE_ACCOUNT_ID}' : null,
      api_key: null,
      api_key_limits: preset.default_key_limits ? { ...preset.default_key_limits } : undefined,
      api_keys: [],
      key_strategy: 'round_robin',
      api_key_pool: null,
      oauth_pool: null,
      auth_header: preset.auth_header ?? null,
      auth_prefix: preset.auth_prefix ?? null,
      headers,
      timeout_seconds: null,
      description: preset.description,
      decision_gateway: null,
      decision_rerank: null,
      enabled: true,
    },
  };
}

/** Build a temporary unsaved provider draft for per-provider "Test" before saving. */
export function buildProviderDraftForTest(
  preset: CatalogProvider,
  kind: GatewayKind,
  sel: WizardProviderSelection,
): GatewayProviderConfig {
  const { provider } = buildBaseProvider(preset, kind, sel);
  provider.api_key = resolveCredentialValue(preset, sel);
  return provider;
}

function makeComboTarget(
  providerId: string,
  model: CatalogModel,
  kind: GatewayKind,
  priority: number,
): GatewayTargetConfig {
  const caps = defaultCapabilityFlags(kind);
  return {
    provider: providerId,
    model: model.id,
    priority,
    weight: 1,
    input_cost_per_million: model.input_cost_per_million,
    output_cost_per_million: model.output_cost_per_million,
    ...(kind === 'llm' || kind === 'live'
      ? {
          supports_vision: model.supports_vision,
          supports_audio: model.supports_audio,
          supports_tools: model.supports_tools,
        }
      : caps),
    enabled: true,
  };
}

function mergeComboTargets(
  combos: GatewayComboConfig[],
  comboId: string,
  description: string,
  newTargets: GatewayTargetConfig[],
): { combos: GatewayComboConfig[]; changed: boolean } {
  if (newTargets.length === 0) return { combos, changed: false };
  const idx = combos.findIndex((c) => c.id === comboId);
  if (idx < 0) {
    return {
      combos: [
        ...combos,
        {
          id: comboId,
          strategy: 'priority',
          description,
          targets: newTargets,
          enabled: true,
        },
      ],
      changed: true,
    };
  }
  const existing = combos[idx];
  const seen = new Set(existing.targets.map((t) => `${t.provider}::${t.model}`));
  const merged = [...existing.targets];
  let changed = false;
  let nextPriority = merged.reduce((acc, t) => Math.max(acc, t.priority), 0) + 1;
  for (const t of newTargets) {
    const key = `${t.provider}::${t.model}`;
    if (!seen.has(key)) {
      seen.add(key);
      merged.push({ ...t, priority: nextPriority++ });
      changed = true;
    }
  }
  if (!changed) return { combos, changed: false };
  const next = [...combos];
  next[idx] = { ...existing, targets: merged };
  return { combos: next, changed: true };
}

export function applyWizardSelectionToDraft(
  draft: GatewayConfig,
  gatewayId: string,
  kind: GatewayKind,
  selections: WizardProviderSelection[],
  catalog: CatalogProvider[],
): WizardApplyResult {
  const next: GatewayConfig = JSON.parse(JSON.stringify(draft));
  if (!next.gateways) next.gateways = {};
  if (!next.api_key_pools) next.api_key_pools = {};
  if (!next.gateways[gatewayId]) {
    next.gateways[gatewayId] = {
      kind,
      path: `/${gatewayId === 'llm' ? 'llm/v1' : `${kind}/v1`}`,
      ingress: kind === 'llm' ? ['openai', 'anthropic'] : ['openai'],
      providers: {},
      combos: [],
      default: true,
      enabled: true,
    };
  }
  const group = next.gateways[gatewayId];
  const catalogMap = new Map(catalog.map((p) => [p.id, p]));
  const addedProviders: string[] = [];
  const addedPools: string[] = [];
  const chosenPresets: { id: string; preset: CatalogProvider }[] = [];

  for (const sel of selections) {
    const preset = catalogMap.get(sel.presetId);
    if (!preset) continue;
    const provId = preset.id === 'cloudflare-clef' ? 'cloudflare' : preset.id;
    const { format, provider } = buildBaseProvider(preset, kind, sel);
    const cred = resolveCredentialValue(preset, sel);

    if (cred) {
      const poolId = provId.replace(/-/g, '_');
      const headerName = defaultAuthHeaderForFormat(format, preset.auth_header);
      const poolEntry: ApiKeyPool = next.api_key_pools[poolId]
        ? { ...next.api_key_pools[poolId], keys: [...next.api_key_pools[poolId].keys] }
        : {
            keys: [],
            strategy: 'round_robin',
            header_name: headerName,
            query_param_name: null,
          };
      if (!poolEntry.keys.some((k) => k.key === cred)) {
        poolEntry.keys.push({
          key: cred,
          weight: 1,
          enabled: true,
          ...(preset.default_key_limits ? { limits: { ...preset.default_key_limits } } : {}),
        });
      }
      next.api_key_pools[poolId] = poolEntry;
      provider.api_key_pool = poolId;
      provider.api_key = null;
      if (!addedPools.includes(poolId)) addedPools.push(poolId);
    }

    group.providers[provId] = provider;
    if (!addedProviders.includes(provId)) addedProviders.push(provId);
    chosenPresets.push({ id: provId, preset });
  }

  let combos = [...(group.combos || [])];
  const updatedCombos: string[] = [];

  if (kind === 'llm') {
    const smartTargets: GatewayTargetConfig[] = [];
    const fastTargets: GatewayTargetConfig[] = [];
    const freeTargets: GatewayTargetConfig[] = [];

    for (const { id: provId, preset } of chosenPresets) {
      const models = pickModelsForKind(preset, kind);
      if (models.length === 0) continue;
      smartTargets.push(makeComboTarget(provId, models[0], kind, smartTargets.length + 1));

      const cheapest = [...models].sort(
        (a, b) =>
          a.input_cost_per_million +
          a.output_cost_per_million -
          (b.input_cost_per_million + b.output_cost_per_million),
      )[0];
      if (cheapest) {
        fastTargets.push(makeComboTarget(provId, cheapest, kind, fastTargets.length + 1));
      }

      const freeModel = models.find(
        (m) => m.input_cost_per_million === 0 && m.output_cost_per_million === 0,
      );
      if (freeModel) {
        freeTargets.push(makeComboTarget(provId, freeModel, kind, freeTargets.length + 1));
      }
    }

    for (const [id, desc, list] of [
      ['smart', 'Frontier flagship models across selected providers', smartTargets],
      ['fast', 'Fastest / lowest-cost models across selected providers', fastTargets],
      ['free', 'Zero-cost & local models across selected providers', freeTargets],
    ] as const) {
      const merged = mergeComboTargets(combos, id, desc, [...list]);
      combos = merged.combos;
      if (merged.changed) updatedCombos.push(id);
    }
  } else {
    const targets: GatewayTargetConfig[] = [];
    for (const { id: provId, preset } of chosenPresets) {
      const models = pickModelsForKind(preset, kind);
      if (models.length > 0) {
        targets.push(makeComboTarget(provId, models[0], kind, targets.length + 1));
      }
    }
    const merged = mergeComboTargets(
      combos,
      'default',
      `Default ${kind} combo across selected providers`,
      targets,
    );
    combos = merged.combos;
    if (merged.changed) updatedCombos.push('default');
  }

  group.combos = combos;
  return { nextDraft: next, addedProviders, addedPools, updatedCombos };
}
