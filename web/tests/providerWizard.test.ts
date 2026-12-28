import { describe, expect, test } from 'bun:test';
import {
  applyWizardSelectionToDraft,
  buildProviderDraftForTest,
  extractUrlPlaceholders,
  getMissingUrlFields,
  resolveTemplatedBaseUrl,
} from '../src/lib/providerWizard';
import type { CatalogProvider, GatewayConfig } from '../src/types';

function sampleCatalog(): CatalogProvider[] {
  return [
    {
      id: 'openai',
      name: 'OpenAI',
      category: 'frontier',
      format: 'openai',
      base_url: 'https://api.openai.com/v1',
      description: 'Official OpenAI API',
      requires_api_key: true,
      api_key_hint: 'sk-...',
      env_var: 'OPENAI_API_KEY',
      docs_url: 'https://platform.openai.com/docs',
      default_headers: [],
      models: [
        {
          id: 'gpt-6.2-astra',
          name: 'GPT-6.2 Astra',
          context_window: 1050000,
          input_cost_per_million: 8.0,
          output_cost_per_million: 40.0,
          supports_tools: true,
          supports_vision: true,
          supports_audio: false,
          model_type: 'chat',
        },
        {
          id: 'gpt-6-luna',
          name: 'GPT-6 Luna',
          context_window: 1050000,
          input_cost_per_million: 0.1,
          output_cost_per_million: 0.5,
          supports_tools: true,
          supports_vision: true,
          supports_audio: false,
          model_type: 'chat',
        },
        {
          id: 'text-embedding-3-small',
          name: 'Text Embedding 3 Small',
          context_window: 8191,
          input_cost_per_million: 0.02,
          output_cost_per_million: 0,
          supports_tools: false,
          supports_vision: false,
          supports_audio: false,
          model_type: 'embedding',
        },
      ],
    },
    {
      id: 'azure-openai',
      name: 'Azure OpenAI',
      category: 'frontier',
      format: 'openai',
      base_url:
        'https://{resource}.openai.azure.com/openai/deployments/{deployment}?api-version={api_version}',
      description: 'Azure OpenAI Service',
      requires_api_key: true,
      api_key_hint: 'Azure key',
      env_var: 'AZURE_OPENAI_API_KEY',
      docs_url: 'https://learn.microsoft.com/en-us/azure/ai-services/openai/reference',
      auth_header: 'api-key',
      auth_prefix: '',
      url_fields: [
        { name: 'resource', label: 'Azure Resource Name', placeholder: 'my-resource' },
        { name: 'deployment', label: 'Deployment ID', placeholder: 'gpt-4o' },
        {
          name: 'api_version',
          label: 'API Version',
          placeholder: '2025-04-01-preview',
          default_value: '2025-04-01-preview',
        },
      ],
      default_headers: [],
      models: [
        {
          id: 'gpt-4.1',
          name: 'GPT-4.1 (Azure)',
          context_window: 1047576,
          input_cost_per_million: 2.0,
          output_cost_per_million: 8.0,
          supports_tools: true,
          supports_vision: true,
          supports_audio: false,
          model_type: 'chat',
        },
      ],
    },
    {
      id: 'nvidia-nim',
      name: 'NVIDIA NIM',
      category: 'aggregator_fast',
      format: 'openai',
      base_url: 'https://integrate.api.nvidia.com/v1',
      description: 'NVIDIA NIM free dev tier',
      requires_api_key: true,
      api_key_hint: 'nvapi-...',
      env_var: 'NVIDIA_API_KEY',
      docs_url: 'https://docs.nvidia.com/nim/',
      default_headers: [],
      models: [
        {
          id: 'nvidia/llama-3.1-nemotron-70b-instruct',
          name: 'Nemotron 70B',
          context_window: 131072,
          input_cost_per_million: 0,
          output_cost_per_million: 0,
          supports_tools: true,
          supports_vision: false,
          supports_audio: false,
          model_type: 'chat',
        },
      ],
    },
    {
      id: 'ollama',
      name: 'Ollama (Local)',
      category: 'local',
      format: 'openai',
      base_url: 'http://127.0.0.1:11434/v1',
      description: 'Local Ollama',
      requires_api_key: false,
      api_key_hint: '(optional)',
      env_var: null,
      docs_url: 'https://ollama.com/library',
      default_headers: [],
      models: [
        {
          id: 'llama3.2:latest',
          name: 'Llama 3.2',
          context_window: 128000,
          input_cost_per_million: 0,
          output_cost_per_million: 0,
          supports_tools: true,
          supports_vision: false,
          supports_audio: false,
          model_type: 'chat',
        },
      ],
    },
  ];
}

function emptyDraft(): GatewayConfig {
  return {
    server: { name: null, host: '127.0.0.1', port: 18800, timeout: 30, max_body_mb: 32, routes: [] },
    metrics: { enabled: true, path: '/metrics' },
    health: { enabled: true, path: '/health' },
    admin: { enabled: true, path: '/control' },
    ui: { enabled: true, path: '/_gateway' },
    master_access_token: { enabled: true, header_name: 'Authorization', tokens: [] },
    routes: [],
    static_files: [],
    api_key_pools: {},
    gateways: {
      llm: {
        kind: 'llm',
        path: '/llm/v1',
        ingress: ['openai', 'anthropic'],
        providers: {},
        combos: [],
        default: true,
        enabled: true,
      },
      embedding: {
        kind: 'embedding',
        path: '/embedding/v1',
        ingress: ['openai'],
        providers: {},
        combos: [],
        default: true,
        enabled: true,
      },
    },
    llm: {
      enabled: true,
      path_prefix: '/v1',
      db_path: './test.db',
      default_timeout_seconds: 120,
      default_cooldown_seconds: 60,
      default_max_retries: 2,
      providers: {},
      models: [],
    },
  };
}

