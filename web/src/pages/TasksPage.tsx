import { useEffect, useState } from 'react';
import {
  AlertTriangle,
  ArrowRight,
  CheckCircle2,
  Edit2,
  Play,
  Plus,
  RefreshCw,
  Trash2,
  Workflow,
} from 'lucide-react';
import { Badge, StrategyBadge } from '../components/Badges';
import { Drawer } from '../components/Drawer';
import { api, getAuthHeaders } from '../lib/api';
import type {
  GatewayConfig,
  LlmRoutingStrategy,
  TaskAdapter,
  TaskOutputMode,
  TaskPipelineConfig,
  TaskPreset,
  TaskTargetConfig,
  TaskTargetHealthSnapshot,
  TaskType,
} from '../types';

const TASK_ADAPTERS: { value: TaskAdapter; label: string }[] = [
  { value: 'openai_tts', label: 'openai_tts (OpenAI /v1/audio/speech)' },
  { value: 'elevenlabs_tts', label: 'elevenlabs_tts (ElevenLabs TTS)' },
  { value: 'gemini_tts', label: 'gemini_tts (Gemini Audio Output)' },
  { value: 'openai_stt', label: 'openai_stt (Whisper /audio/transcriptions)' },
  { value: 'deepgram_stt', label: 'deepgram_stt (Deepgram /v1/listen)' },
  { value: 'gemini_stt', label: 'gemini_stt (Gemini Audio Transcribe)' },
  { value: 'openai_image', label: 'openai_image (/v1/images/generations)' },
  { value: 'gemini_image', label: 'gemini_image (Gemini Imagen :predict)' },
  { value: 'openai_embedding', label: 'openai_embedding (/v1/embeddings)' },
  { value: 'gemini_embedding', label: 'gemini_embedding (Gemini embedContent)' },
  { value: 'jina_rerank', label: 'jina_rerank (Jina /v1/rerank)' },
  { value: 'cohere_rerank', label: 'cohere_rerank (Cohere /rerank)' },
  { value: 'jev_systemone', label: 'jev_systemone (TypeSafe Jev /v1/systemone)' },
  { value: 'template', label: 'template (Custom Declarative JSON/HTTP Map)' },
];

function defaultTasksConfig(): NonNullable<GatewayConfig['tasks']> {
  return {
    enabled: true,
    path_prefix: '/v1/tasks',
    default_timeout_seconds: 120,
    default_cooldown_seconds: 60,
    default_max_retries: 3,
    pipelines: [],
  };
}

function emptyTarget(defaultProvider?: string): TaskTargetConfig {
  return {
    provider: defaultProvider || null,
    url: defaultProvider ? null : 'https://api.openai.com/v1',
    api_key: null,
    api_keys: [],
    key_strategy: 'round_robin',
    api_key_pool: null,
    auth_header: null,
    auth_prefix: null,
    adapter: 'openai_tts',
    model: 'gpt-4o-mini-tts',
    priority: 1,
    weight: 1,
    method: null,
    endpoint_path: null,
    headers: {},
    static_params: {},
    param_value_map: {},
    request_template: null,
    response_map: {},
    output_mode: 'auto',
    timeout_seconds: null,
    enabled: true,
  };
}

interface EditableTarget {
  target: TaskTargetConfig;
  paramMapText: string;
  staticParamsText: string;
  requestTemplateText: string;
  responseMapText: string;
}

