/**
 * Drawing pieces shared by the demo views: a small still of a screen, measuring a box, where
 * elements are inside a frame, one screen on the stage, and the focus drawn over a frame.
 * Every picture of the app here is an <AppFrame>.
 */
import { useId, useLayoutEffect, useRef, useState } from 'react';
import type { ReactNode, RefObject } from 'react';
import { deepEqual } from '@/model/spec';
import { VIEWPORTS } from '@/model/types';
import type { AppSpec, Moment, NodeId, RoutePath, StateId, Viewport } from '@/model/types';
import type { Rows } from '@/sim/app';
import { AppFrame, nodeRect } from '@/sim/app/view';
import type { AppFrameHandle } from '@/sim/app/view';
import { cn } from '@/ui';
import type { Overlay } from './model';

export interface Size {
  width: number;
  height: number;
}
/** The size of an element, kept up to date. Returns a ref to attach and the size (0 × 0 until it is measured). */
export function useBox<T extends HTMLElement = HTMLDivElement>(): [(el: T | null) => void, Size] {
  const [el, setEl] = useState<T | null>(null);
  const [box, setBox] = useState<Size>({ width: 0, height: 0 });
  useLayoutEffect(() => {
    if (!el) return;
    const measure = () => {
      const r = el.getBoundingClientRect();
      setBox((b) => (Math.abs(b.width - r.width) < 0.5 && Math.abs(b.height - r.height) < 0.5 ? b : { width: r.width, height: r.height }));
    };
    measure();
    window.addEventListener('resize', measure);
    const ro = typeof ResizeObserver === 'undefined' ? undefined : new ResizeObserver(measure);
    ro?.observe(el);
    return () => {
      window.removeEventListener('resize', measure);
      ro?.disconnect();
    };
  }, [el]);
  return [setEl, box];
}

/** The largest scale at which a viewport fits a box, never above `max`. 0 until the box is measured. */
export function fitScale(box: Size, viewport: Viewport, max = 1): number {
  const v = VIEWPORTS[viewport];
  if (box.width <= 0 || box.height <= 0) return 0;
  return Math.max(0.05, Math.min(max, box.width / v.width, box.height / v.height));
}

const same = (a: unknown, b: unknown) => a === b || deepEqual(a, b);
/**
 * The app as far as its screens go. Editing a demo changes the spec object but not what any screen
 * looks like, so the frames keep the spec they have and do not redraw while you type a narration.
 */
export function useAppSpec(spec: AppSpec): AppSpec {
  const ref = useRef(spec);
  const prev = ref.current;
  if (prev !== spec) {
    const keep = same(prev.tokens, spec.tokens) && same(prev.features, spec.features) && same(prev.nodes, spec.nodes) && same(prev.routes, spec.routes)
      && same(prev.data, spec.data) && same(prev.api, spec.api) && same(prev.studio.states, spec.studio.states);
    if (!keep) ref.current = spec;
  }
  return ref.current;
}

export interface StillProps {
  spec: AppSpec;
  rows: Rows;
  route: RoutePath;
  state?: StateId;
  viewport: Viewport;
  /** The moment to show. Left out: the screen as it starts. */
  moment?: Moment;
  /** The box the still is fitted into. */
  width: number;
  height: number;
  className?: string;
}
/** A small picture of one screen, fitted into a box. Nothing in it can be clicked. */
export function Still({ spec, rows, route, state, viewport, moment, width, height, className }: StillProps) {
  const v = VIEWPORTS[viewport];
  const scale = Math.min(width / v.width, height / v.height);
  return (
    // A frame this small leaves its own shadows out (see SHADOW_MIN_SCALE in the frame).
    <div aria-hidden className={cn('pointer-events-none flex shrink-0 items-center justify-center overflow-hidden rounded-xs border border-line bg-canvas', className)} style={{ width, height }}>
      {route in spec.routes && <AppFrame spec={spec} rows={rows} route={route} state={state} viewport={viewport} moment={moment} interactive={false} scale={scale} />}
    </div>
  );
}

export interface Rect {
  left: number;
  top: number;
  width: number;
  height: number;
}
const sameRects = (a: Rect[], b: Rect[]) => a.length === b.length && a.every((r, i) => Math.abs(r.left - b[i].left) < 0.5 && Math.abs(r.top - b[i].top) < 0.5 && Math.abs(r.width - b[i].width) < 0.5 && Math.abs(r.height - b[i].height) < 0.5);

