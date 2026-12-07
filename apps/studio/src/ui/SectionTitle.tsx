import type { ReactNode } from 'react';
import { cn } from './cn';

export interface SectionTitleProps {
  children: ReactNode;
  /** A count or short note after the title. */
  meta?: ReactNode;
  /** Right-aligned: an IconButton, a Link. */
  actions?: ReactNode;
  /** Heading level for assistive tech. Default 3. */
  level?: 2 | 3 | 4;
  className?: string;
}

/** The small heading over a group of fields or rows. */
export function SectionTitle({ children, meta, actions, level = 3, className }: SectionTitleProps) {
  const Heading = `h${level}` as 'h2' | 'h3' | 'h4';
  return (
    <div className={cn('flex min-h-6 items-center gap-2', className)}>
      <Heading className="truncate text-xs font-semibold text-ink">{children}</Heading>
      {meta != null && <span className="shrink-0 text-xs text-muted">{meta}</span>}
      {actions != null && <div className="ml-auto flex shrink-0 items-center gap-0.5">{actions}</div>}
    </div>
  );
}
