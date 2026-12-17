/// <reference types="vite/client" />

import captureWorkletUrl from './pcmCaptureWorklet.ts?worker&url';

export type VideoMode = 'camera' | 'screen';

function useStream(stream: MediaStream, signal: AbortSignal, onEnded: () => void) {
  const stop = () => {
    for (const track of stream.getTracks()) {
      track.removeEventListener('ended', onEnded);
      track.stop();
    }
  };
  if (signal.aborted) {
    stop();
    return false;
  }
  signal.addEventListener('abort', stop, { once: true });
  for (const track of stream.getTracks()) {
    track.addEventListener('ended', onEnded);
    if (track.readyState === 'ended') {
      onEnded();
      return false;
    }
  }
  return true;
}

export async function captureMic(
  signal: AbortSignal,
  onChunk: (pcm: Uint8Array, level: number) => void,
  onEnded: () => void,
  onProcessorError: () => void,
  captureRate: number,
) {
  if (!navigator.mediaDevices?.getUserMedia) throw new Error('Microphone capture is unavailable.');
  const context = new AudioContext();
  let source: MediaStreamAudioSourceNode | undefined;
  let worklet: AudioWorkletNode | undefined;
  signal.addEventListener('abort', () => {
    source?.disconnect();
    if (worklet) {
      worklet.port.onmessage = null;
      worklet.port.close();
      worklet.disconnect();
    }
    void context.close().catch(() => {});
  }, { once: true });
  const resumed = context.resume().then(() => true, () => false);
  const stream = await navigator.mediaDevices.getUserMedia({
    audio: { echoCancellation: true, noiseSuppression: true },
  });
  if (!useStream(stream, signal, onEnded)) return;
  await context.audioWorklet.addModule(captureWorkletUrl);
  if (signal.aborted) return;

  source = context.createMediaStreamSource(stream);
  worklet = new AudioWorkletNode(context, 'pcm-capture', {
    channelCount: 1,
    channelCountMode: 'explicit',
    processorOptions: { captureRate },
  });
  worklet.port.onmessage = ({ data }: MessageEvent<{ pcm: ArrayBuffer; level: number }>) => {
    onChunk(new Uint8Array(data.pcm), data.level);
  };
  worklet.onprocessorerror = onProcessorError;
  // The worklet emits silent output and needs to run even when playback is muted.
  source.connect(worklet).connect(context.destination);
  if (!(await resumed) && !signal.aborted) throw new Error('Microphone audio could not start.');
}

export async function captureVideo(
  mode: VideoMode,
  preview: HTMLVideoElement,
  signal: AbortSignal,
  onFrame: (jpeg: string, bytes: number) => void,
  onEnded: () => void,
  onCaptureError: (error: unknown) => void,
) {
  const stream = mode === 'camera'
    ? await navigator.mediaDevices.getUserMedia({ video: true })
    : await navigator.mediaDevices.getDisplayMedia({ video: true, audio: false });
  if (!useStream(stream, signal, onEnded)) return;

  let timer: ReturnType<typeof setTimeout> | undefined;
  signal.addEventListener('abort', () => {
    clearTimeout(timer);
    preview.srcObject = null;
  }, { once: true });
  preview.srcObject = stream;
  await preview.play();
  if (signal.aborted) return;

  const canvas = document.createElement('canvas');
  const context = canvas.getContext('2d');
  if (!context) throw new Error('JPEG capture is unavailable.');

  const captureFrame = () => {
    const { videoWidth, videoHeight } = preview;
    if (!videoWidth || !videoHeight) return;
    const scale = Math.min(1, 768 / Math.max(videoWidth, videoHeight));
    const width = Math.max(1, Math.round(videoWidth * scale));
    const height = Math.max(1, Math.round(videoHeight * scale));
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
    }
    context.drawImage(preview, 0, 0, width, height);
    const prefix = 'data:image/jpeg;base64,';
    const url = canvas.toDataURL('image/jpeg', 0.7);
    if (!url.startsWith(prefix)) return;
    const jpeg = url.slice(prefix.length);
    const padding = jpeg.endsWith('==') ? 2 : Number(jpeg.endsWith('='));
    onFrame(jpeg, jpeg.length * 3 / 4 - padding);
  };
  const tick = () => {
    try {
      captureFrame();
      timer = setTimeout(tick, 1000);
    } catch (error) {
      onCaptureError(error);
    }
  };
  timer = setTimeout(tick, 1000);
}
