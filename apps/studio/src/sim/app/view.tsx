/**
 * The simulated app for people: <AppFrame> draws a screen's element tree with React, at the
 * viewport's real pixel size inside a box scaled with a CSS transform. Every picture of the
 * demo app in Studio (canvas frame, preview, comparison, thumbnail, test filmstrip) is this.
 */
import { createElement, memo, useCallback, useEffect, useImperativeHandle, useInsertionEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode, Ref } from 'react';
import {
  Check, ChevronRight, Circle, CircleAlert, CircleCheck, CreditCard, Inbox, Layers, LoaderCircle, Lock, Mail, Receipt,
  Rocket, SearchX, ShieldCheck, Sparkles, TriangleAlert, UserPlus, Zap,
} from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { VIEWPORTS } from '@/model/types';
import type { AppSpec, Moment, NodeId, RoutePath, StateId, Viewport } from '@/model/types';
import { dispatch, initialMoment, isPending } from './core';
import type { AppEvent } from './core';
import type { El } from './el';
import { render } from './screens';
import type { App, Rows } from './screens';

export { layers, linksOf, statesFor } from './core';
export type { AppLink, LayerNode } from './core';
export { nodeMeta, nodeProps } from './nodes';
export type { FieldDef, NodeKind, NodeMeta } from './nodes';

const ICONS: Record<string, LucideIcon> = {
  check: Check, 'chevron-right': ChevronRight, circle: Circle, 'circle-alert': CircleAlert, 'circle-check': CircleCheck,
  'credit-card': CreditCard, inbox: Inbox, layers: Layers, 'loader-circle': LoaderCircle, lock: Lock, mail: Mail, receipt: Receipt,
  rocket: Rocket, 'search-x': SearchX, 'shield-check': ShieldCheck, sparkles: Sparkles, 'triangle-alert': TriangleAlert,
  'user-plus': UserPlus, zap: Zap,
};

type Fire = (event: AppEvent) => void;

/**
 * Below this scale a frame is drawn without shadows. In Pyro a large blurred `box-shadow` with a
 * negative spread (the highlighted plan card's) paints as a solid grey block once the frame is
 * scaled this far down, and at that size a shadow is a pixel or less anyway.
 */
export const SHADOW_MIN_SCALE = 0.25;
const FRAME_STYLE_ID = 'app-frame-styles';
/** The frame's own stylesheet: rules about the frame box itself, never about the app inside it. */
const FRAME_CSS = '[data-app-frame][data-shadows="off"] * { box-shadow: none !important; }';
/** Puts the frame's stylesheet in the document, once for every frame on the page. */
function useFrameStyles(): void {
  useInsertionEffect(() => {
    if (typeof document === 'undefined' || document.getElementById(FRAME_STYLE_ID)) return;
    const style = document.createElement('style');
    style.id = FRAME_STYLE_ID;
    style.textContent = FRAME_CSS;
    document.head.appendChild(style);
  }, []);
}

