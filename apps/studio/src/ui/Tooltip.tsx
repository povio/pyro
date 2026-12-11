import { cloneElement, useEffect, useId, useRef, useState, type ReactElement, type ReactNode } from 'react';
import { cn } from './cn';
import { Portal } from './Portal';
import { useAnchoredPosition, type Placement } from './position';
import { mergeRefs } from './styles';

export interface TooltipProps {
  /** Plain text. Nothing is shown when empty. */
  content: ReactNode;
  /** Optional shortcut shown after the text, for example "Cmd K". */
  shortcut?: string;
  placement?: Placement;
  /** Milliseconds before it shows on hover. Default 450. Keyboard focus shows it at once. */
  delay?: number;
  disabled?: boolean;
  /** One element that accepts ref and pointer/focus handlers (any kit component or DOM element). */
  children: ReactElement<any>;
}

export function Tooltip({ content, shortcut, placement = 'top', delay = 450, disabled, children }: TooltipProps) {
  const [open, setOpen] = useState(false);
  const anchor = useRef<HTMLElement | null>(null);
  const tip = useRef<HTMLDivElement | null>(null);
  const timer = useRef<number | null>(null);
  const id = useId();
  const pos = useAnchoredPosition(tip, { open, anchor, placement, offset: 6 });

  const clear = () => {
    if (timer.current != null) window.clearTimeout(timer.current);
    timer.current = null;
  };
  const show = (wait: number) => {
    clear();
    if (disabled || !content) return;
    timer.current = window.setTimeout(() => setOpen(true), wait);
  };
  const hide = () => {
    clear();
    setOpen(false);
  };
  useEffect(() => clear, []);
  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') hide();
    };
    window.addEventListener('keydown', onKey);
    window.addEventListener('scroll', hide, true);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('scroll', hide, true);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  const child = children.props as Record<string, any>;
  const trigger = cloneElement(children, {
    ref: mergeRefs(anchor, child.ref),
    'aria-describedby': open ? id : child['aria-describedby'],
    onPointerEnter: (event: any) => {
      child.onPointerEnter?.(event);
      if (event.pointerType !== 'touch') show(delay);
    },
    onPointerLeave: (event: any) => {
      child.onPointerLeave?.(event);
      hide();
    },
    onPointerDown: (event: any) => {
      child.onPointerDown?.(event);
      hide();
    },
    onFocus: (event: any) => {
      child.onFocus?.(event);
      if (event.target?.hasAttribute?.('data-focus-visible')) show(0);
    },
    onBlur: (event: any) => {
      child.onBlur?.(event);
      hide();
    },
  });

  return (
    <>
      {trigger}
      {open && (
        <Portal>
          <div
            ref={tip}
            id={id}
            role="tooltip"
            style={pos.style}
            className={cn(
              'pointer-events-none z-[70] flex max-w-64 items-center gap-2 rounded-sm bg-ink px-2 py-1 text-xs font-medium text-panel shadow-pop',
            )}
          >
            <span>{content}</span>
            {shortcut && <span className="opacity-60">{shortcut}</span>}
          </div>
        </Portal>
      )}
    </>
  );
}
