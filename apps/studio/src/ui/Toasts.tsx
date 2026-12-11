import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type ReactNode } from 'react';
import { CircleAlert, CircleCheck, Info, TriangleAlert, X } from 'lucide-react';
import { cn } from './cn';
import { Portal } from './Portal';
import { Spinner } from './Spinner';

export type ToastTone = 'neutral' | 'info' | 'ok' | 'warn' | 'bad' | 'busy';

export interface ToastOptions {
  tone?: ToastTone;
  /** A second, muted line. */
  description?: ReactNode;
  /** One button on the toast, for example Undo. The toast closes when it is pressed. */
  action?: { label: string; onClick: () => void };
  /** Milliseconds before it goes away. 0 keeps it until dismissed. Default 3500 (5000 with an action). Hovering it holds it. */
  duration?: number;
  /** Reuse an id to update a toast in place ("Saving" then "Saved"). */
  id?: string;
}

interface ToastItem extends ToastOptions {
  id: string;
  message: ReactNode;
}

let items: ToastItem[] = [];
let counter = 0;
const listeners = new Set<() => void>();
const timers = new Map<string, number>();

function emit() {
  for (const listener of listeners) listener();
}

function dismiss(id?: string) {
  if (id == null) {
    for (const timer of timers.values()) window.clearTimeout(timer);
    timers.clear();
    items = [];
  } else {
    const timer = timers.get(id);
    if (timer != null) window.clearTimeout(timer);
    timers.delete(id);
    items = items.filter((item) => item.id !== id);
  }
  emit();
}

function show(message: ReactNode, options: ToastOptions = {}): string {
  const id = options.id ?? `toast-${++counter}`;
  const item: ToastItem = { ...options, id, message };
  items = items.some((existing) => existing.id === id) ? items.map((existing) => (existing.id === id ? item : existing)) : [...items, item].slice(-4);
  const old = timers.get(id);
  if (old != null) window.clearTimeout(old);
  const duration = options.duration ?? (options.tone === 'busy' ? 0 : options.action ? 5000 : 3500);
  if (duration > 0) timers.set(id, window.setTimeout(() => dismiss(id), duration));
  emit();
  return id;
}

/** A toast under the pointer stays; it goes a moment after the pointer leaves. */
function hold(id: string) {
  const timer = timers.get(id);
  if (timer != null) window.clearTimeout(timer);
  timers.delete(id);
}
function release(id: string) {
  const item = items.find((existing) => existing.id === id);
  if (!item || item.tone === 'busy' || item.duration === 0) return;
  timers.set(id, window.setTimeout(() => dismiss(id), 1500));
}

/**
 * Show a short message at the bottom of the window. Returns the toast id.
 * `toast('Saved')`, `toast('Could not share', { tone: 'bad' })`,
 * `toast('Discarded 3 changes', { action: { label: 'Undo', onClick } })`. `toast.dismiss(id?)` closes.
 */
export const toast: ((message: ReactNode, options?: ToastOptions) => string) & { dismiss: (id?: string) => void } = Object.assign(show, { dismiss });

const icons: Record<ToastTone, ReactNode> = {
  neutral: null,
  info: <Info className="size-4 shrink-0 text-blue-ink" aria-hidden />,
  ok: <CircleCheck className="size-4 shrink-0 text-ok-ink" aria-hidden />,
  warn: <TriangleAlert className="size-4 shrink-0 text-warn-ink" aria-hidden />,
  bad: <CircleAlert className="size-4 shrink-0 text-bad-ink" aria-hidden />,
  busy: <Spinner size={14} className="text-muted" />,
};

export interface ToasterProps {
  /** Where the stack sits. Default bottom-center. */
  position?: 'bottom-center' | 'bottom-right' | 'bottom-left';
  className?: string;
}

/**
 * Put this attribute on anything docked at the bottom of the window (a bar of actions, a message box,
 * canvas controls): toasts stack above whatever of it lies under them, never on it.
 */
export const DOCKED_ATTR = 'data-docked';
/** The widest a toast gets. What is docked within this width of the stack's edge lifts it. */
const TOAST_WIDTH = 360;
const EDGE = 12;

/**
 * Where the stack goes: how far it rises to clear what is docked under it, and how wide a toast may be.
 * While a dialog is open its scrim covers the docks, so none count; a toast then stays beside the dialog
 * (no wider than the room to its left) rather than on it, unless the window is too narrow for that.
 */
