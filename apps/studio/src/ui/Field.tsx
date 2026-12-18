import { createContext, useContext, useId, type ReactNode } from 'react';
import { cn } from './cn';

interface FieldContextValue {
  id: string;
  labelId: string;
  describedBy?: string;
  invalid: boolean;
}

const FieldContext = createContext<FieldContextValue | null>(null);

/**
 * What a control inside a Field needs to be named and described by it. Every kit input calls this,
 * so `<Field label="Name"><Input /></Field>` is found by `getByRole('textbox', { name: 'Name' })`.
 */
export function useFieldControl(own: { id?: string; 'aria-label'?: string; 'aria-labelledby'?: string; invalid?: boolean } = {}) {
  const field = useContext(FieldContext);
  return {
    id: own.id ?? field?.id,
    'aria-label': own['aria-label'],
    'aria-labelledby': own['aria-labelledby'] ?? (own['aria-label'] ? undefined : field?.labelId),
    'aria-describedby': field?.describedBy,
    invalid: own.invalid ?? field?.invalid ?? false,
  };
}

export interface FieldProps {
  label: ReactNode;
  /** Help text under the control. */
  hint?: ReactNode;
  /** Error text: replaces the hint and marks the control invalid. */
  error?: ReactNode;
  /** stack: label above (forms). row: label on the left (inspector rows). */
  layout?: 'stack' | 'row';
  /** Width of the label column in row layout. Default 84. */
  labelWidth?: number;
  /** Shown after the label, on the right: a small action or a count. */
  aside?: ReactNode;
  required?: boolean;
  children: ReactNode;
  className?: string;
}

/** A label, a control, and a hint or an error. */
export function Field({ label, hint, error, layout = 'stack', labelWidth = 84, aside, required, children, className }: FieldProps) {
  const base = useId();
  const id = `${base}-control`;
  const labelId = `${base}-label`;
  const noteId = `${base}-note`;
  const note = error || hint;
  const value: FieldContextValue = { id, labelId, describedBy: note ? noteId : undefined, invalid: !!error };

  const labelNode = (
    <label
      id={labelId}
      htmlFor={id}
      className={cn(
        'select-none text-xs text-muted',
        layout === 'row' ? 'flex min-h-7 shrink-0 items-center truncate' : 'font-medium',
      )}
      style={layout === 'row' ? { width: labelWidth } : undefined}
    >
      {label}
      {required && <span className="ml-0.5 text-bad-ink" aria-hidden>*</span>}
    </label>
  );
  const noteNode = note ? (
    <p id={noteId} className={cn('text-2xs', error ? 'text-bad-ink' : 'text-muted')} role={error ? 'alert' : undefined}>
      {note}
    </p>
  ) : null;

  return (
    <FieldContext.Provider value={value}>
      {layout === 'row' ? (
        <div className={cn('flex items-start gap-2', className)}>
          {labelNode}
          <div className="flex min-w-0 flex-1 flex-col gap-1">
            {children}
            {noteNode}
          </div>
        </div>
      ) : (
        <div className={cn('flex flex-col gap-1', className)}>
          <div className="flex items-center justify-between gap-2">
            {labelNode}
            {aside && <span className="text-2xs text-muted">{aside}</span>}
          </div>
          {children}
          {noteNode}
        </div>
      )}
    </FieldContext.Provider>
  );
}
