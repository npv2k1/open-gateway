import { CAPTURE_SAMPLE_RATE, floatToPcm16, PcmResampler } from './pcm';

declare const sampleRate: number;
declare class AudioWorkletProcessor {
  readonly port: MessagePort;
  constructor(options?: AudioWorkletNodeOptions);
}
declare function registerProcessor(name: string, processor: typeof AudioWorkletProcessor): void;

class PcmCaptureProcessor extends AudioWorkletProcessor {
  private readonly resampler: PcmResampler;
  private readonly chunkSamples: number;
  private chunk: DataView;

  constructor(options?: AudioWorkletNodeOptions) {
    super(options);
    const captureRate = options?.processorOptions?.captureRate ?? CAPTURE_SAMPLE_RATE;
    this.resampler = new PcmResampler(sampleRate, captureRate);
    this.chunkSamples = captureRate * 0.04;
    this.chunk = new DataView(new ArrayBuffer(this.chunkSamples * 2));
  }
  private index = 0;
  private squareSum = 0;

  private readonly writeSample = (sample: number) => {
    this.chunk.setInt16(this.index * 2, floatToPcm16(sample), true);
    this.squareSum += sample * sample;
    if (++this.index === this.chunkSamples) {
      const pcm = this.chunk.buffer;
      const level = Math.sqrt(this.squareSum / this.chunkSamples);
      this.port.postMessage({ pcm, level }, [pcm]);
      this.chunk = new DataView(new ArrayBuffer(this.chunkSamples * 2));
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
