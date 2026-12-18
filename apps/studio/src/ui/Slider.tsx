import { useRef, type KeyboardEvent, type PointerEvent } from 'react';
import { cn } from './cn';
import { useFieldControl } from './Field';
import { clamp } from './styles';

export interface SliderProps {
  value: number;
  onChange: (value: number) => void;
  /** Called once when a drag or key press ends: the place to save. */
  onCommit?: (value: number) => void;
  min?: number;
  max?: number;
  step?: number;
  disabled?: boolean;
  id?: string;
  'aria-label'?: string;
  /** How the value is read out, for example "40%". */
  valueText?: string;
  className?: string;
}

const THUMB = 12;

/** A horizontal slider. Drag, click the track, or use the arrow keys. */
export function Slider({ value, onChange, onCommit, min = 0, max = 100, step = 1, disabled, id, valueText, className, ...aria }: SliderProps) {
  const control = useFieldControl({ id, 'aria-label': aria['aria-label'] });
  const track = useRef<HTMLDivElement | null>(null);
  const dragging = useRef(false);
  const latest = useRef(value);
  latest.current = value;
  const pct = max > min ? ((clamp(value, min, max) - min) / (max - min)) * 100 : 0;

  const snap = (raw: number) => {
    const stepped = Math.round((raw - min) / step) * step + min;
    return Number(clamp(stepped, min, max).toFixed(6));
  };
  const fromPointer = (event: PointerEvent) => {
    const rect = track.current!.getBoundingClientRect();
    const travel = rect.width - THUMB;
    const ratio = travel > 0 ? clamp((event.clientX - rect.left - THUMB / 2) / travel, 0, 1) : 0;
    return snap(min + ratio * (max - min));
  };
  const set = (next: number) => {
    if (next !== latest.current) {
      latest.current = next;
      onChange(next);
    }
  };
  const onPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (disabled || event.button !== 0) return;
    event.preventDefault();
    event.currentTarget.focus();
    event.currentTarget.setPointerCapture(event.pointerId);
    dragging.current = true;
    set(fromPointer(event));
  };
  const onPointerMove = (event: PointerEvent<HTMLDivElement>) => {
    if (dragging.current) set(fromPointer(event));
  };
  const onPointerUp = () => {
    if (!dragging.current) return;
    dragging.current = false;
    onCommit?.(latest.current);
  };
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const big = Math.max(step, (max - min) / 10);
    const moves: Record<string, number> = {
      ArrowRight: value + step,
      ArrowUp: value + step,
      ArrowLeft: value - step,
      ArrowDown: value - step,
      PageUp: value + big,
      PageDown: value - big,
      Home: min,
      End: max,
    };
    if (!(event.key in moves) || disabled) return;
    event.preventDefault();
    const next = snap(moves[event.key]);
    set(next);
    onCommit?.(next);
  };

  return (
    <div
      ref={track}
      role="slider"
      tabIndex={disabled ? -1 : 0}
      id={control.id}
      aria-label={aria['aria-label']}
      aria-labelledby={control['aria-labelledby']}
      aria-valuemin={min}
      aria-valuemax={max}
      aria-valuenow={value}
      aria-valuetext={valueText}
      aria-disabled={disabled || undefined}
      aria-orientation="horizontal"
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onPointerCancel={onPointerUp}
      onKeyDown={onKeyDown}
      className={cn('group relative flex h-5 w-full touch-none items-center rounded-sm', disabled && 'opacity-50', className)}
    >
      <div className="relative h-1 w-full rounded-full bg-panel-3">
        <div className="absolute inset-y-0 left-0 rounded-full bg-blue" style={{ width: `calc(${THUMB / 2}px + ${pct / 100} * (100% - ${THUMB}px))` }} />
      </div>
      <div
        className="absolute top-1/2 size-3 -translate-y-1/2 rounded-full border border-line-strong bg-white shadow-raise group-hover:border-blue"
        style={{ left: `calc(${pct / 100} * (100% - ${THUMB}px))` }}
      />
    </div>
  );
}
