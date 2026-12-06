import { CAPTURE_SAMPLE_RATE, floatToPcm16, PcmResampler } from './pcm';

declare const sampleRate: number;
declare class AudioWorkletProcessor {
  readonly port: MessagePort;
}
declare function registerProcessor(name: string, processor: typeof AudioWorkletProcessor): void;

const CHUNK_SAMPLES = CAPTURE_SAMPLE_RATE * 0.04;

class PcmCaptureProcessor extends AudioWorkletProcessor {
  private readonly resampler = new PcmResampler(sampleRate);
  private chunk = new DataView(new ArrayBuffer(CHUNK_SAMPLES * 2));
  private index = 0;
  private squareSum = 0;

  private readonly writeSample = (sample: number) => {
    this.chunk.setInt16(this.index * 2, floatToPcm16(sample), true);
    this.squareSum += sample * sample;
    if (++this.index === CHUNK_SAMPLES) {
      const pcm = this.chunk.buffer;
      const level = Math.sqrt(this.squareSum / CHUNK_SAMPLES);
      this.port.postMessage({ pcm, level }, [pcm]);
      this.chunk = new DataView(new ArrayBuffer(CHUNK_SAMPLES * 2));
      this.index = 0;
      this.squareSum = 0;
    }
  };

  process(inputs: Float32Array[][]): boolean {
    const mono = inputs[0]?.[0];
    if (mono) this.resampler.push(mono, this.writeSample);
    return true;
  }
}

registerProcessor('pcm-capture', PcmCaptureProcessor);
