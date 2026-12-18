/**
 * Where things are on the canvas. Pure: world units are the app's real pixels, so a desktop frame
 * is 1280 wide in the world and the zoom is one CSS transform on top.
 *
 * A screen is a grid: sizes are columns (always Phone, Tablet, Desktop), states are rows.
 * Screens never overlap: `resolve` pushes a screen right (or down, when it sits under another one)
 * until it is clear, so adding a column or a row moves the neighbours.
 */
import { VIEWPORTS } from '@/model/types';
import type { ScreenFrame, StateId, Viewport } from '@/model/types';

export const VIEWPORT_ORDER: Viewport[] = ['phone', 'tablet', 'desktop'];
/** World px between the columns and the rows of one screen. */
export const COL_GAP = 64;
export const ROW_GAP = 96;
/** World px kept free between two screens. The row chips live in the horizontal one. */
export const GAP_X = 220;
export const GAP_Y = 480;
/** Below this zoom a row's state chip is a dot. */
export const DOT_ZOOM = 0.24;
export const MIN_ZOOM = 0.05;
export const MAX_ZOOM = 4;

export type Side = 'before' | 'after';
export interface CellBox {
  key: string;
  frame: string;
  state: StateId;
  viewport: Viewport;
  side: Side;
  x: number;
  y: number;
  w: number;
  h: number;
}
export interface ColBox {
  viewport: Viewport;
  side: Side;
  x: number;
  w: number;
}
export interface RowBox {
  state: StateId;
  y: number;
  h: number;
}
export interface ScreenBox {
  id: string;
  frame: ScreenFrame;
  x: number;
  y: number;
  w: number;
  h: number;
  cols: ColBox[];
  rows: RowBox[];
  cells: CellBox[];
}
export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export const cellKey = (frame: string, state: StateId, viewport: Viewport, side: Side = 'after'): string => `${frame}|${state}|${viewport}|${side}`;
export const sortViewports = (list: Viewport[]): Viewport[] => VIEWPORT_ORDER.filter((v) => list.includes(v));

/** The grid of one screen at a position. `heights` are the measured heights of its frames (a long page is taller than its viewport). */
export function layoutScreen(frame: ScreenFrame, at: { x: number; y: number }, heights: Record<string, number>, sides: Side[] = ['after']): ScreenBox {
  const viewports = sortViewports(frame.viewports.length ? frame.viewports : ['desktop']);
  const states = frame.states.length ? frame.states : ['default'];
  const cols: ColBox[] = [];
  let x = at.x;
  for (const side of sides) {
    for (const viewport of viewports) {
      const w = VIEWPORTS[viewport].width;
      cols.push({ viewport, side, x, w });
      x += w + COL_GAP;
    }
  }
  const rows: RowBox[] = [];
  const cells: CellBox[] = [];
  let y = at.y;
  for (const state of states) {
    let h = 0;
    for (const col of cols) h = Math.max(h, heights[cellKey(frame.id, state, col.viewport, col.side)] ?? VIEWPORTS[col.viewport].height);
    rows.push({ state, y, h });
    for (const col of cols) {
      const key = cellKey(frame.id, state, col.viewport, col.side);
      cells.push({ key, frame: frame.id, state, viewport: col.viewport, side: col.side, x: col.x, y, w: col.w, h: heights[key] ?? VIEWPORTS[col.viewport].height });
    }
    y += h + ROW_GAP;
  }
  return { id: frame.id, frame, x: at.x, y: at.y, w: x - COL_GAP - at.x, h: y - ROW_GAP - at.y, cols, rows, cells };
}

const clash = (a: Rect, b: Rect): boolean => a.x < b.x + b.w + GAP_X && b.x < a.x + a.w + GAP_X && a.y < b.y + b.h + GAP_Y && b.y < a.y + a.h + GAP_Y;

/**
 * Positions for every screen so that none overlaps another. Screens are placed left to right; one
 * that would overlap a placed screen moves right of it, or below it when it started in the same column.
 * `fixed` screens stay exactly where they are given and the others make room for them
 * (a dropped screen moves clear of the ones that did not move).
 */
export function resolve(frames: ScreenFrame[], size: (f: ScreenFrame) => { w: number; h: number }, fixed: Record<string, { x: number; y: number }> = {}): Record<string, { x: number; y: number }> {
  const out: Record<string, { x: number; y: number }> = {};
  const placed: (Rect & { sx: number })[] = [];
  for (const f of frames) {
    const at = fixed[f.id];
    if (!at) continue;
    placed.push({ ...at, ...size(f), sx: at.x });
    out[f.id] = at;
  }
  const order = frames.filter((f) => !fixed[f.id]).sort((a, b) => a.x - b.x || a.y - b.y);
  for (const f of order) {
    const { w, h } = size(f);
    const r = { x: f.x, y: f.y, w, h };
    for (let guard = 0; guard < 200; guard++) {
      const hit = placed.find((p) => clash(r, p));
      if (!hit) break;
      if (Math.abs(f.x - hit.sx) < 200) r.y = hit.y + hit.h + GAP_Y;
      else r.x = hit.x + hit.w + GAP_X;
    }
    placed.push({ ...r, sx: f.x });
    out[f.id] = { x: r.x, y: r.y };
  }
  return out;
}

