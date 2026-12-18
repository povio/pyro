import { useCallback, useEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from 'react';
import { cn } from './cn';
import { useFieldControl } from './Field';
import { FloatingPanel } from './Popover';
import { clamp, fieldBox, fieldDisabled, fieldInput, fieldInvalid, fieldSize, type Size } from './styles';

/* ───────── Colour maths (hex <-> hsv) ───────── */

export interface Hsv {
  h: number; // 0..360
  s: number; // 0..1
  v: number; // 0..1
}

/** "#abc", "abc", "#aabbcc" or "AABBCC" to "#aabbcc"; null when it is not a colour. */
export function normalizeHex(text: string): string | null {
  const raw = text.trim().replace(/^#/, '').toLowerCase();
  if (/^[0-9a-f]{3}$/.test(raw)) return '#' + raw.split('').map((c) => c + c).join('');
  if (/^[0-9a-f]{6}$/.test(raw)) return '#' + raw;
  return null;
}

export function hexToHsv(hex: string): Hsv {
  const n = normalizeHex(hex) ?? '#000000';
  const r = parseInt(n.slice(1, 3), 16) / 255;
  const g = parseInt(n.slice(3, 5), 16) / 255;
  const b = parseInt(n.slice(5, 7), 16) / 255;
  const max = Math.max(r, g, b);
  const min = Math.min(r, g, b);
  const d = max - min;
  let h = 0;
  if (d > 0) {
    if (max === r) h = ((g - b) / d) % 6;
    else if (max === g) h = (b - r) / d + 2;
    else h = (r - g) / d + 4;
    h *= 60;
    if (h < 0) h += 360;
  }
  return { h, s: max === 0 ? 0 : d / max, v: max };
}

export function hsvToHex({ h, s, v }: Hsv): string {
  const c = v * s;
  const x = c * (1 - Math.abs(((h / 60) % 2) - 1));
  const m = v - c;
  const [r, g, b] = h < 60 ? [c, x, 0] : h < 120 ? [x, c, 0] : h < 180 ? [0, c, x] : h < 240 ? [0, x, c] : h < 300 ? [x, 0, c] : [c, 0, x];
  const to = (n: number) => Math.round((n + m) * 255).toString(16).padStart(2, '0');
  return `#${to(r)}${to(g)}${to(b)}`;
}

export const DEFAULT_SWATCHES = [
  '#16181d', '#5f6571', '#9a9fab', '#dfe2e7', '#ffffff', '#ff5a1f', '#d8432f', '#b7791f',
  '#1f9d55', '#0b7f9c', '#2f6bff', '#7c3aed', '#b425c4', '#e64980', '#f5b700', '#12b886',
];

/* ───────── The picker panel ───────── */

interface PickerProps {
  value: string;
  onChange: (hex: string) => void;
  presets: (string | { label: string; value: string })[];
}

function useDrag(onPoint: (x: number, y: number) => void) {
  const dragging = useRef(false);
  const at = (event: PointerEvent<HTMLDivElement>) => {
    const rect = event.currentTarget.getBoundingClientRect();
    onPoint(
      rect.width > 0 ? clamp((event.clientX - rect.left) / rect.width, 0, 1) : 0,
      rect.height > 0 ? clamp((event.clientY - rect.top) / rect.height, 0, 1) : 0,
    );
  };
  return {
    onPointerDown: (event: PointerEvent<HTMLDivElement>) => {
      if (event.button !== 0) return;
      event.preventDefault();
      event.currentTarget.focus();
      event.currentTarget.setPointerCapture(event.pointerId);
      dragging.current = true;
      at(event);
    },
    onPointerMove: (event: PointerEvent<HTMLDivElement>) => {
      if (dragging.current) at(event);
    },
    onPointerUp: () => {
      dragging.current = false;
    },
    onPointerCancel: () => {
      dragging.current = false;
    },
  };
}

function ColorPicker({ value, onChange, presets }: PickerProps) {
  // Hue and saturation are kept here so they survive passing through black, white and grey.
  const [hsv, setHsv] = useState<Hsv>(() => hexToHsv(value));
  const [text, setText] = useState<string | null>(null);
  useEffect(() => {
    if (hsvToHex(hsv) !== (normalizeHex(value) ?? value)) setHsv(hexToHsv(value));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [value]);

  const set = (next: Hsv) => {
    setHsv(next);
    const hex = hsvToHex(next);
    if (hex !== value) onChange(hex);
  };
  const area = useDrag((x, y) => set({ h: hsv.h, s: x, v: 1 - y }));
  const hue = useDrag((x) => set({ ...hsv, h: Math.min(359.9, x * 360) }));

  const onAreaKey = (event: KeyboardEvent) => {
    const step = event.shiftKey ? 0.1 : 0.01;
    const moves: Record<string, Hsv> = {
      ArrowLeft: { ...hsv, s: clamp(hsv.s - step, 0, 1) },
      ArrowRight: { ...hsv, s: clamp(hsv.s + step, 0, 1) },
      ArrowUp: { ...hsv, v: clamp(hsv.v + step, 0, 1) },
      ArrowDown: { ...hsv, v: clamp(hsv.v - step, 0, 1) },
    };
    if (!(event.key in moves)) return;
    event.preventDefault();
    set(moves[event.key]);
  };
  const onHueKey = (event: KeyboardEvent) => {
    const step = event.shiftKey ? 10 : 1;
    const delta = event.key === 'ArrowRight' || event.key === 'ArrowUp' ? step : event.key === 'ArrowLeft' || event.key === 'ArrowDown' ? -step : 0;
    if (!delta) return;
    event.preventDefault();
    set({ ...hsv, h: clamp(hsv.h + delta, 0, 359.9) });
  };
  const commitText = () => {
    if (text == null) return;
    const hex = normalizeHex(text);
    if (hex) {
      setHsv(hexToHsv(hex));
      if (hex !== value) onChange(hex);
    }
    setText(null);
  };

  const pure = hsvToHex({ h: hsv.h, s: 1, v: 1 });
  const current = hsvToHex(hsv);
  return (
    <div className="flex w-[212px] flex-col gap-2.5">
      <div
        role="slider"
        tabIndex={0}
        aria-label="Saturation and brightness"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={Math.round(hsv.s * 100)}
        aria-valuetext={`Saturation ${Math.round(hsv.s * 100)}%, brightness ${Math.round(hsv.v * 100)}%`}
        onKeyDown={onAreaKey}
        {...area}
        className="relative h-32 w-full touch-none rounded-sm"
        style={{ background: `linear-gradient(to top, #000, rgb(0 0 0 / 0)), linear-gradient(to right, #fff, ${pure})` }}
      >
        <span
          className="pointer-events-none absolute size-3 -translate-x-1/2 -translate-y-1/2 rounded-full border-2 border-white shadow-[0_0_0_1px_rgb(0_0_0/0.45)]"
          style={{ left: `${hsv.s * 100}%`, top: `${(1 - hsv.v) * 100}%`, backgroundColor: current }}
        />
      </div>
      <div
        role="slider"
        tabIndex={0}
        aria-label="Hue"
        aria-valuemin={0}
        aria-valuemax={360}
        aria-valuenow={Math.round(hsv.h)}
        onKeyDown={onHueKey}
        {...hue}
        className="relative h-3 w-full touch-none rounded-full"
        style={{ background: 'linear-gradient(to right, #f00, #ff0, #0f0, #0ff, #00f, #f0f, #f00)' }}
      >
        <span
          className="pointer-events-none absolute top-1/2 size-3.5 -translate-x-1/2 -translate-y-1/2 rounded-full border-2 border-white shadow-[0_0_0_1px_rgb(0_0_0/0.45)]"
          style={{ left: `${(hsv.h / 360) * 100}%`, backgroundColor: pure }}
        />
      </div>
      <div className="flex items-center gap-2">
        <span className="size-7 shrink-0 rounded-sm border border-line" style={{ backgroundColor: current }} aria-hidden />
        <div className={cn(fieldBox, fieldSize.md, 'flex-1')}>
          <span className="select-none text-faint">#</span>
          <input
            type="text"
            aria-label="Hex colour"
            autoComplete="off"
            spellCheck={false}
            maxLength={7}
            value={text ?? current.slice(1).toUpperCase()}
            onChange={(event) => setText(event.target.value)}
            onBlur={commitText}
            onKeyDown={(event) => {
              if (event.key === 'Enter') commitText();
            }}
            onFocus={(event) => event.target.select()}
            className={cn(fieldInput, 'font-mono text-xs')}
          />
        </div>
      </div>
      {presets.length > 0 && (
        <div className="grid grid-cols-8 gap-1.5 border-t border-line pt-2.5" role="group" aria-label="Swatches">
          {presets.map((preset) => {
            const hex = normalizeHex(typeof preset === 'string' ? preset : preset.value) ?? '#000000';
            const label = typeof preset === 'string' ? hex.toUpperCase() : preset.label;
            const on = hex === current;
            return (
              <button
                key={label + hex}
                type="button"
                aria-label={label}
                aria-pressed={on}
                title={label}
                onClick={() => {
                  setHsv(hexToHsv(hex));
                  if (hex !== value) onChange(hex);
                }}
                className={cn(
                  'size-5 rounded-xs border border-line-strong transition-shadow duration-150',
                  on && 'shadow-[0_0_0_1.5px_var(--color-panel),0_0_0_3px_var(--color-blue)]',
                )}
                style={{ backgroundColor: hex }}
              />
            );
          })}
        </div>
      )}
    </div>
  );
}

/* ───────── The field ───────── */

export interface ColorFieldProps {
  /** "#rrggbb". */
  value: string;
  onChange: (hex: string) => void;
  /** Swatches offered in the popover: hex strings, or `{ label, value }` for named tokens. */
  presets?: (string | { label: string; value: string })[];
  size?: Size;
  disabled?: boolean;
  invalid?: boolean;
  id?: string;
  'aria-label'?: string;
  'aria-labelledby'?: string;
  className?: string;
}

/** A swatch and a hex input. The swatch opens a picker (no native colour input: Pyro does not paint it). */
export function ColorField({ value, onChange, presets = DEFAULT_SWATCHES, size = 'md', disabled, invalid, id, className, ...aria }: ColorFieldProps) {
  const control = useFieldControl({ id, 'aria-label': aria['aria-label'], 'aria-labelledby': aria['aria-labelledby'], invalid });
  const [open, setOpen] = useState(false);
  const [text, setText] = useState<string | null>(null);
  const box = useRef<HTMLDivElement | null>(null);
  const swatch = useRef<HTMLButtonElement | null>(null);
  const hex = normalizeHex(value) ?? '#000000';
  const close = useCallback(() => setOpen(false), []);

  const commit = () => {
    if (text == null) return;
    const next = normalizeHex(text);
    if (next && next !== hex) onChange(next);
    setText(null);
  };

  return (
    <>
      <div ref={box} className={cn(fieldBox, fieldSize[size], 'pl-1', control.invalid && fieldInvalid, disabled && fieldDisabled, open && 'border-blue hover:border-blue', className)}>
        <button
          ref={swatch}
          type="button"
          aria-label="Pick a colour"
          aria-haspopup="dialog"
          aria-expanded={open}
          disabled={disabled}
          onClick={() => setOpen(!open)}
          className={cn('shrink-0 rounded-xs border border-line-strong', size === 'sm' ? 'size-4' : 'size-[18px]')}
          style={{ backgroundColor: hex }}
        />
        <input
          type="text"
          id={control.id}
          aria-label={control['aria-label']}
          aria-labelledby={control['aria-labelledby']}
          aria-describedby={control['aria-describedby']}
          aria-invalid={control.invalid || undefined}
          autoComplete="off"
          spellCheck={false}
          maxLength={7}
          disabled={disabled}
          value={text ?? hex.toUpperCase()}
          onChange={(event) => setText(event.target.value)}
          onBlur={commit}
          onKeyDown={(event) => {
            if (event.key === 'Enter') commit();
            if (event.key === 'Escape' && text != null) {
              event.stopPropagation();
              setText(null);
            }
          }}
          onFocus={(event) => event.target.select()}
          className={cn(fieldInput, 'font-mono text-xs')}
        />
      </div>
      <FloatingPanel
        open={open}
        onClose={close}
        anchor={box}
        insideRefs={[swatch]}
        placement="bottom-start"
        role="dialog"
        aria-label="Colour picker"
        autoFocus="first"
        className="p-2.5"
      >
        <ColorPicker value={hex} onChange={onChange} presets={presets} />
      </FloatingPanel>
    </>
  );
}
