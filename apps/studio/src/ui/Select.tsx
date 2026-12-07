import { useCallback, useId, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { Check, ChevronDown } from 'lucide-react';
import { cn } from './cn';
import { useFieldControl } from './Field';
import { renderIcon, type IconLike } from './icon';
import { useListNav } from './listnav';
import { FloatingPanel } from './Popover';
import type { Placement } from './position';
import { fieldBox, fieldDisabled, fieldInvalid, fieldSize, menuRow, type Size } from './styles';

export interface SelectOption<T extends string = string> {
  value: T;
  label: string;
  icon?: IconLike;
  /** Muted text after the label. */
  hint?: ReactNode;
  disabled?: boolean;
}

export interface SelectProps<T extends string = string> {
  value: T | null | undefined;
  onChange: (value: T) => void;
  options: SelectOption<T>[];
  placeholder?: string;
  size?: Size;
  /** field: a bordered box like an input. ghost: text and chevron only, for toolbars. */
  variant?: 'field' | 'ghost';
  disabled?: boolean;
  invalid?: boolean;
  placement?: Placement;
  id?: string;
  'aria-label'?: string;
  'aria-labelledby'?: string;
  className?: string;
}

/** Pick one of a list. A custom listbox in a popover (no native select: Pyro does not paint it). */
export function Select<T extends string = string>({
  value,
  onChange,
  options,
  placeholder = 'Select',
  size = 'md',
  variant = 'field',
  disabled,
  invalid,
  placement = 'bottom-start',
  id,
  className,
  ...aria
}: SelectProps<T>) {
  const control = useFieldControl({ id, 'aria-label': aria['aria-label'], 'aria-labelledby': aria['aria-labelledby'], invalid });
  const [open, setOpen] = useState(false);
  const button = useRef<HTMLButtonElement | null>(null);
  const base = useId();
  const listId = `${base}-list`;
  const idOf = (index: number) => `${base}-${index}`;
  const selectedIndex = options.findIndex((option) => option.value === value);
  const selected = selectedIndex >= 0 ? options[selectedIndex] : null;
  const close = useCallback(() => setOpen(false), []);

  const select = (index: number) => {
    const option = options[index];
    if (!option || option.disabled) return;
    setOpen(false);
    if (option.value !== value) onChange(option.value);
  };
  const nav = useListNav({
    open,
    count: options.length,
    skip: (index) => !!options[index]?.disabled,
    onSelect: select,
    labelOf: (index) => options[index]?.label ?? '',
    initial: selectedIndex,
    idOf,
  });

  const onButtonKey = (event: KeyboardEvent) => {
    if (open || disabled) return;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      setOpen(true);
    }
  };

  return (
    <>
      <button
        ref={button}
        type="button"
        role="combobox"
        id={control.id}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={open ? listId : undefined}
        aria-label={control['aria-label']}
        aria-labelledby={control['aria-labelledby']}
        aria-describedby={control['aria-describedby']}
        aria-invalid={control.invalid || undefined}
        disabled={disabled}
        onClick={() => setOpen(!open)}
        onKeyDown={onButtonKey}
        className={cn(
          'select-none text-left',
          variant === 'field'
            ? cn(fieldBox, 'w-full', open && 'border-blue hover:border-blue')
            : 'flex items-center rounded-sm border border-transparent text-ink transition-colors duration-150 hover:bg-hover',
          variant === 'ghost' && open && 'bg-hover',
          fieldSize[size],
          control.invalid && fieldInvalid,
          disabled && fieldDisabled,
          className,
        )}
      >
        {selected?.icon && renderIcon(selected.icon, 'size-3.5 shrink-0 text-muted')}
        <span className={cn('min-w-0 flex-1 truncate', !selected && 'text-faint')}>{selected ? selected.label : placeholder}</span>
        <ChevronDown className="size-3.5 shrink-0 text-muted" aria-hidden />
      </button>
      <FloatingPanel
        open={open}
        onClose={close}
        anchor={button}
        insideRefs={[button]}
        placement={placement}
        matchWidth="min"
        autoFocus="panel"
        role="listbox"
        id={listId}
        aria-label={control['aria-label']}
        aria-labelledby={control['aria-labelledby']}
        aria-activedescendant={nav.active >= 0 ? idOf(nav.active) : undefined}
        onKeyDown={(event) => {
          if (event.key === 'Tab') {
            event.preventDefault();
            close();
            return;
          }
          nav.onKeyDown(event);
        }}
        className="min-w-32 p-1"
      >
        {options.map((option, index) => {
          const isSelected = index === selectedIndex;
          return (
            <div
              key={option.value}
              id={idOf(index)}
              role="option"
              aria-selected={isSelected}
              aria-disabled={option.disabled || undefined}
              onPointerMove={() => {
                if (!option.disabled && nav.active !== index) nav.setActive(index);
              }}
              onClick={() => select(index)}
              className={cn(menuRow, option.disabled ? 'opacity-45' : nav.active === index && 'bg-hover')}
            >
              {option.icon && renderIcon(option.icon, 'size-3.5 shrink-0 text-muted')}
              <span className="min-w-0 flex-1 truncate">{option.label}</span>
              {option.hint != null && <span className="shrink-0 text-xs text-muted">{option.hint}</span>}
              <span className="flex size-3.5 shrink-0 items-center justify-center text-blue-ink">
                {isSelected && <Check className="size-3.5" strokeWidth={2.5} aria-hidden />}
              </span>
            </div>
          );
        })}
      </FloatingPanel>
    </>
  );
}