/** Where elements are inside a frame, relative to its box and at its scale. */
export function measureNodes(frameEl: Element, ids: readonly NodeId[]): Rect[] {
  const box = frameEl.getBoundingClientRect();
  const out: Rect[] = [];
  for (const id of ids) {
    const r = nodeRect(frameEl, id);
    if (r && r.width > 0 && r.height > 0) out.push({ left: r.left - box.left, top: r.top - box.top, width: r.width, height: r.height });
  }
  return out;
}
/**
 * The rectangles of some elements of a frame, relative to the frame, measured again whenever `deps`
 * change and when the window resizes. Call it in the component that renders the frame.
 */
export function useNodeRects(frame: RefObject<AppFrameHandle | null>, ids: readonly NodeId[], deps: readonly unknown[]): Rect[] {
  const [rects, setRects] = useState<Rect[]>([]);
  const key = ids.join(' ');
  useLayoutEffect(() => {
    const measure = () => {
      const now = frame.current?.el;
      const next = now && key ? measureNodes(now, key.split(' ')) : [];
      setRects((prev) => (sameRects(prev, next) ? prev : next));
    };
    measure();
    const raf = requestAnimationFrame(measure);
    window.addEventListener('resize', measure);
    void document.fonts?.ready.then(measure).catch(() => undefined);
    return () => {
      cancelAnimationFrame(raf);
      window.removeEventListener('resize', measure);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [frame, key, ...deps]);
  return rects;
}

/**
 * How far down a screen has to be moved so that the first of the elements is on it: 0 while it is
 * within the first screenful, else the offset that centres it. In screen pixels, at the frame's scale.
 * `frameEl` is a frame drawn whole (fit="content"); `visible` is the height of the viewport box.
 */
export function revealOffset(frameEl: Element | null | undefined, ids: readonly NodeId[] | undefined, visible: number): number {
  if (!frameEl || !ids?.length) return 0;
  const r = nodeRect(frameEl, ids[0]);
  if (!r) return 0;
  const top = r.top - frameEl.getBoundingClientRect().top;
  if (top + r.height <= visible) return 0;
  return Math.max(0, Math.min(top - (visible - r.height) / 2, contentHeight(frameEl) - visible));
}
/** The height of a frame's whole screen, in screen pixels. Read from what is drawn, so it is right before the frame's box has grown to it. */
const contentHeight = (frameEl: Element): number => (frameEl.firstElementChild ?? frameEl).getBoundingClientRect().height;

export interface ScreenProps {
  frame: RefObject<AppFrameHandle | null>;
  spec: AppSpec;
  rows: Rows;
  route: RoutePath;
  state?: StateId;
  viewport: Viewport;
  moment: Moment;
  /** Given: the app is live and reports where it goes. Left out: a still. */
  onMoment?: (moment: Moment) => void;
  scale: number;
  /** Elements to bring onto the screen when `revealKey` changes (a new step). */
  reveal?: readonly NodeId[];
  revealKey?: unknown;
  /** Drawn over the screen and moving with it: the focus, markers. */
  children?: ReactNode;
  /** Drawn over the viewport box and staying put: a layer that catches clicks. */
  over?: ReactNode;
  className?: string;
}
/**
 * One screen of the app in a viewport-sized box, for the stage. A screen longer than the viewport
 * is drawn whole and moved inside the box (the mouse wheel moves it, and a step's focus is
 * brought into view), so what is drawn over it always sits on the element it belongs to.
 * It is moved with a transform, not scrolled: Pyro paints a scrolled box inside a scaled frame at
 * the unscaled offset, which puts everything measured on it in the wrong place.
 */
export function Screen({ frame, spec, rows, route, state, viewport, moment, onMoment, scale, reveal, revealKey, children, over, className }: ScreenProps) {
  const v = VIEWPORTS[viewport];
  const visible = v.height * scale;
  const [offset, setOffset] = useState(0);
  const revealIds = (reveal ?? []).join(' ');
  useLayoutEffect(() => {
    setOffset(revealOffset(frame.current?.el, revealIds ? revealIds.split(' ') : [], visible));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [revealKey, revealIds, visible, viewport, route]);
  const limit = () => Math.max(0, (frame.current?.el ? contentHeight(frame.current.el) : visible) - visible);
  // The screen may have become shorter (another moment): never show past its end.
  useLayoutEffect(() => {
    setOffset((o) => Math.min(o, limit()));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [moment, scale]);
  return (
    <div
      className={cn('relative shrink-0 overflow-hidden', className)}
      style={{ width: v.width * scale, height: visible }}
      onWheel={(e) => {
        const max = limit();
        if (max > 0) setOffset((o) => Math.max(0, Math.min(max, o + e.deltaY)));
      }}
    >
      <div className="absolute left-0 top-0" style={{ transform: offset ? `translateY(${-offset}px)` : undefined }} data-screen-offset={Math.round(offset)}>
        <AppFrame ref={frame} spec={spec} rows={rows} route={route} state={state} viewport={viewport} moment={moment} onMoment={onMoment} interactive={!!onMoment} scale={scale} fit="content" />
        <div className="pointer-events-none absolute inset-0 overflow-hidden">{children}</div>
      </div>
      {over}
    </div>
  );
}

const PAD = 6;
/** The focus as the viewer sees it: nothing, a ring around each element, or everything else dimmed. */
export function FocusLayer({ rects, mode }: { rects: Rect[]; mode: Overlay }) {
  const maskId = `focus-${useId().replace(/[^a-zA-Z0-9]/g, '')}`;
  if (mode === 'none' || !rects.length) return null;
  if (mode === 'outline') {
    return (
      <>
        {rects.map((r, i) => (
          <div
            key={i}
            data-focus-ring=""
            className="pointer-events-none absolute rounded-md border-2 border-accent shadow-[0_0_0_4px_color-mix(in_srgb,var(--color-accent)_24%,transparent)]"
            style={{ left: r.left - PAD, top: r.top - PAD, width: r.width + 2 * PAD, height: r.height + 2 * PAD }}
          />
        ))}
      </>
    );
  }
  return (
    // The dimming is drawn over the app, not over Studio: it is the dark scrim in both themes.
    <svg data-theme="dark" data-focus-spotlight="" aria-hidden className="pointer-events-none absolute inset-0 size-full">
      <defs>
        <mask id={maskId}>
          <rect width="100%" height="100%" fill="white" />
          {rects.map((r, i) => <rect key={i} x={r.left - PAD} y={r.top - PAD} width={r.width + 2 * PAD} height={r.height + 2 * PAD} rx={8} fill="black" />)}
        </mask>
      </defs>
      <rect width="100%" height="100%" mask={`url(#${maskId})`} className="fill-scrim" />
      {rects.map((r, i) => <rect key={i} x={r.left - PAD} y={r.top - PAD} width={r.width + 2 * PAD} height={r.height + 2 * PAD} rx={8} fill="none" strokeWidth={2} className="stroke-accent" />)}
    </svg>
  );
}

/** A plain rectangle over a frame: the element under the pointer, a picked element, a click about to happen. */
export function Marker({ rect, tone = 'blue', label, solid }: { rect: Rect; tone?: 'blue' | 'accent'; label?: ReactNode; solid?: boolean }) {
  return (
    <div
      className={cn('pointer-events-none absolute rounded-sm border-2', tone === 'blue' ? 'border-blue' : 'border-accent', solid && (tone === 'blue' ? 'bg-blue/10' : 'bg-accent/15'))}
      style={{ left: rect.left - 2, top: rect.top - 2, width: rect.width + 4, height: rect.height + 4 }}
    >
      {label != null && (
        <span className={cn('absolute -top-5 left-[-2px] whitespace-nowrap rounded-xs px-1.5 text-2xs font-medium leading-[18px] text-on-solid', tone === 'blue' ? 'bg-blue' : 'bg-accent')}>{label}</span>
      )}
    </div>
  );
}

/** The space kept under a stage frame for the caption, so the frame does not move from step to step. */
export const CAPTION_HEIGHT = { editor: 100, player: 132 };

/** What the viewer reads under the frame: the step's number and title, then its narration. */
export function Caption({ number, title, narration, width, height, large }: { number: number; title: string; narration: string; width: number; height: number; large?: boolean }) {
  return (
    <div className="flex shrink-0 flex-col" style={{ width, height }} data-demo-caption="">
      <div className={cn('max-h-full overflow-auto rounded-lg border border-line bg-panel shadow-raise scroll-thin', large ? 'px-5 py-4' : 'px-4 py-3')}>
        <div className="flex items-center gap-2">
          <span className={cn('flex shrink-0 items-center justify-center rounded-full bg-accent font-semibold text-on-solid', large ? 'size-6 text-xs' : 'size-5 text-2xs')}>{number}</span>
          <span className={cn('truncate font-semibold text-ink', large ? 'text-lg' : 'text-sm')}>{title || 'Untitled step'}</span>
        </div>
        {narration.trim() ? (
          <p className={cn('mt-1.5 text-ink', large ? 'text-lg' : 'text-base')}>{narration}</p>
        ) : (
          <p className="mt-1.5 text-sm text-faint">No narration yet.</p>
        )}
      </div>
    </div>
  );
}
