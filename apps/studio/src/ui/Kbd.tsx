import type { ReactNode } from 'react';
import { cn } from './cn';
import { hotkeyLabel } from './hooks';

export interface KbdProps {
  /** A combo such as "mod+k": shown as Cmd K on macOS and Ctrl K elsewhere. */
  keys?: string;
  /** Or the literal text of one key. */
  children?: ReactNode;
  className?: string;
}

/** Key caps for a shortcut hint. */
export function Kbd({ keys, children, className }: KbdProps) {
  const parts: ReactNode[] = keys ? hotkeyLabel(keys) : [children];
  return (
    <span className={cn('inline-flex shrink-0 items-center gap-0.5', className)}>
      {parts.map((part, i) => (
        <kbd
          key={i}
          className="inline-flex h-4 min-w-4 items-center justify-center rounded-xs border border-line bg-panel-2 px-1 font-sans text-2xs font-medium leading-none text-muted"
        >
          {part}
        </kbd>
      ))}
    </span>
  );
}
