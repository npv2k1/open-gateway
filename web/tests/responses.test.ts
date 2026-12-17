import { expect, test } from 'bun:test';
import { buildResponsesTurn, readResponsesResult } from '../src/lib/responses';
import { resolvePlaygroundEndpoint } from '../src/lib/gatewayMeta';

test('Responses Playground sends a new turn and its predecessor ID', () => {
  const payload = buildResponsesTurn('combo', { content: 'Next turn', imageDataUrl: 'data:image/png;base64,AQ==' }, {
    stream: true, store: true, previous: 'resp_parent', instructions: 'Keep it short',
    maxTokens: 100, temperature: 0.4, webSearch: true,
  });
  expect(resolvePlaygroundEndpoint('llm', '/custom/v1/', 'responses')).toBe('/custom/v1/responses');
  expect(payload.previous_response_id).toBe('resp_parent');
  expect(payload.input).toEqual([{ type: 'message', role: 'user', content: [
    { type: 'input_text', text: 'Next turn' },
    { type: 'input_image', image_url: 'data:image/png;base64,AQ==' },
  ] }]);
  expect(payload).not.toHaveProperty('messages');
  expect(payload.tools).toEqual([{ type: 'web_search' }]);
});

test('Responses Playground reads terminal text, tools, citations, and usage', () => {
  expect(readResponsesResult({
    status: 'completed',
    output: [{ content: [{ text: 'first' }, { text: ' second', annotations: [{ url: 'https://example.test' }] }] }],
    usage: { input_tokens: 5, output_tokens: 3, total_tokens: 8 },
  })).toEqual({
    text: 'first second', continuable: true, annotations: [{ url: 'https://example.test' }],
    usage: { prompt_tokens: 5, completion_tokens: 3, total_tokens: 8 },
  });
  expect(readResponsesResult({ status: 'failed' }).continuable).toBe(false);
  expect(readResponsesResult({ output: [{ type: 'function_call', name: 'lookup', arguments: '{}' }] }).text).toBe('lookup({})');
});
