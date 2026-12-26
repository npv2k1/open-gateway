import { useState } from 'react';
import { Code2, Copy, Play } from 'lucide-react';
import { Select, SelectItem } from '../../shared/ui/Select';
import { Badge } from '../Badges';
import { api } from '../../lib/api';
import { codeModeUrl, DEFAULT_CODEMODE, splitPatterns, toolResultText } from '../../lib/mcpCombos';
import type { McpCodeMode, McpCodemodeConfig, McpGatewayConfig } from '../../types';

const cardCls =
  'rounded-xl bg-white dark:bg-[#111827] border border-slate-200 dark:border-slate-800 p-4 space-y-3';
const inputCls =
  'w-full px-2.5 py-1.5 text-xs rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-900';

const MODES: [McpCodeMode, string][] = [
  ['off', 'Off'],
  ['opt_in', 'Opt-in: only clients using the code mode URL'],
  ['default_on', 'On by default: clients opt out with ?codemode=off'],
  ['enforced', 'Enforced: every client'],
];

const LIMITS: [keyof McpCodemodeConfig, string, number, number][] = [
  ['timeout_seconds', 'Total time (seconds)', 1, 300],
  ['cpu_ms', 'JavaScript time (ms)', 10, 30000],
  ['memory_mb', 'Memory (MB)', 4, 256],
  ['max_calls', 'Tool calls per run', 1, 10000],
  ['max_concurrent_calls', 'Parallel tool calls', 1, 64],
  ['max_output_chars', 'Result size (characters)', 500, 1000000],
];

const EXAMPLE = `async () => {
  // Find signatures with Search first
  return "hello from code mode";
}`;

