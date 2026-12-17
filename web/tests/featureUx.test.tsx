import { modelQueryKey } from '../src/hooks/useProviderModels';
import { expect, test } from 'bun:test';
import { renderToStaticMarkup as render } from 'react-dom/server';
import {
  createChatPayloadBuilder,
  readCitations,
  type ChatIngress,
} from '../src/features/playground/chatPayload';
import { ChatComposer } from '../src/features/playground/ChatComposer';
import { buildInitialArgsFromSchema, parseToolArguments } from '../src/features/mcp/arguments';
import { isToolAllowedInDraft } from '../src/features/mcp/policy';
import { keysToImport, providerNameTaken } from '../src/features/providers/credentials';
import { DraftActions, RemoveFromDraft } from '../src/shared/ui/DraftActions';
import type { McpServerConfig } from '../src/types';

const builder = (format: ChatIngress) =>
  createChatPayloadBuilder({
    format,
    temperature: 0.5,
    maxTokens: 100,
    systemPrompt: ' system ',
    nativeTools: ['web_search'],
    chainIds: ['r1', 'r2'],
  });
const turn = {
  role: 'user' as const,
  content: 'describe',
  imageDataUrl: 'data:image/png;base64,aW1n',
};

test('OpenAI keeps the system message and inline image', () => {
  expect(builder('openai')('m', false, [turn])).toMatchObject({
    messages: [
      { role: 'system', content: 'system' },
      {
        role: 'user',
        content: [
          { type: 'text', text: 'describe' },
          { type: 'image_url', image_url: { url: turn.imageDataUrl } },
        ],
      },
    ],
    tools: [{ type: 'web_search' }],
  });
});

test('Anthropic moves the prompt and sends base64 blocks', () => {
  expect(builder('anthropic')('m', true, [turn])).toMatchObject({
    system: 'system',
    stream: true,
    messages: [
      {
        role: 'user',
        content: [
          { type: 'text', text: 'describe' },
          { type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'aW1n' } },
        ],
      },
    ],
  });
});

test('Responses verification is independent of saved chat history', () => {
  const build = builder('responses');
  expect(build('m', false, [turn], 32, 'verify')).not.toHaveProperty('previous_response_id');
  expect(build('m', true, [turn], undefined, undefined, true)).toMatchObject({
    previous_response_id: 'r2',
    store: true,
  });
  expect(readCitations([{ type: 'url_citation', url: 'javascript:alert(1)' }])).toEqual([]);
});

test('invalid or non-object tool JSON cannot be sent', () => {
  for (const input of ['{', 'null', '42', '[]', '"foo"'])
    expect(parseToolArguments(input)).toBeNull();
  expect(parseToolArguments('')).toEqual({});
  expect(parseToolArguments('{"nested":[1,false]}')).toEqual({ nested: [1, false] });
});

test('schema initializes enum types, explicit defaults, and arrays', () => {
  expect(
    buildInitialArgsFromSchema({
      properties: {
        size: { enum: [5, 10] },
        debug: { default: false },
        list: { type: 'array' },
      },
    }),
  ).toEqual({ size: 5, debug: false, list: [] });
});

test('MCP draft policy respects deny rules inside a wildcard allow list', () => {
  const server = { allowed_tools: ['read_*'], denied_tools: ['read_private'] } as McpServerConfig;
  expect(isToolAllowedInDraft('read_public', server)).toBe(true);
  expect(isToolAllowedInDraft('read_private', server)).toBe(false);
  expect(isToolAllowedInDraft('write', server)).toBe(false);
});

test('renaming a provider cannot overwrite another provider', () => {
  const providers = { one: {}, two: {} };
  expect(providerNameTaken('two', 'one', providers)).toBe(true);
  expect(providerNameTaken('one', 'one', providers)).toBe(false);
  expect(providerNameTaken('three', 'one', providers)).toBe(false);
});

test('bulk import preserves weights and skips existing keys', () => {
  expect(
    keysToImport('original\nnew-key,4\nnew-key\nlabel,another,2', [
      { key: 'original', weight: 1, label: null, enabled: false },
    ]),
  ).toEqual([
    { key: 'new-key', weight: 4, label: null, enabled: true },
    { key: 'another', weight: 2, label: 'label', enabled: true },
  ]);
});

test('chat supports multiline input, explains blocked sends and labels attachments', () => {
  const noop = () => {};
  const markup = render(
    <ChatComposer
      input="test"
      model=""
      sending={false}
      setInput={noop}
      onImage={noop}
      onAudio={noop}
      image={null}
      audio="test.wav"
      onSend={noop}
      allowAudio={false}
      blockedReason="Choose a model."
    />,
  );
  expect(markup).toContain('<textarea');
  expect(markup).toContain('Choose a model.');
  expect(markup).toContain('aria-label="Remove audio"');
  expect(markup).not.toContain('aria-label="Attach audio"');
  expect(markup).toMatch(/<button[^>]*disabled/);
});

test('draft actions expose errors and identify the item to remove', () => {
  const noop = () => {};
  const markup = render(<DraftActions error="Missing model" onCancel={noop} onSave={noop} />);
  expect(markup).toContain('role="alert"');
  expect(markup).toContain('Save to draft');
  expect(render(<RemoveFromDraft label="combo one" onRemove={noop} />)).toContain(
    'aria-label="Remove combo one"',
  );
});

test('model lists stay isolated across providers and gateway groups', () => {
  expect(modelQueryKey('a', 'b')).not.toEqual(modelQueryKey('a', 'c'));
  expect(modelQueryKey('a', 'b')).not.toEqual(modelQueryKey('c', 'b'));
});
