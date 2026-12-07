import { cn } from './cn';
import { toneFill, type Tone } from './styles';

export interface ProgressProps {
  /** 0 to `max`. */
  value: number;
  max?: number;
  tone?: Tone;
  /** Bar thickness. */
  size?: 'sm' | 'md';
  /** Accessible name, for example "Running tests". */
  label?: string;
  className?: string;
}

/** A determinate progress bar. */
export function Progress({ value, max = 100, tone = 'blue', size = 'sm', label, className }: ProgressProps) {
  const pct = max > 0 ? Math.min(100, Math.max(0, (value / max) * 100)) : 0;
  return (
    <div
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={max}
      aria-valuenow={Math.round(value)}
      className={cn('w-full overflow-hidden rounded-full bg-panel-3', size === 'sm' ? 'h-1' : 'h-1.5', className)}
    >
      <div
        className={cn('h-full rounded-full transition-[width] duration-150', toneFill[tone === 'neutral' ? 'neutral' : tone])}
        style={{ width: `${pct}%` }}
      />
    </div>
  );
}
