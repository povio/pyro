import { useCallback, useId, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { Check, ChevronDown } from 'lucide-react';
import { cn } from './cn';
import { useFieldControl } from './Field';
import { renderIcon, type IconLike } from './icon';
import { useListNav } from './listnav';
import { FloatingPanel } from './Popover';
import { fieldBox, fieldDisabled, fieldInput, fieldInvalid, fieldSize, menuRow, type Size } from './styles';

export interface ComboboxOption<T extends string = string> {
  value: T;
  label: string;
  icon?: IconLike;
  hint?: ReactNode;
  /** Extra words the filter should match (a ticket key, an alias). The label and a text `hint` always match. */
  keywords?: string;
  disabled?: boolean;
}

export interface ComboboxProps<T extends string = string> {
  value: T | null | undefined;
  onChange: (value: T) => void;
  options: ComboboxOption<T>[];
  placeholder?: string;
  /** Shown when nothing matches. */
  emptyText?: string;
  size?: Size;
  disabled?: boolean;
  invalid?: boolean;
  icon?: IconLike;
  id?: string;
  'aria-label'?: string;
  'aria-labelledby'?: string;
  className?: string;
}

/** Pick one of a long list by typing to filter. */
export function Combobox<T extends string = string>({
  value,
  onChange,
  options,
  placeholder = 'Search',
  emptyText = 'No matches',
  size = 'md',
  disabled,
  invalid,
  icon,
  id,
  className,
  ...aria
}: ComboboxProps<T>) {
  const control = useFieldControl({ id, 'aria-label': aria['aria-label'], 'aria-labelledby': aria['aria-labelledby'], invalid });
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState<string | null>(null);
  const box = useRef<HTMLDivElement | null>(null);
  const input = useRef<HTMLInputElement | null>(null);
  const base = useId();
  const listId = `${base}-list`;
  const idOf = (index: number) => `${base}-${index}`;
  const selected = options.find((option) => option.value === value) ?? null;

  const shown = useMemo(() => {
    const q = (query ?? '').trim().toLowerCase();
    if (!q) return options;
    return options.filter((option) => `${option.label} ${option.keywords ?? ''} ${typeof option.hint === 'string' ? option.hint : ''}`.toLowerCase().includes(q));
  }, [options, query]);

  const close = useCallback(() => {
    setOpen(false);
    setQuery(null);
  }, []);
  const select = (index: number) => {
    const option = shown[index];
    if (!option || option.disabled) return;
    close();
    if (option.value !== value) onChange(option.value);
  };
  const nav = useListNav({
    open,
    count: shown.length,
    skip: (index) => !!shown[index]?.disabled,
    onSelect: select,
    initial: Math.max(0, shown.findIndex((option) => option.value === value)),
    idOf,
  });

  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (!open) {
      if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
        event.preventDefault();
        setOpen(true);
      }
      return;
    }
    if (event.key === 'Tab') {
      close();
      return;
    }
    nav.onKeyDown(event);
  };

  return (
    <>
      <div
        ref={box}
        className={cn(fieldBox, fieldSize[size], control.invalid && fieldInvalid, disabled && fieldDisabled, className)}
        onMouseDown={(event) => {
          // Keep focus in the input when the icon or the chevron is pressed.
          if (event.target !== input.current) {
            event.preventDefault();
            input.current?.focus();
          }
        }}
        onClick={() => {
          if (!disabled) setOpen(true);
        }}
      >
        {renderIcon(query == null ? (selected?.icon ?? icon) : icon, 'size-3.5 shrink-0 text-muted')}
        <input
          ref={input}
          type="text"
          role="combobox"
          id={control.id}
          aria-label={control['aria-label']}
          aria-labelledby={control['aria-labelledby']}
          aria-describedby={control['aria-describedby']}
          aria-invalid={control.invalid || undefined}
          aria-expanded={open}
          aria-controls={open ? listId : undefined}
          aria-autocomplete="list"
          aria-activedescendant={open && nav.active >= 0 ? idOf(nav.active) : undefined}
          autoComplete="off"
          spellCheck={false}
          disabled={disabled}
          placeholder={selected ? selected.label : placeholder}
          value={query ?? selected?.label ?? ''}
          onChange={(event) => {
            setQuery(event.target.value);
            setOpen(true);
            nav.setActive(0);
          }}
          onFocus={(event) => event.target.select()}
          onKeyDown={onKeyDown}
          className={fieldInput}
        />
        <ChevronDown className="size-3.5 shrink-0 text-muted" aria-hidden />
      </div>
      <FloatingPanel
        open={open}
        onClose={close}
        anchor={box}
        insideRefs={[box]}
        matchWidth="min"
        autoFocus={false}
        restoreFocus={false}
        role="listbox"
        id={listId}
        aria-label={control['aria-label']}
        aria-labelledby={control['aria-labelledby']}
        className="p-1"
        onMouseDown={(event) => event.preventDefault()}
      >
        {shown.length === 0 && <div className="px-2 py-1.5 text-xs text-muted">{emptyText}</div>}
        {shown.map((option, index) => {
          const isSelected = option.value === value;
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
