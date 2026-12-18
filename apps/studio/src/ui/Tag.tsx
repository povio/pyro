import type { ReactNode } from 'react';
import { X } from 'lucide-react';
import { cn } from './cn';
import { renderIcon, type IconLike } from './icon';
import { toneFill, type Tone } from './styles';

export interface TagProps {
  /** A coloured dot before the text: a tone name, or any CSS colour for user-defined labels. */
  color?: Tone | (string & {});
  icon?: IconLike;
  /** Shows a remove button. */
  onRemove?: () => void;
  /** Mono text, for ids and tokens. */
  mono?: boolean;
  children?: ReactNode;
  className?: string;
}

const TONES = new Set(['neutral', 'blue', 'ok', 'warn', 'bad', 'accent', 'violet']);

/** A neutral outlined label for categories: "feature", "bug", a token name. */
export function Tag({ color, icon, onRemove, mono, children, className }: TagProps) {
  const isTone = color != null && TONES.has(color);
  return (
    <span
      className={cn(
        'inline-flex h-[18px] shrink-0 items-center gap-1 whitespace-nowrap rounded-xs border border-line bg-panel-2 px-1.5 text-2xs leading-none text-muted',
        mono && 'font-mono',
        className,
      )}
    >
      {color != null && (
        <span
          aria-hidden
          className={cn('size-1.5 shrink-0 rounded-full', isTone && toneFill[color as Tone])}
          style={isTone ? undefined : { backgroundColor: color }}
        />
      )}
      {renderIcon(icon, 'size-3 shrink-0')}
      <span className="truncate">{children}</span>
      {onRemove && (
        <button
          type="button"
          aria-label="Remove"
          onClick={onRemove}
          className="-mr-1 inline-flex size-3.5 items-center justify-center rounded-xs text-faint hover:bg-hover hover:text-ink"
        >
          <X className="size-2.5" aria-hidden />
        </button>
      )}
    </span>
  );
}
