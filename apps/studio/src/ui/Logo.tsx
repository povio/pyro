import { cn } from './cn';

export interface LogoProps {
  /** Pixel size of the mark. Default 22. */
  size?: number;
  /** Show the "Pyro Studio" wordmark next to the mark. */
  wordmark?: boolean;
  className?: string;
}

/** The Pyro mark. Its colours are the brand's and do not follow the theme. */
export function Logo({ size = 22, wordmark, className }: LogoProps) {
  return (
    <span className={cn('inline-flex shrink-0 items-center gap-2', className)}>
      <svg
        xmlns="http://www.w3.org/2000/svg"
        viewBox="0 0 64 64"
        width={size}
        height={size}
        role="img"
        aria-label={wordmark ? undefined : 'Pyro Studio'}
        aria-hidden={wordmark ? true : undefined}
        className="block shrink-0"
      >
        <path d="M32 3c5 6 7 11 3 16-1-3-2-4-3-5-1 1-2 2-3 5-4-5-2-10 3-16z" fill="#dc1f26" />
        <path d="M5 28 7 4q15 2 22 15z" fill="#fff4ec" />
        <path d="M10 23l1.5-13q9 2 13 9z" fill="#341109" />
        <path d="M59 28 57 4q-15 2-22 15z" fill="#fff4ec" />
        <path d="M54 23l-1.5-13q-9 2-13 9z" fill="#341109" />
        <ellipse cx="32" cy="38" rx="29" ry="24" fill="#d9441f" />
        <ellipse cx="13" cy="46" rx="9.5" ry="7.5" fill="#fff4ec" />
        <ellipse cx="51" cy="46" rx="9.5" ry="7.5" fill="#fff4ec" />
        <ellipse cx="32" cy="48" rx="12.5" ry="9.5" fill="#fff4ec" />
        <ellipse cx="22" cy="27.5" rx="5" ry="2.8" fill="#fff4ec" />
        <ellipse cx="42" cy="27.5" rx="5" ry="2.8" fill="#fff4ec" />
        <circle cx="23" cy="36" r="4.3" fill="#1a0b08" />
        <circle cx="41" cy="36" r="4.3" fill="#1a0b08" />
        <path d="M27.5 43q4.5-2.8 9 0-1.5 4-4.5 4.4-3-.4-4.5-4.4z" fill="#1a0b08" />
      </svg>
      {wordmark && <span className="whitespace-nowrap text-sm font-semibold tracking-tight text-ink">Pyro Studio</span>}
    </span>
  );
}