/** One element of the tree as a React element. `fire` is null in a still frame. */
function draw(el: El, key: string | number, fire: Fire | null): ReactNode {
  if (el.hidden) return null;
  if (el.tag === '#text') return el.text ?? null;
  if (el.tag === 'icon') return createElement(ICONS[el.icon ?? ''] ?? Circle, { key, className: el.cls, 'aria-hidden': true });

  const p: Record<string, unknown> = { key };
  if (el.cls) p.className = el.cls;
  if (el.style) p.style = el.style;
  if (el.node) p['data-node'] = el.node;
  if (el.role) p.role = el.role;
  if (el.name !== undefined) p['aria-label'] = el.name;
  if (el.checked !== undefined) p['aria-checked'] = el.checked;
  if (el.current) p['aria-current'] = 'page';
  if (el.progress !== undefined) {
    p['aria-valuemin'] = 0;
    p['aria-valuemax'] = 100;
    p['aria-valuenow'] = el.progress;
  }
  if (el.tag === 'button') {
    p.type = 'button';
    if (el.disabled) p.disabled = true;
    if (!fire) p.tabIndex = -1;
  } else if (el.disabled) p['aria-disabled'] = true;

  if (el.field !== undefined) {
    const field = el.field;
    p.value = el.value ?? '';
    p.placeholder = el.placeholder;
    if (el.tag === 'input') p.type = el.input === 'password' ? 'password' : 'text';
    if (el.tag === 'textarea') p.rows = 3;
    p.autoComplete = 'off';
    p.spellCheck = false;
    if (fire) p.onChange = (e: { target: { value: string } }) => fire({ input: { field, value: e.target.value } });
    else {
      p.readOnly = true;
      p.tabIndex = -1;
    }
    return createElement(el.tag, p);
  }
  if (fire && el.act && !el.disabled) {
    p.onClick = (e: { preventDefault(): void; stopPropagation(): void }) => {
      e.preventDefault();
      e.stopPropagation();
      fire({ click: el });
    };
    if (el.tag === 'a') p.tabIndex = 0;
  }
  const kids = el.children?.map((k, i) => draw(k, i, fire));
  if (el.text !== undefined) return kids ? createElement(el.tag, p, el.text, ...kids) : createElement(el.tag, p, el.text);
  return kids ? createElement(el.tag, p, ...kids) : createElement(el.tag, p);
}

export interface AppFrameHandle {
  /** Back to the initial moment of the route and state. */
  reset(): void;
  /** The frame's outer element: pass it to nodeAt and nodeRect. */
  readonly el: HTMLDivElement | null;
  /** The moment the frame shows now. */
  readonly moment: Moment;
}
export interface AppFrameProps {
  spec: AppSpec;
  rows: Rows;
  route: RoutePath;
  state?: StateId;
  viewport: Viewport;
  /** Controlled: the moment to show. Omit to let the frame keep its own, starting from initialMoment. */
  moment?: Moment;
  /** Called with every new moment. An uncontrolled frame also calls it with its first moment and after a restart. */
  onMoment?: (moment: Moment) => void;
  /** false = a still: no handlers, no pointer events, nothing moves. Default true. */
  interactive?: boolean;
  /** Size of the box relative to the viewport's real pixels. Default 1. */
  scale?: number;
  /**
   * 'viewport' (default): the box has the viewport's size; a longer screen scrolls inside it
   * (or is cut off in a still). 'content': the box grows to show the whole screen.
   */
  fit?: 'viewport' | 'content';
  /** Draw shadows. Default: on from SHADOW_MIN_SCALE up, off below it (thumbnails, filmstrips, sitemaps). */
  shadows?: boolean;
  className?: string;
  ref?: Ref<AppFrameHandle>;
}

