import type { ComponentProps, ReactNode } from 'react';
import { Search, X } from 'lucide-react';
import { cn } from './cn';
import { fieldBox, fieldDisabled, fieldInput, fieldSize, type Size } from './styles';

export interface SearchInputProps extends Omit<ComponentProps<'input'>, 'size' | 'value' | 'onChange'> {
  value: string;
  onValueChange: (value: string) => void;
  size?: Size;
  /** Shown at the right while the field is empty: usually a <Kbd>. */
  hint?: ReactNode;
  /** Accessible name. Defaults to the placeholder. */
  label?: string;
}

/** A search field with an icon and a clear button. */
export function SearchInput({
  value,
  onValueChange,
  size = 'md',
  hint,
  label,
  placeholder = 'Search',
  disabled,
  className,
  onKeyDown,
  ...rest
}: SearchInputProps) {
  return (
    <div className={cn(fieldBox, fieldSize[size], disabled && fieldDisabled, className)}>
      <Search className="size-3.5 shrink-0 text-muted" aria-hidden />
      <input
        type="text"
        role="searchbox"
        aria-label={label ?? placeholder}
        placeholder={placeholder}
        disabled={disabled}
        autoComplete="off"
        spellCheck={false}
        value={value}
        onChange={(event) => onValueChange(event.target.value)}
        onKeyDown={(event) => {
          onKeyDown?.(event);
          if (event.key === 'Escape' && value) {
            event.stopPropagation();
            onValueChange('');
          }
        }}
        className={fieldInput}
        {...rest}
      />
      {value ? (
        <button
          type="button"
          aria-label="Clear search"
          onClick={() => onValueChange('')}
          className="-mr-0.5 inline-flex size-4 shrink-0 items-center justify-center rounded-xs text-muted hover:bg-hover hover:text-ink"
        >
          <X className="size-3" aria-hidden />
        </button>
      ) : (
        hint
      )}
    </div>
  );
}
