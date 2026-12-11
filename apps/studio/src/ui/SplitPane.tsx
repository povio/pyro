import { Children, useEffect, useRef, useState, type KeyboardEvent, type PointerEvent, type ReactNode } from 'react';
import { cn } from './cn';
import { useControllable } from './hooks';
import { clamp } from './styles';

export interface SplitPaneProps {
  /** Exactly two children: the first and the second pane. */
  children: ReactNode;
  /** horizontal: side by side. vertical: stacked. */
  direction?: 'horizontal' | 'vertical';
  /** Which pane has the fixed size; the other one takes the rest. Default "first". */
  fixed?: 'first' | 'second';
  /** Size of the fixed pane in px. Leave out to let the split keep it (see `defaultSize`). */
  size?: number;
  defaultSize?: number;
  /** Smallest size of the fixed pane. */
  min?: number;
  /** Largest size of the fixed pane. */
  max?: number;
  /** Smallest size of the other pane. */
  minOther?: number;
  /** Called while dragging and on arrow keys. Persist the size from here. */
  onResize?: (size: number) => void;
  /** Accessible name of the divider. */
  label?: string;
  className?: string;
}

/** Two panes with a draggable divider. Double-click the divider to return to the default size. */
export function SplitPane({ children, direction = 'horizontal', fixed = 'first', size: sizeProp, defaultSize = 280, min = 160, max = 640, minOther = 200, onResize, label = 'Resize panes', className }: SplitPaneProps) {
  const [size, setSize] = useControllable(sizeProp, defaultSize, onResize);
  const root = useRef<HTMLDivElement | null>(null);
  const drag = useRef<{ at: number; size: number } | null>(null);
  const [dragging, setDragging] = useState(false);
  const horizontal = direction === 'horizontal';
  const [first, second] = Children.toArray(children);

  const limit = (next: number) => {
    const rect = root.current?.getBoundingClientRect();
    const total = rect ? (horizontal ? rect.width : rect.height) : Infinity;
    return Math.round(clamp(next, min, Math.max(min, Math.min(max, total - minOther))));
  };
  const onPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    drag.current = { at: horizontal ? event.clientX : event.clientY, size };
    setDragging(true);
  };
  const onPointerMove = (event: PointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (!d) return;
    const delta = (horizontal ? event.clientX : event.clientY) - d.at;
    const next = limit(d.size + (fixed === 'first' ? delta : -delta));
    if (next !== size) setSize(next);
  };
  const onPointerUp = () => {
    drag.current = null;
    setDragging(false);
  };
  const onKeyDown = (event: KeyboardEvent) => {
    const step = event.shiftKey ? 48 : 12;
    const grow = horizontal ? 'ArrowRight' : 'ArrowDown';
    const shrink = horizontal ? 'ArrowLeft' : 'ArrowUp';
    let delta = event.key === grow ? step : event.key === shrink ? -step : 0;
    if (!delta) return;
    if (fixed === 'second') delta = -delta;
    event.preventDefault();
    setSize(limit(size + delta));
  };
  useEffect(() => {
    if (!dragging) return;
    const previous = document.body.style.cursor;
    document.body.style.cursor = horizontal ? 'col-resize' : 'row-resize';
    document.body.style.userSelect = 'none';
    return () => {
      document.body.style.cursor = previous;
      document.body.style.userSelect = '';
    };
  }, [dragging, horizontal]);

  const fixedStyle = horizontal ? { width: size } : { height: size };
  // One-cell grids: whatever is put in a pane fills it, without needing flex-1 or h-full.
  const pane = 'grid min-h-0 min-w-0 grid-cols-[minmax(0,1fr)] grid-rows-[minmax(0,1fr)] overflow-hidden';
  const divider = (
    <div
      role="separator"
      tabIndex={0}
      aria-label={label}
      aria-orientation={horizontal ? 'vertical' : 'horizontal'}
      aria-valuenow={size}
      aria-valuemin={min}
      aria-valuemax={max}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onPointerCancel={onPointerUp}
      onDoubleClick={() => setSize(limit(defaultSize))}
      onKeyDown={onKeyDown}
      className={cn('group relative z-10 shrink-0 touch-none bg-line', horizontal ? 'w-px cursor-col-resize' : 'h-px cursor-row-resize')}
    >
      {/* A wider invisible grab area, and the line that lights up. */}
      <span className={cn('absolute', horizontal ? '-left-1 -right-1 inset-y-0' : '-top-1 -bottom-1 inset-x-0')} />
      <span
        className={cn(
          'pointer-events-none absolute bg-blue opacity-0 transition-opacity duration-150 group-hover:opacity-100',
          horizontal ? '-left-px -right-px inset-y-0' : '-top-px -bottom-px inset-x-0',
          dragging && 'opacity-100',
        )}
      />
    </div>
  );

  return (
    <div ref={root} className={cn('flex min-h-0 min-w-0', horizontal ? 'flex-row' : 'flex-col', className)}>
      <div className={cn(pane, fixed === 'first' ? 'shrink-0' : 'flex-1')} style={fixed === 'first' ? fixedStyle : undefined}>
        {first}
      </div>
      {divider}
      <div className={cn(pane, fixed === 'second' ? 'shrink-0' : 'flex-1')} style={fixed === 'second' ? fixedStyle : undefined}>
        {second}
      </div>
    </div>
  );
}
