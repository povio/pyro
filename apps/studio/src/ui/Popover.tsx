import {
  cloneElement,
  useCallback,
  useEffect,
  useRef,
  type ComponentProps,
  type ReactElement,
  type ReactNode,
  type RefObject,
} from 'react';
import { cn } from './cn';
import { focusables } from './focus';
import { useControllable, useOutsideClick } from './hooks';
import { Portal, useLayer } from './Portal';
import { useAnchoredPosition, type Anchor, type Placement } from './position';
import { mergeRefs, popSurface } from './styles';

/* ───────── The floating panel every anchored overlay is built on (menu, select, combobox, colour) ───────── */

export interface FloatingPanelProps extends Omit<ComponentProps<'div'>, 'ref' | 'autoFocus'> {
  open: boolean;
  onClose: () => void;
  anchor: Anchor | null | undefined;
  placement?: Placement;
  offset?: number;
  matchWidth?: boolean | 'min';
  /** Elements that count as inside for outside-click (the trigger, a combobox input). */
  insideRefs?: RefObject<HTMLElement | null>[];
  /** Where focus goes on open: the first control inside, the panel itself, or nowhere. */
  autoFocus?: 'first' | 'panel' | false;
  /** Give focus back to what had it before, when the panel closes. Default true. */
  restoreFocus?: boolean;
  panelRef?: RefObject<HTMLDivElement | null>;
}

export function FloatingPanel({
  open,
  onClose,
  anchor,
  placement = 'bottom-start',
  offset = 4,
  matchWidth,
  insideRefs = [],
  autoFocus = 'first',
  restoreFocus = true,
  panelRef,
  className,
  style,
  children,
  ...rest
}: FloatingPanelProps) {
  const inner = useRef<HTMLDivElement | null>(null);
  const pos = useAnchoredPosition(inner, { open, anchor, placement, offset, matchWidth });
  const isTop = useLayer(open);

  useOutsideClick([inner, ...insideRefs], onClose, open);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || !isTop()) return;
      event.preventDefault();
      event.stopPropagation();
      onClose();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, onClose]);

  useEffect(() => {
    if (!open) return;
    const previous = document.activeElement as HTMLElement | null;
    const panel = inner.current;
    if (panel && autoFocus) {
      const first = autoFocus === 'first' ? focusables(panel)[0] : null;
      (first ?? panel).focus({ preventScroll: true });
    }
    return () => {
      if (!restoreFocus || !previous || !previous.isConnected) return;
      const active = document.activeElement;
      if (!active || active === document.body || (panel && panel.contains(active))) previous.focus({ preventScroll: true });
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  if (!open) return null;
  return (
    <Portal>
      <div
        ref={mergeRefs(inner, panelRef)}
        data-ui-layer=""
        data-side={pos.side}
        tabIndex={-1}
        style={{ ...pos.style, ...style }}
        className={cn('z-50 overflow-auto outline-none scroll-thin', popSurface, className)}
        {...rest}
      >
        {children}
      </div>
    </Portal>
  );
}

/* ───────── Trigger wiring shared by Popover, Menu and friends ───────── */

export function useTrigger(
  trigger: ReactElement<any> | undefined,
  state: { open: boolean; setOpen: (open: boolean) => void; popup: 'dialog' | 'menu' | 'listbox' | 'true'; controls?: string },
): [ReactNode, RefObject<HTMLElement | null>] {
  const ref = useRef<HTMLElement | null>(null);
  if (!trigger) return [null, ref];
  const child = trigger.props as Record<string, any>;
  const node = cloneElement(trigger, {
    ref: mergeRefs(ref, child.ref),
    'aria-haspopup': state.popup,
    'aria-expanded': state.open,
    'aria-controls': state.open ? state.controls : undefined,
    'data-open': state.open ? '' : undefined,
    onClick: (event: any) => {
      child.onClick?.(event);
      if (!event.defaultPrevented) state.setOpen(!state.open);
    },
  });
  return [node, ref];
}

/* ───────── Popover ───────── */

export interface PopoverProps {
  /** The element that opens it (a Button, IconButton, Pill ...). It gets the click handler and aria state. */
  trigger?: ReactElement<any>;
  /** Anchor to something other than the trigger: an element ref, or a point `{ x, y }`. */
  anchor?: Anchor;
  open?: boolean;
  defaultOpen?: boolean;
  onOpenChange?: (open: boolean) => void;
  placement?: Placement;
  offset?: number;
  matchWidth?: boolean | 'min';
  /** Content, or a function that receives `close`. */
  children: ReactNode | ((api: { close: () => void }) => ReactNode);
  /** Inner padding. Default true. */
  padded?: boolean;
  /** Fixed width in px. */
  width?: number;
  autoFocus?: 'first' | 'panel' | false;
  'aria-label'?: string;
  className?: string;
}

/**
 * A panel anchored to an element. It flips and clamps inside the viewport, closes on outside click
 * and Escape, and gives focus back to the trigger.
 */
export function Popover({
  trigger,
  anchor,
  open: openProp,
  defaultOpen = false,
  onOpenChange,
  placement = 'bottom-start',
  offset,
  matchWidth,
  children,
  padded = true,
  width,
  autoFocus = 'first',
  className,
  ...aria
}: PopoverProps) {
  const [open, setOpen] = useControllable(openProp, defaultOpen, onOpenChange);
  const [triggerNode, triggerRef] = useTrigger(trigger, { open, setOpen, popup: 'dialog' });
  const close = useCallback(() => setOpen(false), [setOpen]);
  return (
    <>
      {triggerNode}
      <FloatingPanel
        open={open}
        onClose={close}
        anchor={anchor ?? triggerRef}
        insideRefs={[triggerRef]}
        placement={placement}
        offset={offset}
        matchWidth={matchWidth}
        autoFocus={autoFocus}
        role="dialog"
        aria-label={aria['aria-label']}
        style={width ? { width } : undefined}
        className={cn(padded && 'p-3', className)}
      >
        {typeof children === 'function' ? children({ close }) : children}
      </FloatingPanel>
    </>
  );
}
