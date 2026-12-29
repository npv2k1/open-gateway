export type ProviderFormat = 'openai' | 'anthropic' | 'gemini' | 'gemini_decision' | 'jev' | 'cloudflare_clef' | 'gemini_interactions';
export type LlmRoutingStrategy = 'priority' | 'round_robin' | 'weighted' | 'random' | 'auto' | 'split';
export type ApiKeyStrategy = 'round_robin' | 'random' | 'weight';
export type ProtocolType = 'http' | 'mcp';

export type GatewayKind =
  | 'llm'
  | 'embedding'
  | 'decision'
  | 'stt'
  | 'tts'
  | 'image'
  | 'rerank'
  | 'live';

export type GatewayProviderFormat =
  | 'openai'
  | 'anthropic'
  | 'gemini'
  | 'gemini_cli'
  | 'gemini_interactions'
  | 'gemini_decision'
  | 'jev'
  | 'cloudflare_clef'
  | 'openai_tts'
  | 'elevenlabs_tts'
  | 'gemini_tts'
  | 'edge_tts'
  | 'google_tts'
  | 'openai_stt'
  | 'groq_stt'
  | 'deepgram_stt'
  | 'gemini_stt'
  | 'gcloud_stt'
  | 'gemini_live_stt'
  | 'gemini_live_transcribe_stt'
  | 'deepgram_live_stt'
  | 'openai_image'
  | 'gemini_image'
  | 'openai_embedding'
  | 'gemini_embedding'
  | 'cohere_rerank'
  | 'jina_rerank'
  | 'decision'
  | 'jev_systemone'
  | 'template';

export type DecisionRerankMode = 'binary' | 'graded';
export type DecisionRerankIsolation = 'per_document' | 'batch';

export interface DecisionRerankConfig {
  mode: DecisionRerankMode;
  isolation: DecisionRerankIsolation;
  concurrency: number;
  max_documents: number;
  max_doc_chars: number;
  batch_max_questions: number;
  batch_max_chars: number;
  instructions: string;
  levels: string[];
}

export interface NativeToolCapabilities {
  formats: Partial<Record<GatewayProviderFormat, string[]>>;
  openai_search_models: string[];
}

export interface GatewayProviderConfig {
  host?: string;
  native_tools?: string[];
  format: GatewayProviderFormat;
  base_url: string;
  account_id?: string | null;
  api_key?: string | null;
  api_key_limits?: UpstreamKeyLimits;
  api_keys?: ProviderApiKeyConfig[];
  key_strategy?: ApiKeyStrategy;
  api_key_pool?: string | null;
  oauth_pool?: string | null;
  auth_header?: string | null;
  auth_prefix?: string | null;
  headers?: Record<string, string>;
  timeout_seconds?: number | null;
  description?: string | null;
  decision_gateway?: string | null;
  decision_rerank?: DecisionRerankConfig | null;
  chromium_version?: string | null;
  api_revision?: string | null;
  poll_interval_ms?: number | null;
  max_poll_timeout_seconds?: number | null;
  enabled: boolean;
}

export interface AgentInteractionRecord {
  id: string;
  gateway: string;
  combo: string;
  provider: string;
  model: string;
  key_id: string;
  key_index?: number | null;
  key_pool?: string | null;
  status: string;
  environment_id?: string | null;
  previous_interaction_id?: string | null;
  caller?: string | null;
  created_at: string;
  updated_at: string;
  duration_ms: number;
  input_tokens: number;
  output_tokens: number;
  total_tokens: number;
  cost_usd: number;
  usage_logged: boolean;
  output_text?: string | null;
  error_message?: string | null;
  usage_json?: unknown;
  last_response_json?: {
    steps?: Record<string, unknown>[];
    [k: string]: unknown;
  } | null;
}

export type ComboAutoMode = 'difficulty' | 'rules';

export interface ComboAutoConfig {
  decision_combo: string;
  decision_gateway: string;
  mode: ComboAutoMode;
  fast_combo?: string | null;
  strong_combo?: string | null;
  fast_threshold: number;
  timeout_ms: number;
  shadow: boolean;
  rules?: { condition: string; combo: string }[];
}

export interface GatewayTargetConfig {
  combo?: string;
  native_tools?: string[] | null;
  provider: string;
  model: string;
  priority: number;
  weight: number;
  input_cost_per_million?: number;
  output_cost_per_million?: number;
  unit_cost?: number | null;
  supports_vision?: boolean;
  supports_audio?: boolean;
  supports_tools?: boolean;
  adapter?: TaskAdapter | null;
  method?: string | null;
  endpoint_path?: string | null;
  headers?: Record<string, string>;
  static_params?: Record<string, unknown>;
  param_value_map?: Record<string, Record<string, string>>;
  request_template?: unknown;
  response_map?: Record<string, string>;
  output_mode?: TaskOutputMode;
  timeout_seconds?: number | null;
  max_concurrent_sessions?: number | null;
  audio_input_cost_per_million?: number | null;
  audio_output_cost_per_million?: number | null;
  video_input_cost_per_million?: number | null;
  default_voice?: string | null;
  context_compression?: 'auto' | 'off' | null;
  transparent_resume?: boolean | null;
  enabled: boolean;
}

export interface ResponseCacheConfig {
  enabled: boolean;
  ttl_secs: number;
  semantic: boolean;
  embedding_gateway?: string | null;
  embedding_combo?: string | null;
  similarity_threshold: number;
  max_entries: number;
  allow_nonzero_temperature: boolean;
}

export interface ResponseCacheCounters {
  hits: number;
  misses: number;
  tokens_saved: number;
  saved_cost_usd: number;
  hit_rate: number;
}

export interface ResponseCacheStats extends ResponseCacheCounters {
  gateway: string;
  combo: string;
  entries: number;
  last_24h: ResponseCacheCounters;
}

export interface ResponseCacheEntry {
  key: string;
  gateway: string;
  combo: string;
  created_at: number;
  expires_at: number;
  hits: number;
  last_hit_at: number | null;
  prompt_preview: string;
  total_tokens: number;
  cost_usd: number;
}

export interface ComboSplitConfig {
  planner: string;
  worker: string;
  merge: 'aggregate' | 'join';
  aggregator?: string | null;
  max_subtasks: number;
  max_parallel: number;
  subtask_max_tokens?: number | null;
  timeout_secs: number;
}

export interface SplitReport {
  mode: 'split' | 'direct';
  plan_ms?: number;
  work_ms?: number;
  merge_ms?: number;
  cost_usd?: number;
  subtasks: {
    id: string;
    title: string;
    status: 'pending' | 'ok' | 'failed' | 'cancelled';
    attempts: number;
    latency_ms: number;
    usage: { total_tokens: number; cost_usd: number };
  }[];
}

