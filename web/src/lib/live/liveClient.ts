import { CAPTURE_SAMPLE_RATE, decodeBase64, encodeBase64 } from './pcm';

export type LiveProtocol = 'realtime' | 'gemini';
export const GEMINI_LIVE_PATH = '/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent';
export const REALTIME_SAMPLE_RATE = 24_000;

export type LiveEvent =
  | { type: 'setup' | 'setupComplete' | 'interrupted' | 'turnComplete' }
  | { type: 'error'; message?: string }
  | { type: 'audio'; pcm: Uint8Array }
  | { type: 'transcript'; speaker: 'you' | 'model'; text: string }
  | { type: 'usage'; tokens: number }
  | { type: 'goAway'; timeLeft?: string }
  | { type: 'message'; name: string; bytes?: number }
  | { type: 'close'; code: number; reason: string };

type Emit = (event: LiveEvent) => void;
const decoder = new TextDecoder();

function object(value: unknown): Record<string, unknown> | undefined {
  if (value && typeof value === 'object' && !Array.isArray(value)) {
    return value as Record<string, unknown>;
  }
}

export async function dispatchLiveFrame(frame: string | ArrayBuffer | Blob, emit: Emit) {
  let message;
  try {
    const text = typeof frame === 'string'
      ? frame
      : decoder.decode(frame instanceof Blob ? await frame.arrayBuffer() : frame);
    message = object(JSON.parse(text));
  } catch {
    return;
  }
  if (!message) return;

  if (typeof message.type === 'string') {
    dispatchRealtimeEvent(message, emit);
    return;
  }

  if (object(message.setupComplete)) {
    emit({ type: 'message', name: 'setupComplete' });
    emit({ type: 'setupComplete' });
  }
  const content = object(message.serverContent);
  if (content) {
    if (content.interrupted === true) emit({ type: 'interrupted' });
    const parts = object(content.modelTurn)?.parts;
    let bytes = 0;
    if (Array.isArray(parts)) {
      for (const part of parts) {
        const data = object(object(part)?.inlineData)?.data;
        if (typeof data !== 'string') continue;
        let pcm;
        try {
          pcm = decodeBase64(data);
        } catch {
          continue;
        }
        bytes += pcm.byteLength;
        emit({ type: 'audio', pcm });
      }
    }
    const input = object(content.inputTranscription)?.text;
    const output = object(content.outputTranscription)?.text;
    if (typeof input === 'string') emit({ type: 'transcript', speaker: 'you', text: input });
    if (typeof output === 'string') emit({ type: 'transcript', speaker: 'model', text: output });
    if (content.turnComplete === true) emit({ type: 'turnComplete' });
    emit({ type: 'message', name: 'serverContent', bytes: bytes || undefined });
  }

  const usage = object(message.usageMetadata);
  if (usage) {
    emit({ type: 'message', name: 'usageMetadata' });
    if (typeof usage.totalTokenCount === 'number') {
      emit({ type: 'usage', tokens: usage.totalTokenCount });
    }
  }

  const goAway = object(message.goAway);
  if (goAway) {
    emit({ type: 'message', name: 'goAway' });
    emit({ type: 'goAway', timeLeft: typeof goAway.timeLeft === 'string' ? goAway.timeLeft : undefined });
  }
  for (const name of ['sessionResumptionUpdate', 'toolCall', 'toolCallCancellation', 'voiceActivity']) {
    if (object(message[name])) emit({ type: 'message', name });
  }
}

function dispatchRealtimeEvent(message: Record<string, unknown>, emit: Emit) {
  const name = message.type as string;
  emit({ type: 'message', name });
  const delta = typeof message.delta === 'string' ? message.delta : undefined;
  switch (name) {
    case 'session.updated':
      emit({ type: 'setupComplete' });
      break;
    case 'response.output_audio.delta':
      if (delta) {
        try { emit({ type: 'audio', pcm: decodeBase64(delta) }); } catch { /* invalid frame */ }
      }
      break;
    case 'conversation.item.input_audio_transcription.delta':
    case 'response.output_audio_transcript.delta':
    case 'response.output_text.delta':
      if (delta) emit({ type: 'transcript', speaker: name.startsWith('conversation.') ? 'you' : 'model', text: delta });
      break;
    case 'input_audio_buffer.speech_started':
      emit({ type: 'interrupted' });
      break;
    case 'response.done': {
      const response = object(message.response);
      if (response?.status === 'cancelled') emit({ type: 'interrupted' });
      const tokens = object(response?.usage)?.total_tokens;
      if (typeof tokens === 'number') emit({ type: 'usage', tokens });
      emit({ type: 'turnComplete' });
      break;
    }
    case 'error': {
      const error = object(message.error)?.message;
      emit({ type: 'error', message: typeof error === 'string' ? error : undefined });
      break;
    }
  }
}

