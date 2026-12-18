import type { ReactNode } from 'react';
import { cn } from './cn';
import { toneFill, type Tone } from './styles';

export interface StatusDotProps {
  tone?: Tone;
  /** A soft pulse for things that are happening now (an agent running). */
  pulse?: boolean;
  /** Hollow ring instead of a filled dot (not started). */
  hollow?: boolean;
  /** Text after the dot. Without it, pass `label` for an accessible name. */
  children?: ReactNode;
  label?: string;
  className?: string;
}

/** A small coloured dot, alone or before a status word. */
export function StatusDot({ tone = 'neutral', pulse, hollow, children, label, className }: StatusDotProps) {
  const dot = (
    <span className="relative inline-flex size-2 shrink-0">
      {pulse && <span className={cn('absolute inset-0 animate-ping rounded-full opacity-60', toneFill[tone])} aria-hidden />}
      <span
        className={cn(
          'relative size-2 rounded-full',
          hollow ? 'border-[1.5px] border-faint bg-transparent' : toneFill[tone],
        )}
        role={label && !children ? 'img' : undefined}
        aria-label={label && !children ? label : undefined}
      />
    </span>
  );
  if (children == null) return <span className={cn('inline-flex items-center', className)}>{dot}</span>;
  return (
    <span className={cn('inline-flex items-center gap-1.5 whitespace-nowrap text-xs text-muted', className)}>
      {dot}
      <span>{children}</span>
    </span>
  );
}
