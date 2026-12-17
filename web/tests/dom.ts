import { afterAll } from 'bun:test';
import { Window } from 'happy-dom';

export function setupDom() {
  const browser = new Window({ url: 'http://localhost/_gateway/' });
  const globals = {
    window: browser,
    ...Object.fromEntries(
      [
        'document',
        'HTMLElement',
        'HTMLInputElement',
        'HTMLFormElement',
        'Element',
        'Node',
        'HTMLSelectElement',
        'HTMLOptionElement',
        'ResizeObserver',
        'PointerEvent',
        'KeyboardEvent',
        'SVGElement',
        'MutationObserver',
        'Event',
        'NodeFilter',
        'CustomEvent',
        'DocumentFragment',
      ].map((key) => [key, browser[key]]),
    ),
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
    getComputedStyle: browser.getComputedStyle.bind(browser),
    IS_REACT_ACT_ENVIRONMENT: true,
  };
  const originals = Object.getOwnPropertyDescriptors(globalThis);
  Object.assign(globalThis, globals);
  afterAll(async () => {
    await browser.happyDOM.close();
    for (const key of Object.keys(globals)) {
      if (originals[key]) Object.defineProperty(globalThis, key, originals[key]);
      else Reflect.deleteProperty(globalThis, key);
    }
  });

  return browser;
}
