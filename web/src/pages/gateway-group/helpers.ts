import { defaultCapabilityFlags, GATEWAY_KIND_META } from '../../lib/gatewayMeta';
import { type ComboAutoConfig, type DecisionRerankConfig, type GatewayComboConfig, type ResponseCacheConfig, type GatewayGroupConfig, type GatewayKind, type GatewayProviderConfig, type GatewayProviderFormat, type GatewayTargetConfig, type ComboSplitConfig } from '../../types';

export const DEFAULT_DECISION_RERANK: DecisionRerankConfig = {
  mode: 'binary',
  isolation: 'per_document',
  concurrency: 8,
  max_documents: 1000,
  max_doc_chars: 8000,
  batch_max_questions: 32,
  batch_max_chars: 48000,
  instructions: 'Is this document relevant and useful for answering the query?',
  levels: ['Irrelevant', 'Related but does not answer', 'Partially answers', 'Fully answers'],
};

export type CredMode = 'single' | 'multi' | 'pool' | 'oauth';

export function effectiveGroupPath(id: string, group: GatewayGroupConfig): string {
  const raw = (group.path || `/${id}/v1`).trim();
  return raw === '/' ? '' : raw.replace(/\/+$/, '');
}

export function defaultFormatForKind(kind: GatewayKind): GatewayProviderFormat {
  return GATEWAY_KIND_META[kind].validFormats[0];
}

export function emptyProvider(kind: GatewayKind): GatewayProviderConfig {
  return {
    format: defaultFormatForKind(kind),
    base_url: '',
    api_key: null,
    api_keys: [],
    key_strategy: 'round_robin',
    api_key_pool: null,
    auth_header: null,
    auth_prefix: null,
    headers: {},
    timeout_seconds: null,
    description: null,
    enabled: true,
  };
}

export function emptyTarget(provider: string, kind: GatewayKind, priority = 1): GatewayTargetConfig {
  return {
    provider,
    model: '',
    priority,
    weight: 1,
    input_cost_per_million: 0,
    output_cost_per_million: 0,
    unit_cost: null,
    ...defaultCapabilityFlags(kind),
    enabled: true,
  };
}

export const DEFAULT_RESPONSE_CACHE: ResponseCacheConfig = {
  enabled: false, ttl_secs: 3600, semantic: false, similarity_threshold: 0.95,
  max_entries: 5000, allow_nonzero_temperature: false,
};

export function emptyCombo(defaultProvider: string, kind: GatewayKind): GatewayComboConfig {
  return {
    id: '',
    aliases: [],
    strategy: 'priority',
    targets: defaultProvider ? [emptyTarget(defaultProvider, kind, 1)] : [],
    cooldown_seconds: null,
    max_retries: null,
    description: null,
    enabled: true,
  };
}

export const GEMINI_CLI_BASE_URL = 'https://cloudcode-pa.googleapis.com/v1internal';
export function defaultAutoConfig(
  decisionGateways: [string, GatewayGroupConfig][],
  nonAutoCombos: GatewayComboConfig[],
): ComboAutoConfig {
  const firstDec = decisionGateways[0];
  return {
    decision_gateway: firstDec?.[0] || '',
    decision_combo: firstDec?.[1]?.combos[0]?.id || '',
    mode: 'difficulty',
    fast_combo: nonAutoCombos[0]?.id || null,
    strong_combo: nonAutoCombos[Math.min(1, Math.max(0, nonAutoCombos.length - 1))]?.id || null,
    fast_threshold: 0.85,
    timeout_ms: 750,
    shadow: false,
    rules: [],
  };
}

export function isAntigravityTarget(model: string, format?: GatewayProviderFormat) {
  return format === 'gemini_interactions' || model.trim().replace(/^models\//, '').startsWith('antigravity-');
}

export function defaultSplitConfig(combos: GatewayComboConfig[]): ComboSplitConfig {
  const first = combos[0]?.id ?? '';
  return {
    planner: first, worker: combos[1]?.id ?? first, merge: 'aggregate', aggregator: first,
    max_subtasks: 8, max_parallel: 4, timeout_secs: 300,
  };
}
