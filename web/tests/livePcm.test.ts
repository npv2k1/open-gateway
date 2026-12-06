import { describe, expect, test } from 'bun:test';
import {
  decodeBase64,
  decodePcm16,
  encodeBase64,
  floatToPcm16,
  PcmResampler,
} from '../src/lib/live/pcm';

describe('Live Playground PCM', () => {
  test('clamps floats to the signed PCM16 range', () => {
    expect([-2, -1, -0.5, 0, 0.5, 1, 2].map(floatToPcm16))
      .toEqual([-32768, -32768, -16384, 0, 16384, 32767, 32767]);
  });

  test('resamples 48 kHz to 16 kHz across worklet blocks', () => {
    const resampler = new PcmResampler(48_000);
    const input = Float32Array.from({ length: 1920 }, (_, i) => (i % 3) / 2);
    const output: number[] = [];
    for (let offset = 0; offset < input.length; offset += 128) {
      resampler.push(input.subarray(offset, offset + 128), (sample) => output.push(sample));
    }
    expect(output).toHaveLength(640);
    expect(output.every((sample) => sample === 0.5)).toBe(true);
  });

  test('retains the fractional position at 44.1 kHz', () => {
    const resampler = new PcmResampler(44_100);
    const input = new Float32Array(4410).fill(0.25);
    const output: number[] = [];
    for (let offset = 0; offset < input.length; offset += 128) {
      resampler.push(input.subarray(offset, offset + 128), (sample) => output.push(sample));
    }
    expect(output).toHaveLength(1600);
    expect(output.every((sample) => sample === 0.25)).toBe(true);
  });

  test('round-trips base64 across encoding block boundaries', () => {
    const bytes = Uint8Array.from({ length: 20_001 }, (_, i) => i % 256);
    expect(decodeBase64(encodeBase64(bytes))).toEqual(bytes);
  });

  test('decodes signed little-endian PCM into a mono 24 kHz AudioBuffer', () => {
    const channel = new Float32Array(4);
    const context = {
      createBuffer(channels: number, length: number, rate: number) {
        expect([channels, length, rate]).toEqual([1, 4, 24_000]);
        return { getChannelData: (index: number) => {
          expect(index).toBe(0);
          return channel;
        } };
      },
    } as unknown as BaseAudioContext;
    const bytes = Uint8Array.of(42, 0, 128, 0, 0, 0, 64, 255, 127).subarray(1);
    decodePcm16(bytes, context);
    expect([...channel]).toEqual([-1, 0, 0.5, 32767 / 32768]);
  });
});