export interface LiveSetup {
  model: string;
  protocol?: LiveProtocol;
  voice: string;
  instruction: string;
}

export class LiveClient {
  private readonly socket: WebSocket;
  private ready = false;
  private closing = false;
  private readonly standard: boolean;
  private turnTokens = 0;

  get sampleRate() {
    return this.standard ? REALTIME_SAMPLE_RATE : CAPTURE_SAMPLE_RATE;
  }

  constructor(wsBase: string, credential: string, options: LiveSetup, emit: Emit) {
    this.standard = options.protocol !== 'gemini';
    const url = new URL(`${wsBase}${this.standard ? '/realtime' : GEMINI_LIVE_PATH}`);
    if (this.standard) url.searchParams.set('model', options.model);
    const browserAuth = this.standard && /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/.test(credential);
    if (credential && !browserAuth) url.searchParams.set('token', credential);
    const socket = this.standard
      ? new WebSocket(url, browserAuth ? ['realtime', `openai-insecure-api-key.${credential}`] : ['realtime'])
      : new WebSocket(url);
    this.socket = socket;
    socket.binaryType = 'arraybuffer';

    socket.onopen = () => {
      if (this.closing) return;
      emit({ type: 'setup' });
      if (this.standard) {
        const format = { type: 'audio/pcm', rate: REALTIME_SAMPLE_RATE };
        this.send({
          type: 'session.update',
          session: {
            type: 'realtime',
            ...(options.instruction && { instructions: options.instruction }),
            output_modalities: ['audio'],
            audio: {
              input: { format, transcription: { model: 'whisper-1' } },
              output: { format, ...(options.voice && { voice: options.voice }) },
            },
          },
        });
        return;
      }
      socket.send(JSON.stringify({
        setup: {
          model: options.model,
          generationConfig: {
            responseModalities: ['AUDIO'],
            ...(options.voice && {
              speechConfig: { voiceConfig: { prebuiltVoiceConfig: { voiceName: options.voice } } },
            }),
          },
          ...(options.instruction && { systemInstruction: { parts: [{ text: options.instruction }] } }),
          inputAudioTranscription: {},
          outputAudioTranscription: {},
        },
      }));
    };

    // Keep dispatch ordered if a browser delivers a Blob that must be read asynchronously.
    let pending = Promise.resolve();
    socket.onmessage = ({ data }) => {
      pending = pending.then(() => dispatchLiveFrame(data, (event) => {
        if (this.closing) return;
        if (event.type === 'setupComplete') this.ready = true;
        if (this.standard && event.type === 'usage') {
          this.turnTokens += event.tokens;
          emit({ type: 'usage', tokens: this.turnTokens });
        } else if (event.type === 'error' && event.message && credential) {
          emit({ ...event, message: event.message.replaceAll(credential, '[redacted]') });
        } else {
          emit(event);
        }
      })).catch(() => {
        if (!this.closing) emit({ type: 'error' });
      });
    };
    socket.onerror = () => emit({ type: 'error' });
    socket.onclose = ({ code, reason }) => {
      const encodedCredential = new URLSearchParams({ token: credential }).toString().slice('token='.length);
      for (const secret of [credential, encodedCredential, encodeURIComponent(credential)]) {
        if (secret) reason = reason.replaceAll(secret, '[redacted]');
      }
      void pending.then(() => {
        this.ready = false;
        emit({ type: 'close', code, reason });
      });
    };
  }

  private send(input: Record<string, unknown>) {
    if (this.socket.readyState !== WebSocket.OPEN) return false;
    this.socket.send(JSON.stringify(input));
    return true;
  }

  private sendInput(input: Record<string, unknown>) {
    return this.ready && this.send({ realtimeInput: input });
  }

  sendAudio(pcm: Uint8Array) {
    if (this.standard) return this.ready && this.send({ type: 'input_audio_buffer.append', audio: encodeBase64(pcm) });
    return this.sendInput({
      audio: { data: encodeBase64(pcm), mimeType: `audio/pcm;rate=${CAPTURE_SAMPLE_RATE}` },
    });
  }

  endAudio() {
    if (!this.standard) this.sendInput({ audioStreamEnd: true });
  }

  sendText(text: string) {
    if (!this.standard) return this.sendInput({ text });
    return this.ready && this.send({
      type: 'conversation.item.create',
      item: { type: 'message', role: 'user', content: [{ type: 'input_text', text }] },
    }) && this.send({ type: 'response.create' });
  }

  sendVideo(jpeg: string) {
    return !this.standard && this.sendInput({ video: { data: jpeg, mimeType: 'image/jpeg' } });
  }

  close() {
    this.closing = true;
    this.ready = false;
    this.socket.close(1000, 'Disconnected');
  }
}
