import { useState, type ReactNode } from 'react';
import {
  getCoreRowModel,
  getSortedRowModel,
  useReactTable,
  type SortingState,
} from '@tanstack/react-table';
import { ArrowDown, ArrowUp, ArrowUpDown } from 'lucide-react';
import { cn } from '../lib/cn';
import { ErrorState } from './Feedback';

interface Column<T> {
  header: string;
  align?: 'right' | 'left';
  className?: string;
  render: (row: T) => ReactNode;
  // Only enable local sorting for complete datasets.
  sortValue?: (row: T) => string | number;
}

interface Props<T> {
  compact?: boolean;
  label: string;
  data: T[];
  columns: Column<T>[];
  rowId: (row: T) => string;
  onOpen?: (row: T) => void;
  loading: boolean;
  empty: ReactNode;
  error?: string;
  retry?: () => void;
}

export function DataTable<T>({
  compact,
  label,
  data,
  columns,
  rowId,
  onOpen,
  loading,
  empty,
  error,
  retry,
}: Props<T>) {
  const [sorting, setSorting] = useState<SortingState>([]);
  const table = useReactTable({
    data,
    columns: columns.map(({ header, sortValue }) => ({
      id: header,
      header,
      accessorFn: sortValue,
      enableSorting: !!sortValue,
    })),
    getRowId: rowId,
    state: { sorting },
    onSortingChange: setSorting,
    getCoreRowModel: getCoreRowModel(),
    getSortedRowModel: getSortedRowModel(),
    autoResetPageIndex: false,
    enableMultiSort: false,
  });

  return (
    <>
      {error && <ErrorState message={error} onRetry={retry} />}
      <div
        className="overflow-x-auto focus-visible:outline-blue-500"
        role="region"
        aria-label={label}
        tabIndex={0}
      >
        <table aria-busy={loading} className="w-full text-xs">
          <caption className="sr-only">{label}</caption>
          <thead className="border-b border-divider bg-row-hover text-muted-text">
            <tr>
              {table.getFlatHeaders().map(({ column, id, index }) => {
                const direction = column.getIsSorted();
                const Icon =
                  direction === 'asc' ? ArrowUp : direction === 'desc' ? ArrowDown : ArrowUpDown;
                return (
                  <th
                    key={id}
                    scope="col"
                    aria-sort={
                      direction ? (direction === 'asc' ? 'ascending' : 'descending') : undefined
                    }
                    className={cn(
                      'px-4 py-2.5 text-left font-medium whitespace-nowrap',
                      compact && 'px-1.5 whitespace-normal 2xl:px-3',
                      columns[index].align === 'right' && 'text-right',
                    )}
                  >
                    {column.getCanSort() ? (
                      <button
                        type="button"
                        onClick={column.getToggleSortingHandler()}
                        className="inline-flex items-center gap-1 hover:text-action-text"
                      >
                        {column.id}
                        <Icon aria-hidden className="size-3" />
                      </button>
                    ) : (
                      column.id
                    )}
                  </th>
                );
              })}
            </tr>
          </thead>
          <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
            {table.getRowModel().rows.map((row) => (
              <tr
                key={row.id}
                className={cn(
                  'hover:bg-row-hover focus-within:bg-row-hover',
                  onOpen && 'cursor-pointer',
                )}
                onClick={
                  onOpen &&
                  ((event) => {
                    if (!(event.target as Element).closest('a,button,input,select,textarea'))
                      onOpen(row.original);
                  })
                }
              >
                {columns.map((col) => (
                  <td
                    key={col.header}
                    className={cn(
                      'px-4 py-2.5',
                      compact && 'px-1.5 2xl:px-3',
                      col.align === 'right' && 'text-right',
                      col.className,
                    )}
                  >
                    {col.render(row.original)}
                  </td>
                ))}
              </tr>
            ))}
            {!data.length && !error && (
              <tr>
                <td colSpan={columns.length} className="p-8 text-center text-muted-text">
                  <div role="status">
                    {loading ? 'Loading ' + label.toLowerCase() + '…' : empty}
                  </div>
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
    </>
  );
}
