import { expect, test } from 'bun:test';
import {
  codeModeUrl,
  comboClientSnippet,
  isToolInCombo,
  isWorkflowInCombo,
  loggedCode,
  newCombo,
  parseStepsJson,
  splitPatterns,
  toggleComboServer,
  toggleComboTool,
  toggleComboWorkflow,
  toolResultText,
  workflowToolName,
} from '../src/lib/mcpCombos';

test('combo filters servers and tools like the backend', () => {
  const combo = { ...newCombo(), servers: ['github'], disabled_tools: ['gh__delete_*'] };
  expect(isToolInCombo(combo, 'github', 'gh__create_issue')).toBe(true);
  expect(isToolInCombo(combo, 'github', 'gh__delete_repo')).toBe(false);
  expect(isToolInCombo(combo, 'pg', 'pg__query')).toBe(false);
  expect(isToolInCombo(newCombo(), 'pg', 'pg__query')).toBe(true);
  const allowOnly = { ...newCombo(), allowed_tools: ['gh__search_*'] };
  expect(isToolInCombo(allowOnly, 'github', 'gh__search_code')).toBe(true);
  expect(isToolInCombo(allowOnly, 'github', 'gh__create_issue')).toBe(false);
});

test('toggling a tool edits disabled and allowed lists', () => {
  let c = toggleComboTool(newCombo(), 'gh__a', false);
  expect(c.disabled_tools).toEqual(['gh__a']);
  c = toggleComboTool(c, 'gh__a', true);
  expect(c.disabled_tools).toEqual([]);

  let allow = { ...newCombo(), allowed_tools: ['gh__a'] };
  allow = toggleComboTool(allow, 'gh__b', true);
  expect(allow.allowed_tools).toEqual(['gh__a', 'gh__b']);
  allow = toggleComboTool(allow, 'gh__a', false);
  expect(allow.allowed_tools).toEqual(['gh__b']);
  allow = toggleComboTool(allow, 'gh__b', false);
  expect(isToolInCombo(allow, 'github', 'gh__b')).toBe(false);
});

test('server and workflow picks collapse to empty when all are selected', () => {
  const all = ['github', 'pg'];
  let c = toggleComboServer(newCombo(), 'pg', false, all);
  expect(c.servers).toEqual(['github']);
  c = toggleComboServer(c, 'pg', true, all);
  expect(c.servers).toEqual([]);
  const w = toggleComboWorkflow(newCombo(), 'triage', false, ['triage', 'deploy']);
  expect(w.workflows).toEqual(['deploy']);
  expect(isWorkflowInCombo(w, 'triage')).toBe(false);
});

test('steps JSON is checked and helper strings are built', () => {
  expect(parseStepsJson('[]').error).toContain('non-empty');
  expect(parseStepsJson('[{"id":"a"}]').error).toContain('tool');
  expect(parseStepsJson('[{"tool":"x"},{"id":"step1","tool":"y"}]').error).toContain('Duplicate');
  expect(parseStepsJson('[{"tool":"gh__search"}]').steps?.length).toBe(1);
  expect(workflowToolName('wf', 'triage')).toBe('wf__triage');
  expect(JSON.parse(comboClientSnippet('http://h/mcp', 'x-mcp-combo', 'dev'))).toEqual({
    mcpServers: { 'open-gateway-dev': { type: 'http', url: 'http://h/mcp', headers: { 'x-mcp-combo': 'dev' } } },
  });
});

test('code mode helpers build the URL and read tool results', () => {
  expect(codeModeUrl('http://x/mcp', 'opt_in')).toBe('http://x/mcp?codemode=search_and_execute');
  expect(codeModeUrl('http://x/mcp', 'enforced')).toBe('http://x/mcp');
  expect(splitPatterns(' *__delete_* \n\ngh__x')).toEqual(['*__delete_*', 'gh__x']);
  expect(toolResultText({ isError: true, content: [{ type: 'text', text: 'no' }] })).toEqual({ text: 'no', failed: true });
  expect(toolResultText(null)).toEqual({ text: '', failed: false });
  expect(loggedCode('codemode__execute', '{"code":"1\\n2"}')).toBe('1\n2');
  expect(loggedCode('codemode__execute', '{"code":"cut of')).toBeNull();
  expect(loggedCode('gh__search', '{"code":"1"}')).toBeNull();
});
