import { useRef, type KeyboardEvent, type ReactNode } from 'react';
import { cn } from './cn';
import { useFieldControl } from './Field';
import { renderIcon, type IconLike } from './icon';
import type { Size } from './styles';

export interface SegmentedOption<T extends string = string> {
  value: T;
  /** Text. Leave out for an icon-only segment and give `ariaLabel`. */
  label?: ReactNode;
  icon?: IconLike;
  /** Accessible name for icon-only segments (also the tooltip title). */
  ariaLabel?: string;
  disabled?: boolean;
}

export interface SegmentedProps<T extends string = string> {
  value: T;
  onChange: (value: T) => void;
  /** Two to five options. */
  options: SegmentedOption<T>[];
  size?: Size;
  /** Fill the container; segments share the width equally. */
  block?: boolean;
  disabled?: boolean;
  id?: string;
  'aria-label'?: string;
  className?: string;
}

/** A compact either/or switch between a few views or values. */
export function Segmented<T extends string = string>({ value, onChange, options, size = 'md', block, disabled, id, className, ...aria }: SegmentedProps<T>) {
  const control = useFieldControl({ id, 'aria-label': aria['aria-label'] });
  const group = useRef<HTMLDivElement | null>(null);
  const onKeyDown = (event: KeyboardEvent) => {
    const enabled = options.filter((option) => !option.disabled);
    const at = enabled.findIndex((option) => option.value === value);
    let next = -1;
    if (event.key === 'ArrowRight' || event.key === 'ArrowDown') next = (at + 1) % enabled.length;
    else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') next = (at - 1 + enabled.length) % enabled.length;
    if (next < 0 || !enabled[next]) return;
    event.preventDefault();
    onChange(enabled[next].value);
    group.current?.querySelector<HTMLElement>(`[data-segment="${CSS.escape(enabled[next].value)}"]`)?.focus();
  };
  return (
    <div
      ref={group}
      role="radiogroup"
      id={control.id}
      aria-label={aria['aria-label']}
      aria-labelledby={control['aria-labelledby']}
      aria-disabled={disabled || undefined}
      onKeyDown={onKeyDown}
      className={cn(
        'inline-flex shrink-0 items-center gap-0.5 rounded-sm border border-line bg-panel-2 p-0.5',
        size === 'sm' ? 'h-6' : 'h-7',
        block && 'flex w-full',
        disabled && 'pointer-events-none opacity-55',
        className,
      )}
    >
      {options.map((option) => {
        const selected = option.value === value;
        return (
          <button
            key={option.value}
            type="button"
            role="radio"
            aria-checked={selected}
            aria-label={option.ariaLabel}
            title={option.label == null ? option.ariaLabel : undefined}
            data-segment={option.value}
            tabIndex={selected ? 0 : -1}
            disabled={disabled || option.disabled}
            onClick={() => onChange(option.value)}
            className={cn(
              'inline-flex h-full select-none items-center justify-center gap-1.5 whitespace-nowrap rounded-xs font-medium transition-colors duration-150 disabled:opacity-45',
              size === 'sm' ? 'text-2xs' : 'text-xs',
              option.label == null ? (size === 'sm' ? 'w-6' : 'w-7') : 'px-2',
              block && 'flex-1',
              selected ? 'bg-panel text-ink shadow-raise' : 'text-muted hover:text-ink',
            )}
          >
            {renderIcon(option.icon, 'size-3.5 shrink-0')}
            {option.label}
          </button>
        );
      })}
    </div>
  );
}
