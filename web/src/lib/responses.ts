type Turn = { content: string; imageDataUrl?: string };

export function buildResponsesTurn(
  model: string,
  turn: Turn,
  options: {
    stream: boolean;
    store: boolean;
    previous?: string;
    instructions: string;
    maxTokens?: number | null;
    temperature: number;
    webSearch: boolean;
  },
) {
  const input = turn.imageDataUrl
    ? [{ type: 'message', role: 'user', content: [
      { type: 'input_text', text: turn.content },
      { type: 'input_image', image_url: turn.imageDataUrl },
    ] }]
    : turn.content;
  return {
    model,
    input,
    stream: options.stream,
    store: options.store,
    ...(options.maxTokens ? { max_output_tokens: options.maxTokens } : {}),
    temperature: options.temperature,
    ...(options.previous && { previous_response_id: options.previous }),
    ...(options.instructions && { instructions: options.instructions }),
    ...(options.webSearch && { tools: [{ type: 'web_search' }] }),
  };
}

interface OutputPart {
  text?: string;
  refusal?: string;
  annotations?: unknown[];
}

export interface ResponsesResult {
  id?: string;
  status?: string;
  error?: { message?: string } | null;
  output?: { type?: string; name?: string; arguments?: string; content?: OutputPart[] }[];
  usage?: { input_tokens?: number; output_tokens?: number; total_tokens?: number } | null;
}

export function readResponsesResult(response: ResponsesResult) {
  const parts = (response.output ?? []).flatMap((item) => item.content ?? []);
  const text = parts.map((part) => part.text ?? part.refusal ?? '').join('');
  const calls = (response.output ?? []).filter((item) => item.type === 'function_call')
    .map((item) => `${item.name}(${item.arguments ?? ''})`).join('\n');
  return {
    text: text || calls,
    annotations: parts.flatMap((part) => part.annotations ?? []),
    usage: response.usage ? {
      prompt_tokens: response.usage.input_tokens ?? 0,
      completion_tokens: response.usage.output_tokens ?? 0,
      total_tokens: response.usage.total_tokens ?? ((response.usage.input_tokens ?? 0) + (response.usage.output_tokens ?? 0)),
    } : undefined,
    continuable: response.status === 'completed' || response.status === 'incomplete',
  };
}