function placeFor(stack: HTMLElement, position: NonNullable<ToasterProps['position']>): { lift: number; width: number } {
  const modal = document.querySelector('[aria-modal="true"]');
  if (modal) {
    const room = modal.getBoundingClientRect().left - EDGE * 2;
    return { lift: 0, width: position === 'bottom-left' && room >= 200 ? Math.min(TOAST_WIDTH, room) : TOAST_WIDTH };
  }
  const box = stack.getBoundingClientRect();
  const left = position === 'bottom-left' ? box.left : position === 'bottom-right' ? box.right - TOAST_WIDTH : box.left + box.width / 2 - TOAST_WIDTH / 2;
  const right = left + TOAST_WIDTH;
  let top = window.innerHeight;
  for (const el of Array.from(document.querySelectorAll(`[${DOCKED_ATTR}]`))) {
    const r = el.getBoundingClientRect();
    if (!r.width || !r.height || r.right <= left || r.left >= right || r.bottom < window.innerHeight / 2) continue;
    top = Math.min(top, r.top);
  }
  return { lift: Math.max(0, Math.round(window.innerHeight - top)), width: TOAST_WIDTH };
}

/**
 * Renders the toasts. Mount once, near the root of the app. They sit above what is open in the app
 * (dialogs included) but under popovers and menus, so an open list is never hidden by one.
 */
export function Toaster({ position = 'bottom-center', className }: ToasterProps) {
  const list = useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => items,
    () => items,
  );
  useEffect(() => () => dismiss(), []);
  const stack = useRef<HTMLDivElement | null>(null);
  const [lift, setLift] = useState(0);
  const [width, setWidth] = useState(TOAST_WIDTH);
  const some = list.length > 0;
  // While toasts are up, keep clear of what is docked under them: it can appear, grow or go (a mode changes, a message box grows).
  useLayoutEffect(() => {
    if (!some) return;
    const place = () => {
      if (!stack.current) return;
      const at = placeFor(stack.current, position);
      setLift(at.lift);
      setWidth(at.width);
    };
    place();
    window.addEventListener('resize', place);
    const timer = window.setInterval(place, 300);
    return () => {
      window.removeEventListener('resize', place);
      window.clearInterval(timer);
    };
  }, [some, list, position]);
  return (
    <Portal>
      <div
        ref={stack}
        role="region"
        aria-label="Notifications"
        style={{ bottom: EDGE + lift }}
        className={cn(
          'pointer-events-none fixed z-[45] flex flex-col gap-2',
          position === 'bottom-center' ? 'left-1/2 -translate-x-1/2 items-center' : position === 'bottom-right' ? 'right-3 items-end' : 'left-3 items-start',
          className,
        )}
      >
        {list.map((item) => (
          <div
            key={item.id}
            role={item.tone === 'bad' ? 'alert' : 'status'}
            onPointerEnter={() => hold(item.id)}
            onPointerLeave={() => release(item.id)}
            style={{ maxWidth: `min(${width}px, calc(100vw - ${EDGE * 2}px))` }}
            className="pointer-events-auto flex items-start gap-2.5 rounded-md border border-line bg-panel py-2 pl-3 pr-2 text-sm text-ink shadow-pop"
          >
            {icons[item.tone ?? 'neutral'] && <span className="flex h-[18px] items-center">{icons[item.tone ?? 'neutral']}</span>}
            <div className="min-w-0 flex-1 break-words">
              <div className="font-medium">{item.message}</div>
              {item.description && <div className="mt-0.5 text-xs text-muted">{item.description}</div>}
            </div>
            {item.action && (
              <button
                type="button"
                onClick={() => {
                  dismiss(item.id);
                  item.action!.onClick();
                }}
                className="-my-0.5 inline-flex h-[22px] shrink-0 items-center rounded-sm px-1.5 text-sm font-medium text-blue-ink hover:bg-hover"
              >
                {item.action.label}
              </button>
            )}
            <button
              type="button"
              aria-label="Dismiss"
              onClick={() => dismiss(item.id)}
              className="-my-0.5 inline-flex size-[22px] shrink-0 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-ink"
            >
              <X className="size-3.5" aria-hidden />
            </button>
          </div>
        ))}
      </div>
    </Portal>
  );
}
