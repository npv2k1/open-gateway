import { Select, SelectItem } from '../../shared/ui/Select';
import { useEffect, useState } from 'react';
import { Lightbulb, Play, Plus, RefreshCw, Trash2, Workflow } from 'lucide-react';
import { Badge } from '../Badges';
import { api } from '../../lib/api';
import type {
  McpCodemodeConfig,
  McpGatewayConfig,
  McpWorkflowConfig,
  McpWorkflowRunResult,
  McpWorkflowSuggestion,
} from '../../types';
import { isValidName, newWorkflow, parseStepsJson, workflowToolName } from '../../lib/mcpCombos';

const inputCls =
  'w-full px-2.5 py-1.5 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900';

const DEFAULT_CODEMODE: McpCodemodeConfig = {
  enabled: true,
  workflow_prefix: 'wf',
  expose_runner: false,
  runner_tool: 'codemode__run',
  max_calls: 50,
};

function parseOptionalJson(text: string): { value?: unknown; error?: string } {
  if (!text.trim()) return { value: null };
  try {
    return { value: JSON.parse(text) };
  } catch (e) {
    return { error: (e as Error).message };
  }
}

/** Local text buffers for one workflow, so half-typed JSON does not clobber the draft. */
function WorkflowEditor({
  name,
  wf,
  prefix,
  combos,
  onSave,
  onDelete,
  onToast,
}: {
  name: string;
  wf: McpWorkflowConfig;
  prefix: string;
  combos: string[];
  onSave: (wf: McpWorkflowConfig) => void;
  onDelete: () => void;
  onToast: (msg: string) => void;
}) {
  const [description, setDescription] = useState(wf.description || '');
  const [enabled, setEnabled] = useState(wf.enabled);
  const [stepsText, setStepsText] = useState(JSON.stringify(wf.steps, null, 2));
  const [schemaText, setSchemaText] = useState(wf.input_schema ? JSON.stringify(wf.input_schema, null, 2) : '');
  const [outputText, setOutputText] = useState(
    wf.output === undefined || wf.output === null ? '' : JSON.stringify(wf.output, null, 2),
  );
  const [argsText, setArgsText] = useState('{}');
  const [combo, setCombo] = useState('');
  const [err, setErr] = useState<string | null>(null);
  const [running, setRunning] = useState(false);
  const [run, setRun] = useState<McpWorkflowRunResult | null>(null);

  const build = (): McpWorkflowConfig | null => {
    const steps = parseStepsJson(stepsText);
    if (steps.error) {
      setErr(`Steps: ${steps.error}`);
      return null;
    }
    const schema = parseOptionalJson(schemaText);
    if (schema.error) {
      setErr(`Input schema: ${schema.error}`);
      return null;
    }
    const output = parseOptionalJson(outputText);
    if (output.error) {
      setErr(`Output: ${output.error}`);
      return null;
    }
    setErr(null);
    return {
      description: description.trim() || null,
      enabled,
      input_schema: (schema.value as Record<string, unknown> | null) ?? null,
      steps: steps.steps!,
      output: output.value ?? null,
    };
  };

  const test = async () => {
    const built = build();
    if (!built) return;
    const args = parseOptionalJson(argsText);
    if (args.error) {
      setErr(`Test arguments: ${args.error}`);
      return;
    }
    setRunning(true);
    try {
      setRun(await api.testMcpWorkflow(name, built, args.value ?? {}, combo || undefined));
    } catch (e) {
      onToast('Workflow test failed: ' + (e as Error).message);
    } finally {
      setRunning(false);
    }
  };

  return (
    <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3">
      <div className="flex flex-wrap items-center gap-3">
        <h3 className="text-sm font-semibold font-mono">{name}</h3>
        <Badge tone="purple">tool: {workflowToolName(prefix, name)}</Badge>
        <label className="flex items-center gap-1.5 text-xs">
          <input type="checkbox" checked={enabled} onChange={(e) => setEnabled(e.target.checked)} />
          Enabled
        </label>
        <button
          onClick={onDelete}
          className="ml-auto inline-flex items-center gap-1 text-xs text-red-500 hover:underline"
        >
          <Trash2 className="w-3.5 h-3.5" /> Delete
        </button>
      </div>
      <input
        value={description}
        onChange={(e) => setDescription(e.target.value)}
        placeholder="Description shown to the model"
        className={inputCls}
      />
      <label className="block text-[11px] text-slate-500">
        Steps (JSON array). Each step: id, tool, arguments, optional when, foreach, continue_on_error.
        Templates: {'{{input.x}}'}, {'{{steps.<id>.json}}'}, {'{{prev}}'}, {'{{item}}'}.
        <textarea
          value={stepsText}
          onChange={(e) => setStepsText(e.target.value)}
          rows={10}
          className={`${inputCls} font-mono mt-1`}
          spellCheck={false}
        />
      </label>
      <div className="grid md:grid-cols-2 gap-2">
        <label className="block text-[11px] text-slate-500">
          Input schema (JSON Schema, optional)
          <textarea
            value={schemaText}
            onChange={(e) => setSchemaText(e.target.value)}
            rows={5}
            className={`${inputCls} font-mono mt-1`}
            spellCheck={false}
          />
        </label>
        <label className="block text-[11px] text-slate-500">
          Output template (optional, default = last step result)
          <textarea
            value={outputText}
            onChange={(e) => setOutputText(e.target.value)}
            rows={5}
            className={`${inputCls} font-mono mt-1`}
            spellCheck={false}
          />
        </label>
      </div>
      {err && <div className="text-xs text-red-600 dark:text-red-400">{err}</div>}
      <div className="flex flex-wrap items-end gap-2">
        <button
          onClick={() => {
            const built = build();
            if (built) {
              onSave(built);
              onToast(`Workflow "${name}" updated in draft. Save changes to apply.`);
            }
          }}
          className="px-3 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
        >
          Apply to draft
        </button>
        <div className="flex-1" />
        <label className="text-[11px] text-slate-500">
          Test arguments
          <input
            value={argsText}
            onChange={(e) => setArgsText(e.target.value)}
            className={`${inputCls} font-mono mt-1 w-64`}
          />
        </label>
        <Select aria-label="Combo" value={combo} onValueChange={setCombo} className="w-36 text-xs">
          <SelectItem value="">No combo</SelectItem>
          {combos.map((c) => (
            <SelectItem key={c} value={c}>
              {c}
            </SelectItem>
          ))}
        </Select>
        <button
          onClick={test}
          disabled={running}
          className="inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
        >
          <Play className="w-3.5 h-3.5" /> {running ? 'Running…' : 'Test run'}
        </button>
      </div>
      <p className="text-[11px] text-slate-500">
        A test run uses the steps in this editor and calls the real upstream tools.
      </p>
      {run && (
        <div className="space-y-2">
          <div className="flex flex-wrap gap-2">
            <Badge tone={run.ok ? 'emerald' : 'red'}>{run.ok ? 'ok' : 'failed'}</Badge>
            <Badge tone="neutral">{run.calls} upstream calls</Badge>
            <Badge tone="neutral">{run.latency_ms.toFixed(0)} ms</Badge>
          </div>
          {run.error && <div className="text-xs text-red-600 dark:text-red-400 font-mono">{run.error}</div>}
          <pre className="p-2.5 rounded bg-slate-950 text-slate-100 text-[11px] font-mono overflow-auto max-h-64">
            {JSON.stringify({ result: run.result, steps: run.steps }, null, 2)}
          </pre>
        </div>
      )}
    </div>
  );
}

