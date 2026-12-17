import { afterEach, beforeEach, expect, test } from 'bun:test';
import { act, useState } from 'react';
import { setupDom } from './dom';

const browser = setupDom();
const { createRoot } = await import('react-dom/client');
const { Select, SelectGroup, SelectItem, MultiSelect } = await import('../src/shared/ui/Select');
const { Drawer } = await import('../src/shared/ui/Dialog');
const host = document.body.appendChild(document.createElement('div'));
let root: ReturnType<typeof createRoot>;
beforeEach(() => {
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
});

async function press(target: Element, key: string) {
  await act(async () => {
    target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
    await browser.happyDOM.waitUntilComplete();
  });
}

function Filter() {
  const [value, setValue] = useState('');
  return (
    <Select aria-label="Filter" value={value} onValueChange={setValue}>
      <SelectItem value="">All pools</SelectItem>
      <SelectItem value="one">Pool one</SelectItem>
      <SelectItem value={2}>Pool two</SelectItem>
    </Select>
  );
}

test('keyboard selection and empty reset use the option label', async () => {
  await act(async () => root.render(<Filter />));
  const trigger = host.querySelector('button')!;
  expect(trigger.textContent).toBe('All pools');
  await press(trigger, 'Enter');
  const choices = document.querySelectorAll('[role=option]');
  expect(choices.length).toBe(3);
  await press(choices[2], 'Enter');
  expect(trigger.textContent).toBe('Pool two');
  await press(trigger, 'Enter');
  await press(document.querySelector('[role=option]')!, 'Enter');
  expect(trigger.textContent).toBe('All pools');
});

function Grouped() {
  const [value, setValue] = useState('combo:fast');
  return (
    <Select aria-label="Target" value={value} onValueChange={setValue}>
      <SelectGroup label="Providers">
        <SelectItem value="provider:openai">openai</SelectItem>
      </SelectGroup>
      <SelectGroup label="Combos">
        <SelectItem value="combo:fast">fast</SelectItem>
      </SelectGroup>
    </Select>
  );
}

test('grouped items show their label and group headings', async () => {
  await act(async () => root.render(<Grouped />));
  const trigger = host.querySelector('button')!;
  expect(trigger.textContent).toBe('fast');
  await press(trigger, 'Enter');
  expect([...document.querySelectorAll('[role=group]')].map((g) => g.firstElementChild?.textContent)).toEqual([
    'Providers',
    'Combos',
  ]);
  await press(document.querySelector('[role=option]')!, 'Enter');
  expect(trigger.textContent).toBe('openai');
});

test('Escape closes the dropdown before the drawer', async () => {
  let closed = false;
  await act(async () =>
    root.render(
      <Drawer
        open
        onOpenChange={() => {
          closed = true;
        }}
        title="Edit"
      >
        <Filter />
      </Drawer>,
    ),
  );
  const trigger = document.querySelector('[role=combobox]')!;
  await press(trigger, 'ArrowDown');
  expect(trigger.getAttribute('aria-expanded')).toBe('true');
  await press(document.querySelector('[role=option]')!, 'Escape');
  expect(trigger.getAttribute('aria-expanded')).toBe('false');
  expect(closed).toBe(false);
});

test('multi-select keeps the menu open across checks and allows clearing', async () => {
  function Servers() {
    const [servers, setServers] = useState<string[]>([]);
    return (
      <MultiSelect
        aria-label="Servers"
        value={servers}
        onValueChange={setServers}
        options={['one', 'two']}
        placeholder="None"
      />
    );
  }
  await act(async () => root.render(<Servers />));
  const trigger = host.querySelector('button')!;
  await press(trigger, 'Enter');
  const choices = document.querySelectorAll<HTMLElement>('[role=menuitemcheckbox]');
  expect(choices.length).toBe(2);
  for (const choice of choices) await act(async () => choice.click());
  expect(trigger.textContent).toContain('one, two');
  expect(trigger.getAttribute('aria-expanded')).toBe('true');
  for (const choice of choices) await act(async () => choice.click());
  expect(trigger.textContent).toBe('None');
});

test('required filters preserve empty form values and disabled controls stay closed', async () => {
  await act(async () =>
    root.render(
      <form>
        <Select required value="" onValueChange={() => {}}>
          <SelectItem value="">Select combo</SelectItem>
          <SelectItem value="fast">Fast</SelectItem>
        </Select>
        <Select disabled value="fast" onValueChange={() => {}}>
          <SelectItem value="fast">Fast</SelectItem>
        </Select>
      </form>,
    ),
  );
  const input = host.querySelector('select')!;
  expect(input.required).toBe(true);
  expect(input.value).toBe('');
  expect(host.querySelectorAll('button')[1].disabled).toBe(true);
});

test('reduced motion skips the menu entrance animation', async () => {
  browser.happyDOM.settings.device.prefersReducedMotion = 'reduce';
  try {
    await act(async () => root.render(<Filter />));
    await act(async () => {
      host
        .querySelector('button')!
        .dispatchEvent(
          new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
        );
    });
    expect(document.querySelector('[role=listbox]')!.getAnimations()).toHaveLength(0);
  } finally {
    browser.happyDOM.settings.device.prefersReducedMotion = 'no-preference';
  }
});