export interface McpToolLoopConfig {
  servers: string[];
  tools: string[];
  max_steps: number;
  step_timeout_seconds: number;
  parallel_tool_calls: boolean;
  expose_trace: boolean;
}

export interface McpStepTrace {
  step: number;
  request_id: string;
  status: number;
  duration_ms: number;
  tools: { tool: string; args_bytes: number; duration_ms: number; ok: boolean; error?: string }[];
}

export interface McpToolLoopTrace {
  model_calls: number;
  cost_usd: number;
  total_tokens: number;
  steps: McpStepTrace[];
}

export interface GatewayComboConfig {
  nested_timeout_seconds?: number | null;
  nested_max_sends?: number | null;
  mcp_tools?: McpToolLoopConfig | null;
  split?: ComboSplitConfig | null;
  id: string;
  aliases?: string[];
  strategy: LlmRoutingStrategy;
  targets: GatewayTargetConfig[];
  auto?: ComboAutoConfig | null;
  cache?: ResponseCacheConfig | null;
  json_guard?: { enabled: boolean; max_repairs: number; repair_strategy: "same_then_next" } | null;
  vision_fallback_model?: string | null;
  audio_fallback_model?: string | null;
  vision_bridge_prompt?: string | null;
  audio_bridge_prompt?: string | null;
  cooldown_seconds?: number | null;
  max_retries?: number | null;
  description?: string | null;
  enabled: boolean;
}

export interface GatewayGroupConfig {
  kind: GatewayKind;
  path?: string | null;
  ingress?: string[];
  enabled: boolean;
  default?: boolean;
  description?: string | null;
  providers: Record<string, GatewayProviderConfig>;
  combos: GatewayComboConfig[];
}

export interface GatewayGroupStatus {
  id: string;
  kind: GatewayKind;
  path: string;
  enabled: boolean;
  default: boolean;
  providers_count: number;
  combos_count: number;
  requests_24h: number;
  errors_24h: number;
}

export type TaskType =
  | 'text_to_audio'
  | 'audio_to_text'
  | 'text_to_image'
  | 'image_to_text'
  | 'embedding'
  | 'rerank'
  | 'jev_decision'
  | 'custom';

export type TaskAdapter =
  | 'openai_tts'
  | 'elevenlabs_tts'
  | 'gemini_tts'
  | 'edge_tts'
  | 'google_tts'
  | 'openai_stt'
  | 'groq_stt'
  | 'deepgram_stt'
  | 'gemini_stt'
  | 'gcloud_stt'
  | 'gemini_live_stt'
  | 'gemini_live_transcribe_stt'
  | 'deepgram_live_stt'
  | 'openai_image'
  | 'gemini_image'
  | 'openai_embedding'
  | 'gemini_embedding'
  | 'cohere_rerank'
  | 'jina_rerank'
  | 'decision_rerank'
  | 'jev_systemone'
  | 'template';

export type TaskOutputMode = 'auto' | 'json' | 'binary_base64' | 'binary_raw';

export type UpstreamCounter =
  | 'rpm'
  | 'rpd'
  | 'tpm'
  | 'tpd'
  | 'ash'
  | 'asd'
  | 'max_tokens'
  | 'max_budget_usd';
export type UpstreamKeyLimits = Partial<Record<UpstreamCounter, number>>;

export interface UpstreamQuotaCounter {
  counter: UpstreamCounter;
  used: number;
  limit: number;
  exhausted: boolean;
}

export interface ProviderApiKeyConfig {
  limits?: UpstreamKeyLimits;
  label: string | null;
  key: string;
  account_id?: string | null;
  weight: number;
  enabled: boolean;
}

export interface LlmProviderConfig {
  api_key_limits?: UpstreamKeyLimits;
  format: ProviderFormat;
  base_url: string;
  account_id?: string | null;
  api_key: string | null;
  api_keys: ProviderApiKeyConfig[];
  key_strategy: ApiKeyStrategy;
  api_key_pool: string | null;
  oauth_pool?: string | null;
  headers: Record<string, string>;
  timeout_seconds: number | null;
  description: string | null;
  enabled: boolean;
}

export interface LlmModelTarget {
  provider: string;
  model: string;
  priority: number;
  weight: number;
  input_cost_per_million: number;
  output_cost_per_million: number;
  supports_vision?: boolean;
  supports_audio?: boolean;
  supports_tools?: boolean;
  enabled: boolean;
}

export interface LlmModelConfig {
  id: string;
  aliases: string[];
  strategy: LlmRoutingStrategy;
  targets: LlmModelTarget[];
  vision_fallback_model?: string | null;
  audio_fallback_model?: string | null;
  vision_bridge_prompt?: string | null;
  audio_bridge_prompt?: string | null;
  cooldown_seconds: number | null;
  max_retries: number | null;
  description: string | null;
  enabled: boolean;
}

export interface AutoRoutingConfig {
  decision_provider: string;
  strategy?: 'difficulty' | 'custom_rules';
  rules?: { condition: string; combo: string }[];
  fast_combo?: string | null;
  strong_combo?: string | null;
  fast_threshold: number;
  timeout_ms: number;
  shadow: boolean;
}

export interface LlmConfig {
  enabled: boolean;
  path_prefix: string;
  db_path: string;
  default_timeout_seconds: number;
  default_cooldown_seconds: number;
  default_max_retries: number;
  default_vision_fallback_model?: string | null;
  default_audio_fallback_model?: string | null;
  providers: Record<string, LlmProviderConfig>;
  models: LlmModelConfig[];
  auto_routing?: AutoRoutingConfig | null;
}

export interface McpServerConfig {
  url: string;
  auth_header: string;
  auth_prefix: string;
  api_key: string | null;
  api_keys: ProviderApiKeyConfig[];
  key_strategy: ApiKeyStrategy;
  api_key_pool: string | null;
  oauth_pool?: string | null;
  headers: Record<string, string>;
  tool_prefix: string | null;
  allowed_tools: string[];
  denied_tools: string[];
  timeout_seconds: number | null;
  description: string | null;
  enabled: boolean;
}

export interface McpGatewayConfig {
  enabled: boolean;
  path: string;
  server_name: string;
  server_version: string;
  default_timeout_seconds: number;
  default_cooldown_seconds: number;
  servers: Record<string, McpServerConfig>;
  /** Request header that selects a combo (default "x-mcp-combo") */
  combo_header?: string;
  combos?: Record<string, McpComboConfig>;
  codemode?: McpCodemodeConfig;
  workflows?: Record<string, McpWorkflowConfig>;
  log_tool_calls?: boolean;
  log_retention?: number;
}