export function McpCodeModePanel({
  mcp,
  endpointUrl,
  updateMcp,
  onToast,
}: {
  mcp: McpGatewayConfig;
  endpointUrl: string;
  updateMcp: (fn: (m: McpGatewayConfig) => void) => void;
  onToast: (msg: string) => void;
}) {
  const cm = { ...DEFAULT_CODEMODE, ...(mcp.codemode || {}) };
  const combos = Object.keys(mcp.combos || {}).sort();
  const [directText, setDirectText] = useState(cm.direct_tools.join('\n'));
  const [query, setQuery] = useState('');
  const [code, setCode] = useState(EXAMPLE);
  const [combo, setCombo] = useState('');
  const [running, setRunning] = useState(false);
  const [output, setOutput] = useState<{ text: string; failed: boolean; ms: number } | null>(null);

  const patch = (p: Partial<McpCodemodeConfig>) =>
    updateMcp((m) => {
      m.codemode = { ...DEFAULT_CODEMODE, ...(m.codemode || {}), ...p };
    });

  const run = async (tool: string, args: unknown) => {
    setRunning(true);
    try {
      const res = await api.callMcpTool(tool, args, { combo: combo || undefined });
      const { text, failed } = toolResultText(res.result);
      setOutput({ text, failed, ms: res.latency_ms });
    } catch (e) {
      setOutput({ text: (e as Error).message, failed: true, ms: 0 });
    } finally {
      setRunning(false);
    }
  };

  const url = codeModeUrl(endpointUrl, cm.mode);

  return (
    <div className="space-y-4">
      <div className={cardCls}>
        <div className="flex items-center gap-2 text-sm font-semibold">
          <Code2 className="w-4 h-4 text-[#1155CB]" /> Code mode
        </div>
        <p className="text-xs text-slate-500">
          Clients see two tools, <code>codemode__search</code> and <code>codemode__execute</code>, in place of
          every upstream tool. The agent writes JavaScript that calls the tools and returns only the final data.
        </p>
        <label className="block text-xs text-slate-500 max-w-md">
          When to use it
          <Select
            aria-label="Code mode"
            value={cm.mode}
            onValueChange={(v) => patch({ mode: v as McpCodeMode })}
            className="w-full text-xs mt-1"
          >
            {MODES.map(([value, label]) => (
              <SelectItem key={value} value={value}>
                {label}
              </SelectItem>
            ))}
          </Select>
        </label>
        {cm.mode !== 'off' && (
          <div className="flex items-center gap-2">
            <code className="px-2.5 py-1 rounded bg-slate-100 dark:bg-slate-900 font-mono text-[11px] truncate">
              {url}
            </code>
            <button
              type="button"
              onClick={() => {
                void navigator.clipboard.writeText(url);
                onToast('Copied code mode URL');
              }}
              className="p-1.5 rounded border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
              title="Copy code mode URL"
            >
              <Copy className="w-3.5 h-3.5" />
            </button>
          </div>
        )}
        <label className="flex items-start gap-1.5 text-xs">
          <input
            type="checkbox"
            className="mt-0.5"
            checked={cm.allow_non_master}
            onChange={(e) => patch({ allow_non_master: e.target.checked })}
          />
          <span>
            Let virtual keys run code
            <span className="block text-slate-500">
              The code runs on this server in a restricted process. Leave this off if people you do not trust hold keys.
            </span>
          </span>
        </label>
        <label className="block text-xs text-slate-500">
          Tools kept out of code, one pattern per line. Clients see them as normal tools and ask before each call.
          <textarea
            value={directText}
            onChange={(e) => {
              setDirectText(e.target.value);
              patch({ direct_tools: splitPatterns(e.target.value) });
            }}
            rows={3}
            placeholder={'*__delete_*\ngmail__send_*'}
            className={`${inputCls} font-mono mt-1`}
            spellCheck={false}
          />
        </label>
        <div className="grid sm:grid-cols-2 lg:grid-cols-3 gap-3">
          {LIMITS.map(([key, label, min, max]) => (
            <label key={key} className="block text-xs text-slate-500">
              {label}
              <input
                type="number"
                min={min}
                max={max}
                value={cm[key] as number}
                onChange={(e) => patch({ [key]: Number(e.target.value) || min })}
                className={`${inputCls} font-mono mt-1`}
              />
            </label>
          ))}
        </div>
      </div>

      <div className={cardCls}>
        <div className="flex flex-wrap items-center gap-2">
          <h3 className="text-sm font-semibold mr-auto">Try it</h3>
          <Select aria-label="Combo" value={combo} onValueChange={setCombo} className="w-36 text-xs">
            <SelectItem value="">No combo</SelectItem>
            {combos.map((c) => (
              <SelectItem key={c} value={c}>
                {c}
              </SelectItem>
            ))}
          </Select>
        </div>
        <p className="text-xs text-slate-500">Uses the saved settings and calls the real upstream tools.</p>
        <form
          className="flex gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            void run('codemode__search', { query });
          }}
        >
          <input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search tools, for example: issue"
            aria-label="Search tools"
            className={inputCls}
          />
          <button
            type="submit"
            disabled={running}
            className="px-3 py-1.5 rounded-lg text-xs font-medium border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
          >
            Search
          </button>
        </form>
        <textarea
          value={code}
          onChange={(e) => setCode(e.target.value)}
          rows={10}
          aria-label="JavaScript code"
          className={`${inputCls} font-mono`}
          spellCheck={false}
        />
        <button
          onClick={() => void run('codemode__execute', { code })}
          disabled={running}
          className="inline-flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-medium bg-[#1155CB] hover:bg-[#0D44A5] text-white"
        >
          <Play className="w-3.5 h-3.5" /> {running ? 'Running…' : 'Run code'}
        </button>
        {output && (
          <div className="space-y-2">
            <div className="flex gap-2">
              <Badge tone={output.failed ? 'red' : 'emerald'}>{output.failed ? 'failed' : 'ok'}</Badge>
              <Badge tone="neutral">{output.ms.toFixed(0)} ms</Badge>
            </div>
            <pre className="p-2.5 rounded bg-slate-950 text-slate-100 text-[11px] font-mono overflow-auto max-h-80 whitespace-pre-wrap">
              {output.text}
            </pre>
          </div>
        )}
      </div>
    </div>
  );
}
