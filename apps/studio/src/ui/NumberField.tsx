import { useEffect, useRef, useState, type KeyboardEvent, type PointerEvent, type ReactNode } from 'react';
import { ChevronDown, ChevronUp } from 'lucide-react';
import { cn } from './cn';
import { useFieldControl } from './Field';
import { clamp, fieldBox, fieldDisabled, fieldInput, fieldInvalid, fieldSize, type Size } from './styles';

export interface NumberFieldProps {
  value: number | null;
  onChange: (value: number) => void;
  min?: number;
  max?: number;
  /** Step for arrows and steppers. Shift is ten steps, Alt a tenth. Default 1. */
  step?: number;
  /** Decimal places kept. Default: as many as `step` has. */
  precision?: number;
  /** Text after the number: "px", "%", "ms". */
  unit?: string;
  /** Short label inside the box, before the number: "W", "X", an icon. */
  label?: ReactNode;
  /** Drag the inside label left and right to change the value. Needs `label`. */
  scrub?: boolean;
  /** Up and down buttons. Default true. */
  steppers?: boolean;
  size?: Size;
  disabled?: boolean;
  invalid?: boolean;
  placeholder?: string;
  id?: string;
  'aria-label'?: string;
  'aria-labelledby'?: string;
  className?: string;
}

function decimals(step: number): number {
  const text = String(step);
  const dot = text.indexOf('.');
  return dot < 0 ? 0 : text.length - dot - 1;
}

/** A number with steppers, arrow keys, an optional unit and drag-to-scrub on its label. */
export function NumberField({
  value,
  onChange,
  min = -Infinity,
  max = Infinity,
  step = 1,
  precision,
  unit,
  label,
  scrub,
  steppers = true,
  size = 'md',
  disabled,
  invalid,
  placeholder,
  id,
  className,
  ...aria
}: NumberFieldProps) {
  const control = useFieldControl({ id, 'aria-label': aria['aria-label'], 'aria-labelledby': aria['aria-labelledby'], invalid });
  const places = precision ?? Math.min(4, decimals(step));
  const format = (n: number | null) => (n == null || Number.isNaN(n) ? '' : String(Number(n.toFixed(places))));
  const [draft, setDraft] = useState<string | null>(null);
  const text = draft ?? format(value);
  const drag = useRef<{ x: number; start: number; moved: boolean } | null>(null);
  const [scrubbing, setScrubbing] = useState(false);

  const commit = (n: number) => {
    const next = Number(clamp(n, min, max).toFixed(places));
    if (next !== value) onChange(next);
  };
  const commitDraft = () => {
    if (draft == null) return;
    const parsed = Number.parseFloat(draft.replace(',', '.'));
    if (!Number.isNaN(parsed)) commit(parsed);
    setDraft(null);
  };
  const nudge = (direction: 1 | -1, event?: { shiftKey: boolean; altKey: boolean }) => {
    const size = event?.shiftKey ? step * 10 : event?.altKey ? step / 10 : step;
    const from = draft != null ? Number.parseFloat(draft) : value;
    const base = from == null || Number.isNaN(from) ? (Number.isFinite(min) ? min : 0) : from;
    setDraft(null);
    commit(base + direction * size);
  };
  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === 'ArrowUp') {
      event.preventDefault();
      nudge(1, event);
    } else if (event.key === 'ArrowDown') {
      event.preventDefault();
      nudge(-1, event);
    } else if (event.key === 'Enter') {
      commitDraft();
    } else if (event.key === 'Escape' && draft != null) {
      event.stopPropagation();
      setDraft(null);
    }
  };

  const onScrubDown = (event: PointerEvent<HTMLSpanElement>) => {
    if (!scrub || disabled || event.button !== 0) return;
    event.preventDefault();
    commitDraft();
    drag.current = { x: event.clientX, start: value ?? (Number.isFinite(min) ? min : 0), moved: false };
    event.currentTarget.setPointerCapture(event.pointerId);
    setScrubbing(true);
  };
  const onScrubMove = (event: PointerEvent<HTMLSpanElement>) => {
    const d = drag.current;
    if (!d) return;
    const dx = event.clientX - d.x;
    if (Math.abs(dx) > 1) d.moved = true;
    const size = event.shiftKey ? step * 10 : step;
    commit(d.start + Math.round(dx / 2) * size);
  };
  const onScrubUp = () => {
    drag.current = null;
    setScrubbing(false);
  };
  useEffect(() => {
    if (!scrubbing) return;
    const previous = document.body.style.cursor;
    document.body.style.cursor = 'ew-resize';
    return () => {
      document.body.style.cursor = previous;
    };
  }, [scrubbing]);

  const stepButton = 'flex h-1/2 w-3.5 items-center justify-center text-faint hover:text-ink disabled:opacity-40';
  return (
    <div
      className={cn(
        fieldBox,
        fieldSize[size],
        'group',
        steppers && 'pr-0.5',
        control.invalid && fieldInvalid,
        disabled && fieldDisabled,
        className,
      )}
    >
      {label != null && (
        <span
          onPointerDown={onScrubDown}
          onPointerMove={onScrubMove}
          onPointerUp={onScrubUp}
          onPointerCancel={onScrubUp}
          data-scrub={scrub ? '' : undefined}
          className={cn(
            'flex shrink-0 select-none items-center text-xs text-muted',
            scrub && 'cursor-ew-resize touch-none hover:text-ink',
          )}
        >
          {label}
        </span>
      )}
      <input
        type="text"
        inputMode="decimal"
        role="spinbutton"
        autoComplete="off"
        spellCheck={false}
        id={control.id}
        aria-label={control['aria-label']}
        aria-labelledby={control['aria-labelledby']}
        aria-describedby={control['aria-describedby']}
        aria-invalid={control.invalid || undefined}
        aria-valuenow={value ?? undefined}
        aria-valuemin={Number.isFinite(min) ? min : undefined}
        aria-valuemax={Number.isFinite(max) ? max : undefined}
        aria-valuetext={value != null && unit ? `${format(value)} ${unit}` : undefined}
        disabled={disabled}
        placeholder={placeholder}
        value={text}
        onChange={(event) => setDraft(event.target.value)}
        onBlur={commitDraft}
        onKeyDown={onKeyDown}
        onFocus={(event) => event.target.select()}
        className={cn(fieldInput, 'tnum')}
      />
      {unit && <span className="shrink-0 select-none text-xs text-faint">{unit}</span>}
      {steppers && (
        <span className="flex h-full shrink-0 flex-col opacity-0 transition-opacity duration-150 group-focus-within:opacity-100 group-hover:opacity-100">
          <button type="button" tabIndex={-1} aria-label="Increase" disabled={disabled || (value ?? -Infinity) >= max} onClick={(e) => nudge(1, e)} className={stepButton}>
            <ChevronUp className="size-3" aria-hidden />
          </button>
          <button type="button" tabIndex={-1} aria-label="Decrease" disabled={disabled || (value ?? Infinity) <= min} onClick={(e) => nudge(-1, e)} className={stepButton}>
            <ChevronDown className="size-3" aria-hidden />
          </button>
        </span>
      )}
    </div>
  );
}