export interface McpComboConfig {
  description?: string | null;
  enabled: boolean;
  /** Upstream servers in this combo (empty = all) */
  servers: string[];
  /** Namespaced allow-list (empty = all tools of the servers) */
  allowed_tools: string[];
  /** Namespaced tools turned off in this combo (trailing * wildcard) */
  disabled_tools: string[];
  /** Workflows exposed (empty = all) */
  workflows: string[];
}

export type McpCodeMode = 'off' | 'opt_in' | 'default_on' | 'enforced';

export interface McpCodemodeConfig {
  enabled: boolean;
  workflow_prefix: string;
  expose_runner: boolean;
  runner_tool: string;
  max_calls: number;
  /** When clients get codemode__search and codemode__execute in place of the tools */
  mode: McpCodeMode;
  allow_non_master: boolean;
  /** Tools (`*` wildcard) listed one by one and not callable from code */
  direct_tools: string[];
  timeout_seconds: number;
  cpu_ms: number;
  memory_mb: number;
  max_concurrent_calls: number;
  max_output_chars: number;
}

export interface McpWorkflowStep {
  id?: string | null;
  tool: string;
  arguments?: Record<string, unknown> | null;
  when?: string | null;
  foreach?: string | null;
  continue_on_error?: boolean;
}

export interface McpWorkflowConfig {
  description?: string | null;
  enabled: boolean;
  input_schema?: Record<string, unknown> | null;
  steps: McpWorkflowStep[];
  output?: unknown;
}

export interface McpToolCallLog {
  id: number;
  call_id: string;
  parent_id: string | null;
  timestamp: string;
  tool: string;
  server: string;
  original_tool: string;
  combo: string | null;
  source: 'rpc' | 'dashboard' | 'workflow' | 'codemode' | string;
  key_label: string | null;
  ok: boolean;
  latency_ms: number;
  error: string | null;
  arguments: string | null;
  result_preview: string | null;
}

export interface McpToolStat {
  tool: string;
  server: string;
  calls: number;
  errors: number;
  avg_latency_ms: number;
  last_at: string;
}

export interface McpWorkflowRunResult {
  name?: string | null;
  ok: boolean;
  call_id: string;
  result: unknown;
  steps: Record<string, unknown>;
  calls: number;
  error: string | null;
  latency_ms: number;
}

export interface McpWorkflowSuggestion {
  name: string;
  tools: string[];
  count: number;
  combo: string | null;
  workflow: McpWorkflowConfig;
}

export interface TaskTargetConfig {
  provider: string | null;
  url: string | null;
  api_key: string | null;
  api_keys: ProviderApiKeyConfig[];
  key_strategy: ApiKeyStrategy;
  api_key_pool: string | null;
  auth_header: string | null;
  auth_prefix: string | null;
  adapter: TaskAdapter;
  model: string;
  priority: number;
  weight: number;
  method: string | null;
  endpoint_path: string | null;
  headers: Record<string, string>;
  static_params: Record<string, unknown>;
  param_value_map: Record<string, Record<string, string>>;
  request_template: unknown;
  response_map: Record<string, string>;
  output_mode: TaskOutputMode;
  timeout_seconds: number | null;
  enabled: boolean;
}

export interface TaskPipelineConfig {
  id: string;
  task_type: TaskType;
  description: string | null;
  strategy: LlmRoutingStrategy;
  input_schema: unknown;
  output_schema: unknown;
  targets: TaskTargetConfig[];
  cooldown_seconds: number | null;
  max_retries: number | null;
  enabled: boolean;
}

export interface TaskGatewayConfig {
  enabled: boolean;
  path_prefix: string;
  default_timeout_seconds: number;
  default_cooldown_seconds: number;
  default_max_retries: number;
  pipelines: TaskPipelineConfig[];
}

export type RoutePlugin =
  | { name: 'key-auth'; key_hashes: string[] }
  | { name: 'rate-limiting'; requests: number; window_seconds: number }
  | { name: 'request-termination'; message: string };

export interface RouteConfig {
  plugins?: RoutePlugin[];
  name: string | null;
  path: string;
  target: string;
  methods: string[];
  strip_prefix: boolean;
  api_key_pool: string | null;
  oauth_pool?: string | null;
  headers: Record<string, string>;
  description: string | null;
  enabled: boolean;
  protocol: ProtocolType;
  auth?: RouteAuth;
  timeout_seconds: number | null;
}

export type RouteAuth = 'none' | 'virtual_key';

export interface ApiKeyConfig {
  limits?: UpstreamKeyLimits;
  key: string;
  account_id?: string | null;
  weight: number;
  enabled: boolean;
}

export interface ApiKeyPool {
  keys: ApiKeyConfig[];
  strategy: ApiKeyStrategy;
  header_name: string;
  query_param_name: string | null;
}

export interface StaticFilesConfig {
  enabled: boolean;
  path: string;
  assets: string;
  rewrite: boolean;
}

export interface HostSample {
  at: number;
  ram_mib: number | null;
  ram_used_mib: number | null;
  load: number | null;
  disk_pct: number | null;
  vram_mib: number | null;
  vram_used_mib: number | null;
  gpu_pct: number | null;
  temp_c: number | null;
  power_w: number | null;
  cpu_pct?: number | null;
  cpu_temp_c?: number | null;
  load5?: number | null;
  load15?: number | null;
  swap_mib?: number | null;
  swap_used_mib?: number | null;
  net_rx_bps?: number | null;
  net_tx_bps?: number | null;
  disk_read_bps?: number | null;
  disk_write_bps?: number | null;
  uptime_s?: number | null;
}

export interface HostGpu {
  name: string;
  vram_mib: number | null;
  vram_used_mib: number | null;
  gpu_pct: number | null;
  temp_c: number | null;
  power_w: number | null;
}

export interface HostMetrics {
  status: string;
  latest: {
    ollama_up: boolean;
    profile: {
      os: string | null;
      arch: string | null;
      distro: string | null;
      gpu_kind: 'apple_silicon' | 'nvidia' | 'amd' | 'cpu' | null;
      chip: string | null;
      gpu_cores: number | null;
      cpu_model?: string | null;
      cpu_cores?: number | null;
      service_manager: string | null;
      ollama_version: string | null;
      ollama_port: number;
      ollama_in_path: boolean | null;
    };
    sample: HostSample;
    models: string[] | null;
    gpus?: HostGpu[];
    disks?: { mount: string; total_mib: number; used_mib: number }[];
    processes?: { pid: number; name: string; mem_pct: number | null; rss_mib: number }[];
  } | null;
  history: HostSample[];
}

