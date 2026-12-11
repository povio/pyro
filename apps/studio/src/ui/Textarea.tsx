import { useLayoutEffect, useRef, type ComponentProps } from 'react';
import { cn } from './cn';
import { useFieldControl } from './Field';
import { mergeRefs } from './styles';

export interface TextareaProps extends ComponentProps<'textarea'> {
  onValueChange?: (value: string) => void;
  /** Grow with the text, between `minRows` and `maxRows`. */
  autoGrow?: boolean;
  minRows?: number;
  maxRows?: number;
  invalid?: boolean;
  /** No border or background: for a composer that draws its own box. */
  bare?: boolean;
}

const LINE = 18;

/** A multi-line text field. */
export function Textarea({
  onValueChange,
  onChange,
  autoGrow,
  minRows = 2,
  maxRows = 10,
  invalid,
  bare,
  disabled,
  className,
  id,
  ref,
  value,
  ...rest
}: TextareaProps) {
  const control = useFieldControl({ id, 'aria-label': rest['aria-label'], 'aria-labelledby': rest['aria-labelledby'], invalid });
  const inner = useRef<HTMLTextAreaElement | null>(null);
  const pad = bare ? 0 : 12;

  const fit = () => {
    const el = inner.current;
    if (!el || !autoGrow) return;
    el.style.height = 'auto';
    const border = el.offsetHeight - el.clientHeight;
    const max = maxRows * LINE + pad + border;
    const next = Math.min(max, el.scrollHeight + border);
    el.style.height = `${next}px`;
    el.style.overflowY = el.scrollHeight + border > max ? 'auto' : 'hidden';
  };
  useLayoutEffect(fit);

  return (
    <textarea
      ref={mergeRefs(inner, ref)}
      rows={minRows}
      disabled={disabled}
      spellCheck={false}
      value={value}
      {...rest}
      id={control.id}
      aria-labelledby={control['aria-labelledby']}
      aria-describedby={rest['aria-describedby'] ?? control['aria-describedby']}
      aria-invalid={control.invalid || undefined}
      onChange={(event) => {
        onChange?.(event);
        onValueChange?.(event.target.value);
        fit();
      }}
      className={cn(
        'block w-full resize-none text-sm leading-[18px] text-ink outline-none placeholder:text-faint scroll-thin',
        bare
          ? 'bg-transparent p-0'
          : 'rounded-sm border border-line bg-field px-2 py-[5px] transition-[border-color,box-shadow] duration-150 field-ring hover:border-line-strong',
        !bare && control.invalid && 'border-bad hover:border-bad',
        disabled && 'pointer-events-none opacity-55',
        className,
      )}
    />
  );
}
