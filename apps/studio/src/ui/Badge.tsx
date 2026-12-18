import type { ReactNode } from 'react';
import { cn } from './cn';
import { renderIcon, type IconLike } from './icon';
import { toneSoft, toneSolid, type Tone } from './styles';

export interface BadgeProps {
  tone?: Tone;
  /** soft: tinted background (default). solid: filled, for counts and things that must be seen. */
  variant?: 'soft' | 'solid';
  icon?: IconLike;
  /** Small coloured dot before the text. */
  dot?: boolean;
  children?: ReactNode;
  className?: string;
  title?: string;
}

/** A short status label: "Ready", "3 failing", "Needs answer". */
export function Badge({ tone = 'neutral', variant = 'soft', icon, dot, children, className, title }: BadgeProps) {
  return (
    <span
      title={title}
      className={cn(
        'inline-flex h-[18px] min-w-[18px] shrink-0 items-center justify-center gap-1 whitespace-nowrap rounded-xs border px-1.5 text-2xs font-medium leading-none tnum',
        variant === 'solid' ? toneSolid[tone] : toneSoft[tone],
        className,
      )}
    >
      {dot && <span className="size-1.5 shrink-0 rounded-full bg-current" aria-hidden />}
      {renderIcon(icon, 'size-3 shrink-0')}
      {children}
    </span>
  );
}