export interface ComputeHost {
  host: string;
  port: number;
  user: string;
  auth: 'key' | 'password';
  fingerprint?: string;
  ollama: { host: string; port: number };
}

export interface GatewayConfig {
  hosts?: Record<string, ComputeHost>;
  server: {
    name: string | null;
    host: string;
    port: number;
    timeout: number;
    max_body_mb: number;
    routes: string[];
  };
  metrics: { enabled: boolean; path: string };
  health: { enabled: boolean; path: string };
  admin: { enabled: boolean; path: string };
  ui: { enabled: boolean; path: string };
  master_access_token: {
    enabled: boolean;
    header_name: string;
    tokens: string[];
    password_hash?: string;
  };
  static_files: StaticFilesConfig[];
  routes: RouteConfig[];
  api_key_pools: Record<string, ApiKeyPool>;
  oauth?: OAuthGlobalConfig;
  oauth_pools?: Record<string, OAuthPoolConfig>;
  gateways?: Record<string, GatewayGroupConfig>;
  alerts?: AlertsConfig;
  model_list_ttl_hours?: number;
  migration_warnings?: string[];
  llm: LlmConfig;
  mcp?: McpGatewayConfig;
  tasks?: TaskGatewayConfig;
  capture?: CaptureConfig;
  log_store?: LogStoreConfig;
  tracing?: { retention_days: number };
  budget?: BudgetConfig;
}

export interface LogStoreConfig {
  enabled: boolean;
  gateways: string[];
  url_env: string;
  spool_key_env: string;
  spool_dir?: string;
  max_body_kb: number;
  queue_max_mb: number;
  spool_max_mb: number;
}

export interface LogStoreStatus {
  enabled: boolean;
  ready: boolean;
  spool_ready: boolean;
  queued_rows: number;
  spooled_rows: number;
  dropped_rows: number;
  omitted_bodies: number;
  reserved_bytes: number;
}

export type BudgetScopeKind = 'virtual_key' | 'combo' | 'gateway';

export interface BudgetScopeConfig {
  kind: BudgetScopeKind;
  id: string;
  monthly_usd: number;
  warn_pct?: number;
}

export interface BudgetConfig {
  monthly_usd?: number | null;
  warn_pct?: number;
  scopes?: BudgetScopeConfig[];
}

export type BudgetState = 'ok' | 'warn' | 'over' | 'exceeded';

export interface BudgetStatus {
  scope: string;
  id: string;
  label: string;
  monthly_usd: number;
  warn_pct: number;
  mtd_usd: number;
  projected_usd: number;
  mtd_pct: number;
  projected_pct: number;
  state: BudgetState;
  estimated_cross_date: string | null;
}

export interface ForecastDailyPoint {
  day: string;
  day_of_month: number;
  actual_daily_usd: number | null;
  actual_cumulative_usd: number | null;
  projected_daily_usd: number | null;
  projected_cumulative_usd: number | null;
  band_low_usd: number | null;
  band_high_usd: number | null;
}

export interface ForecastBreakdownRow {
  id: string;
  label: string;
  mtd_usd: number;
  projected_usd: number;
  saved_cost_usd: number;
  requests: number;
  last_7d_usd: number;
  prev_7d_usd: number;
  change_pct: number | null;
}

export interface ForecastResponse {
  month: string;
  timezone: string;
  as_of_day: string;
  totals: {
    mtd_usd: number;
    projected_usd: number;
    band_low_usd: number;
    band_high_usd: number;
    blended_daily_rate_usd: number;
    mtd_daily_avg_usd: number;
    last_7d_daily_avg_usd: number;
    prev_month_last_7d_daily_avg_usd: number;
    stddev_14d_usd: number;
    saved_cost_mtd_usd: number;
    requests_mtd: number;
    elapsed_days: number;
    remaining_days: number;
    days_in_month: number;
    low_confidence: boolean;
    used_prev_month_fallback: boolean;
  };
  series: ForecastDailyPoint[];
  breakdowns: {
    gateways: ForecastBreakdownRow[];
    combos: ForecastBreakdownRow[];
    providers: ForecastBreakdownRow[];
    virtual_keys: ForecastBreakdownRow[];
  };
  budgets: {
    global: BudgetStatus | null;
    scopes: BudgetStatus[];
  };
}

export interface PathStats {
  method: string;
  path: string;
  requests: number;
  errors: number;
  status_2xx: number;
  status_3xx: number;
  status_4xx: number;
  status_5xx: number;
  total_latency_ms: number;
  max_latency_ms: number;
}

export interface RecentRequest {
  timestamp: string;
  method: string;
  path: string;
  status: number;
  latency_ms: number;
}

export interface ModelUsageRow {
  model: string;
  requests: number;
  errors: number;
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
  cache_read_input_tokens: number | null;
  cache_write_input_tokens: number | null;
  cost_usd: number;
  avg_latency_ms: number;
}

export interface ProviderUsageRow {
  provider: string;
  requests: number;
  errors: number;
  total_tokens: number;
  cache_read_input_tokens: number | null;
  cache_write_input_tokens: number | null;
  cost_usd: number;
  avg_latency_ms: number;
}

export interface AccountUsageRow {
  account_id: string | null;
  account_name: string;
  requests: number;
  errors: number;
  error_rate: number;
  prompt_tokens: number;
  completion_tokens: number;
  embedding_tokens: number;
  total_tokens: number;
  cache_read_input_tokens: number | null;
  cache_write_input_tokens: number | null;
  cost_usd: number;
  avg_latency_ms: number;
}

export interface UpstreamKeyUsageRow {
  provider: string;
  key_label: string;
  attempts: number;
  attempt_errors: number;
  rate_limit_errors: number;
  auth_errors: number;
  server_errors: number;
  requests: number;
  request_errors: number;
  error_count: number;
  error_rate: number;
  error_rank: number | null;
  is_most_failing: boolean;
  prompt_tokens: number;
  completion_tokens: number;
  embedding_tokens: number;
  total_tokens: number;
  cost_usd: number;
  avg_latency_ms: number;
  last_error_status: number | null;
  last_error_at: string | null;
}

export interface TimeSeriesBucket {
  bucket: string;
  requests: number;
  errors: number;
  prompt_tokens: number;
  completion_tokens: number;
  embedding_tokens: number;
  tokens: number;
  cost_usd: number;
}

