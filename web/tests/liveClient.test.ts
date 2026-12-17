import { describe, expect, test } from 'bun:test';
import { dispatchLiveFrame, GEMINI_LIVE_PATH, LiveClient, type LiveEvent } from '../src/lib/live/liveClient';

async function eventsFor(frame: string | ArrayBuffer | Blob) {
  const events: LiveEvent[] = [];
  await dispatchLiveFrame(frame, (event) => events.push(event));
  return events;
}

describe('Live Playground WebSocket', () => {
  test('decodes UTF-8 text, ArrayBuffer, and Blob frames', async () => {
    const text = JSON.stringify({ setupComplete: {}, serverContent: { inputTranscription: { text: 'Xin chào' } } });
    const binary = new TextEncoder().encode(text).buffer;
    const expected = [
      { type: 'message', name: 'setupComplete' },
      { type: 'setupComplete' },
      { type: 'transcript', speaker: 'you', text: 'Xin chào' },
      { type: 'message', name: 'serverContent', bytes: undefined },
    ];
    expect(await eventsFor(text)).toEqual(expected);
    expect(await eventsFor(binary)).toEqual(expected);
    expect(await eventsFor(new Blob([binary]))).toEqual(expected);
  });

  test('dispatches content, usage, and shutdown events with payload-free event rows', async () => {
    const events = await eventsFor(JSON.stringify({
      serverContent: {
        modelTurn: { parts: [
          { inlineData: { data: '%%%invalid%%%' } },
          { inlineData: { data: 'AID/fw==', mimeType: 'audio/pcm;rate=24000' } },
        ] },
        outputTranscription: { text: 'Hello' },
        interrupted: true,
        turnComplete: true,
      },
      usageMetadata: { totalTokenCount: 43 },
      goAway: { timeLeft: '15s' },
      sessionResumptionUpdate: { newHandle: 'private-handle' },
    }));
    expect(events).toEqual([
      { type: 'interrupted' },
      { type: 'audio', pcm: Uint8Array.of(0, 128, 255, 127) },
      { type: 'transcript', speaker: 'model', text: 'Hello' },
      { type: 'turnComplete' },
      { type: 'message', name: 'serverContent', bytes: 4 },
      { type: 'message', name: 'usageMetadata' },
      { type: 'usage', tokens: 43 },
      { type: 'message', name: 'goAway' },
      { type: 'goAway', timeLeft: '15s' },
      { type: 'message', name: 'sessionResumptionUpdate' },
    ]);
  });

  test('ignores non-JSON and unexpected frame values', async () => {
    expect(await eventsFor('not JSON')).toEqual([]);
    expect(await eventsFor(new Blob(['not JSON']))).toEqual([]);
    expect(await eventsFor('null')).toEqual([]);
    expect(await eventsFor('{"serverContent":{"modelTurn":{"parts":[null]}}}'))
      .toEqual([{ type: 'message', name: 'serverContent', bytes: undefined }]);
  });

  test('sends setup first, gates realtime input, and redacts credentials from the close reason', async () => {
    class Socket {
      static OPEN = 1;
      static latest: Socket;
      readyState = Socket.OPEN;
      sent: unknown[] = [];
      onopen?: () => void;
      onmessage?: (message: { data: string | Blob }) => void;
      onclose?: (event: { code: number; reason: string }) => void;

      constructor(readonly url: URL) {
        Socket.latest = this;
      }

      send(message: string) {
        this.sent.push(JSON.parse(message));
      }
    }

    const original = globalThis.WebSocket;
    globalThis.WebSocket = Socket as unknown as typeof WebSocket;
    try {
      let ready!: () => void;
      const setupComplete = new Promise<void>((resolve) => { ready = resolve; });
      let closed!: (event: LiveEvent) => void;
      const close = new Promise<LiveEvent>((resolve) => { closed = resolve; });
      const client = new LiveClient('wss://example.test/custom/v1', 'token& x', {
        model: 'gemini-live',
        protocol: 'gemini',
        voice: 'Kore',
        instruction: 'Be brief.',
      }, (event) => {
        if (event.type === 'setupComplete') ready();
        if (event.type === 'close') closed(event);
      });
      const socket = Socket.latest;
      expect(socket.url.pathname).toBe(`/custom/v1${GEMINI_LIVE_PATH}`);
      expect(socket.url.searchParams.get('token')).toBe('token& x');
      expect(client.sendText('early')).toBe(false);
      socket.onopen?.();
      expect(client.sendAudio(Uint8Array.of(0, 0))).toBe(false);
      expect(socket.sent).toEqual([{ setup: {
        model: 'gemini-live',
        generationConfig: {
          responseModalities: ['AUDIO'],
          speechConfig: { voiceConfig: { prebuiltVoiceConfig: { voiceName: 'Kore' } } },
        },
        systemInstruction: { parts: [{ text: 'Be brief.' }] },
        inputAudioTranscription: {},
        outputAudioTranscription: {},
      } }]);

      socket.onmessage?.({ data: new Blob(['{"setupComplete":{}}']) });
      await setupComplete;
      expect(client.sendAudio(Uint8Array.of(0, 128))).toBe(true);
      client.endAudio();
      expect(client.sendText('Hello')).toBe(true);
      expect(client.sendVideo('/9j/')).toBe(true);
      expect(socket.sent.slice(1)).toEqual([
        { realtimeInput: { audio: { data: 'AIA=', mimeType: 'audio/pcm;rate=16000' } } },
        { realtimeInput: { audioStreamEnd: true } },
        { realtimeInput: { text: 'Hello' } },
        { realtimeInput: { video: { data: '/9j/', mimeType: 'image/jpeg' } } },
      ]);

      socket.onclose?.({ code: 1008, reason: 'Rejected token%26+x and token& x' });
      expect(await close).toEqual({ type: 'close', code: 1008, reason: 'Rejected [redacted] and [redacted]' });
      expect(client.sendText('late')).toBe(false);
    } finally {
      globalThis.WebSocket = original;
    }
  });
  test('defaults to GA Realtime with model routing, browser authentication, and PCM24 input', async () => {
    class Socket {
      static OPEN = 1;
      static latest: Socket;
      readyState = Socket.OPEN;
      sent: unknown[] = [];
      onopen?: () => void;
      onmessage?: (message: { data: string }) => void;
      constructor(readonly url: URL, readonly protocols: string[]) {
        Socket.latest = this;
      }
      send(message: string) {
        this.sent.push(JSON.parse(message));
      }
    }

    const original = globalThis.WebSocket;
    globalThis.WebSocket = Socket as unknown as typeof WebSocket;
    try {
      const events: LiveEvent[] = [];
      let ready!: () => void;
      const setupComplete = new Promise<void>((resolve) => { ready = resolve; });
      const client = new LiveClient('wss://example.test/live/v1', 'mock-key', {
        model: 'voice alias', voice: '', instruction: 'Be brief.',
      }, (event) => {
        events.push(event);
        if (event.type === 'setupComplete') ready();
      });
      const socket = Socket.latest;
      expect(socket.url.pathname).toBe('/live/v1/realtime');
      expect(socket.url.searchParams.get('model')).toBe('voice alias');
      expect(socket.url.searchParams.has('token')).toBe(false);
      expect(socket.protocols).toEqual(['realtime', 'openai-insecure-api-key.mock-key']);
      expect(client.sampleRate).toBe(24_000);
      socket.onopen?.();
      socket.onmessage?.({ data: JSON.stringify({ type: 'session.created' }) });
      expect(client.sendText('early')).toBe(false);
      expect(socket.sent[0]).toMatchObject({
        type: 'session.update',
        session: { instructions: 'Be brief.', audio: { input: { format: { type: 'audio/pcm', rate: 24000 } } } },
      });
      socket.onmessage?.({ data: JSON.stringify({ type: 'session.updated' }) });
      await setupComplete;
      expect(client.sendAudio(Uint8Array.of(0, 128))).toBe(true);
      expect(client.sendText('Hello')).toBe(true);
      expect(client.sendVideo('/9j/')).toBe(false);
      expect(socket.sent.slice(1)).toEqual([
        { type: 'input_audio_buffer.append', audio: 'AIA=' },
        { type: 'conversation.item.create', item: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'Hello' }] } },
        { type: 'response.create' },
      ]);
      expect(events.map((event) => event.type)).toEqual(['setup', 'message', 'message', 'setupComplete']);
      expect(await eventsFor(JSON.stringify({ type: 'response.output_audio.delta', delta: 'AIA=' })))
        .toContainEqual({ type: 'audio', pcm: Uint8Array.of(0, 128) });
    } finally {
      globalThis.WebSocket = original;
    }
  });

});
