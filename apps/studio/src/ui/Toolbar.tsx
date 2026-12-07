import type { ComponentProps } from 'react';
import { cn } from './cn';

export interface ToolbarProps extends ComponentProps<'div'> {
  /** Draw it as a floating bar (border, shadow, rounded): canvas tools. Default: a flat row. */
  floating?: boolean;
  /** Gap between items. Default "sm" (4px). */
  gap?: 'none' | 'sm' | 'md';
}

const gaps = { none: 'gap-0', sm: 'gap-1', md: 'gap-2' };

/** A row of controls. Put a <Divider vertical /> between groups and <ToolbarSpacer /> to push right. */
export function Toolbar({ floating, gap = 'sm', className, children, ...rest }: ToolbarProps) {
  return (
    <div
      role="toolbar"
      className={cn('flex shrink-0 items-center', gaps[gap], floating && 'rounded-md border border-line bg-panel p-1 shadow-pop', className)}
      {...rest}
    >
      {children}
    </div>
  );
}

/** Takes the free space in a Toolbar (or any flex row), pushing what follows to the end. */
export function ToolbarSpacer({ className, ...rest }: ComponentProps<'span'>) {
  return <span className={cn('min-w-0 flex-1', className)} aria-hidden {...rest} />;
}