export interface UsageTimeSeries {
  window_hours: number;
  buckets: TimeSeriesBucket[];
}

export interface KeyPoolKeyStat {
  pool: string;
  /** 0-based index into the pool's keys */
  key_index: number;
  key_label: string;
  requests: number;
  success: number;
  errors: number;
  rate_limited: number;
  auth_errors: number;
  server_errors: number;
  avg_latency_ms: number;
  last_used_at: string | null;
  last_error_status: number | null;
  last_error_at: string | null;
}

export interface KeyPoolSeriesPoint {
  /** UTC `YYYY-MM-DDTHH` (hour) or `YYYY-MM-DD` (day) */
  bucket: string;
  pool: string;
  key_index: number;
  requests: number;
  success: number;
  errors: number;
}

export interface KeyPoolStats {
  window_hours: number;
  bucket: 'hour' | 'day';
  keys: KeyPoolKeyStat[];
  series: KeyPoolSeriesPoint[];
}

export interface UsageSummary {
  window_hours: number;
  total_requests: number;
  error_requests: number;
  fallback_requests: number;
  prompt_tokens: number;
  completion_tokens: number;
  embedding_tokens: number;
  embedding_requests: number;
  total_tokens: number;
  cache_read_input_tokens: number | null;
  cache_write_input_tokens: number | null;
  total_cost_usd: number;
  avg_latency_ms: number;
  avg_ttft_ms: number | null;
  by_model: ModelUsageRow[];
  by_provider: ProviderUsageRow[];
  by_account: AccountUsageRow[];
  by_upstream_key: UpstreamKeyUsageRow[];
  most_failing_key: UpstreamKeyUsageRow | null;
  timeseries: TimeSeriesBucket[];
}

export interface UiStatus {
  version: string;
  health: string;
  uptime_seconds: number;
  started_at: string;
  server: {
    name: string | null;
    host: string;
    port: number;
    timeout: number;
  };
  endpoints: {
    health: { enabled: boolean; path: string };
    metrics: { enabled: boolean; path: string };
    admin: { enabled: boolean; path: string };
    ui: { enabled: boolean; path: string };
    master_access_token_enabled: boolean;
    master_access_token_header: string;
  };
  routes: (RouteConfig & { active: boolean })[];
  api_key_pools: {
    name: string;
    strategy: ApiKeyStrategy;
    keys_total: number;
    keys_enabled: number;
    injection: string;
  }[];
  static_files: StaticFilesConfig[];
  metrics: {
    total_requests: number;
    total_errors: number;
    error_rate: number;
    paths: PathStats[];
    recent_requests: RecentRequest[];
  };
  llm: {
    enabled: boolean;
    path_prefix: string;
    db_path: string;
    providers_count: number;
    models_count: number;
    active_cooldowns: number;
    virtual_keys_count: number;
    usage_24h: UsageSummary | null;
  };
  mcp?: {
    enabled: boolean;
    path: string;
    servers_count: number;
    enabled_servers_count: number;
  };
  tasks?: {
    enabled: boolean;
    path_prefix: string;
    pipelines_count: number;
    enabled_pipelines_count: number;
  };
  gateways?: GatewayGroupStatus[];
  capturing?: boolean;
  active_capture_sessions?: number;
  oauth_needs_reauth?: number;
  oauth_secret_key_configured?: boolean;
  oauth_public_base_url?: string | null;
}

export interface TargetHealthSnapshot {
  model_id: string;
  provider: string;
  target_model: string;
  priority: number;
  healthy: boolean;
  cooldown_remaining_secs: number;
  consecutive_failures: number;
  total_requests: number;
  total_failures: number;
  last_status: number | null;
  last_error: string | null;
}

export interface ProviderTestResult {
  provider: string;
  ok: boolean;
  status_code: number | null;
  latency_ms: number;
  message: string;
}

export interface ProviderProbeKey {
  key_index: number;
  label: string;
  key_hint: string;
  enabled: boolean;
}

export type ProviderProbeOutcome =
  | 'connected'
  | 'rejected'
  | 'rate_limited'
  | 'unavailable'
  | 'timeout'
  | 'network_error'
  | 'missing_credential'
  | 'request_error';

export interface ProviderKeyProbeResult extends ProviderProbeKey, ProviderTestResult {
  outcome: ProviderProbeOutcome;
}

export interface VirtualKeyRecord {
  id: string;
  name: string;
  key_prefix: string;
  allowed_models: string[];
  allowed_gateways: string[];
  allowed_mcp_servers?: string[];
  capture?: CapturePolicy;
  max_budget_usd: number | null;
  spend_usd: number;
  rpm_limit: number | null;
  tpm_limit: number | null;
  enabled: boolean;
  expires_at: string | null;
  metadata: Record<string, unknown>;
  created_at: string;
  last_used_at: string | null;
}

export interface CreatedVirtualKey {
  record: VirtualKeyRecord;
  raw_key: string;
}

export interface PromptCacheUsage {
  uncached_input_tokens: number;
  cache_read_input_tokens: number;
  cache_write_input_tokens: number;
  cache_write_long_input_tokens: number | null;
  upstream_cost_estimate_usd: number | null;
  cache_savings_estimate_usd: number | null;
}

export interface UsageLogRow {
  grounded?: boolean;
  split_parent_id?: string;
  tool_loop_parent_id?: string;
  tool_loop?: McpToolLoopTrace;
  repair_of?: string;
  id: number;
  request_id: string;
  gateway?: string;
  timestamp: string;
  virtual_key_id: string | null;
  virtual_key_name: string | null;
  ingress_format: string;
  requested_model: string;
  resolved_provider: string;
  resolved_model: string;
  upstream_key_label: string | null;
  audio_input_seconds?: number;
  audio_output_seconds?: number;
  fallback_count: number;
  stream: boolean;
  status_code: number;
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
  reported_prompt_tokens: number;
  reported_total_tokens: number;
  saved_cost_usd?: number;
  prompt_cache: PromptCacheUsage | null;
  cost_usd: number;
  latency_ms: number;
  ttft_ms: number | null;
  error_message: string | null;
  capture_id?: string | null;
}

export interface ProviderAttempt {
  request_id: string;
  ordinal: number;
  provider: string;
  model: string;
  key_label: string | null;
  outcome: string;
  status_code: number | null;
  latency_ms: number;
}

export interface UsageLogPage {
  total: number;
  limit: number;
  offset: number;
  rows: UsageLogRow[];
}

