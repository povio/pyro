import type { ComponentProps, ReactNode } from 'react';
import { cn } from './cn';
import { renderIcon, type IconLike } from './icon';

export interface PanelHeaderProps {
  title: ReactNode;
  icon?: IconLike;
  /** Muted text after the title: a count, a scope. */
  meta?: ReactNode;
  /** Right-aligned actions: IconButtons, a small Button. */
  actions?: ReactNode;
  /** Draw the bottom border. Default true. */
  divider?: boolean;
  className?: string;
}

/** The 36px bar at the top of a panel. */
export function PanelHeader({ title, icon, meta, actions, divider = true, className }: PanelHeaderProps) {
  return (
    <div className={cn('flex h-9 shrink-0 items-center gap-2 pl-3 pr-1.5', divider && 'border-b border-line', className)}>
      {renderIcon(icon, 'size-3.5 shrink-0 text-muted')}
      <h3 className="min-w-0 truncate text-sm font-semibold text-ink">{title}</h3>
      {meta != null && <span className="shrink-0 text-xs text-muted">{meta}</span>}
      <div className="ml-auto flex shrink-0 items-center gap-0.5">{actions}</div>
    </div>
  );
}

export interface PanelProps extends Omit<ComponentProps<'section'>, 'title'> {
  /** Shorthand for a <PanelHeader title=...>. For more control pass `header`. */
  title?: ReactNode;
  icon?: IconLike;
  meta?: ReactNode;
  actions?: ReactNode;
  /** A custom header node, replacing the shorthand. */
  header?: ReactNode;
  /** A bar under the body. */
  footer?: ReactNode;
  /** Pad the body. Default false: lists and trees run edge to edge. */
  padded?: boolean;
  /** Draw a border and round the corners (a floating panel). Default: a flat pane meant to fill a layout cell. */
  framed?: boolean;
  /** Let the body scroll. Default true. */
  scroll?: boolean;
  bodyClassName?: string;
}

/** A surface with an optional header: the building block of every pane. */
export function Panel({ title, icon, meta, actions, header, footer, padded, framed, scroll = true, className, bodyClassName, children, ...rest }: PanelProps) {
  return (
    <section className={cn('flex min-h-0 min-w-0 flex-col bg-panel', framed && 'rounded-md border border-line', className)} {...rest}>
      {header ?? (title != null && <PanelHeader title={title} icon={icon} meta={meta} actions={actions} />)}
      <div className={cn('min-h-0 flex-1', scroll && 'overflow-auto scroll-thin', padded && 'p-3', bodyClassName)}>{children}</div>
      {footer != null && <div className="shrink-0 border-t border-line">{footer}</div>}
    </section>
  );
}