export function TasksPage({
  draft,
  onChangeDraft,
  onToast,
}: {
  draft: GatewayConfig | null;
  onChangeDraft: (updater: (d: GatewayConfig) => void) => void;
  onToast: (msg: string) => void;
}) {
  const [presets, setPresets] = useState<TaskPreset[]>([]);
  const [health, setHealth] = useState<TaskTargetHealthSnapshot[]>([]);

  // Pipeline editor drawer
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editIdx, setEditIdx] = useState<number | null>(null);
  const [idInput, setIdInput] = useState('');
  const [taskType, setTaskType] = useState<TaskType>('text_to_audio');
  const [strategy, setStrategy] = useState<LlmRoutingStrategy>('priority');
  const [descInput, setDescInput] = useState('');
  const [enabledInput, setEnabledInput] = useState(true);
  const [inputSchemaText, setInputSchemaText] = useState('');
  const [editableTargets, setEditableTargets] = useState<EditableTarget[]>([]);
  const [formErr, setFormErr] = useState<string | null>(null);

  // Task tester drawer
  const [testPipeline, setTestPipeline] = useState<TaskPipelineConfig | null>(null);
  const [testBody, setTestBody] = useState('{}');
  const [runningTest, setRunningTest] = useState(false);
  const [testOutput, setTestOutput] = useState<{
    ok: boolean;
    status: number;
    provider: string | null;
    model: string | null;
    keyLabel: string | null;
    fallbacks: string | null;
    json: Record<string, unknown> | null;
    raw: string;
  } | null>(null);

  useEffect(() => {
    api.getTaskPresets().then(setPresets).catch(() => {});
    api.getTaskHealth().then(setHealth).catch(() => {});
  }, []);

  if (!draft) {
    return (
      <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-sm text-slate-500">
        Enable <code className="font-mono">[admin] enabled = true</code> to configure Task Pipelines.
      </div>
    );
  }

  const tasksCfg = draft.tasks || defaultTasksConfig();
  const providerNames = Object.keys(draft.llm.providers).sort();

  const ensureTasks = (d: GatewayConfig) => {
    if (!d.tasks) d.tasks = defaultTasksConfig();
    if (!d.tasks.pipelines) d.tasks.pipelines = [];
    return d.tasks;
  };

  const toEditable = (t: TaskTargetConfig): EditableTarget => ({
    target: JSON.parse(JSON.stringify(t)),
    paramMapText: JSON.stringify(t.param_value_map || {}, null, 2),
    staticParamsText: JSON.stringify(t.static_params || {}, null, 2),
    requestTemplateText: t.request_template ? JSON.stringify(t.request_template, null, 2) : '',
    responseMapText: JSON.stringify(t.response_map || {}, null, 2),
  });

  const openFromPreset = (p?: TaskPreset) => {
    setEditIdx(null);
    setIdInput(p?.suggested_id || 'my-task');
    setTaskType(p?.task_type || 'text_to_audio');
    setStrategy('priority');
    setDescInput(p?.description || '');
    setEnabledInput(true);
    setInputSchemaText(p ? JSON.stringify(p.input_schema, null, 2) : '');
    const t = emptyTarget(providerNames[0]);
    if (p) t.adapter = p.default_adapter;
    if (t.adapter === 'elevenlabs_tts') {
      t.param_value_map = { voice: { narrator: '21m00Tcm4TlvDq8ikWAM' } };
    } else if (t.adapter === 'openai_tts') {
      t.param_value_map = { voice: { narrator: 'alloy' } };
    } else if (t.adapter === 'template') {
      t.request_template = { text: '{{input.text}}', style: '{{map:style|neutral}}' };
      t.response_map = { result: 'output.text' };
    }
    setEditableTargets([toEditable(t)]);
    setFormErr(null);
    setDrawerOpen(true);
  };

  const openEditPipeline = (idx: number) => {
    const p = tasksCfg.pipelines[idx];
    setEditIdx(idx);
    setIdInput(p.id);
    setTaskType(p.task_type);
    setStrategy(p.strategy);
    setDescInput(p.description || '');
    setEnabledInput(p.enabled);
    setInputSchemaText(p.input_schema ? JSON.stringify(p.input_schema, null, 2) : '');
    setEditableTargets(p.targets.map(toEditable));
    setFormErr(null);
    setDrawerOpen(true);
  };

  const savePipeline = () => {
    const cleanId = idInput.trim();
    if (!cleanId) return setFormErr('Task ID is required.');
    if (tasksCfg.pipelines.some((p, i) => i !== editIdx && p.id === cleanId)) {
      return setFormErr(`Task ID "${cleanId}" already exists.`);
    }

    let parsedSchema: unknown = null;
    if (inputSchemaText.trim()) {
      try {
        parsedSchema = JSON.parse(inputSchemaText);
      } catch (e) {
        return setFormErr('Invalid Input Schema JSON: ' + (e as Error).message);
      }
    }

    const finalTargets: TaskTargetConfig[] = [];
    for (let i = 0; i < editableTargets.length; i++) {
      const et = editableTargets[i];
      if (!et.target.provider && (!et.target.url || !/^https?:\/\//i.test(et.target.url.trim()))) {
        return setFormErr(`Target #${i + 1} needs a linked LLM Provider or an http(s):// URL.`);
      }
      try {
        const param_value_map = et.paramMapText.trim() ? JSON.parse(et.paramMapText) : {};
        const static_params = et.staticParamsText.trim() ? JSON.parse(et.staticParamsText) : {};
        const request_template = et.requestTemplateText.trim()
          ? JSON.parse(et.requestTemplateText)
          : null;
        const response_map = et.responseMapText.trim() ? JSON.parse(et.responseMapText) : {};
        finalTargets.push({
          ...et.target,
          param_value_map,
          static_params,
          request_template,
          response_map,
        });
      } catch (e) {
        return setFormErr(`Target #${i + 1} has invalid JSON mapping: ${(e as Error).message}`);
      }
    }

    const pipeline: TaskPipelineConfig = {
      id: cleanId,
      task_type: taskType,
      description: descInput.trim() || null,
      strategy,
      input_schema: parsedSchema,
      output_schema: editIdx !== null ? tasksCfg.pipelines[editIdx].output_schema : null,
      targets: finalTargets,
      cooldown_seconds: editIdx !== null ? tasksCfg.pipelines[editIdx].cooldown_seconds : null,
      max_retries: editIdx !== null ? tasksCfg.pipelines[editIdx].max_retries : null,
      enabled: enabledInput,
    };

    onChangeDraft((d) => {
      const cfg = ensureTasks(d);
      if (!d.tasks?.enabled) cfg.enabled = true;
      if (editIdx === null) cfg.pipelines.push(pipeline);
      else cfg.pipelines[editIdx] = pipeline;
    });
    setDrawerOpen(false);
  };

  const openTester = (p: TaskPipelineConfig) => {
    setTestPipeline(p);
    setTestOutput(null);
    const preset = presets.find((pr) => pr.task_type === p.task_type);
    setTestBody(JSON.stringify(preset?.sample_input || { text: 'Hello' }, null, 2));
  };

  const runTaskTest = async () => {
    if (!testPipeline) return;
    setRunningTest(true);
    setTestOutput(null);
    try {
      const parsedBody = JSON.parse(testBody);
      const prefix = tasksCfg.path_prefix.replace(/\/+$/, '');
      const res = await fetch(`${prefix}/${encodeURIComponent(testPipeline.id)}`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          ...getAuthHeaders(),
        },
        body: JSON.stringify(parsedBody),
      });
      const raw = await res.text();
      let jsonVal: Record<string, unknown> | null = null;
      try {
        jsonVal = JSON.parse(raw) as Record<string, unknown>;
      } catch {
        jsonVal = null;
      }
      setTestOutput({
        ok: res.ok,
        status: res.status,
        provider: res.headers.get('x-open-gateway-provider'),
        model: res.headers.get('x-open-gateway-model'),
        keyLabel: res.headers.get('x-open-gateway-key-label'),
        fallbacks: res.headers.get('x-open-gateway-fallbacks'),
        json: jsonVal,
        raw,
      });
    } catch (e) {
      setTestOutput({
        ok: false,
        status: 0,
        provider: null,
        model: null,
        keyLabel: null,
        fallbacks: null,
        json: null,
        raw: (e as Error).message,
      });
    } finally {
      setRunningTest(false);
    }
  };

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-base font-semibold flex items-center gap-2">
            <Workflow className="w-4 h-4 text-[#1155CB]" />
            Unified Task Gateway &amp; Parameter Mapping
          </h2>
          <p className="text-xs text-slate-500">
            Expose one canonical task schema (e.g. <code className="font-mono">POST /v1/tasks/tts</code>)
            so clients never change when you swap or fail over between providers.
          </p>
        </div>
        <div className="flex items-center gap-2">
          {health.some((h) => !h.healthy) && (
            <button
              onClick={() =>
                api.resetTaskCooldown().then(() => {
                  onToast('Task cooldowns reset.');
                  api.getTaskHealth().then(setHealth).catch(() => {});
                })
              }
              className="inline-flex items-center gap-1 px-3 py-2 rounded-lg text-xs border border-amber-300 text-amber-700"
            >
              <RefreshCw className="w-3.5 h-3.5" /> Reset Cooldowns
            </button>
          )}
          <button
            onClick={() => openFromPreset()}
            className="inline-flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
          >
            <Plus className="w-4 h-4" />
            New Task Pipeline
          </button>
        </div>
      </div>

      {/* Global Task Gateway Switch */}
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 flex flex-wrap items-center justify-between gap-4">
        <label className="inline-flex items-center gap-2 text-xs font-semibold cursor-pointer">
          <input
            type="checkbox"
            checked={tasksCfg.enabled}
            onChange={(e) =>
              onChangeDraft((d) => {
                ensureTasks(d).enabled = e.target.checked;
              })
            }
          />
          <span>Enable Task Pipelines &amp; OpenAI Media Shorthands (/v1/audio/*, /v1/images/*, /v1/rerank)</span>
          <Badge tone={tasksCfg.enabled ? 'emerald' : 'neutral'}>
            {tasksCfg.enabled ? 'active' : 'disabled'}
          </Badge>
        </label>
        <label className="flex items-center gap-2 text-xs">
          <span className="text-slate-500">Path Prefix:</span>
          <input
            value={tasksCfg.path_prefix}
            onChange={(e) =>
              onChangeDraft((d) => {
                ensureTasks(d).path_prefix = e.target.value;
              })
            }
            className="px-2.5 py-1 font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>
      </div>

      {/* Quick Presets */}
      {presets.length > 0 && (
        <div className="space-y-2">
          <div className="text-xs font-semibold text-slate-500 uppercase tracking-wider">
            Quick-Start Canonical Task Templates
          </div>
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-2.5">
            {presets.map((p) => (
              <button
                key={p.suggested_id}
                onClick={() => openFromPreset(p)}
                className="text-left p-3 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 hover:border-[#1155CB] transition-all space-y-1"
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs font-semibold">{p.label}</span>
                  <Badge tone="blue">{p.task_type}</Badge>
                </div>
                <p className="text-[11px] text-slate-500 line-clamp-2">{p.description}</p>
              </button>
            ))}
          </div>
        </div>
      )}

      {/* Configured Pipelines */}
      <div className="space-y-3">
        {tasksCfg.pipelines.length ? (
          tasksCfg.pipelines.map((p, idx) => (
            <div
              key={`${p.id}-${idx}`}
              className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3"
            >
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="space-y-1">
                  <div className="flex items-center gap-2 flex-wrap">
                    <span className="text-sm font-bold font-mono">
                      POST {tasksCfg.path_prefix.replace(/\/+$/, '')}/{p.id}
                    </span>
                    <Badge tone="cyan">{p.task_type}</Badge>
                    <StrategyBadge strategy={p.strategy} />
                    <Badge tone={p.enabled ? 'emerald' : 'neutral'}>
                      {p.enabled ? 'enabled' : 'disabled'}
                    </Badge>
                  </div>
                  {p.description && <p className="text-xs text-slate-500">{p.description}</p>}
                </div>
                <div className="flex items-center gap-1.5">
                  <button
                    onClick={() => openTester(p)}
                    className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-xs border border-[#1155CB]/40 text-[#1155CB] hover:bg-blue-50 dark:hover:bg-blue-950/30"
                  >
                    <Play className="w-3 h-3" /> Test Task
                  </button>
                  <button
                    onClick={() => openEditPipeline(idx)}
                    className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-xs border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
                  >
                    <Edit2 className="w-3 h-3" /> Edit
                  </button>
                  <button
                    onClick={() =>
                      onChangeDraft((d) => {
                        d.tasks?.pipelines.splice(idx, 1);
                      })
                    }
                    className="inline-flex items-center gap-1 px-2 py-1 rounded-md text-xs border border-slate-200 dark:border-slate-700 text-red-600"
                  >
                    <Trash2 className="w-3 h-3" />
                  </button>
                </div>
              </div>

              <div className="flex flex-wrap items-center gap-2">
                {p.targets.map((t, ti) => {
                  const th = health.find((h) => h.task_id === p.id && h.target_index === ti);
                  return (
                    <div key={ti} className="flex items-center gap-2">
                      <div className="px-3 py-2 rounded-lg border border-slate-200 dark:border-slate-700 bg-slate-50 dark:bg-slate-900/70 text-xs space-y-0.5">
                        <div className="flex items-center gap-1.5">
                          <span className="text-[10px] font-semibold px-1.5 py-0.5 rounded bg-slate-200 dark:bg-slate-800">
                            T{t.priority}
                          </span>
                          <Badge tone="purple">{t.adapter}</Badge>
                          <span className="font-mono font-semibold">
                            {t.provider || 'custom'}/{t.model || 'endpoint'}
                          </span>
                          {th && !th.healthy ? (
                            <AlertTriangle className="w-3.5 h-3.5 text-amber-500" />
                          ) : (
                            <CheckCircle2 className="w-3.5 h-3.5 text-emerald-500" />
                          )}
                        </div>
                        {Object.keys(t.param_value_map || {}).length > 0 && (
                          <div className="text-[10px] text-slate-400 font-mono">
                            mapped fields: {Object.keys(t.param_value_map).join(', ')}
                          </div>
                        )}
                      </div>
                      {ti < p.targets.length - 1 && (
                        <ArrowRight className="w-4 h-4 text-slate-400 shrink-0" />
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          ))
        ) : (
          <div className="p-8 rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 text-center text-xs text-slate-400">
            No task pipelines configured yet. Pick a template above to create one!
          </div>
        )}
      </div>

      {/* Edit Task Pipeline Drawer */}
      <Drawer
        open={drawerOpen}
        width="max-w-3xl"
        title={editIdx === null ? 'Create Task Pipeline' : `Edit Task: ${idInput}`}
        subtitle="Configure canonical task contract and multi-provider adapters with parameter value mapping."
        onClose={() => setDrawerOpen(false)}
        footer={
          <>
            <button
              onClick={() => setDrawerOpen(false)}
              className="px-3.5 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Cancel
            </button>
            <button
              onClick={savePipeline}
              className="px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white"
            >
              Apply to Draft
            </button>
          </>
        }
      >
        <div className="grid grid-cols-3 gap-3">
          <label className="block">
            <span className="text-xs font-medium">Task ID</span>
            <input
              value={idInput}
              onChange={(e) => setIdInput(e.target.value)}
              placeholder="tts"
              className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="block">
            <span className="text-xs font-medium">Task Type</span>
            <select
              value={taskType}
              onChange={(e) => setTaskType(e.target.value as TaskType)}
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="text_to_audio">text_to_audio</option>
              <option value="audio_to_text">audio_to_text</option>
              <option value="text_to_image">text_to_image</option>
              <option value="image_to_text">image_to_text</option>
              <option value="embedding">embedding</option>
              <option value="rerank">rerank</option>
              <option value="jev_decision">jev_decision</option>
              <option value="custom">custom</option>
            </select>
          </label>
          <label className="block">
            <span className="text-xs font-medium">Strategy</span>
            <select
              value={strategy}
              onChange={(e) => setStrategy(e.target.value as LlmRoutingStrategy)}
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            >
              <option value="priority">priority</option>
              <option value="round_robin">round_robin</option>
              <option value="weighted">weighted</option>
              <option value="random">random</option>
            </select>
          </label>
        </div>

        <div className="grid grid-cols-3 gap-3 items-center">
          <label className="block col-span-2">
            <span className="text-xs font-medium">Description</span>
            <input
              value={descInput}
              onChange={(e) => setDescInput(e.target.value)}
              className="mt-1 w-full px-3 py-1.5 text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          <label className="flex items-center gap-2 text-xs pt-5">
            <input
              type="checkbox"
              checked={enabledInput}
              onChange={(e) => setEnabledInput(e.target.checked)}
            />
            <span>Pipeline Enabled</span>
          </label>
        </div>

        <label className="block">
          <span className="text-xs font-medium">Canonical Input Schema JSON (optional)</span>
          <textarea
            rows={4}
            value={inputSchemaText}
            onChange={(e) => setInputSchemaText(e.target.value)}
            className="mt-1 w-full px-3 py-1.5 text-xs font-mono rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
          />
        </label>

        {/* Provider Targets */}
        <div className="space-y-3 pt-2">
          <div className="flex items-center justify-between">
            <span className="text-xs font-semibold">Provider Targets &amp; Parameter Mapping</span>
            <button
              type="button"
              onClick={() => setEditableTargets((prev) => [...prev, toEditable(emptyTarget(providerNames[0]))])}
              className="inline-flex items-center gap-1 px-2.5 py-1 rounded text-xs bg-slate-100 dark:bg-slate-800"
            >
              <Plus className="w-3 h-3" /> Add Provider Target
            </button>
          </div>

          {editableTargets.map((et, idx) => (
            <div
              key={idx}
              className="p-3 rounded-lg border border-slate-200 dark:border-slate-700 bg-slate-50/70 dark:bg-slate-900/50 space-y-2.5 text-xs"
            >
              <div className="flex items-center justify-between">
                <span className="font-semibold text-slate-500">Target #{idx + 1}</span>
                <div className="flex items-center gap-3">
                  <label className="inline-flex items-center gap-1">
                    <input
                      type="checkbox"
                      checked={et.target.enabled}
                      onChange={(e) => {
                        const next = [...editableTargets];
                        next[idx].target.enabled = e.target.checked;
                        setEditableTargets(next);
                      }}
                    />
                    Enabled
                  </label>
                  <button
                    type="button"
                    onClick={() => setEditableTargets((p) => p.filter((_, i) => i !== idx))}
                    className="text-red-500"
                  >
                    Remove
                  </button>
                </div>
              </div>

              <div className="grid grid-cols-3 gap-2">
                <label className="block">
                  <span className="text-[11px] text-slate-500">Adapter</span>
                  <select
                    value={et.target.adapter}
                    onChange={(e) => {
                      const next = [...editableTargets];
                      next[idx].target.adapter = e.target.value as TaskAdapter;
                      setEditableTargets(next);
                    }}
                    className="mt-0.5 w-full px-2 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  >
                    {TASK_ADAPTERS.map((a) => (
                      <option key={a.value} value={a.value}>
                        {a.label}
                      </option>
                    ))}
                  </select>
                </label>

                <label className="block">
                  <span className="text-[11px] text-slate-500">Linked LLM Provider (or Custom URL)</span>
                  <select
                    value={et.target.provider || ''}
                    onChange={(e) => {
                      const next = [...editableTargets];
                      next[idx].target.provider = e.target.value || null;
                      setEditableTargets(next);
                    }}
                    className="mt-0.5 w-full px-2 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  >
                    <option value="">(Use Custom URL below)</option>
                    {providerNames.map((pn) => (
                      <option key={pn} value={pn}>
                        {pn}
                      </option>
                    ))}
                  </select>
                </label>

                <label className="block">
                  <span className="text-[11px] text-slate-500">Upstream Model</span>
                  <input
                    value={et.target.model}
                    onChange={(e) => {
                      const next = [...editableTargets];
                      next[idx].target.model = e.target.value;
                      setEditableTargets(next);
                    }}
                    placeholder="gpt-4o-mini-tts"
                    className="mt-0.5 w-full px-2 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </label>
              </div>

              {!et.target.provider && (
                <div className="grid grid-cols-2 gap-2">
                  <input
                    value={et.target.url || ''}
                    onChange={(e) => {
                      const next = [...editableTargets];
                      next[idx].target.url = e.target.value || null;
                      setEditableTargets(next);
                    }}
                    placeholder="https://api.elevenlabs.io/v1"
                    className="px-2 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                  <input
                    type="password"
                    value={et.target.api_key || ''}
                    onChange={(e) => {
                      const next = [...editableTargets];
                      next[idx].target.api_key = e.target.value || null;
                      setEditableTargets(next);
                    }}
                    placeholder="API Key or $ENV_VAR"
                    className="px-2 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </div>
              )}

              <div className="grid grid-cols-3 gap-2">
                <label className="block">
                  <span className="text-[11px] text-slate-500">Priority</span>
                  <input
                    type="number"
                    min={1}
                    value={et.target.priority}
                    onChange={(e) => {
                      const next = [...editableTargets];
                      next[idx].target.priority = Number(e.target.value) || 1;
                      setEditableTargets(next);
                    }}
                    className="mt-0.5 w-full px-2 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </label>
                <label className="block">
                  <span className="text-[11px] text-slate-500">Weight</span>
                  <input
                    type="number"
                    min={1}
                    value={et.target.weight}
                    onChange={(e) => {
                      const next = [...editableTargets];
                      next[idx].target.weight = Number(e.target.value) || 1;
                      setEditableTargets(next);
                    }}
                    className="mt-0.5 w-full px-2 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </label>
                <label className="block">
                  <span className="text-[11px] text-slate-500">Output Mode</span>
                  <select
                    value={et.target.output_mode}
                    onChange={(e) => {
                      const next = [...editableTargets];
                      next[idx].target.output_mode = e.target.value as TaskOutputMode;
                      setEditableTargets(next);
                    }}
                    className="mt-0.5 w-full px-2 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  >
                    <option value="auto">auto</option>
                    <option value="json">json</option>
                    <option value="binary_base64">binary_base64</option>
                    <option value="binary_raw">binary_raw</option>
                  </select>
                </label>
              </div>

              <div className="grid grid-cols-2 gap-2">
                <label className="block">
                  <span className="text-[11px] text-slate-500">
                    Parameter Value Map JSON (e.g. canonical voice -&gt; provider ID)
                  </span>
                  <textarea
                    rows={3}
                    value={et.paramMapText}
                    onChange={(e) => {
                      const next = [...editableTargets];
                      next[idx].paramMapText = e.target.value;
                      setEditableTargets(next);
                    }}
                    className="mt-0.5 w-full px-2 py-1 font-mono text-[11px] rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </label>
                <label className="block">
                  <span className="text-[11px] text-slate-500">Static Params Defaults JSON</span>
                  <textarea
                    rows={3}
                    value={et.staticParamsText}
                    onChange={(e) => {
                      const next = [...editableTargets];
                      next[idx].staticParamsText = e.target.value;
                      setEditableTargets(next);
                    }}
                    className="mt-0.5 w-full px-2 py-1 font-mono text-[11px] rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                </label>
              </div>

              {et.target.adapter === 'template' && (
                <div className="space-y-2 pt-1 border-t border-slate-200 dark:border-slate-700">
                  <input
                    value={et.target.endpoint_path || ''}
                    onChange={(e) => {
                      const next = [...editableTargets];
                      next[idx].target.endpoint_path = e.target.value || null;
                      setEditableTargets(next);
                    }}
                    placeholder="Endpoint path e.g. /v1/speak/{{map:voice|default}}"
                    className="w-full px-2 py-1 font-mono text-[11px] rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                  />
                  <div className="grid grid-cols-2 gap-2">
                    <textarea
                      rows={3}
                      value={et.requestTemplateText}
                      onChange={(e) => {
                        const next = [...editableTargets];
                        next[idx].requestTemplateText = e.target.value;
                        setEditableTargets(next);
                      }}
                      placeholder='{"text": "{{input.text}}", "model": "{{model}}"}'
                      className="w-full px-2 py-1 font-mono text-[11px] rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                    <textarea
                      rows={3}
                      value={et.responseMapText}
                      onChange={(e) => {
                        const next = [...editableTargets];
                        next[idx].responseMapText = e.target.value;
                        setEditableTargets(next);
                      }}
                      placeholder='{"text": "data.0.transcript"}'
                      className="w-full px-2 py-1 font-mono text-[11px] rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                    />
                  </div>
                </div>
              )}
            </div>
          ))}
        </div>

        {formErr && (
          <div className="p-2.5 rounded-lg bg-red-50 text-red-700 dark:bg-red-950/60 dark:text-red-300 text-xs">
            {formErr}
          </div>
        )}
      </Drawer>

      {/* Task Runner / Tester Drawer */}
      <Drawer
        open={!!testPipeline}
        width="max-w-xl"
        title={testPipeline ? `Test Task: ${testPipeline.id}` : ''}
        subtitle={testPipeline ? `POST ${tasksCfg.path_prefix.replace(/\/+$/, '')}/${testPipeline.id}` : ''}
        onClose={() => setTestPipeline(null)}
        footer={
          <>
            <button
              onClick={() => setTestPipeline(null)}
              className="px-3.5 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
            >
              Close
            </button>
            <button
              onClick={runTaskTest}
              disabled={runningTest}
              className="inline-flex items-center gap-1.5 px-4 py-1.5 rounded-lg text-xs font-medium bg-[#00B887] text-white disabled:opacity-50"
            >
              <Play className="w-3.5 h-3.5" />
              {runningTest ? 'Running…' : 'Execute Canonical Task'}
            </button>
          </>
        }
      >
        <div className="space-y-3 text-xs">
          <label className="block">
            <span className="font-medium">Canonical Request Input JSON</span>
            <textarea
              rows={8}
              value={testBody}
              onChange={(e) => setTestBody(e.target.value)}
              className="mt-1 w-full px-3 py-2 font-mono text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
          {testOutput && (
            <div className="p-3 rounded-lg border border-slate-200 dark:border-slate-700 space-y-2.5">
              <div className="flex items-center gap-2 flex-wrap">
                <Badge tone={testOutput.ok ? 'emerald' : 'red'}>HTTP {testOutput.status}</Badge>
                {testOutput.provider && (
                  <Badge tone="blue">
                    {testOutput.provider}/{testOutput.model}
                  </Badge>
                )}
                {testOutput.keyLabel && <Badge tone="purple">key: {testOutput.keyLabel}</Badge>}
                {testOutput.fallbacks && Number(testOutput.fallbacks) > 0 && (
                  <Badge tone="amber">fallbacks: {testOutput.fallbacks}</Badge>
                )}
              </div>

              {typeof testOutput.json?.audio_base64 === 'string' && (
                <audio
                  controls
                  src={`data:${(testOutput.json.content_type as string) || 'audio/mp3'};base64,${testOutput.json.audio_base64}`}
                  className="w-full"
                />
              )}

              {Array.isArray(testOutput.json?.images) && (
                <div className="grid grid-cols-2 gap-2">
                  {(testOutput.json.images as { b64_json?: string; url?: string; mime_type?: string }[]).map(
                    (im, idx) =>
                      im.b64_json ? (
                        <img
                          key={idx}
                          src={`data:${im.mime_type || 'image/png'};base64,${im.b64_json}`}
                          alt="Generated"
                          className="rounded-lg border border-slate-200 max-h-48 object-contain"
                        />
                      ) : im.url ? (
                        <img
                          key={idx}
                          src={im.url}
                          alt="Generated"
                          className="rounded-lg border border-slate-200 max-h-48 object-contain"
                        />
                      ) : null,
                  )}
                </div>
              )}

              <pre className="p-2.5 rounded bg-slate-950 text-slate-100 text-[11px] font-mono overflow-x-auto max-h-60">
                {testOutput.json ? JSON.stringify(testOutput.json, null, 2) : testOutput.raw}
              </pre>
            </div>
          )}
        </div>
      </Drawer>
    </div>
  );
}
