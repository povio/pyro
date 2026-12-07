import type { ComponentProps } from 'react';
import { cn } from './cn';

export interface CardProps extends ComponentProps<'div'> {
  /** Inner padding. Default "md" (12px). */
  padding?: 'none' | 'sm' | 'md';
  /** Hover and focus styling for a card that can be clicked. Give it onClick. */
  interactive?: boolean;
  selected?: boolean;
  /** Sits on the canvas or the page background: adds a faint shadow. */
  raised?: boolean;
}

const paddings = { none: '', sm: 'p-2', md: 'p-3' };

/** A bordered surface for one thing: a ticket, a test run, a migration. */
export function Card({ padding = 'md', interactive, selected, raised, className, children, onClick, ...rest }: CardProps) {
  return (
    <div
      onClick={onClick}
      role={interactive ? 'button' : undefined}
      tabIndex={interactive ? 0 : undefined}
      onKeyDown={
        interactive
          ? (event) => {
              if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault();
                event.currentTarget.click();
              }
            }
          : undefined
      }
      className={cn(
        'rounded-md border bg-panel text-ink',
        paddings[padding],
        selected ? 'border-blue shadow-[0_0_0_1px_var(--color-blue)]' : 'border-line',
        interactive && !selected && 'transition-colors duration-150 hover:border-line-strong',
        raised && !selected && 'shadow-raise',
        className,
      )}
      {...rest}
    >
      {children}
    </div>
  );
}
