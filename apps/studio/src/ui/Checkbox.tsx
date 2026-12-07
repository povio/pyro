import type { ReactNode } from 'react';
import { Check, Minus } from 'lucide-react';
import { cn } from './cn';
import { useFieldControl } from './Field';

export interface CheckboxProps {
  /** true, false, or 'mixed' for a parent of partly checked children. */
  checked: boolean | 'mixed';
  onChange: (checked: boolean) => void;
  /** Text next to the box. It is part of the click target and gives the accessible name. */
  label?: ReactNode;
  /** A second, muted line under the label. */
  description?: ReactNode;
  disabled?: boolean;
  id?: string;
  'aria-label'?: string;
  className?: string;
}

export function Checkbox({ checked, onChange, label, description, disabled, id, className, ...aria }: CheckboxProps) {
  const control = useFieldControl({ id, 'aria-label': aria['aria-label'] });
  const on = checked === true || checked === 'mixed';
  return (
    <button
      type="button"
      role="checkbox"
      id={control.id}
      aria-checked={checked}
      aria-label={aria['aria-label']}
      aria-labelledby={label == null ? control['aria-labelledby'] : undefined}
      disabled={disabled}
      onClick={() => onChange(checked !== true)}
      className={cn(
        'group inline-flex max-w-full select-none items-start gap-2 rounded-xs text-left text-sm text-ink disabled:opacity-50',
        className,
      )}
    >
      <span
        className={cn(
          'mt-px flex size-4 shrink-0 items-center justify-center rounded-xs border transition-colors duration-150',
          on ? 'border-blue bg-blue text-on-solid' : 'border-line-strong bg-field group-hover:border-faint',
        )}
      >
        {checked === true && <Check className="size-3" strokeWidth={3} aria-hidden />}
        {checked === 'mixed' && <Minus className="size-3" strokeWidth={3} aria-hidden />}
      </span>
      {(label != null || description != null) && (
        <span className="flex min-w-0 flex-col">
          {label != null && <span>{label}</span>}
          {description != null && <span className="text-xs text-muted">{description}</span>}
        </span>
      )}
    </button>
  );
}