function Frame({ spec, rows, route, state, viewport, moment: given, onMoment, interactive = true, scale = 1, fit = 'viewport', shadows, className, ref }: AppFrameProps) {
  useFrameStyles();
  const withShadows = shadows ?? scale >= SHADOW_MIN_SCALE;
  const app = useMemo<App>(() => ({ spec, rows, viewport }), [spec, rows, viewport]);
  const [own, setOwn] = useState(() => ({ spec, route, state, moment: initialMoment(app, route, state) }));
  let cur = own;
  if (own.spec !== spec || own.route !== route || own.state !== state) {
    // A different branch, screen or state: an uncontrolled frame starts over.
    cur = { spec, route, state, moment: initialMoment(app, route, state) };
    setOwn(cur);
  }
  const moment = given ?? cur.moment;
  const tree = useMemo(() => render(app, moment), [app, moment]);

  const live = useRef({ app, moment, onMoment, controlled: given !== undefined, route, state });
  live.current = { app, moment, onMoment, controlled: given !== undefined, route, state };
  const show = useCallback((next: Moment) => {
    const now = live.current;
    if (next === now.moment) return;
    // An uncontrolled frame reports its moment from the effect below (that covers restarts too).
    if (now.controlled) now.onMoment?.(next);
    else setOwn((o) => ({ ...o, moment: next }));
  }, []);
  const fire = useCallback<Fire>((event) => show(dispatch(live.current.app, live.current.moment, event)), [show]);

  const box = useRef<HTMLDivElement>(null);
  const inner = useRef<HTMLDivElement>(null);
  useImperativeHandle(ref, () => ({
    reset: () => show(initialMoment(live.current.app, live.current.route, live.current.state)),
    get el() { return box.current; },
    get moment() { return live.current.moment; },
  }), [show]);

  // An uncontrolled frame tells its owner where it is: at the start, after every event and after a restart.
  const controlled = given !== undefined;
  useEffect(() => {
    if (!controlled) live.current.onMoment?.(moment);
  }, [controlled, moment]);

  // Something in flight (the Pay spinner) finishes by itself in a live frame. A still keeps showing it.
  useEffect(() => {
    if (!interactive || !isPending(moment)) return;
    const t = setTimeout(() => fire({ settle: true }), 900);
    return () => clearTimeout(t);
  }, [interactive, moment, fire]);

  const { width, height } = VIEWPORTS[viewport];
  const [tall, setTall] = useState(height);
  useLayoutEffect(() => {
    if (fit !== 'content') return;
    const el = inner.current;
    if (!el) return;
    const measure = () => setTall(Math.max(height, Math.ceil(el.offsetHeight)));
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [fit, height, tree]);
  const boxHeight = fit === 'content' ? tall : height;

  const content = useMemo(() => draw(tree, 'screen', interactive ? fire : null), [tree, interactive, fire]);
  return (
    <div
      ref={box}
      data-app-frame={viewport}
      data-route={moment.route}
      data-shadows={withShadows ? undefined : 'off'}
      className={className}
      style={{ position: 'relative', flex: 'none', width: width * scale, height: boxHeight * scale, overflow: 'hidden' }}
    >
      <div
        ref={inner}
        style={{
          position: 'absolute', left: 0, top: 0, width, minHeight: height, height: fit === 'content' ? undefined : height,
          display: 'flex', flexDirection: 'column',
          transform: scale === 1 ? undefined : `scale(${scale})`, transformOrigin: '0 0',
          overflowX: 'hidden', overflowY: fit === 'content' || !interactive ? 'hidden' : 'auto',
          pointerEvents: interactive ? undefined : 'none',
        }}
      >
        {content}
      </div>
    </div>
  );
}

/**
 * One screen of the simulated app. Cheap enough for a canvas of 20-30 frames: it re-renders only
 * when `spec`, `rows`, `moment`, `viewport` or another prop changes by identity.
 */
export const AppFrame = memo(Frame);

/**
 * The editable element under a point of the screen (client px), or null. Works on stills too:
 * it compares rectangles, so it does not need pointer events and ignores anything drawn on top.
 */
export function nodeAt(frameRootEl: Element, clientX: number, clientY: number): NodeId | null {
  const outer = frameRootEl.getBoundingClientRect();
  if (clientX < outer.left || clientX > outer.right || clientY < outer.top || clientY > outer.bottom) return null;
  let best: Element | null = null;
  let bestDepth = -1;
  for (const el of Array.from(frameRootEl.querySelectorAll('[data-node]'))) {
    const r = el.getBoundingClientRect();
    if (r.width === 0 || r.height === 0 || clientX < r.left || clientX > r.right || clientY < r.top || clientY > r.bottom) continue;
    let depth = 0;
    for (let p = el.parentElement; p && p !== frameRootEl; p = p.parentElement) depth++;
    // The deepest element wins; among equals, the later one (it is drawn on top).
    if (depth >= bestDepth) {
      best = el;
      bestDepth = depth;
    }
  }
  return best ? best.getAttribute('data-node') : null;
}

/** Where an editable element is on the screen (client px, the frame's scale included), or null. */
export function nodeRect(frameRootEl: Element, nodeId: NodeId): DOMRect | null {
  for (const el of Array.from(frameRootEl.querySelectorAll('[data-node]'))) if (el.getAttribute('data-node') === nodeId) return el.getBoundingClientRect();
  return null;
}