export interface CatalogModel {
  id: string;
  name: string;
  context_window: number;
  input_cost_per_million: number;
  output_cost_per_million: number;
  supports_tools: boolean;
  supports_vision?: boolean;
  supports_audio?: boolean;
  model_type?: string;
}

export interface CatalogHeader {
  name: string;
  value: string;
}

export interface CatalogUrlField {
  name: string;
  label: string;
  placeholder: string;
  default_value?: string | null;
  env_var?: string | null;
}

export interface CatalogProvider {
  id: string;
  name: string;
  category: 'frontier' | 'coding_budget' | 'aggregator_fast' | 'local';
  format: ProviderFormat;
  base_url: string;
  description: string;
  requires_api_key: boolean;
  api_key_hint: string;
  env_var: string | null;
  docs_url: string;
  auth_header?: string | null;
  auth_prefix?: string | null;
  url_fields?: CatalogUrlField[];
  default_key_limits?: UpstreamKeyLimits;
  default_headers: CatalogHeader[];
  models: CatalogModel[];
}

export interface CatalogEnvDetection {
  present_env_vars: string[];
  providers: string[];
}

export interface ProviderModelMeta {
  context_window?: number;
  max_output_tokens?: number;
  input_cost_per_million?: number;
  output_cost_per_million?: number;
  capabilities?: string[];
}

export interface TtsVoiceItem {
  id: string;
  name: string;
  language: string;
  gender?: string;
  provider: string;
  format: string;
}

export interface GatewayVoicesResponse {
  gateway: string;
  voices: TtsVoiceItem[];
  warnings: string[];
}

export interface CachedProviderModelsResponse {
  gateway: string;
  provider: string;
  models: string[];
  metadata: Record<string, ProviderModelMeta>;
  source: 'live' | 'catalog';
  fetched_at: number;
  stale: boolean;
  error: string | null;
}

export type LiveLogEvent =
  | {
      event: 'request_started';
      request_id: string;
      timestamp: string;
      gateway: string;
      combo: string;
      client: string;
      ingress: string;
    }
  | {
      event: 'attempt';
      request_id: string;
      timestamp: string;
      gateway: string;
      combo: string;
      ordinal: number;
      provider: string;
      model: string;
      key_label: string | null;
      status: number | null;
      latency_ms: number;
      outcome: string;
      reason: string | null;
      decision_calls?: number | null;
      mode?: string | null;
    }
  | {
      event: 'auto_decision';
      request_id: string;
      timestamp: string;
      gateway: string;
      combo: string;
      decision_gateway: string;
      decision_combo: string;
      mode: string;
      chosen_combo: string;
      confidence: number | null;
      shadow: boolean;
      latency_ms: number;
    }
  | {
      event: 'request_finished';
      request_id: string;
      timestamp: string;
      gateway: string;
      combo: string;
      provider: string;
      model: string;
      status: number;
      prompt_tokens: number;
      completion_tokens: number;
      total_tokens: number;
      cost_usd: number;
      saved_cost_usd?: number;
      latency_ms: number;
      error: string | null;
      captured?: boolean;
      capture_id?: string | null;
    }
  | {
      event: 'oauth_refreshed';
      timestamp: string;
      pool: string;
      connection_id: string;
      expires_in?: number | null;
    }
  | {
      event: 'oauth_refresh_failed';
      timestamp: string;
      pool: string;
      connection_id: string;
      error: string;
    }
  | {
      event: 'oauth_needs_reauth';
      timestamp: string;
      pool: string;
      connection_id: string;
      reason: string;
    };

export type CapturePolicy = 'never' | 'allow' | 'always';

export interface CaptureRuleConfig {
  gateway?: string | null;
  combo?: string | null;
  virtual_key?: string | null;
  sample_rate: number;
  status?: string | null;
  only_errors: boolean;
  include_stream_chunks: boolean;
  include_binary: boolean;
}

export interface CaptureConfig {
  enabled: boolean;
  include_stream_chunks?: boolean;
  include_binary?: boolean;
  only_errors?: boolean;
  retention_days: number;
  max_storage_mb: number;
  max_body_kb: number;
  queue_size: number;
  redact_headers: string[];
  redact_json_paths: string[];
  redact_patterns: string[];
  rules: CaptureRuleConfig[];
}

export interface CaptureSummary {
  id: string;
  request_id: string;
  created_at: string;
  gateway: string;
  combo: string;
  virtual_key_id: string | null;
  status: number;
  latency_ms: number;
  fallback_count: number;
  size_bytes: number;
  truncated: boolean;
  session_id: string | null;
  attempt_count: number;
  traffic_type?: string;
  split_parent_id?: string | null;
}

export interface CapturePartDetail {
  seq: number;
  kind:
    | 'ingress_request'
    | 'attempt_request'
    | 'attempt_response'
    | 'stream_chunks'
    | 'ingress_response'
    | 'ws_client_frame'
    | 'ws_server_frame'
    | string;
  attempt_no: number;
  provider: string | null;
  model: string | null;
  status: number | null;
  headers: Record<string, string>;
  body: string;
  body_json: unknown | null;
  body_mime: string;
  truncated: boolean;
}

export interface CaptureDetail extends CaptureSummary {
  parts: CapturePartDetail[];
}

export interface CaptureListPage {
  items: CaptureSummary[];
  next_cursor: string | null;
  storage_bytes?: number;
  total_count?: number;
}

export interface CaptureStats {
  enabled: boolean;
  include_stream_chunks: boolean;
  include_binary: boolean;
  only_errors: boolean;
  retention_days: number;
  max_storage_mb: number;
  max_body_kb: number;
  queue_size: number;
  storage_bytes: number;
  total_count: number;
  active_sessions: number;
}

export interface CaptureSession {
  id: string;
  created_at: string;
  expires_at: string;
  gateway?: string | null;
  combo?: string | null;
  vk?: string | null;
  duration_minutes: number;
  max_requests: number;
  captured_requests: number;
  include_stream_chunks: boolean;
  include_binary: boolean;
}

export interface CreateCaptureSessionRequest {
  gateway?: string | null;
  combo?: string | null;
  vk?: string | null;
  duration_minutes: number;
  max_requests: number;
  include_stream_chunks: boolean;
  include_binary: boolean;
}

export interface CaptureReplayResponse {
  target: 'combo' | 'attempt';
  attempt_no?: number;
  status: number;
  gateway?: string;
  combo?: string;
  provider?: string;
  model?: string;
  latency_ms: number;
  body: string;
  body_json?: unknown | null;
}

export interface DiscoverModelsResult {
  provider: string;
  source: 'live' | 'catalog';
  models: string[];
  error: string | null;
}

