import equal from 'fast-deep-equal';
import { produce } from 'immer';
import type { GatewayConfig, CaptureConfig } from '../../types';

export function editDraft(config: GatewayConfig, update: (value: GatewayConfig) => void) {
  return produce(config, (value) => {
    update(value);
  });
}

export function sameConfig(a: unknown, b: unknown) {
  return equal(a, b);
}

// Only rebase the section that was saved. Keep concurrent edits to that section too.
export function mergeCapture(current: GatewayConfig, base: GatewayConfig, capture: CaptureConfig) {
  return sameConfig(current.capture, base.capture) ? { ...current, capture } : current;
}
