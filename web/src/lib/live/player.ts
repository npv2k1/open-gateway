import { decodePcm16, PLAYBACK_SAMPLE_RATE } from './pcm';

export class LiveAudioPlayer {
  private readonly context = new AudioContext({ sampleRate: PLAYBACK_SAMPLE_RATE });
  private readonly gain = this.context.createGain();
  private readonly sources = new Set<AudioBufferSourceNode>();
  private nextStartTime = 0;

  constructor(volume: number) {
    this.gain.connect(this.context.destination);
    this.setVolume(volume);
  }

  resume() {
    return this.context.resume();
  }

  setVolume(volume: number) {
    this.gain.gain.value = volume;
  }

  enqueue(pcm: Uint8Array) {
    if (pcm.byteLength < 2) return;
    const source = this.context.createBufferSource();
    source.buffer = decodePcm16(pcm, this.context);
    source.connect(this.gain);
    source.onended = () => {
      this.sources.delete(source);
      source.disconnect();
    };
    const now = this.context.currentTime;
    const start = this.nextStartTime > now ? this.nextStartTime : now + 0.03;
    source.start(start);
    this.sources.add(source);
    this.nextStartTime = start + source.buffer.duration;
  }

  interrupt() {
    for (const source of this.sources) {
      source.onended = null;
      source.stop();
      source.disconnect();
    }
    this.sources.clear();
    this.nextStartTime = 0;
  }

  close() {
    this.interrupt();
    void this.context.close().catch(() => {});
  }
}
