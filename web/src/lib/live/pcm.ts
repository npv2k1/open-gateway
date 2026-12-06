export const CAPTURE_SAMPLE_RATE = 16_000;
export const PLAYBACK_SAMPLE_RATE = 24_000;

export function floatToPcm16(sample: number): number {
  const clamped = Math.max(-1, Math.min(1, sample));
  return Math.round(clamped * (clamped < 0 ? 32768 : 32767));
}

// Average each output sample's input interval and retain partial intervals
// between render quanta, including at non-integer ratios such as 44.1 kHz.
export class PcmResampler {
  private weight = 0;
  private sum = 0;

  constructor(private inputRate: number, private outputRate = CAPTURE_SAMPLE_RATE) {}

  push(input: Float32Array, emit: (sample: number) => void) {
    for (const sample of input) {
      let remaining = this.outputRate;
      while (remaining > 0) {
        const weight = Math.min(remaining, this.inputRate - this.weight);
        this.weight += weight;
        this.sum += sample * weight;
        remaining -= weight;
        if (this.weight === this.inputRate) {
          emit(this.sum / this.inputRate);
          this.weight = 0;
          this.sum = 0;
        }
      }
    }
  }
}

export function encodeBase64(bytes: Uint8Array): string {
  let binary = '';
  for (let offset = 0; offset < bytes.length; offset += 8192) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + 8192));
  }
  return btoa(binary);
}

export function decodeBase64(base64: string): Uint8Array<ArrayBuffer> {
  return Uint8Array.from(atob(base64), (char) => char.charCodeAt(0));
}

export function decodePcm16(bytes: Uint8Array, context: BaseAudioContext): AudioBuffer {
  const samples = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const buffer = context.createBuffer(1, Math.floor(samples.byteLength / 2), PLAYBACK_SAMPLE_RATE);
  const channel = buffer.getChannelData(0);
  for (let i = 0; i < channel.length; i++) {
    channel[i] = samples.getInt16(i * 2, true) / 32768;
  }
  return buffer;
}
