import type { ReactNode } from 'react';
import { cn } from './cn';

export interface DividerProps {
  /** A vertical line between things in a row. Default horizontal. */
  vertical?: boolean;
  /** Text in the middle of a horizontal divider ("Opened pull request"). */
  label?: ReactNode;
  className?: string;
}

/** A hairline between groups. */
export function Divider({ vertical, label, className }: DividerProps) {
  if (vertical) return <span role="separator" aria-orientation="vertical" className={cn('mx-1 h-4 w-px shrink-0 self-center bg-line', className)} />;
  if (label != null) {
    return (
      <div role="separator" className={cn('flex items-center gap-3 text-xs text-muted', className)}>
        <span className="h-px flex-1 bg-line" />
        <span className="shrink-0">{label}</span>
        <span className="h-px flex-1 bg-line" />
      </div>
    );
  }
  return <div role="separator" className={cn('h-px w-full shrink-0 bg-line', className)} />;
}
