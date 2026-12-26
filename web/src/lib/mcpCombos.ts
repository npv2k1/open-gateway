import type {
  McpCodeMode,
  McpCodemodeConfig,
  McpComboConfig,
  McpWorkflowConfig,
  McpWorkflowStep,
} from '../types';

/** Exact match, or prefix match when the pattern ends with `*` (same rule as the backend). */
export function toolMatches(pattern: string, name: string): boolean {
  const p = pattern.trim();
  if (!p) return false;
  return p.endsWith('*') ? name.startsWith(p.slice(0, -1)) : name === p;
}

export function newCombo(): McpComboConfig {
  return {
    description: null,
    enabled: true,
    servers: [],
    allowed_tools: [],
    disabled_tools: [],
    workflows: [],
  };
}

export function newWorkflow(): McpWorkflowConfig {
  return {
    description: null,
    enabled: true,
    input_schema: { type: 'object', properties: {} },
    steps: [],
    output: null,
  };
}

export function comboHasServer(combo: McpComboConfig, server: string): boolean {
  return combo.servers.length === 0 || combo.servers.includes(server);
}

/** Whether a namespaced upstream tool is visible in the combo. */
export function isToolInCombo(combo: McpComboConfig, server: string, toolName: string): boolean {
  if (!comboHasServer(combo, server)) return false;
  if (combo.allowed_tools.length > 0 && !combo.allowed_tools.some((p) => toolMatches(p, toolName))) {
    return false;
  }
  return !combo.disabled_tools.some((p) => toolMatches(p, toolName));
}

export function isWorkflowInCombo(combo: McpComboConfig, workflow: string): boolean {
  return combo.workflows.length === 0 || combo.workflows.includes(workflow);
}

/** Turn one tool on or off in a combo, returning a new combo. */
export function toggleComboTool(
  combo: McpComboConfig,
  toolName: string,
  enabled: boolean,
): McpComboConfig {
  const next: McpComboConfig = {
    ...combo,
    allowed_tools: [...combo.allowed_tools],
    disabled_tools: [...combo.disabled_tools],
  };
  if (enabled) {
    next.disabled_tools = next.disabled_tools.filter((p) => p.trim() !== toolName);
    if (next.allowed_tools.length > 0 && !next.allowed_tools.some((p) => toolMatches(p, toolName))) {
      next.allowed_tools.push(toolName);
    }
  } else if (next.allowed_tools.includes(toolName)) {
    next.allowed_tools = next.allowed_tools.filter((p) => p !== toolName);
    // An emptied allow-list would mean "everything", so keep the tool off explicitly
    if (next.allowed_tools.length === 0) next.disabled_tools.push(toolName);
  } else if (!next.disabled_tools.includes(toolName)) {
    next.disabled_tools.push(toolName);
  }
  return next;
}

/**
 * Include or drop a server. An empty list means "all servers", so the first explicit pick
 * starts from every known server.
 */
export function toggleComboServer(
  combo: McpComboConfig,
  server: string,
  on: boolean,
  allServers: string[],
): McpComboConfig {
  const current = combo.servers.length === 0 ? [...allServers] : [...combo.servers];
  const set = new Set(current);
  if (on) set.add(server);
  else set.delete(server);
  const servers = allServers.filter((s) => set.has(s));
  return { ...combo, servers: servers.length === allServers.length ? [] : servers };
}

export function toggleComboWorkflow(
  combo: McpComboConfig,
  workflow: string,
  on: boolean,
  allWorkflows: string[],
): McpComboConfig {
  const current = combo.workflows.length === 0 ? [...allWorkflows] : [...combo.workflows];
  const set = new Set(current);
  if (on) set.add(workflow);
  else set.delete(workflow);
  const workflows = allWorkflows.filter((w) => set.has(w));
  return { ...combo, workflows: workflows.length === allWorkflows.length ? [] : workflows };
}

export function workflowToolName(prefix: string | undefined, name: string): string {
  const p = (prefix || 'wf').trim();
  return p ? `${p}__${name}` : name;
}

/** Names may only use letters, digits, `_` and `-` (same rule as the backend). */
export function isValidName(name: string): boolean {
  return /^[A-Za-z0-9_-]+$/.test(name);
}

/** Parse and check a steps array typed as JSON. */
export function parseStepsJson(text: string): { steps?: McpWorkflowStep[]; error?: string } {
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch (e) {
    return { error: `Invalid JSON: ${(e as Error).message}` };
  }
  if (!Array.isArray(raw) || raw.length === 0) {
    return { error: 'Steps must be a non-empty JSON array' };
  }
  const ids = new Set<string>();
  for (const [i, s] of raw.entries()) {
    if (!s || typeof s !== 'object' || Array.isArray(s)) {
      return { error: `Step ${i + 1} must be an object` };
    }
    const step = s as Record<string, unknown>;
    if (typeof step.tool !== 'string' || !step.tool.trim()) {
      return { error: `Step ${i + 1} needs a "tool"` };
    }
    const id = typeof step.id === 'string' && step.id.trim() ? step.id : `step${i + 1}`;
    if (ids.has(id)) return { error: `Duplicate step id "${id}"` };
    ids.add(id);
  }
  return { steps: raw as McpWorkflowStep[] };
}

/** `.mcp.json` style client config that selects a combo through the header. */
export function comboClientSnippet(
  endpointUrl: string,
  header: string | undefined,
  combo: string,
): string {
  return JSON.stringify(
    {
      mcpServers: {
        [`open-gateway-${combo}`]: {
          type: 'http',
          url: endpointUrl,
          headers: { [header || 'x-mcp-combo']: combo },
        },
      },
    },
    null,
    2,
  );
}

export const DEFAULT_CODEMODE: McpCodemodeConfig = {
  enabled: true,
  workflow_prefix: 'wf',
  expose_runner: false,
  runner_tool: 'codemode__run',
  max_calls: 50,
  mode: 'off',
  allow_non_master: false,
  direct_tools: [],
  timeout_seconds: 60,
  cpu_ms: 1000,
  memory_mb: 32,
  max_concurrent_calls: 8,
  max_output_chars: 24000,
};

/** Endpoint URL that turns code mode on. Only `opt_in` needs the query parameter. */
export function codeModeUrl(endpointUrl: string, mode: McpCodeMode): string {
  return mode === 'opt_in' ? `${endpointUrl}?codemode=search_and_execute` : endpointUrl;
}

/** Non-empty trimmed lines. */
export function splitPatterns(text: string): string[] {
  return text.split('\n').map((l) => l.trim()).filter(Boolean);
}

/** Text and error flag of an MCP `CallToolResult`. */
export function toolResultText(result: unknown): { text: string; failed: boolean } {
  const r = result as { isError?: boolean; content?: { type: string; text?: string }[] } | null | undefined;
  const text = (r?.content || []).filter((c) => c.type === 'text').map((c) => c.text ?? '').join('\n');
  return { text, failed: r?.isError === true };
}

/** Code of a logged `codemode__execute` call, or null when the row holds something else. */
export function loggedCode(tool: string, args: string | null): string | null {
  if (tool !== 'codemode__execute' || !args) return null;
  try {
    const code = (JSON.parse(args) as { code?: unknown }).code;
    return typeof code === 'string' ? code : null;
  } catch {
    return null;
  }
}
