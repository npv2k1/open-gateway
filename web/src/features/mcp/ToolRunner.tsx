import { useState } from 'react';
import { Play } from 'lucide-react';
import { Drawer } from '../../components/Drawer';
import { Badge } from '../../components/Badges';
import { api } from '../../lib/api';
import type { AggregatedToolInfo, McpServerConfig, McpToolCallResult } from '../../types';
import { buildInitialArgsFromSchema, parseToolArguments, type SchemaProp } from './arguments';

export function ToolRunner({
  selectedTool,
  draftCfg,
  onClose,
}: {
  selectedTool: AggregatedToolInfo;
  draftCfg?: McpServerConfig;
  onClose: () => void;
}) {
  const [argsJson, setArgsJson] = useState(() =>
    JSON.stringify(buildInitialArgsFromSchema(selectedTool.inputSchema), null, 2),
  );
  const [calling, setCalling] = useState(false);
  const [callResult, setCallResult] = useState<McpToolCallResult | null>(null);
  const parsedArgsObj = parseToolArguments(argsJson);
  const runTool = async () => {
    if (!parsedArgsObj || calling) return;
    setCalling(true);
    setCallResult(null);
    try {
      const parsedArgs = parsedArgsObj;

      const res = await api.callMcpTool(selectedTool.name, parsedArgs, {
        server: selectedTool.server,
        original_tool: selectedTool.original_name,
        config: draftCfg,
      });
      setCallResult(res);
    } catch (e) {
      setCallResult({
        ok: false,
        server: selectedTool.server,
        original_tool: selectedTool.original_name,
        key_label: null,
        latency_ms: 0,
        result: null,
        error: (e as Error).message,
      });
    } finally {
      setCalling(false);
    }
  };

  const schemaProps =
    (selectedTool?.inputSchema?.properties as Record<string, SchemaProp> | undefined) || {};
  const requiredFields = Array.isArray(selectedTool?.inputSchema?.required)
    ? (selectedTool?.inputSchema?.required as string[])
    : [];

  const updateArgField = (field: string, value: unknown) => {
    const base = parsedArgsObj ? { ...parsedArgsObj } : {};
    base[field] = value;
    setCallResult(null);
    setArgsJson(JSON.stringify(base, null, 2));
  };

  return (
    <Drawer
      open={!!selectedTool}
      width="max-w-xl"
      title={selectedTool ? `Test MCP Tool: ${selectedTool.name}` : ''}
      subtitle={
        selectedTool
          ? `Server: ${selectedTool.server} · Upstream tool: ${selectedTool.original_name}`
          : ''
      }
      onClose={onClose}
      footer={
        <>
          <button
            onClick={onClose}
            className="px-3.5 py-1.5 rounded-lg text-xs border border-slate-300 dark:border-slate-700"
          >
            Close
          </button>
          <button
            onClick={runTool}
            disabled={calling || !parsedArgsObj}
            className="inline-flex items-center gap-1.5 px-4 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] text-white disabled:opacity-50"
          >
            <Play className="w-3.5 h-3.5" />
            {calling ? 'Calling…' : 'Execute Tool'}
          </button>
        </>
      }
    >
      <div className="space-y-3 text-xs">
        {selectedTool?.description && <p className="text-slate-500">{selectedTool.description}</p>}

        <fieldset disabled={calling} className="min-w-0 space-y-3">
          {Object.keys(schemaProps).length > 0 && parsedArgsObj && (
            <div className="p-3 rounded-xl border border-slate-200 dark:border-slate-700 bg-slate-50/70 dark:bg-slate-900/50 space-y-2.5">
              <div className="text-[11px] font-semibold text-slate-500 uppercase tracking-wider">
                Schema Parameters
              </div>
              {Object.entries(schemaProps).map(([propName, spec]) => {
                const isReq = requiredFields.includes(propName);
                const curVal = parsedArgsObj[propName];
                return (
                  <label key={propName} className="block space-y-0.5">
                    <div className="flex items-center gap-1.5">
                      <span className="font-mono font-semibold">{propName}</span>
                      {isReq && <span className="text-red-500">*</span>}
                      {spec.type && (
                        <span className="text-[10px] text-slate-400 font-mono">({spec.type})</span>
                      )}
                    </div>
                    {spec.description && (
                      <div className="text-[11px] text-slate-500">{spec.description}</div>
                    )}
                    {spec.enum && spec.enum.length > 0 ? (
                      <select
                        value={JSON.stringify(curVal)}
                        onChange={(e) => updateArgField(propName, JSON.parse(e.target.value))}
                        className="w-full px-2.5 py-1 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      >
                        {spec.enum.map((opt) => (
                          <option key={String(opt)} value={JSON.stringify(opt)}>
                            {String(opt)}
                          </option>
                        ))}
                      </select>
                    ) : spec.type === 'boolean' ? (
                      <input
                        type="checkbox"
                        checked={Boolean(curVal)}
                        onChange={(e) => updateArgField(propName, e.target.checked)}
                      />
                    ) : spec.type === 'number' || spec.type === 'integer' ? (
                      <input
                        type="number"
                        value={typeof curVal === 'number' ? curVal : 0}
                        onChange={(e) => updateArgField(propName, Number(e.target.value))}
                        className="w-full px-2.5 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    ) : spec.type === 'object' || spec.type === 'array' ? (
                      <input
                        value={typeof curVal === 'string' ? curVal : JSON.stringify(curVal ?? {})}
                        onChange={(e) => {
                          try {
                            updateArgField(propName, JSON.parse(e.target.value));
                          } catch {
                            updateArgField(propName, e.target.value);
                          }
                        }}
                        className="w-full px-2.5 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    ) : (
                      <input
                        value={typeof curVal === 'string' ? curVal : String(curVal ?? '')}
                        onChange={(e) => updateArgField(propName, e.target.value)}
                        className="w-full px-2.5 py-1 text-xs font-mono rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
                      />
                    )}
                  </label>
                );
              })}
            </div>
          )}

          <label className="block">
            <span className="font-medium">Arguments JSON</span>
            <textarea
              rows={6}
              value={argsJson}
              aria-invalid={!parsedArgsObj}
              aria-describedby={!parsedArgsObj ? 'tool-args-error' : undefined}
              onChange={(e) => {
                setCallResult(null);
                setArgsJson(e.target.value);
              }}
              className="mt-1 w-full px-3 py-2 font-mono text-xs rounded-lg border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900"
            />
          </label>
        </fieldset>
        {!parsedArgsObj && (
          <p id="tool-args-error" role="alert" className="text-red-600 dark:text-red-400">
            Enter a valid JSON object, for example {'{"query":"demo"}'}.
          </p>
        )}
        {callResult && (
          <div
            className={`p-3 rounded-lg border space-y-2 ${
              callResult.ok
                ? 'bg-emerald-50/70 border-emerald-200 dark:bg-emerald-950/30 dark:border-emerald-800'
                : 'bg-red-50/70 border-red-200 dark:bg-red-950/30 dark:border-red-800'
            }`}
          >
            <div className="flex items-center gap-2 flex-wrap">
              <Badge tone={callResult.ok ? 'emerald' : 'red'}>
                {callResult.ok ? 'Success' : 'Failed'}
              </Badge>
              <Badge tone="blue">{callResult.server}</Badge>
              {callResult.key_label && <Badge tone="purple">key: {callResult.key_label}</Badge>}
              <Badge tone="neutral">{callResult.latency_ms.toFixed(0)} ms</Badge>
            </div>
            {callResult.ok &&
              Array.isArray(
                (callResult.result as { content?: { type?: string; text?: string }[] })?.content,
              ) && (
                <div className="p-2.5 rounded bg-white dark:bg-slate-900 border border-slate-200 dark:border-slate-700 whitespace-pre-wrap font-mono text-[11px] max-h-44 overflow-y-auto">
                  {(callResult.result as { content: { type?: string; text?: string }[] }).content
                    .map((c) => c.text || JSON.stringify(c))
                    .join('\n')}
                </div>
              )}
            <pre className="p-2.5 rounded bg-slate-950 text-slate-100 text-[11px] font-mono overflow-x-auto max-h-56">
              {callResult.ok ? JSON.stringify(callResult.result, null, 2) : callResult.error}
            </pre>
          </div>
        )}
      </div>
    </Drawer>
  );
}
