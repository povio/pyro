import type { MouseEventHandler, ReactNode, Ref } from 'react';
import { cn } from './cn';
import { renderIcon, type IconLike } from './icon';

export interface ListRowProps {
  /** Leading icon, or any element (an Avatar, a StatusDot). */
  icon?: IconLike;
  /** Small line above the title: a ticket key, a category. */
  overline?: ReactNode;
  title: ReactNode;
  /** A muted second line. */
  description?: ReactNode;
  /** Right-aligned slot: a Badge, a time, an AvatarStack. */
  trailing?: ReactNode;
  selected?: boolean;
  disabled?: boolean;
  /** Makes the row a button. */
  onClick?: MouseEventHandler<HTMLElement>;
  /** One-line compact row (28px) instead of the roomy default. */
  dense?: boolean;
  'aria-label'?: string;
  className?: string;
  ref?: Ref<any>;
}

/** A row in a list: icon, title, description, trailing slot. Selectable when it has onClick. */
export function ListRow({ icon, overline, title, description, trailing, selected, disabled, onClick, dense, className, ref, ...aria }: ListRowProps) {
  const multi = !dense && (description != null || overline != null);
  const cls = cn(
    'flex w-full select-none gap-2 rounded-sm px-2 text-left text-sm text-ink focus-ring-inset',
    multi ? 'items-start py-1.5' : cn('items-center', dense ? 'h-7' : 'min-h-8 py-1'),
    onClick && !selected && 'hover:bg-hover',
    selected && 'bg-blue-soft',
    disabled && 'pointer-events-none opacity-50',
    className,
  );
  const body = (
    <>
      {icon && <span className={cn('flex shrink-0 items-center justify-center', multi && 'mt-0.5')}>{renderIcon(icon, cn('size-3.5', selected ? 'text-blue-ink' : 'text-muted'))}</span>}
      <span className="flex min-w-0 flex-1 flex-col">
        {overline != null && <span className="truncate text-2xs text-muted">{overline}</span>}
        <span className={cn('truncate', multi && 'font-medium')}>{title}</span>
        {description != null && !dense && <span className="truncate text-xs text-muted">{description}</span>}
      </span>
      {trailing != null && <span className={cn('flex shrink-0 items-center gap-1.5 text-xs text-muted', multi && 'mt-0.5')}>{trailing}</span>}
    </>
  );
  if (onClick) {
    return (
      <button ref={ref} type="button" onClick={onClick} disabled={disabled} aria-current={selected ? 'true' : undefined} aria-label={aria['aria-label']} className={cls}>
        {body}
      </button>
    );
  }
  return (
    <div ref={ref} aria-current={selected ? 'true' : undefined} aria-label={aria['aria-label']} className={cls}>
      {body}
    </div>
  );
}
