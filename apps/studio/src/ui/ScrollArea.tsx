import type { ComponentProps } from 'react';
import { cn } from './cn';

export interface ScrollAreaProps extends ComponentProps<'div'> {
  /** Which way it scrolls. Default "y". */
  axis?: 'y' | 'x' | 'both';
}

/** A scrolling box with thin, quiet scrollbars. Give it a height through its parent (flex-1 min-h-0) or className. */
export function ScrollArea({ axis = 'y', className, children, ...rest }: ScrollAreaProps) {
  return (
    <div
      className={cn(
        'min-h-0 min-w-0 scroll-thin',
        axis === 'y' && 'overflow-y-auto overflow-x-hidden',
        axis === 'x' && 'overflow-x-auto overflow-y-hidden',
        axis === 'both' && 'overflow-auto',
        className,
      )}
      {...rest}
    >
      {children}
    </div>
  );
}
