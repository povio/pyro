import type { ReactNode } from 'react';
import { ArrowDownRight, ArrowUpRight } from 'lucide-react';
import { cn } from './cn';
import { renderIcon, type IconLike } from './icon';
import { toneText, type Tone } from './styles';

export interface StatProps {
  label: ReactNode;
  value: ReactNode;
  icon?: IconLike;
  /** A change next to the value: "+2", "12%". `direction` picks the arrow, `tone` the colour. */
  delta?: { text: ReactNode; direction?: 'up' | 'down'; tone?: Tone };
  /** A muted line under the value. */
  hint?: ReactNode;
  className?: string;
}

/** One number with its label: "In progress 3". */
export function Stat({ label, value, icon, delta, hint, className }: StatProps) {
  return (
    <div className={cn('flex min-w-0 flex-col gap-0.5', className)}>
      <div className="flex items-center gap-1.5 text-xs text-muted">
        {renderIcon(icon, 'size-3.5 shrink-0')}
        <span className="truncate">{label}</span>
      </div>
      <div className="flex items-baseline gap-2">
        <span className="text-xl font-semibold tracking-tight text-ink tnum">{value}</span>
        {delta && (
          <span className={cn('inline-flex items-center gap-0.5 text-xs font-medium', toneText[delta.tone ?? 'neutral'])}>
            {delta.direction === 'up' && <ArrowUpRight className="size-3" aria-hidden />}
            {delta.direction === 'down' && <ArrowDownRight className="size-3" aria-hidden />}
            {delta.text}
          </span>
        )}
      </div>
      {hint != null && <div className="truncate text-xs text-muted">{hint}</div>}
    </div>
  );
}
