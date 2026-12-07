import type { ReactNode } from 'react';
import { cn } from './cn';

export interface TableColumn<Row> {
  /** Unique key. Also the row field shown when there is no `render`. */
  key: string;
  header: ReactNode;
  /** Cell content. Default: `row[key]`. */
  render?: (row: Row, index: number) => ReactNode;
  /** CSS width: 120, "30%". Columns without one share the rest. */
  width?: number | string;
  align?: 'left' | 'right' | 'center';
  /** Mono text with tabular numbers: ids, sizes, timings. */
  mono?: boolean;
  /** Muted text. */
  muted?: boolean;
}

export interface TableProps<Row> {
  columns: TableColumn<Row>[];
  rows: Row[];
  /** A stable key for a row. */
  rowKey: (row: Row, index: number) => string;
  /** Makes rows clickable. */
  onRowClick?: (row: Row, index: number) => void;
  /** Key of the selected row. */
  selectedKey?: string | null;
  /** 28px rows instead of 32px. */
  compact?: boolean;
  /** Keep the header visible while the body scrolls (the table must sit in a scrolling box). Default true. */
  stickyHeader?: boolean;
  /** Shown instead of rows when there are none. */
  empty?: ReactNode;
  'aria-label'?: string;
  className?: string;
}

const aligns = { left: 'text-left', right: 'text-right', center: 'text-center' };

/** A simple data table: sticky header, row hover and selection. */
export function Table<Row>({ columns, rows, rowKey, onRowClick, selectedKey, compact, stickyHeader = true, empty, className, ...aria }: TableProps<Row>) {
  const pad = compact ? 'h-7 px-2.5' : 'h-8 px-3';
  return (
    <table aria-label={aria['aria-label']} className={cn('w-full border-separate border-spacing-0 text-sm', className)}>
      <thead>
        <tr>
          {columns.map((column) => (
            <th
              key={column.key}
              scope="col"
              style={column.width != null ? { width: column.width } : undefined}
              className={cn(
                'whitespace-nowrap border-b border-line bg-panel-2 text-xs font-medium text-muted',
                pad,
                aligns[column.align ?? 'left'],
                stickyHeader && 'sticky top-0 z-[1]',
              )}
            >
              {column.header}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {rows.length === 0 && empty != null && (
          <tr>
            <td colSpan={columns.length} className="px-3 py-6 text-center text-sm text-muted">
              {empty}
            </td>
          </tr>
        )}
        {rows.map((row, index) => {
          const key = rowKey(row, index);
          const selected = selectedKey != null && key === selectedKey;
          return (
            <tr
              key={key}
              aria-selected={selectedKey !== undefined ? selected : undefined}
              tabIndex={onRowClick ? 0 : undefined}
              onClick={onRowClick ? () => onRowClick(row, index) : undefined}
              onKeyDown={
                onRowClick
                  ? (event) => {
                      if (event.key === 'Enter' || event.key === ' ') {
                        event.preventDefault();
                        onRowClick(row, index);
                      }
                    }
                  : undefined
              }
              className={cn('group focus-ring-inset', selected ? 'bg-blue-soft' : onRowClick && 'hover:bg-hover')}
            >
              {columns.map((column) => (
                <td
                  key={column.key}
                  className={cn(
                    'border-b border-line',
                    pad,
                    aligns[column.align ?? 'left'],
                    column.mono && 'font-mono text-xs tnum',
                    column.muted && 'text-muted',
                  )}
                >
                  {column.render ? column.render(row, index) : ((row as Record<string, ReactNode>)[column.key] ?? null)}
                </td>
              ))}
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}
