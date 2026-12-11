import type { MouseEventHandler, ReactNode, Ref } from 'react';
import { cn } from './cn';
import { renderIcon, type IconLike } from './icon';

export interface PillProps {
  icon?: IconLike;
  /** Mono text, for branch names, commit ids and paths. */
  mono?: boolean;
  /** Something after the text: a count, a dot. */
  trailing?: ReactNode;
  /** Makes the pill a button. */
  onClick?: MouseEventHandler<HTMLElement>;
  /** Cut long text with an ellipsis at this width (CSS length). */
  maxWidth?: number | string;
  children?: ReactNode;
  className?: string;
  title?: string;
  'aria-label'?: string;
  ref?: Ref<any>;
}

/** A quiet rounded label with an optional icon. The home of branch names. */
export function Pill({ icon, mono, trailing, onClick, maxWidth, children, className, title, ref, ...rest }: PillProps) {
  const cls = cn(
    'inline-flex h-[22px] shrink-0 items-center gap-1.5 whitespace-nowrap rounded-full border border-line bg-panel-2 px-2 text-xs text-ink',
    onClick && 'transition-colors duration-150 hover:border-line-strong hover:bg-panel-3',
    className,
  );
  const body = (
    <>
      {renderIcon(icon, 'size-3 shrink-0 text-muted')}
      <span className={cn('truncate', mono && 'font-mono text-[11.5px]')}>{children}</span>
      {trailing}
    </>
  );
  const style = maxWidth != null ? { maxWidth } : undefined;
  if (onClick) {
    return (
      <button ref={ref} type="button" title={title} onClick={onClick} className={cls} style={style} {...rest}>
        {body}
      </button>
    );
  }
  return (
    <span ref={ref} title={title} className={cls} style={style} {...rest}>
      {body}
    </span>
  );
}
