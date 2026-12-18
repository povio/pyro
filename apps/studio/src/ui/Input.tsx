import type { ComponentProps, ReactNode } from 'react';
import { cn } from './cn';
import { useFieldControl } from './Field';
import { renderIcon, type IconLike } from './icon';
import { fieldBox, fieldDisabled, fieldInput, fieldInvalid, fieldSize, type Size } from './styles';

export interface InputProps extends Omit<ComponentProps<'input'>, 'size' | 'prefix'> {
  size?: Size;
  /** Called with the new text. `onChange` with the event works too. */
  onValueChange?: (value: string) => void;
  /** Leading icon. */
  icon?: IconLike;
  /** Leading text or node inside the box ("https://", "W"). */
  prefix?: ReactNode;
  /** Trailing text or node inside the box ("px", a button). */
  suffix?: ReactNode;
  invalid?: boolean;
  /** Mono text, for ids, branch names, code. */
  mono?: boolean;
  /** Classes for the inner <input>. `className` goes on the box. */
  inputClassName?: string;
}

/** A single-line text field. */
export function Input({
  size = 'md',
  onValueChange,
  onChange,
  icon,
  prefix,
  suffix,
  invalid,
  mono,
  disabled,
  className,
  inputClassName,
  type = 'text',
  id,
  ...rest
}: InputProps) {
  const control = useFieldControl({ id, 'aria-label': rest['aria-label'], 'aria-labelledby': rest['aria-labelledby'], invalid });
  return (
    <div className={cn(fieldBox, fieldSize[size], control.invalid && fieldInvalid, disabled && fieldDisabled, className)}>
      {renderIcon(icon, 'size-3.5 shrink-0 text-muted')}
      {prefix != null && <span className="shrink-0 select-none text-muted">{prefix}</span>}
      <input
        type={type}
        disabled={disabled}
        autoComplete="off"
        spellCheck={false}
        {...rest}
        id={control.id}
        aria-labelledby={control['aria-labelledby']}
        aria-describedby={rest['aria-describedby'] ?? control['aria-describedby']}
        aria-invalid={control.invalid || undefined}
        onChange={(event) => {
          onChange?.(event);
          onValueChange?.(event.target.value);
        }}
        className={cn(fieldInput, mono && 'font-mono text-xs', inputClassName)}
      />
      {suffix != null && <span className="shrink-0 select-none text-muted">{suffix}</span>}
    </div>
  );
}