export interface ProviderKeyHealthSnapshot {
  pool?: string | null;
  quota_id?: string | null;
  quota_counters?: UpstreamQuotaCounter[];
  provider: string;
  key_index: number;
  label: string;
  key_hint: string;
  weight: number;
  enabled: boolean;
  healthy: boolean;
  cooldown_remaining_secs: number;
  consecutive_failures: number;
  total_requests: number;
  total_failures: number;
  attempts_24h?: number;
  failures_24h?: number;
  error_rate?: number;
  is_most_failing?: boolean;
  last_status: number | null;
  last_error: string | null;
}

export interface PlaygroundTarget {
  mode: 'combo' | 'provider';
  comboId?: string;
  providerId?: string;
  providerModel?: string;
  autoVerify?: boolean;
}

export interface McpServerStatus {
  name: string;
  url: string;
  enabled: boolean;
  tool_prefix: string;
  ok: boolean;
  tools_count: number;
  total_tools_count?: number;
  latency_ms?: number;
  key_label?: string | null;
  error: string | null;
}

export interface AggregatedToolInfo {
  name: string;
  original_name: string;
  server: string;
  enabled: boolean;
  description: string | null;
  inputSchema: Record<string, unknown>;
}

export interface McpToolsSnapshot {
  servers: McpServerStatus[];
  tools: AggregatedToolInfo[];
}

export interface McpServerInspectResult {
  ok: boolean;
  server: string;
  url: string;
  latency_ms: number;
  key_label: string | null;
  protocol_version: string | null;
  server_info: { name?: string; version?: string } | null;
  capabilities: Record<string, unknown> | null;
  tools: AggregatedToolInfo[];
  enabled_tools_count: number;
  resources_count: number;
  prompts_count: number;
  error: string | null;
  oauth_discovery?: McpOAuthProbeResult | null;
}

export type OAuthGrantType =
  | 'authorization_code'
  | 'mcp_discovery'
  | 'client_credentials'
  | 'google_service_account'
  | 'static_token';

export type OAuthPoolStrategy = 'failover' | 'round_robin' | 'least_used';

export interface OAuthInjectConfig {
  header: string;
  prefix: string;
}

export interface OAuthGlobalConfig {
  public_base_url?: string | null;
}

export interface OAuthPoolConfig {
  grant: OAuthGrantType;
  preset?: string | null;
  strategy?: OAuthPoolStrategy;
  client_id?: string | null;
  client_secret?: string | null;
  authorize_url?: string | null;
  token_url?: string | null;
  revoke_url?: string | null;
  userinfo_url?: string | null;
  resource?: string | null;
  redirect_uri?: string | null;
  scopes?: string[];
  inject?: OAuthInjectConfig;
  extra_headers?: Record<string, string>;
  description?: string | null;
  enabled: boolean;
}

export interface OAuthPresetInfo {
  id: string;
  label: string;
  grant: OAuthGrantType;
  description: string;
  authorize_url?: string | null;
  token_url?: string | null;
  revoke_url?: string | null;
  userinfo_url?: string | null;
  resource?: string | null;
  default_scopes: string[];
  redirect_hint?: string | null;
}

export interface OAuthConnectionSummary {
  id: string;
  pool_id: string;
  owner?: string | null;
  label?: string | null;
  subject?: string | null;
  email?: string | null;
  scopes: string[];
  state: 'active' | 'expiring' | 'refreshing' | 'needs_reauth' | 'revoked' | 'error' | string;
  enabled: boolean;
  token_preview: string;
  issued_at?: number | null;
  expires_at?: number | null;
  last_refreshed_at?: number | null;
  last_used_at?: number | null;
  use_count: number;
  last_error?: string | null;
  metadata?: Record<string, unknown>;
  created_at: string;
  updated_at: string;
}

export interface OAuthPoolUsageRef {
  kind: string;
  id: string;
  gateway?: string | null;
  label: string;
}

export interface OAuthPoolSummary {
  id: string;
  config: OAuthPoolConfig;
  total_connections: number;
  active_connections: number;
  expiring_connections: number;
  needs_reauth_connections: number;
  error_connections: number;
  redirect_uri?: string | null;
  used_by: OAuthPoolUsageRef[];
}

export interface OAuthPoolTestResult {
  ok: boolean;
  pool_id: string;
  connection_id?: string | null;
  token_preview?: string | null;
  status?: number | null;
  message: string;
}

export interface OAuthAuditEntry {
  id: number;
  timestamp: string;
  actor: string;
  action: string;
  pool_id: string;
  connection_id?: string | null;
  detail?: string | null;
}

export interface McpOAuthProbeResult {
  requires_oauth: boolean;
  status_code?: number | null;
  resource?: string | null;
  resource_metadata_url?: string | null;
  authorization_server?: string | null;
  authorization_endpoint?: string | null;
  token_endpoint?: string | null;
  registration_endpoint?: string | null;
  revocation_endpoint?: string | null;
  userinfo_endpoint?: string | null;
  scopes_supported: string[];
  suggested_scopes: string[];
  supports_pkce_s256: boolean;
  supports_dcr: boolean;
  error?: string | null;
}

export interface ConnectFlowResponse {
  pool_id: string;
  authorize_url: string;
  redirect_uri: string;
  state: string;
  expires_in_secs: number;
  discovered?: McpOAuthProbeResult | null;
}

export interface McpKeyHealthSnapshot {
  server: string;
  key_index: number;
  label: string;
  key_hint: string;
  weight: number;
  enabled: boolean;
  healthy: boolean;
  cooldown_remaining_secs: number;
  consecutive_failures: number;
  total_requests: number;
  total_failures: number;
  last_status: number | null;
  last_error: string | null;
}

export interface McpToolCallResult {
  ok: boolean;
  server: string;
  original_tool: string;
  key_label: string | null;
  latency_ms: number;
  result: unknown;
  error: string | null;
}

export interface TaskPresetTarget {
  provider: string;
  adapter: TaskAdapter;
  model: string;
  priority: number;
}

export interface TaskPreset {
  task_type: TaskType;
  suggested_id: string;
  label: string;
  description: string;
  default_adapter: TaskAdapter;
  suggested_provider?: string | null;
  suggested_model?: string | null;
  suggested_targets?: TaskPresetTarget[];
  input_schema: unknown;
  output_schema: unknown;
  sample_input: unknown;
}

export interface TaskTargetHealthSnapshot {
  task_id: string;
  task_type: TaskType;
  target_index: number;
  adapter: TaskAdapter;
  provider_label: string;
  model: string;
  priority: number;
  healthy: boolean;
  cooldown_remaining_secs: number;
  consecutive_failures: number;
  total_requests: number;
  total_failures: number;
  last_status: number | null;
  last_error: string | null;
}


