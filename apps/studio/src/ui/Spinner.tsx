import { cn } from './cn';

export interface SpinnerProps {
  /** Pixel size. Default 14. */
  size?: number;
  /** Accessible name. Omit when the spinner sits next to text that already says what is happening. */
  label?: string;
  className?: string;
}

/** A small turning ring. Takes the current text colour. */
export function Spinner({ size = 14, label, className }: SpinnerProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2.5"
      strokeLinecap="round"
      className={cn('shrink-0 animate-spin', className)}
      role={label ? 'img' : undefined}
      aria-label={label}
      aria-hidden={label ? undefined : true}
    >
      <circle cx="12" cy="12" r="9" opacity="0.22" />
      <path d="M21 12a9 9 0 0 0-9-9" />
    </svg>
  );
}
