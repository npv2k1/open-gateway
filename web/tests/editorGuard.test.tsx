import { afterAll, afterEach, beforeEach, expect, test } from 'bun:test';
import { Window } from 'happy-dom';
import { act, useState } from 'react';

const browser = new Window({ url: 'http://localhost/_gateway/' });
const globals = {
  window: browser,
  ...Object.fromEntries(
    [
      'document',
      'HTMLElement',
      'HTMLInputElement',
      'Element',
      'Node',
      'MutationObserver',
      'Event',
      'NodeFilter',
      'CustomEvent',
      'DocumentFragment',
    ].map((key) => [key, browser[key]]),
  ),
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

const { createRoot } = await import('react-dom/client');
const { useEditorGuard } = await import('../src/hooks/useEditorGuard');
const { useRouter } = await import('../src/lib/router');

function Editor() {
  const { route, navigate, closeEdit } = useRouter();
  const [name, setName] = useState('initial');
  const { requestClose, discardDialog } = useEditorGuard(!!route.query.edit, { name });
  if (!route.query.edit) return <span>{route.tab}</span>;
  return (
    <>
      <output>{name}</output>
      <button onClick={() => setName('changed')}>Change</button>
      <button onClick={() => requestClose(closeEdit)}>Close editor</button>
      <button onClick={() => navigate('usage')}>Navigate</button>
      {discardDialog}
    </>
  );
}

const host = document.body.appendChild(document.createElement('div'));
let root: ReturnType<typeof createRoot>;
beforeEach(async () => {
  window.history.replaceState(null, '', '/_gateway/');
  window.history.pushState(null, '', '/_gateway/?edit=example');
  root = createRoot(host);
  await act(async () => root.render(<Editor />));
});
afterEach(async () => {
  await act(async () => root.unmount());
});

async function click(label: string) {
  const button = [...document.querySelectorAll('button')].find((b) => b.textContent === label);
  expect(button).toBeDefined();
  await act(async () => button!.click());
}

test('closing an unchanged editor needs no confirmation', async () => {
  await click('Close editor');
  expect(host.textContent).toBe('overview');
  expect(document.querySelector('[role=dialog]')).toBeNull();
});

for (const action of ['Close editor', 'Navigate', 'Back']) {
  test(action + ' waits for confirmation and Keep editing preserves the changes', async () => {
    const leave = async () => {
      if (action !== 'Back') return click(action);
      await act(async () => {
        window.history.back();
        await browser.happyDOM.waitUntilComplete();
      });
    };
    await click('Change');
    await leave();
    expect(document.querySelector('[role=dialog]')?.textContent).toContain(
      'Discard unsaved changes?',
    );
    await click('Keep editing');
    expect(window.location.search).toBe('?edit=example');
    expect(host.querySelector('output')?.textContent).toBe('changed');
    await leave();
    await click('Discard');
    await act(async () => browser.happyDOM.waitUntilComplete());
    expect(host.textContent).toBe(action === 'Navigate' ? 'usage' : 'overview');
    expect(window.location.search).toBe('');
  });
}
