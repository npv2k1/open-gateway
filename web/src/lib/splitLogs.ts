import type { UsageLogRow } from '../types';

export function groupSplitRows(rows: UsageLogRow[]): UsageLogRow[] {
  const groups = new Map<string, { parents: UsageLogRow[]; children: UsageLogRow[] }>();
  for (const row of rows) {
    const id = row.split_parent_id ?? row.request_id;
    const group = groups.get(id) ?? { parents: [], children: [] };
    if (row.split_parent_id) {
      group.children.push(row);
    } else {
      group.parents.push(row);
    }
    groups.set(id, group);
  }
  return [...groups.values()].flatMap(({ parents, children }) => [...parents, ...children]);
}
