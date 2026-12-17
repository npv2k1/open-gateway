import { expect, test } from 'bun:test';
import { renderToStaticMarkup as render } from 'react-dom/server';
import { DataTable } from '../src/shared/ui/DataTable';
import { EditorSections } from '../src/shared/ui/EditorSections';
import { issueKeys } from '../src/features/virtual-keys/batch';

const table = {
  label: 'Requests',
  rowId: (row: string) => row,
  columns: [
    { header: 'Name', render: (row: string) => row },
    {
      header: 'Length',
      sortValue: (row: string) => row.length,
      render: (row: string) => row.length,
    },
  ],
  empty: 'No matching requests',
  loading: false,
};

test('tables expose real headers, labels and only the allowed sort controls', () => {
  const html = render(<DataTable {...table} data={['first', 'second']} />);
  expect(html).toContain('<caption class="sr-only">Requests</caption>');
  expect(html.match(/scope="col"/g)).toHaveLength(2);
  expect(html.match(/<button/g)).toHaveLength(1);
  expect(html.indexOf('first')).toBeLessThan(html.indexOf('second'));
});

test('loading, empty and failed loads are distinct', () => {
  const pending = render(<DataTable {...table} data={[]} loading />);
  expect(pending).toContain('Loading requests');
  expect(pending).not.toContain(table.empty);
  expect(render(<DataTable {...table} data={[]} />)).toContain(table.empty);
  const failed = render(<DataTable {...table} data={[]} error="Unavailable" retry={() => {}} />);
  expect(failed).toContain('role="alert"');
  expect(failed).toContain('Retry');
  expect(failed).not.toContain(table.empty);
});

test('a failed refresh keeps existing rows visible', () => {
  const html = render(<DataTable {...table} data={['existing']} error="Unavailable" />);
  expect(html).toContain('existing');
  expect(html).toContain('Unavailable');
});

test('editor navigation references only visible sections and keeps their fields mounted', () => {
  const html = render(
    <EditorSections
      sections={[
        { title: 'General', content: <input name="model" /> },
        false,
        { title: 'Access', content: <input name="access" /> },
      ]}
    />,
  );
  const targets = [...html.matchAll(/aria-controls="([^"]+)"/g)];
  expect(targets.length).toBe(2);
  for (const [, id] of targets) expect(html).toContain('id="' + id + '"');
  expect(html.match(/<input/g)).toHaveLength(2);
});

test('batch failure returns issued keys and leaves only failed and unattempted names', async () => {
  const calls: string[] = [];
  const batch = await issueKeys(['alice', 'bob', 'carol'], async (name) => {
    calls.push(name);
    if (name === 'bob') throw new Error('offline');
    return { name, raw_key: 'fixture' };
  });
  expect(calls).toEqual(['alice', 'bob']);
  expect(batch.issued).toEqual([{ name: 'alice', raw_key: 'fixture' }]);
  expect(batch.remaining).toEqual(['bob', 'carol']);
  expect(batch.error).toBe('offline');
});

test('a complete batch preserves issuance order', async () => {
  const result = await issueKeys(['a', 'b'], async (name) => ({ name, raw_key: 'fixture' }));
  expect(result.issued.map((item) => item.name)).toEqual(['a', 'b']);
  expect(result.remaining).toEqual([]);
  expect(result.error).toBeNull();
});
