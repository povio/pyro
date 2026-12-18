import type { ReactNode } from 'react';
import { cn } from './cn';
import { renderIcon, type IconLike } from './icon';

export interface EmptyStateProps {
  icon?: IconLike;
  title: ReactNode;
  /** One or two plain sentences: what this place is for and how to fill it. */
  text?: ReactNode;
  /** A Button, or a few. */
  action?: ReactNode;
  /** Less padding, for small panels. */
  compact?: boolean;
  className?: string;
}

/** What a pane shows when there is nothing in it yet. */
export function EmptyState({ icon, title, text, action, compact, className }: EmptyStateProps) {
  return (
    <div className={cn('flex flex-col items-center justify-center text-center', compact ? 'gap-1.5 p-4' : 'gap-2 px-6 py-10', className)}>
      {icon && (
        <span className={cn('flex items-center justify-center rounded-md border border-line bg-panel-2 text-muted', compact ? 'size-7' : 'mb-1 size-9')}>
          {renderIcon(icon, compact ? 'size-3.5' : 'size-4')}
        </span>
      )}
      <div className="text-sm font-semibold text-ink">{title}</div>
      {text != null && <p className="max-w-80 text-sm text-muted">{text}</p>}
      {action != null && <div className={cn('flex items-center gap-2', compact ? 'mt-1' : 'mt-2')}>{action}</div>}
    </div>
  );
}