export interface ConfigPreview {
  revision: string;
  changes: { section: string; action: 'added' | 'removed' | 'modified'; name: string }[];
  impacted_routes: string[];
  impacted_models: string[];
}

export interface RouteSampleRequest {
  gateway?: string;
  model: string;
  ingress: 'openai' | 'anthropic' | 'gemini' | 'gemini_decision';
  tools: boolean;
  image: boolean;
  audio: boolean;
}

export interface RouteExclusion {
  code: string;
  message: string;
}

export interface RoutePreviewTarget {
  provider: string;
  model: string;
  priority: number;
  weight: number;
  order: number | null;
  eligible: boolean;
  reasons: RouteExclusion[];
  notes: string[];
  combo?: string;
  cooling_down: boolean;
  within_attempt_budget: boolean;
}

export interface RoutePreview {
  source: 'active' | 'draft';
  requested_model: string;
  ingress: string;
  resolved_model: string | null;
  matched_by: 'id' | 'alias' | 'provider_passthrough' | null;
  strategy: LlmRoutingStrategy | null;
  max_attempts: number;
  targets: RoutePreviewTarget[];
  candidate_combos: string[];
  deterministic: boolean;
  uncertainties: { kind: string; message: string }[];
  error: string | null;
}

export interface ComboSloThreshold {
  combo: string;
  success_target_pct: number;
  p95_target_ms: number | null;
  min_samples: number;
  updated_at: string | null;
}

export type ComboSloStatus = 'ok' | 'breach' | 'insufficient_data';

export interface ComboSloReport {
  combo: string;
  samples: number;
  successes: number;
  failures: number;
  fallback_successes: number;
  success_rate_pct: number | null;
  p95_latency_ms: number | null;
  threshold: ComboSloThreshold & { source: 'combo' | 'default' };
  status: ComboSloStatus;
  breaches: ('success_rate' | 'p95_latency')[];
}

export interface ComboSloResponse {
  from: string;
  to: string;
  method: { sample: string; success: string; combo: string; p95: string; window: string };
  default_threshold: ComboSloThreshold;
  combos: ComboSloReport[];
}

export interface ComboSloThresholdInput {
  success_target_pct: number;
  p95_target_ms: number | null;
  min_samples: number;
}

export type AlertChannelKind = 'telegram' | 'webhook';

export interface AlertChannelConfig {
  id: string;
  kind: AlertChannelKind;
  bot_token?: string | null;
  chat_id?: string | null;
  url?: string | null;
  telegram_api_base?: string | null;
  enabled: boolean;
}

export type AlertRuleKind =
  | 'combo_slo_breach'
  | 'provider_keys_exhausted'
  | 'oauth_refresh_failed'
  | 'quota_threshold'
  | 'compute_host'
  | 'gateway_error_rate';

export interface AlertRuleConfig {
  kind: AlertRuleKind;
  channels: string[];
  enabled: boolean;
  threshold_pct?: number | null;
  error_rate?: number | null;
  min_requests?: number | null;
  window_secs?: number | null;
}

export interface AlertsConfig {
  enabled: boolean;
  check_interval_secs: number;
  cooldown_secs: number;
  channels: AlertChannelConfig[];
  rules: AlertRuleConfig[];
}

export interface ActiveAlertState {
  alert_key: string;
  kind: AlertRuleKind;
  subject: string;
  message: string;
  details: Record<string, unknown>;
  fired_at: string;
  last_notified_at: string;
}

export interface AlertEventRow {
  id: number;
  at: string;
  kind: string;
  subject: string;
  status: string;
  message: string;
  channels: string[];
  delivery_result: string;
}

export interface AlertTestResult {
  ok: boolean;
  results: {
    channel_id: string;
    kind: string;
    ok: boolean;
    status_code?: number | null;
    error?: string | null;
  }[];
}

export type DoctorSeverity = 'ok' | 'warn' | 'error';

export interface DoctorFinding {
  id: string;
  severity: DoctorSeverity;
  area: string;
  subject: string;
  title: string;
  detail: string;
  fix: string;
  ui_path: string;
}

export interface DoctorSummary {
  ok: number;
  warn: number;
  error: number;
}

export interface DoctorReport {
  started_at: string;
  duration_ms: number;
  score: number;
  summary: DoctorSummary;
  findings: DoctorFinding[];
}

export interface ArenaTarget {
  gateway: string;
  combo: string;
}

export interface ArenaCaptureFilter {
  session_id?: string;
  gateway?: string;
  combo?: string;
  q?: string;
  from?: string;
  to?: string;
}

export interface StartArenaRun {
  baseline: ArenaTarget;
  candidate: ArenaTarget;
  judge: ArenaTarget;
  source: { type: 'prompts'; prompts: string[] } | { type: 'captures'; filter: ArenaCaptureFilter };
  n: number;
  concurrency: number;
}

export interface ArenaSummary {
  completed: number;
  judged: number;
  wins: number;
  ties: number;
  losses: number;
  unjudged: number;
  win_rate: number;
  tie_rate: number;
  loss_rate: number;
  comparable: number;
  baseline_avg_latency_ms: number | null;
  candidate_avg_latency_ms: number | null;
  baseline_cost_per_request_usd: number | null;
  candidate_cost_per_request_usd: number | null;
  judge_cost_usd: number;
  savings_pct: number | null;
  verdict: string;
}

export interface ArenaRun {
  id: string;
  created_at: string;
  status: 'running' | 'completed' | 'cancelled' | 'failed' | 'interrupted';
  baseline: ArenaTarget;
  candidate: ArenaTarget;
  judge: ArenaTarget;
  source: { type: 'prompts' } | ({ type: 'captures' } & ArenaCaptureFilter);
  n: number;
  concurrency: number;
  summary: ArenaSummary;
}

export interface ArenaItem {
  idx: number;
  prompt_preview: string;
  baseline_answer: string | null;
  candidate_answer: string | null;
  winner: 'baseline' | 'candidate' | 'tie' | null;
  reason: string | null;
  baseline_latency_ms: number | null;
  candidate_latency_ms: number | null;
  judge_latency_ms: number | null;
  baseline_cost_usd: number | null;
  candidate_cost_usd: number | null;
  judge_cost_usd: number | null;
  baseline_error: string | null;
  candidate_error: string | null;
  judge_error: string | null;
}

export interface ArenaRunDetail extends ArenaRun {
  items: ArenaItem[];
}