export function bounds(rects: Rect[]): Rect | null {
  if (!rects.length) return null;
  let x0 = Infinity;
  let y0 = Infinity;
  let x1 = -Infinity;
  let y1 = -Infinity;
  for (const r of rects) {
    x0 = Math.min(x0, r.x);
    y0 = Math.min(y0, r.y);
    x1 = Math.max(x1, r.x + r.w);
    y1 = Math.max(y1, r.y + r.h);
  }
  return { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
}

export interface Camera {
  z: number;
  x: number;
  y: number;
}
/**
 * The camera that shows `content` (world units) inside a view of `view` screen px.
 * `over` is how far the labels stick out of the content in SCREEN px (they do not scale with the
 * zoom), so it is taken off the room first and never multiplied by the zoom.
 */
export function fitCamera(content: Rect, view: { w: number; h: number }, pad: { l: number; t: number; r: number; b: number }, over: { l: number; t: number; r: number; b: number }, maxZoom = 1): Camera {
  const roomW = Math.max(40, view.w - pad.l - pad.r - over.l - over.r);
  const roomH = Math.max(40, view.h - pad.t - pad.b - over.t - over.b);
  const z = Math.max(MIN_ZOOM, Math.min(maxZoom, roomW / Math.max(1, content.w), roomH / Math.max(1, content.h)));
  const x = pad.l + over.l + (roomW - content.w * z) / 2 - content.x * z;
  const y = pad.t + over.t + (roomH - content.h * z) / 2 - content.y * z;
  return { z, x, y };
}

type Pt = { x: number; y: number };
const SIDES = ['l', 'r', 't', 'b'] as const;
type EdgeSide = (typeof SIDES)[number];
const mid = (r: Rect, s: EdgeSide): Pt => (s === 'l' ? { x: r.x, y: r.y + r.h / 2 } : s === 'r' ? { x: r.x + r.w, y: r.y + r.h / 2 } : s === 't' ? { x: r.x + r.w / 2, y: r.y } : { x: r.x + r.w / 2, y: r.y + r.h });
const out = (s: EdgeSide): Pt => (s === 'l' ? { x: -1, y: 0 } : s === 'r' ? { x: 1, y: 0 } : s === 't' ? { x: 0, y: -1 } : { x: 0, y: 1 });

/** A curved arrow between two boxes, attached to their nearest sides. Points are in the units of the boxes. */
export function linkCurve(a: Rect, b: Rect, shift = 0): { from: Pt; c1: Pt; c2: Pt; to: Pt; mid: Pt; room: number; sideways: boolean } {
  let best: { d: number; sa: EdgeSide; sb: EdgeSide } | undefined;
  for (const sa of SIDES) {
    for (const sb of SIDES) {
      const p = mid(a, sa);
      const q = mid(b, sb);
      const d = Math.hypot(p.x - q.x, p.y - q.y);
      if (!best || d < best.d) best = { d, sa, sb };
    }
  }
  const { sa, sb, d } = best!;
  // `shift` slides both ends along their sides, so two arrows between the same screens do not lie on each other.
  const slide = (p: Pt, side: EdgeSide): Pt => (side === 'l' || side === 'r' ? { x: p.x, y: p.y + shift } : { x: p.x + shift, y: p.y });
  const from = slide(mid(a, sa), sa);
  const to = slide(mid(b, sb), sb);
  const k = Math.max(24, d * 0.4);
  const c1 = { x: from.x + out(sa).x * k, y: from.y + out(sa).y * k };
  const c2 = { x: to.x + out(sb).x * k, y: to.y + out(sb).y * k };
  // The point of the curve at t = 0.5, for the label.
  const m = { x: (from.x + 3 * c1.x + 3 * c2.x + to.x) / 8, y: (from.y + 3 * c1.y + 3 * c2.y + to.y) / 8 };
  // How wide a label at the middle may be without touching either box: the gap between them when the
  // arrow runs sideways; when it runs up or down the label only needs the height of a line.
  const sideways = (sa === 'l' || sa === 'r') && (sb === 'l' || sb === 'r');
  const room = sideways ? Math.abs(to.x - from.x) : Math.abs(to.y - from.y) > 34 ? 400 : 0;
  return { from, c1, c2, to, mid: m, room, sideways };
}

export const intersects = (a: Rect, b: Rect): boolean => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
