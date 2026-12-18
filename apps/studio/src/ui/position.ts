import { useCallback, useLayoutEffect, useState, type CSSProperties, type RefObject } from 'react';
import { clamp } from './styles';

/*
  Overlay positioning without a library: measure the anchor, place the floating element next to it with
  position: fixed, flip to the other side when it does not fit, clamp inside the viewport.
*/

export type Side = 'top' | 'bottom' | 'left' | 'right';
export type Align = 'start' | 'center' | 'end';
export type Placement = Side | `${Side}-start` | `${Side}-end`;

/** An element, or a point in the viewport (for context menus). */
export type Anchor = RefObject<Element | null> | { x: number; y: number };

export interface PositionOptions {
  open: boolean;
  anchor: Anchor | null | undefined;
  placement?: Placement;
  /** Gap between anchor and floating element. */
  offset?: number;
  /** Minimum distance to the viewport edge. */
  padding?: number;
  /** true: same width as the anchor. 'min': at least as wide. */
  matchWidth?: boolean | 'min';
}

export interface Position {
  style: CSSProperties;
  side: Side;
  ready: boolean;
  update: () => void;
}

interface Placed {
  left: number;
  top: number;
  maxHeight: number;
  maxWidth: number;
  anchorWidth: number;
  side: Side;
}

function anchorRect(anchor: Anchor): { left: number; top: number; right: number; bottom: number; width: number; height: number } | null {
  if ('x' in anchor) return { left: anchor.x, right: anchor.x, top: anchor.y, bottom: anchor.y, width: 0, height: 0 };
  const el = anchor.current;
  if (!el) return null;
  const r = el.getBoundingClientRect();
  return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height };
}

const OPPOSITE: Record<Side, Side> = { top: 'bottom', bottom: 'top', left: 'right', right: 'left' };

export function useAnchoredPosition(floating: RefObject<HTMLElement | null>, options: PositionOptions): Position {
  const { open, anchor, placement = 'bottom-start', offset = 4, padding = 8, matchWidth } = options;
  const [placed, setPlaced] = useState<Placed | null>(null);
  const pointX = anchor && 'x' in anchor ? anchor.x : null;
  const pointY = anchor && 'x' in anchor ? anchor.y : null;

  const update = useCallback(() => {
    const el = floating.current;
    if (!el || !anchor) return;
    const a = anchorRect(anchor);
    if (!a) return;
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const [wantSide, align = 'center'] = placement.split('-') as [Side, Align | undefined];
    // Natural size: what the content wants, before our max-height clamps it.
    const width = el.offsetWidth;
    const height = el.scrollHeight + (el.offsetHeight - el.clientHeight);

    const room: Record<Side, number> = {
      top: a.top - offset - padding,
      bottom: vh - a.bottom - offset - padding,
      left: a.left - offset - padding,
      right: vw - a.right - offset - padding,
    };
    const vertical = wantSide === 'top' || wantSide === 'bottom';
    const need = vertical ? height : width;
    let side = wantSide;
    if (need > room[side] && room[OPPOSITE[side]] > room[side]) side = OPPOSITE[side];

    let left: number;
    let top: number;
    let maxHeight: number;
    if (vertical) {
      maxHeight = Math.max(96, room[side]);
      const h = Math.min(height, maxHeight);
      top = side === 'bottom' ? a.bottom + offset : a.top - offset - h;
      left = align === 'start' ? a.left : align === 'end' ? a.right - width : a.left + a.width / 2 - width / 2;
      top = clamp(top, padding, Math.max(padding, vh - padding - h));
    } else {
      maxHeight = vh - padding * 2;
      const h = Math.min(height, maxHeight);
      left = side === 'right' ? a.right + offset : a.left - offset - width;
      top = align === 'start' ? a.top : align === 'end' ? a.bottom - h : a.top + a.height / 2 - h / 2;
      top = clamp(top, padding, Math.max(padding, vh - padding - h));
    }
    left = clamp(left, padding, Math.max(padding, vw - padding - width));

    const next: Placed = {
      left: Math.round(left),
      top: Math.round(top),
      maxHeight: Math.floor(maxHeight),
      maxWidth: vw - padding * 2,
      anchorWidth: Math.round(a.width),
      side,
    };
    setPlaced((prev) =>
      prev &&
      prev.left === next.left &&
      prev.top === next.top &&
      prev.maxHeight === next.maxHeight &&
      prev.maxWidth === next.maxWidth &&
      prev.anchorWidth === next.anchorWidth &&
      prev.side === next.side
        ? prev
        : next,
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [floating, anchor && 'x' in anchor ? null : anchor, pointX, pointY, placement, offset, padding]);

  useLayoutEffect(() => {
    if (!open) {
      setPlaced(null);
      return;
    }
    update();
    const el = floating.current;
    const anchorEl = anchor && !('x' in anchor) ? anchor.current : null;
    const onChange = () => update();
    window.addEventListener('resize', onChange);
    document.addEventListener('scroll', onChange, true);
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(onChange);
      if (el) observer.observe(el);
      if (anchorEl) observer.observe(anchorEl);
    }
    return () => {
      window.removeEventListener('resize', onChange);
      document.removeEventListener('scroll', onChange, true);
      observer?.disconnect();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, update]);

  const style: CSSProperties = {
    position: 'fixed',
    left: placed?.left ?? 0,
    top: placed?.top ?? 0,
    maxHeight: placed?.maxHeight,
    maxWidth: placed?.maxWidth,
  };
  // Not `visibility: hidden` while measuring: a hidden element cannot take focus.
  if (!placed) {
    style.opacity = 0;
    style.pointerEvents = 'none';
  }
  if (placed && matchWidth === true) style.width = placed.anchorWidth;
  if (placed && matchWidth === 'min') style.minWidth = placed.anchorWidth;

  return { style, side: placed?.side ?? (placement.split('-')[0] as Side), ready: !!placed, update };
}