export function McpWorkflowsPanel({
  mcp,
  updateMcp,
  onToast,
}: {
  mcp: McpGatewayConfig;
  updateMcp: (fn: (m: McpGatewayConfig) => void) => void;
  onToast: (msg: string) => void;
}) {
  const workflows = mcp.workflows || {};
  const names = Object.keys(workflows).sort();
  const codemode = { ...DEFAULT_CODEMODE, ...(mcp.codemode || {}) };
  const combos = Object.keys(mcp.combos || {}).sort();
  const [selected, setSelected] = useState<string | null>(names[0] ?? null);
  const [newName, setNewName] = useState('');
  const [suggestions, setSuggestions] = useState<McpWorkflowSuggestion[]>([]);
  const [loadingSug, setLoadingSug] = useState(false);

  const setCodemode = (patch: Partial<McpCodemodeConfig>) =>
    updateMcp((m) => {
      m.codemode = { ...DEFAULT_CODEMODE, ...(m.codemode || {}), ...patch };
    });

  const putWorkflow = (name: string, wf: McpWorkflowConfig) =>
    updateMcp((m) => {
      if (!m.workflows) m.workflows = {};
      m.workflows[name] = wf;
    });

  const loadSuggestions = () => {
    setLoadingSug(true);
    api
      .getMcpWorkflowSuggestions()
      .then(setSuggestions)
      .catch((e) => onToast('Failed to load suggestions: ' + (e as Error).message))
      .finally(() => setLoadingSug(false));
  };

  useEffect(loadSuggestions, []); // eslint-disable-line react-hooks/exhaustive-deps

  const addWorkflow = (name: string, wf: McpWorkflowConfig) => {
    if (!isValidName(name)) {
      onToast('Workflow names may only use letters, digits, _ and -');
      return false;
    }
    if (workflows[name]) {
      onToast(`Workflow "${name}" already exists`);
      return false;
    }
    putWorkflow(name, wf);
    setSelected(name);
    return true;
  };

  return (
    <div className="space-y-4">
      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3">
        <div className="flex items-center gap-2 text-sm font-semibold">
          <Workflow className="w-4 h-4 text-[#1155CB]" /> Codemode workflows
        </div>
        <p className="text-xs text-slate-500">
          A workflow bundles a sequence of tool calls the agent keeps repeating into one MCP tool.
          The agent makes one call, and the gateway runs the steps and passes results between them.
        </p>
        <div className="grid sm:grid-cols-2 lg:grid-cols-4 gap-3 text-xs">
          <label className="flex items-center gap-1.5">
            <input
              type="checkbox"
              checked={codemode.enabled}
              onChange={(e) => setCodemode({ enabled: e.target.checked })}
            />
            Expose workflows as tools
          </label>
          <label className="flex items-center gap-2">
            <span className="text-slate-500 whitespace-nowrap">Tool prefix</span>
            <input
              value={codemode.workflow_prefix}
              onChange={(e) => setCodemode({ workflow_prefix: e.target.value })}
              className={`${inputCls} font-mono`}
            />
          </label>
          <label className="flex items-center gap-1.5">
            <input
              type="checkbox"
              checked={codemode.expose_runner}
              onChange={(e) => setCodemode({ expose_runner: e.target.checked })}
            />
            Ad-hoc runner tool
            <code className="font-mono text-[11px]">{codemode.runner_tool}</code>
          </label>
          <label className="flex items-center gap-2">
            <span className="text-slate-500 whitespace-nowrap">Max calls per run</span>
            <input
              type="number"
              min={1}
              value={codemode.max_calls}
              onChange={(e) => setCodemode({ max_calls: Math.max(1, Number(e.target.value) || 1) })}
              className={`${inputCls} font-mono`}
            />
          </label>
        </div>
      </div>

      <div className="grid md:grid-cols-[220px_1fr] gap-4">
        <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-3 space-y-2 h-fit">
          {names.length === 0 && <div className="text-xs text-slate-500">No workflows yet.</div>}
          {names.map((n) => (
            <button
              key={n}
              onClick={() => setSelected(n)}
              className={`w-full text-left px-2.5 py-1.5 rounded text-xs font-mono flex items-center justify-between ${
                selected === n
                  ? 'bg-blue-50 dark:bg-blue-950/50 text-[#1155CB]'
                  : 'hover:bg-slate-50 dark:hover:bg-slate-900'
              }`}
            >
              <span className="truncate">{n}</span>
              <span className="text-[10px] text-slate-400">{workflows[n].steps.length} steps</span>
            </button>
          ))}
          <div className="flex gap-1 pt-2 border-t border-slate-100 dark:border-slate-800">
            <input
              value={newName}
              onChange={(e) => setNewName(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && addWorkflow(newName.trim(), newWorkflow())) setNewName('');
              }}
              placeholder="new_workflow"
              className={`${inputCls} font-mono`}
            />
            <button
              onClick={() => addWorkflow(newName.trim(), newWorkflow()) && setNewName('')}
              className="px-2 rounded bg-[#1155CB] text-white"
              title="Add workflow"
            >
              <Plus className="w-3.5 h-3.5" />
            </button>
          </div>
        </div>

        {selected && workflows[selected] ? (
          <WorkflowEditor
            key={selected}
            name={selected}
            wf={workflows[selected]}
            prefix={codemode.workflow_prefix}
            combos={combos}
            onSave={(wf) => putWorkflow(selected, wf)}
            onDelete={() => {
              if (!window.confirm(`Delete workflow "${selected}" from the draft?`)) return;
              updateMcp((m) => {
                if (m.workflows) delete m.workflows[selected];
              });
              setSelected(null);
            }}
            onToast={onToast}
          />
        ) : (
          <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-6 text-xs text-slate-500">
            Pick a workflow on the left, add one, or start from a suggestion below.
          </div>
        )}
      </div>

      <div className="rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 overflow-hidden">
        <div className="px-4 py-3 border-b border-slate-200 dark:border-slate-800 flex items-center gap-2">
          <Lightbulb className="w-4 h-4 text-amber-500" />
          <h3 className="text-sm font-semibold">Repeated call sequences</h3>
          <span className="text-xs text-slate-500">from the tool call log</span>
          <button
            onClick={loadSuggestions}
            className="ml-auto p-1.5 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
            title="Refresh"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loadingSug ? 'animate-spin' : ''}`} />
          </button>
        </div>
        {suggestions.length === 0 ? (
          <div className="p-4 text-xs text-slate-500">
            Nothing repeated yet. When an agent calls the same tools in the same order a few times,
            the sequence shows up here.
          </div>
        ) : (
          <div className="divide-y divide-slate-100 dark:divide-slate-800">
            {suggestions.map((s) => (
              <div key={`${s.combo || ''}-${s.name}`} className="px-4 py-2.5 flex flex-wrap items-center gap-2 text-xs">
                <span className="font-mono">{s.tools.join(' → ')}</span>
                <Badge tone="amber">{s.count}×</Badge>
                {s.combo && <Badge tone="blue">{s.combo}</Badge>}
                <button
                  onClick={() => {
                    let name = s.name;
                    for (let i = 2; workflows[name]; i++) name = `${s.name}_${i}`;
                    if (addWorkflow(name, s.workflow)) {
                      onToast(`Added draft workflow "${name}". Wire the step arguments, then save.`);
                    }
                  }}
                  className="ml-auto text-[#1155CB] hover:underline"
                >
                  Create workflow
                </button>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
