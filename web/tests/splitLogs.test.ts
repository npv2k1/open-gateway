import { expect, test } from 'bun:test';
import { groupSplitRows } from '../src/lib/splitLogs';
import type { UsageLogRow } from '../src/types';

test('groups Split calls under their parent and keeps children visible on other pages', () => {
  const row = (id: string, parent?: string) => ({
    request_id: id,
    split_parent_id: parent,
  } as UsageLogRow);
  const rows = [row('later'), row('parent'), row('ordinary'), row('worker', 'parent'), row('orphan', 'previous-page'), row('planner', 'parent')];
  expect(groupSplitRows(rows).map(({ request_id }) => request_id)).toEqual([
    'later', 'parent', 'worker', 'planner', 'ordinary', 'orphan',
  ]);
});