describe('providerWizard helpers', () => {
  test('extracts and resolves templated URL fields and reports missing fields', () => {
    const azure = sampleCatalog().find((p) => p.id === 'azure-openai')!;
    expect(extractUrlPlaceholders(azure.base_url)).toEqual([
      'resource',
      'deployment',
      'api_version',
    ]);
    // With empty inputs, default_value fills api_version while resource & deployment remain missing.
    expect(getMissingUrlFields(azure.base_url, {}, azure.url_fields).map((f) => f.name)).toEqual([
      'resource',
      'deployment',
    ]);
    const resolved = resolveTemplatedBaseUrl(
      azure.base_url,
      { resource: 'contoso-ai', deployment: 'gpt4-dep' },
      azure.url_fields,
    );
    expect(resolved).toBe(
      'https://contoso-ai.openai.azure.com/openai/deployments/gpt4-dep?api-version=2025-04-01-preview',
    );
    expect(getMissingUrlFields(resolved, {}, azure.url_fields)).toEqual([]);
  });

  test('buildProviderDraftForTest uses env ref when in env mode and entered literal when in literal mode', () => {
    const azure = sampleCatalog().find((p) => p.id === 'azure-openai')!;
    const envDraft = buildProviderDraftForTest(azure, 'llm', {
      presetId: 'azure-openai',
      keyMode: 'env',
      apiKeyInput: '',
      urlValues: { resource: 'res1', deployment: 'dep1' },
    });
    expect(envDraft.api_key).toBe('${AZURE_OPENAI_API_KEY}');
    expect(envDraft.auth_header).toBe('api-key');
    expect(envDraft.auth_prefix).toBe('');
    expect(envDraft.base_url).toBe(
      'https://res1.openai.azure.com/openai/deployments/dep1?api-version=2025-04-01-preview',
    );

    const blankLiteralDraft = buildProviderDraftForTest(azure, 'llm', {
      presetId: 'azure-openai',
      keyMode: 'literal',
      apiKeyInput: '   ',
      urlValues: { resource: 'res1', deployment: 'dep1' },
    });
    expect(blankLiteralDraft.api_key).toBeNull();
  });

  test('applyWizardSelectionToDraft creates providers, api_key_pools, and smart/fast/free combos without unentered keys', () => {
    const cat = sampleCatalog();
    const res = applyWizardSelectionToDraft(
      emptyDraft(),
      'llm',
      'llm',
      [
        { presetId: 'openai', keyMode: 'env', apiKeyInput: '', urlValues: {} },
        {
          presetId: 'azure-openai',
          keyMode: 'literal',
          apiKeyInput: 'az-user-key',
          urlValues: { resource: 'myres', deployment: 'mydep' },
        },
        { presetId: 'nvidia-nim', keyMode: 'literal', apiKeyInput: '', urlValues: {} },
        { presetId: 'ollama', keyMode: 'env', apiKeyInput: '', urlValues: {} },
      ],
      cat,
    );

    expect(res.addedProviders).toEqual(['openai', 'azure-openai', 'nvidia-nim', 'ollama']);
    expect(res.addedPools).toEqual(['openai', 'azure_openai']);
    const pools = res.nextDraft.api_key_pools;
    expect(pools.openai.header_name).toBe('Authorization');
    expect(pools.openai.keys[0].key).toBe('${OPENAI_API_KEY}');
    expect(pools.azure_openai.header_name).toBe('api-key');
    expect(pools.azure_openai.keys[0].key).toBe('az-user-key');
    // Unentered key for nvidia-nim and keyless ollama must not create pools or store empty keys.
    expect(pools.nvidia_nim).toBeUndefined();
    expect(pools.ollama).toBeUndefined();

    const llm = res.nextDraft.gateways!.llm;
    expect(llm.providers['nvidia-nim'].api_key).toBeNull();
    expect(llm.providers['nvidia-nim'].api_key_pool).toBeNull();
    expect(llm.providers['azure-openai'].auth_header).toBe('api-key');
    expect(llm.providers['azure-openai'].base_url).toBe(
      'https://myres.openai.azure.com/openai/deployments/mydep?api-version=2025-04-01-preview',
    );

    const smart = llm.combos.find((c) => c.id === 'smart')!;
    const fast = llm.combos.find((c) => c.id === 'fast')!;
    const free = llm.combos.find((c) => c.id === 'free')!;
    expect(smart.targets.map((t) => `${t.provider}:${t.model}`)).toEqual([
      'openai:gpt-6.2-astra',
      'azure-openai:gpt-4.1',
      'nvidia-nim:nvidia/llama-3.1-nemotron-70b-instruct',
      'ollama:llama3.2:latest',
    ]);
    expect(fast.targets[0]).toMatchObject({ provider: 'openai', model: 'gpt-6-luna' });
    expect(free.targets.map((t) => t.provider)).toEqual(['nvidia-nim', 'ollama']);
  });

  test('applyWizardSelectionToDraft builds default combo for non-LLM gateway kinds', () => {
    const res = applyWizardSelectionToDraft(
      emptyDraft(),
      'embedding',
      'embedding',
      [{ presetId: 'openai', keyMode: 'env', apiKeyInput: '', urlValues: {} }],
      sampleCatalog(),
    );
    const emb = res.nextDraft.gateways!.embedding;
    expect(emb.providers.openai.format).toBe('openai_embedding');
    expect(emb.combos.map((c) => c.id)).toEqual(['default']);
    expect(emb.combos[0].targets[0]).toMatchObject({
      provider: 'openai',
      model: 'text-embedding-3-small',
    });
  });
});
