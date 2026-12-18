import type { ReactNode } from 'react';
import { cn } from './cn';

export interface KeyValueItem {
  label: ReactNode;
  value: ReactNode;
  /** Mono value: a branch, a commit id, a path. */
  mono?: boolean;
}

export interface KeyValueProps {
  items: KeyValueItem[];
  /** Width of the label column in px. Default 96. */
  labelWidth?: number;
  /** Labels above values instead of beside them. */
  stacked?: boolean;
  className?: string;
}

/** A definition list: label on the left, value on the right. */
export function KeyValue({ items, labelWidth = 96, stacked, className }: KeyValueProps) {
  return (
    <dl className={cn('flex flex-col', stacked ? 'gap-2.5' : 'gap-1.5', className)}>
      {items.map((item, index) => (
        <div key={index} className={cn('flex min-w-0', stacked ? 'flex-col gap-0.5' : 'items-baseline gap-3')}>
          <dt className="shrink-0 text-xs text-muted" style={stacked ? undefined : { width: labelWidth }}>
            {item.label}
          </dt>
          <dd className={cn('min-w-0 flex-1 break-words text-sm text-ink', item.mono && 'font-mono text-xs')}>{item.value}</dd>
        </div>
      ))}
    </dl>
  );
}
