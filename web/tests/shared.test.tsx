import { expect, test } from 'bun:test';
import { renderToStaticMarkup as render } from 'react-dom/server';
import { ApiAuthError, ConfigConflictError } from '../src/lib/api';
import { createQueryClient } from '../src/shared/Providers';
import { cn } from '../src/shared/lib/cn';
import { formatDurationMs, formatNumber, formatRate } from '../src/shared/lib/format';
import { Button, ErrorState, Field, Input, StatusBadge } from '../src/shared/ui';

test('classes respect conditional styles and overrides', () => {
  expect(cn('p-2 dark:p-3', false && 'hidden', { 'p-4': true })).toBe('dark:p-3 p-4');
});

test('metrics distinguish zero, missing and invalid values', () => {
  expect(formatNumber(0)).toBe('0');
  expect(formatNumber(1234)).toBe('1,234');
  expect(formatNumber(null)).toBe('—');
  expect(formatRate(0, 10)).toBe('0%');
  expect(formatRate(1, 3)).toBe('33.3%');
  expect(formatRate(1, 0)).toBe('—');
  expect(formatDurationMs(Infinity)).toBe('—');
  expect(formatDurationMs(999)).toBe('999 ms');
  expect(formatDurationMs(1250)).toBe('1.25 s');
});

test('loading button stays labelled and prevents submission', () => {
  const html = render(<Button loading>Apply</Button>);
  expect(html).toContain('type="button"');
  expect(html).toContain('disabled');
  expect(html).toContain('aria-busy="true"');
  expect(html).toContain('Apply');
  expect(render(<Button type="submit">Save</Button>)).toContain('type="submit"');
});

test('field binds label and error to input and replaces hint', () => {
  const html = render(
    <Field label="Model" hint="Select a model" error="Required">
      {(attrs) => <Input {...attrs} />}
    </Field>,
  );
  const id = html.match(/for="([^"]+)"/)?.[1];
  expect(id).toBeTruthy();
  expect(html).toContain('id="' + id + '"');
  expect(html).toContain('aria-describedby="' + id + '-description"');
  expect(html).toContain('id="' + id + '-description"');
  expect(html).toContain('aria-invalid="true"');
  expect(html).not.toContain('Select a model');
});

test('feedback uses text labels and optional retry', () => {
  expect(render(<StatusBadge status="unhealthy" />)).toContain('unhealthy');
  expect(render(<ErrorState message="Failed" />)).not.toContain('Retry');
  expect(render(<ErrorState message="Failed" onRetry={() => {}} />)).toContain('Retry');
});

test('query clients isolate data and avoid retrying auth or config errors', () => {
  const client = createQueryClient();
  client.setQueryData(['status'], true);
  expect(createQueryClient().getQueryData(['status'])).toBeUndefined();
  const retry = client.getDefaultOptions().queries?.retry;
  if (typeof retry !== 'function') throw new Error('Missing retry policy');
  expect(retry(0, new ApiAuthError())).toBe(false);
  expect(retry(0, new ConfigConflictError())).toBe(false);
  expect(retry(0, new Error())).toBe(true);
  expect(retry(1, new Error())).toBe(false);
  client.clear();
});
