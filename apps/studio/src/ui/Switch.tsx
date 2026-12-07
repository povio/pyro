import type { ReactNode } from 'react';
import { cn } from './cn';
import { useFieldControl } from './Field';
import type { Size } from './styles';

export interface SwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  /** Text next to the switch. Part of the click target; gives the accessible name. */
  label?: ReactNode;
  /** Put the label before the switch, pushed apart (settings rows). */
  labelFirst?: boolean;
  size?: Size;
  disabled?: boolean;
  id?: string;
  'aria-label'?: string;
  className?: string;
}

/** An on/off setting that applies at once. */
export function Switch({ checked, onChange, label, labelFirst, size = 'md', disabled, id, className, ...aria }: SwitchProps) {
  const control = useFieldControl({ id, 'aria-label': aria['aria-label'] });
  const track = size === 'sm' ? 'h-3.5 w-6' : 'h-4 w-7';
  const thumb = size === 'sm' ? 'size-2.5' : 'size-3';
  const shift = size === 'sm' ? 'translate-x-2.5' : 'translate-x-3';
  return (
    <button
      type="button"
      role="switch"
      id={control.id}
      aria-checked={checked}
      aria-label={aria['aria-label']}
      aria-labelledby={label == null ? control['aria-labelledby'] : undefined}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={cn(
        'group inline-flex max-w-full select-none items-center gap-2 rounded-full text-left text-sm text-ink disabled:opacity-50',
        labelFirst && 'w-full flex-row-reverse justify-between rounded-xs',
        className,
      )}
    >
      <span
        className={cn(
          'flex shrink-0 items-center rounded-full p-0.5 transition-colors duration-150',
          track,
          checked ? 'bg-blue' : 'bg-line-strong group-hover:bg-faint',
        )}
      >
        <span className={cn('rounded-full bg-white shadow-raise transition-transform duration-150', thumb, checked && shift)} />
      </span>
      {label != null && <span className="min-w-0 truncate">{label}</span>}
    </button>
  );
}
