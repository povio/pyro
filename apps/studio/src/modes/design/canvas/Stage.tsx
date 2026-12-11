/**
 * The canvas itself: the world layer (frames, notes) under one CSS transform, and a layer of
 * labels on top that keep a constant size on screen (screen headers, size labels, state chips,
 * outlines, arrows, pins). Zooming and panning never re-render anything: `applyView` writes the
 * transform and moves the labels by hand.
 */
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { PointerEvent as ReactPointerEvent } from 'react';
import { Check, Copy, Ellipsis, GitFork, Hand, Maximize, MessageCircle, Minus, MousePointer2, Pause, Play, Plus, RotateCcw, Spline, StickyNote as NoteIcon, Trash2 } from 'lucide-react';
import { newId } from '@/model/git';
import { VIEWPORTS } from '@/model/types';
import type { AppSpec, CanvasComment, CanvasPage, FrameLink, Moment, NodeId, Person, ScreenFrame, StateId, StickyNote, Viewport } from '@/model/types';
import { linksOf, nodeMeta, nodeProps, statesFor } from '@/sim/app';
import { AppFrame, SHADOW_MIN_SCALE, nodeAt, nodeRect } from '@/sim/app/view';
import type { AppFrameHandle } from '@/sim/app/view';
import type { Rows } from '@/shell/world';
import { Avatar, Button, DEFAULT_SWATCHES, Divider, IconButton, Menu, MenuPanel, Segmented, Switch, Textarea, Tooltip, cn, useHotkey } from '@/ui';
import type { MenuItem } from '@/ui';
import { DOT_ZOOM, GAP_X, MAX_ZOOM, MIN_ZOOM, VIEWPORT_ORDER, bounds, cellKey, fitCamera, intersects, layoutScreen, linkCurve, resolve, sortViewports } from './geometry';
import type { Camera, Rect, ScreenBox, Side } from './geometry';
import type { VariantGroup } from './variants';
import { clipboard } from './view';
import type { CompareView, Sel, Tool } from './view';

/** A variant group as laid out: beside its originals, with its own copies of their screens. */
interface GroupBox extends Rect {
  group: VariantGroup;
  screens: ScreenBox[];
}
/** World px around a group's screens, and the room a parked group's chip keeps. */
const GROUP_PAD = 56;
const PARKED = { w: 1100, h: 120 };
/** Cells of a group's screens are keyed `g:<workspace>:<frame>|...`: drawn from the variant, never edited. */
const isGroupCell = (key: string | undefined): boolean => !!key && key.startsWith('g:');

/** Where the groups go: right of the screens they vary, after the groups already beside the same screens. */
function layoutGroups(groups: VariantGroup[], screens: ScreenBox[], heights: Record<string, number>): GroupBox[] {
  const out: GroupBox[] = [];
  for (const g of groups) {
    const originals = screens.filter((s) => g.routes.includes(s.frame.route));
    const ob = bounds(originals);
    if (!ob) continue;
    let x = ob.x + ob.w + GAP_X + GROUP_PAD;
    for (let moved = true, guard = 0; moved && guard < 50; guard++) {
      moved = false;
      for (const p of out) {
        const sameBand = p.y - GROUP_PAD < ob.y + ob.h && ob.y < p.y + p.h + GROUP_PAD;
        const after = p.x + p.w + GROUP_PAD + GAP_X + GROUP_PAD;
        if (sameBand && p.x >= ob.x && after > x) {
          x = after;
          moved = true;
        }
      }
    }
    if (g.parked) {
      out.push({ group: g, x, y: ob.y, w: PARKED.w, h: PARKED.h, screens: [] });
      continue;
    }
    const boxes = originals.map((s) => layoutScreen({ ...s.frame, id: `g:${g.id}:${s.id}` }, { x: x + (s.x - ob.x), y: s.y }, heights));
    out.push({ group: g, ...bounds(boxes)!, screens: boxes });
  }
  return out;
}

/** What the frames report to, shared with the panes: every frame's handle and current moment. */
export interface FrameRegistry {
  handles: Map<string, AppFrameHandle>;
  moments: Map<string, Moment>;
  onMoment?: (key: string, moment: Moment) => void;
  onHeight?: (key: string, height: number | undefined) => void;
}
export const newRegistry = (): FrameRegistry => ({ handles: new Map(), moments: new Map() });

/** How often a frame was drawn again. Zooming and panning must leave it alone: the checks read it. */
export const renderCount = { cell: 0 };
(globalThis as { __canvasRenders?: typeof renderCount }).__canvasRenders = renderCount;

/** What Cmd K can ask of the canvas. */
export interface StageApi {
  fit(): void;
  zoomTo(z: number): void;
  openAddScreen(): void;
}

export interface PageOps {
  patchFrame(id: string, patch: Partial<ScreenFrame>): void;
  moveFrames(moves: Record<string, { x: number; y: number }>): void;
  addFrames(frames: ScreenFrame[]): void;
  removeFrames(ids: string[]): void;
  setNotes(notes: StickyNote[], title?: string): void;
  addLink(link: FrameLink): void;
  labelLink(id: string, label: string): void;
  removeLink(id: string): void;
  keepFrame(id: string): void;
  newState(frameId: string): void;
  editText(node: NodeId, text: string): void;
}
export interface CommentApi {
  add(c: { text: string; route: string; state?: StateId; viewport?: Viewport; node?: NodeId; x: number; y: number }): void;
  reply(id: string, text: string): void;
  resolve(id: string, resolved: boolean): void;
  remove(id: string): void;
}

export interface StageProps {
  spec: AppSpec;
  rows: Rows;
  /** The app as main has it, to compare with. Null when this workspace does not differ from main. */
  before: { spec: AppSpec; rows: Rows } | null;
  /** How the two are called on the labels: "main" and the branch. */
  baseName: string;
  branchName: string;
  page: CanvasPage | undefined;
  /** The page's screens, plus the ones shown without being saved on it. */
  frames: ScreenFrame[];
  unsaved: Set<string>;
  compare: CompareView;
  onCompare(v: CompareView): void;
  api?: { current: StageApi | null };
  sel: Sel;
  onSel(sel: Sel): void;
  tool: Tool;
  onTool(tool: Tool): void;
  /** The camera to start from, or undefined to fit. */
  camera: Camera | undefined;
  onCamera(cam: Camera): void;
  /** Outlined because a layer is hovered. */
  hoverNode: NodeId | null;
  parentOf(node: NodeId): NodeId | undefined;
  ops: PageOps;
  reg: FrameRegistry;
  comments: CanvasComment[];
  commentApi: CommentApi | null;
  people: Person[];
  /** A screen to bring into view (from the address). The number changes for every request. */
  focus: { frame: string; n: number } | null;
  /** What to say when the branch has no canvas page at all, with a way on when there is one. */
  empty?: { title: string; text: string; action?: { label: string; onClick(): void } };
  /** Variants drawn beside the screens they vary (inside a variant: the original). */
  groups?: VariantGroup[];
  /** Mark what the variants change. */
  marks?: boolean;
  onMarks?(on: boolean): void;
  /** Make a variant of the selection, for the context menu. Undefined where none can be made. */
  variantOf?: { label: string; run(): void };
  /** A group to bring into view with what it varies. The number changes for every request. */
  showGroup?: { id: string; n: number } | null;
}

const SEL_BOX = 'pointer-events-none absolute left-0 top-0 border-[1.5px] border-blue';
const HOVER_BOX = 'pointer-events-none absolute left-0 top-0 border border-dashed border-blue';
const MARK_BOX = 'pointer-events-none absolute left-0 top-0 rounded-sm border-[1.5px] border-dashed border-violet bg-violet/10';
const TAG = 'absolute -top-5 left-[-1.5px] whitespace-nowrap rounded-xs bg-blue px-1 text-2xs font-medium leading-4 text-on-solid';
const FLOAT = 'pointer-events-auto absolute flex items-center gap-1 rounded-md border border-line bg-panel p-1 shadow-pop';

interface CellProps {
  k: string;
  x: number;
  y: number;
  spec: AppSpec;
  rows: Rows;
  route: string;
  state: StateId;
  viewport: Viewport;
  interactive: boolean;
  reg: FrameRegistry;
  /** Set when main has no such screen or state: said instead of drawn. */
  missing?: string;
}
/** One live frame at its place in the world. Re-renders its <AppFrame> only when the app changes. */
const Cell = memo(function Cell({ k, x, y, spec, rows, route, state, viewport, interactive, reg, missing }: CellProps) {
  renderCount.cell++;
  const wrap = useRef<HTMLDivElement>(null);
  const handle = useCallback((h: AppFrameHandle | null) => {
    if (h) reg.handles.set(k, h);
    else reg.handles.delete(k);
  }, [k, reg]);
  const onMoment = useCallback((m: Moment) => {
    reg.moments.set(k, m);
    reg.onMoment?.(k, m);
  }, [k, reg]);
  useLayoutEffect(() => {
    const el = wrap.current;
    if (!el) return;
    const measure = () => reg.onHeight?.(k, el.offsetHeight);
    let stop: () => void;
    if (typeof ResizeObserver === 'undefined') {
      const t = setInterval(measure, 400);
      stop = () => clearInterval(t);
    } else {
      const ro = new ResizeObserver(measure);
      ro.observe(el);
      stop = () => ro.disconnect();
    }
    return () => {
      stop();
      reg.onHeight?.(k, undefined);
      reg.moments.delete(k);
    };
  }, [k, reg]);
  if (missing) {
    return (
      <div ref={wrap} data-cell={k} data-missing="" className="absolute flex items-center justify-center rounded-xs border-2 border-dashed border-line-strong bg-panel-2 text-muted" style={{ left: x, top: y, width: VIEWPORTS[viewport].width, height: VIEWPORTS[viewport].height, fontSize: 40 }}>
        {missing}
      </div>
    );
  }
  return (
    <div ref={wrap} data-cell={k} className="absolute overflow-hidden rounded-xs shadow-raise outline outline-1 outline-line" style={{ left: x, top: y }}>
      <AppFrame ref={handle} spec={spec} rows={rows} route={route} state={state} viewport={viewport} interactive={interactive} scale={1} fit="content" onMoment={onMoment} />
    </div>
  );
});

/** The colours a note can have. */
const NOTE_COLORS = [DEFAULT_SWATCHES[14], DEFAULT_SWATCHES[5], DEFAULT_SWATCHES[15], DEFAULT_SWATCHES[13], DEFAULT_SWATCHES[3], DEFAULT_SWATCHES[4]];
const NOTE_COLOR_NAMES = ['Yellow', 'Orange', 'Green', 'Pink', 'Grey', 'White'];
/** Screen px a whole screen header needs on one line; it wraps into more lines when the screen is narrower. */
const HEADER_FULL = 360;
/** Screen px the header's controls need at the least: its widest part, which cannot wrap. */
const HEADER_MIN = 78;
/** Screen px a name needs to say anything when it is cut short: a few letters and the ellipsis. */
const NAME_MIN = 48;
/** About how wide a screen's name is in the header (12px semibold). */
const nameWidth = (name: string): number => Math.ceil(name.length * 6.8) + 2;
const NO_COLLAPSED: ReadonlySet<string> = new Set();

function track(e: { clientX: number; clientY: number }, onMove: (dx: number, dy: number, ev: PointerEvent) => void, onUp: (dx: number, dy: number, moved: boolean, ev: PointerEvent) => void): void {
  const sx = e.clientX;
  const sy = e.clientY;
  let moved = false;
  const move = (ev: PointerEvent) => {
    const dx = ev.clientX - sx;
    const dy = ev.clientY - sy;
    if (!moved && Math.hypot(dx, dy) < 3) return;
    moved = true;
    onMove(dx, dy, ev);
  };
  const up = (ev: PointerEvent) => {
    window.removeEventListener('pointermove', move);
    window.removeEventListener('pointerup', up);
    onUp(ev.clientX - sx, ev.clientY - sy, moved, ev);
  };
  window.addEventListener('pointermove', move);
  window.addEventListener('pointerup', up);
}
const NO_IDS: string[] = [];
const NO_NOTES: StickyNote[] = [];
const NO_GROUPS: VariantGroup[] = [];
/** Where the four link handles sit on the selection outline of a screen. */
const LINK_SIDES = [
  { side: 'left', fx: 0, fy: 0.5, dx: -6, dy: 0 },
  { side: 'right', fx: 1, fy: 0.5, dx: 6, dy: 0 },
  { side: 'top', fx: 0.5, fy: 0, dx: 0, dy: -6 },
  { side: 'bottom', fx: 0.5, fy: 1, dx: 0, dy: 6 },
] as const;
const typing = (t: EventTarget | null): boolean => t instanceof HTMLElement && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.isContentEditable);
const frameOfCell = (key: string): string => key.split('|')[0];

export function Stage(props: StageProps) {
  const { spec, before, rows, page, frames, unsaved, sel, onSel, tool, onTool, ops, reg, comments, commentApi } = props;
  // Without anything to compare with there is only this branch.
  const compare: CompareView = before ? props.compare : 'after';
  const selNotes = sel.notes ?? NO_IDS;
  const stageRef = useRef<HTMLDivElement>(null);
  const worldRef = useRef<HTMLDivElement>(null);
  const hudRef = useRef<HTMLDivElement>(null);
  const outlinesRef = useRef<HTMLDivElement>(null);
  const marqueeRef = useRef<HTMLDivElement>(null);
  const zoomRef = useRef<HTMLSpanElement>(null);
  const cam = useRef<Camera>(props.camera ?? { z: 0.4, x: 80, y: 120 });
  const stageBox = useRef({ left: 0, top: 0, w: 1, h: 1 });
  const space = useRef(false);
  const [heights, setHeights] = useState<Record<string, number>>({});
  const [drag, setDrag] = useState<{ ids: string[]; dx: number; dy: number } | null>(null);
  const [noteDrag, setNoteDrag] = useState<{ ids: string[]; dx: number; dy: number } | null>(null);
  // Connecting: from a screen (or an element of it) to the screen under the pointer.
  const linkFrom = useRef<{ frame: string; node?: NodeId; wx: number; wy: number } | null>(null);
  const [linking, setLinking] = useState<{ from: string; target: string | null } | null>(null);
  const [armed, setArmed] = useState(false);
  const [linkEdit, setLinkEdit] = useState<string | null>(null);
  const rubberRef = useRef<SVGPathElement>(null);
  const nodeHandleRef = useRef<HTMLButtonElement>(null);
  const addScreenRef = useRef<HTMLSpanElement>(null);
  const anchors = useRef(new Map<string, Rect>());
  const [editing, setEditing] = useState<{ node: NodeId; rect: Rect; text: string; size: number; weight: string; align: string } | null>(null);
  const [noteEdit, setNoteEdit] = useState<string | null>(null);
  const [composer, setComposer] = useState<{ cell: string; fx: number; fy: number; node?: NodeId; text: string } | null>(null);
  const [openPin, setOpenPin] = useState<string | null>(null);
  const [reply, setReply] = useState('');
  const hover = useRef<{ node: NodeId; cell?: string; frame?: string } | null>(null);
  const autoFit = useRef(props.camera ? 0 : Date.now() + 900);
  const needFit = useRef<{ id: string; until: number } | null>(null);
  const interactive = tool === 'interact';

  // ── frame heights, reported by the frames, applied in one go
  const pendingHeights = useRef<Record<string, number | undefined>>({});
  const flushTimer = useRef<number | null>(null);
  // A layout effect: it has to be listening before the frames' first size report (which comes after layout).
  useLayoutEffect(() => {
    const mine = (reg.onHeight = (key, h) => {
      pendingHeights.current[key] = h;
      if (flushTimer.current != null) return;
      flushTimer.current = requestAnimationFrame(() => {
        flushTimer.current = null;
        const batch = pendingHeights.current;
        pendingHeights.current = {};
        setHeights((prev) => {
          let next = prev;
          for (const [k, v] of Object.entries(batch)) {
            if (v === undefined) {
              if (k in next) {
                if (next === prev) next = { ...prev };
                delete next[k];
              }
            } else if (v > 0 && next[k] !== v) {
              if (next === prev) next = { ...prev };
              next[k] = v;
            }
          }
          return next;
        });
      });
    });
    return () => {
      if (reg.onHeight === mine) reg.onHeight = undefined;
      if (flushTimer.current != null) cancelAnimationFrame(flushTimer.current);
      flushTimer.current = null;
    };
  }, [reg]);

  // ── layout
  const sidesOf = useCallback((id: string): Side[] => (compare === 'before' ? ['before'] : compare === 'split' && sel.frames[0] === id ? ['before', 'after'] : ['after']), [compare, sel.frames]);
  const groups = props.groups ?? NO_GROUPS;
  const { screens, groupBoxes } = useMemo(() => {
    const sized = new Map<string, ScreenBox>();
    for (const f of frames) sized.set(f.id, layoutScreen(f, { x: 0, y: 0 }, heights, sidesOf(f.id)));
    // While a screen is dragged the others stay where they were; it finds its own place when it is dropped.
    const at = resolve(frames, (f) => sized.get(f.id)!);
    const place = (pos: Record<string, { x: number; y: number }>) => frames.map((f) => layoutScreen(f, drag?.ids.includes(f.id) ? { x: pos[f.id].x + drag.dx, y: pos[f.id].y + drag.dy } : pos[f.id], heights, sidesOf(f.id)));
    let laid = place(at);
    let boxes = layoutGroups(groups, laid, heights);
    // The screens a group stands beside stay; any other screen in its way makes room, as for a dropped screen.
    if (boxes.length && !drag) {
      const fixed: Record<string, { x: number; y: number }> = {};
      for (const b of boxes) for (const s of laid) if (b.group.routes.includes(s.frame.route)) fixed[s.id] = at[s.id];
      const pseudo = boxes.map((b): ScreenFrame => ({ id: `group:${b.group.id}`, route: '', x: b.x - GROUP_PAD, y: b.y - GROUP_PAD, viewports: [], states: [] }));
      for (const p of pseudo) fixed[p.id] = { x: p.x, y: p.y };
      const room = new Map(boxes.map((b) => [`group:${b.group.id}`, { w: b.w + 2 * GROUP_PAD, h: b.h + 2 * GROUP_PAD }]));
      const again = resolve([...frames, ...pseudo], (f) => room.get(f.id) ?? sized.get(f.id)!, fixed);
      if (frames.some((f) => again[f.id].x !== at[f.id].x || again[f.id].y !== at[f.id].y)) {
        laid = place(again);
        boxes = layoutGroups(groups, laid, heights);
      }
    }
    return { screens: laid, groupBoxes: boxes };
  }, [frames, heights, drag, sidesOf, groups]);
  const screensRef = useRef(screens);
  screensRef.current = screens;
  const groupsRef = useRef(groupBoxes);
  groupsRef.current = groupBoxes;
  const marksRef = useRef(!!props.marks);
  marksRef.current = !!props.marks;
  // World px between a screen and the nearest one above it: what its header has to fit into.
  const roomAbove = useMemo(() => {
    const out = new Map<string, number>();
    for (const s of screens) {
      let gap = Infinity;
      for (const o of screens) if (o.id !== s.id && o.y + o.h <= s.y && o.x < s.x + s.w && s.x < o.x + o.w) gap = Math.min(gap, s.y - (o.y + o.h));
      if (gap !== Infinity) out.set(s.id, gap);
    }
    return out;
  }, [screens]);
  const roomRef = useRef(roomAbove);
  roomRef.current = roomAbove;
  // Screen px each screen's name needs, and the screens whose header is collapsed for want of width (they get a tooltip).
  const nameNeed = useMemo(() => new Map(screens.map((s) => [s.id, nameWidth(spec.routes[s.frame.route]?.title ?? s.frame.route)])), [screens, spec.routes]);
  const nameNeedRef = useRef(nameNeed);
  nameNeedRef.current = nameNeed;
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(NO_COLLAPSED);
  const collapsedKey = useRef('');
  const notes = page?.notes ?? NO_NOTES;
  const noteRects = useMemo<(Rect & { id: string })[]>(() => notes.map((n) => ({ id: n.id, x: n.x + (noteDrag?.ids.includes(n.id) ? noteDrag.dx : 0), y: n.y + (noteDrag?.ids.includes(n.id) ? noteDrag.dy : 0), w: 240, h: 150 })), [notes, noteDrag]);

  // ── arrows: the page's own, and lighter ones for every way the app itself leads from one screen to another
  const links = useMemo(() => {
    const out: { id: string; a: string; b: string; label: string; own: boolean; shift: number; node?: NodeId }[] = [];
    const byId = new Set(frames.map((f) => f.id));
    for (const l of page?.links ?? []) if (byId.has(l.from.frame) && byId.has(l.to.frame)) out.push({ id: l.id, a: l.from.frame, b: l.to.frame, label: l.label ?? '', own: true, shift: 0, node: l.from.node });
    for (const l of linksOf(spec, { rows: rows as never })) {
      const a = frames.find((f) => f.route === l.from);
      const b = frames.find((f) => f.route === l.to);
      if (!a || !b || a.id === b.id) continue;
      const same = out.find((o) => o.a === a.id && o.b === b.id);
      if (same) {
        if (!same.own && !same.label.includes(l.label) && same.label.split(', ').length < 2) same.label += `, ${l.label}`;
        continue;
      }
      out.push({ id: `auto:${a.id}:${b.id}`, a: a.id, b: b.id, label: l.label, own: false, shift: 0 });
    }
    // Two arrows between the same two screens (there and back) run side by side.
    for (const l of out) {
      const back = out.find((o) => o.a === l.b && o.b === l.a);
      if (back) l.shift = l.id < back.id ? -16 : 16;
    }
    return out;
  }, [page?.links, frames, spec, rows]);
  const linksRef = useRef(links);
  linksRef.current = links;

  // ── camera
  // The frames are drawn at full size and the world is scaled, so a frame cannot know how small it is
  // on screen. Far out, the canvas tells the frames to leave their shadows out, as a small frame does itself.
  const flat = useRef<boolean | null>(null);
  const applyShadows = useCallback((force = false) => {
    const world = worldRef.current;
    if (!world) return;
    const off = cam.current.z < SHADOW_MIN_SCALE;
    if (!force && flat.current === off) return;
    flat.current = off;
    for (const el of Array.from(world.querySelectorAll<HTMLElement>('[data-app-frame]'))) {
      if (off) el.dataset.shadows = 'off';
      else delete el.dataset.shadows;
    }
  }, []);
  const applyView = useCallback(() => {
    const stage = stageRef.current;
    const world = worldRef.current;
    const hud = hudRef.current;
    if (!stage || !world || !hud) return;
    const { z, x, y } = cam.current;
    applyShadows();
    world.style.transform = `translate(${x}px, ${y}px) scale(${z})`;
    stage.style.backgroundPosition = `${x}px ${y}px`;
    stage.dataset.dots = z < DOT_ZOOM ? '1' : '0';
    stage.style.setProperty('--chip-max', `${Math.max(14, Math.floor(GAP_X * z - 16))}px`);
    // A header must not reach into the screen above it. Where the gap (constant in the world, so smaller on
    // screen the further out you zoom) is too small for the whole header, it is the name only (1), and
    // where even that does not fit above the size labels, the size labels go and the name takes their place (2).
    const level = new Map<string, number>();
    // Screen px each screen's labels take above it: the arrows' labels stay out of that too.
    const reserve = new Map<string, number>();
    // A header must not reach sideways past its own screen either, into the header of the screen beside it.
    // Where the screen is narrower on screen than the header's controls need, the header is the name only
    // (1) and as wide as the screen; where not even a few letters of the name fit, it shows nothing and the
    // name is its tooltip (2).
    const narrow = new Map<string, number>();
    for (const s of screensRef.current) {
      const gap = roomRef.current.get(s.id);
      const own = s.w * z;
      const tight = own >= HEADER_MIN ? 0 : own >= Math.min(nameNeedRef.current.get(s.id) ?? NAME_MIN, NAME_MIN) ? 1 : 2;
      if (tight) narrow.set(s.id, tight);
      const lines = Math.min(5, Math.ceil(HEADER_FULL / Math.max(own, HEADER_MIN)));
      // A compared screen has one more line of labels (whose app each side is) under its header.
      const top = s.cols.some((c) => c.side === 'before') ? 38 : 22;
      const room = gap === undefined ? Infinity : gap * z;
      const lv = tight === 2 ? 2 : !tight && room >= top + 4 + lines * 24 ? 0 : room >= top + 24 ? 1 : 2;
      if (gap !== undefined || tight) level.set(s.id, lv);
      reserve.set(s.id, tight === 2 ? 10 : lv === 2 ? 24 : lv === 1 ? top + 22 : top + lines * 24);
    }
    // The collapsed headers say their name in a tooltip: that is React's to draw, told only when the set changes.
    const key = [...narrow.keys()].join(' ');
    if (key !== collapsedKey.current) {
      collapsedKey.current = key;
      setCollapsed(narrow.size ? new Set(narrow.keys()) : NO_COLLAPSED);
    }
    for (const el of Array.from(hud.querySelectorAll<HTMLElement>('[data-pin]'))) {
      const d = el.dataset;
      const tight = d.header !== undefined ? (narrow.get(d.header) ?? 0) : 0;
      if (d.header !== undefined) {
        const lv = level.get(d.header) ?? 0;
        d.compact = lv ? '1' : '0';
        d.bare = tight === 2 ? '1' : '0';
        d.dy = lv === 2 ? '-3' : String(-Number(d.top ?? 22));
      } else if (d.colOf !== undefined) el.style.display = level.get(d.colOf) === 2 ? 'none' : '';
      const px = Math.round(Number(d.wx) * z + x + Number(d.dx ?? 0));
      const py = Math.round(Number(d.wy) * z + y + Number(d.dy ?? 0));
      el.style.transform = `translate(${px}px, ${py}px) translate(${-Number(d.ax ?? 0) * 100}%, ${-Number(d.ay ?? 0) * 100}%)`;
      // A collapsed header is exactly as wide as its screen: it has no controls that need more.
      if (d.ww) el.style.width = `${Math.max(Number(d.ww) * z + Number(d.grow ?? 0), tight ? 0 : Number(d.minw ?? 0))}px`;
      if (d.wh) el.style.height = `${Number(d.wh) * z + Number(d.growh ?? d.grow ?? 0)}px`;
    }
    const boxes = new Map(screensRef.current.map((s) => [s.id, { x: s.x * z + x, y: s.y * z + y, w: s.w * z, h: s.h * z }]));
    for (const l of linksRef.current) {
      // A link from an element starts at that element.
      const at = l.node ? anchors.current.get(l.id) : undefined;
      const a = at ? { x: at.x * z + x, y: at.y * z + y, w: at.w * z, h: at.h * z } : boxes.get(l.a);
      const b = boxes.get(l.b);
      const path = hud.querySelector<SVGPathElement>(`path[data-link="${l.id}"]`);
      const head = hud.querySelector<SVGPathElement>(`path[data-head="${l.id}"]`);
      const label = hud.querySelector<HTMLElement>(`[data-link-label="${l.id}"]`);
      if (!a || !b || !path) continue;
      const c = linkCurve(a, b, l.shift);
      path.setAttribute('d', `M${c.from.x},${c.from.y} C${c.c1.x},${c.c1.y} ${c.c2.x},${c.c2.y} ${c.to.x},${c.to.y}`);
      const ang = Math.atan2(c.to.y - c.c2.y, c.to.x - c.c2.x);
      const p = (da: number, len: number) => `${c.to.x - Math.cos(ang + da) * len},${c.to.y - Math.sin(ang + da) * len}`;
      head?.setAttribute('d', `M${c.to.x},${c.to.y} L${p(0.42, 9)} L${p(-0.42, 9)} Z`);
      if (label) {
        // The label has to fit between the two screens. Where it cannot, it is a dot that opens on hover.
        let room = c.room - 18;
        let my = c.mid.y;
        const sa = boxes.get(l.a);
        const sb = boxes.get(l.b);
        if (!c.sideways && c.room > 0 && sa && sb) {
          // An arrow that runs up or down: its label goes into what the lower screen's header leaves of the gap.
          const down = sb.y >= sa.y;
          const upper = down ? sa : sb;
          const free = (down ? sb : sa).y - (upper.y + upper.h) - (reserve.get(down ? l.b : l.a) ?? 0);
          if (free < (l.shift ? 44 : 22)) room = 0;
          else my = upper.y + upper.h + free / 2 + (l.shift > 0 ? 11 : l.shift < 0 ? -11 : 0);
        }
        label.style.transform = `translate(${Math.round(c.mid.x)}px, ${Math.round(my)}px) translate(-50%, -50%)`;
        // Very far out there is no room for words between the screens: every label is a dot.
        const tiny = room < 56 || z < 0.08 || label.dataset.empty === '1';
        label.dataset.tiny = tiny ? '1' : '0';
        label.style.maxWidth = tiny || label.tagName === 'INPUT' ? '' : `${Math.floor(room)}px`;
      }
    }
    if (zoomRef.current) zoomRef.current.textContent = `${Math.round(z * 100)}%`;
  }, [applyShadows]);

  const camTimer = useRef<number | null>(null);
  const onCamera = useRef(props.onCamera);
  onCamera.current = props.onCamera;
  const moved = useCallback((user = true) => {
    if (user) autoFit.current = 0;
    applyView();
    if (camTimer.current != null) clearTimeout(camTimer.current);
    camTimer.current = window.setTimeout(() => onCamera.current({ ...cam.current }), 200);
  }, [applyView]);
  useEffect(() => () => {
    if (camTimer.current != null) clearTimeout(camTimer.current);
    onCamera.current({ ...cam.current });
  }, []);

  const zoomTo = useCallback((nz: number, at?: { x: number; y: number }) => {
    const c = cam.current;
    const p = at ?? { x: stageBox.current.w / 2, y: stageBox.current.h / 2 };
    const z = Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, nz));
    c.x = p.x - (p.x - c.x) * (z / c.z);
    c.y = p.y - (p.y - c.y) * (z / c.z);
    c.z = z;
    moved();
  }, [moved]);

  /**
   * Fit everything that is drawn. The labels around a screen are a constant size on screen, so
   * their overhang is measured in screen px and taken off the room; only the frames scale.
   */
  const fit = useCallback((user = true, only?: Rect) => {
    const stage = stageRef.current;
    const hud = hudRef.current;
    if (!stage || !hud) return;
    const content = only ?? bounds([...screensRef.current, ...noteRectsRef.current, ...groupsRef.current.map((g) => ({ x: g.x - GROUP_PAD, y: g.y - GROUP_PAD, w: g.w + 2 * GROUP_PAD, h: g.h + 2 * GROUP_PAD }))]);
    if (!content) return;
    const view = { w: stage.clientWidth, h: stage.clientHeight };
    const pad = { l: 20, t: 56, r: 20, b: 60 };
    if (only) {
      // Part of the canvas (a group and what it varies): the labels of the rest do not count.
      cam.current = fitCamera(only, view, pad, { l: 110, t: 72, r: 16, b: 8 });
      applyView();
      return moved(user);
    }
    let over = { l: 110, t: 48, r: 0, b: 0 };
    const measure = () => {
      const sr = stage.getBoundingClientRect();
      const c = cam.current;
      const x0 = sr.left + content.x * c.z + c.x;
      const y0 = sr.top + content.y * c.z + c.y;
      const x1 = x0 + content.w * c.z;
      const y1 = y0 + content.h * c.z;
      const o = { l: 0, t: 0, r: 0, b: 0 };
      for (const el of Array.from(hud.querySelectorAll<HTMLElement>('[data-fit]'))) {
        const q = el.getBoundingClientRect();
        if (!q.width || !q.height) continue;
        o.l = Math.max(o.l, Math.ceil(x0 - q.left));
        o.t = Math.max(o.t, Math.ceil(y0 - q.top));
        o.r = Math.max(o.r, Math.ceil(q.right - x1));
        o.b = Math.max(o.b, Math.ceil(q.bottom - y1));
      }
      return o;
    };
    // The overhang depends on the zoom (a header wraps, a chip becomes a dot), so: assume, zoom, measure, repeat.
    const seen = new Set<string>();
    let good: Camera | null = null;
    for (let i = 0; i < 8; i++) {
      cam.current = fitCamera(content, view, pad, over);
      applyView();
      const real = measure();
      const fits = real.l <= over.l && real.t <= over.t && real.r <= over.r && real.b <= over.b;
      const key = `${real.l},${real.t},${real.r},${real.b}`;
      if (fits) good = { ...cam.current };
      if (fits && (key === `${over.l},${over.t},${over.r},${over.b}` || seen.has(key))) break;
      seen.add(key);
      over = real;
    }
    if (good) {
      cam.current = good;
      applyView();
    }
    moved(user);
  }, [applyView, moved]);
  const noteRectsRef = useRef(noteRects);
  noteRectsRef.current = noteRects;

  /** Is this screen, with its labels, inside the view? */
  const visible = useCallback((id: string): boolean => {
    const s = screensRef.current.find((x) => x.id === id);
    const stage = stageRef.current;
    if (!s || !stage) return true;
    const { z, x, y } = cam.current;
    return s.x * z + x - 110 >= 0 && s.y * z + y - 70 >= 40 && (s.x + s.w) * z + x <= stage.clientWidth - 8 && (s.y + s.h) * z + y <= stage.clientHeight - 50;
  }, []);
  const centre = useCallback((id: string) => {
    const s = screensRef.current.find((x) => x.id === id);
    const stage = stageRef.current;
    if (!s || !stage) return;
    const z = Math.min(1, Math.max(MIN_ZOOM, Math.min((stage.clientWidth - 240) / s.w, (stage.clientHeight - 200) / s.h)));
    cam.current = { z, x: (stage.clientWidth - s.w * z) / 2 - s.x * z + 40, y: (stage.clientHeight - s.h * z) / 2 - s.y * z + 20 };
    moved();
  }, [moved]);

  // ── outlines: the selected element in every frame of its screen, and the hovered one
  const selRef = useRef(sel);
  selRef.current = sel;
  const syncOutlines = useCallback(() => {
    const box = outlinesRef.current;
    const stage = stageRef.current;
    if (!box || !stage) return;
    const sr = stage.getBoundingClientRect();
    stageBox.current = { left: sr.left, top: sr.top, w: sr.width, h: sr.height };
    const c = cam.current;
    const items: { r: Rect; sel: boolean | 'mark'; tag?: string }[] = [];
    const add = (key: string, node: NodeId, isSel: boolean | 'mark', tag?: string) => {
      const fe = stage.querySelector(`[data-cell="${CSS.escape(key)}"] [data-app-frame]`);
      const r = fe ? nodeRect(fe, node) : null;
      if (!r || (!r.width && !r.height)) return;
      items.push({ r: { x: (r.left - sr.left - c.x) / c.z, y: (r.top - sr.top - c.y) / c.z, w: r.width / c.z, h: r.height / c.z }, sel: isSel, tag });
    };
    const s = selRef.current;
    const cellsOf = (frame: string) => screensRef.current.find((x) => x.id === frame)?.cells ?? [];
    if (s.node && s.frames[0]) {
      const cells = cellsOf(s.frames[0]);
      const active = cells.find((x) => x.key === s.cell) ?? cells.find((x) => x.viewport === 'desktop') ?? cells[0];
      for (const cell of cells) add(cell.key, s.node, true, cell === active ? nodeMeta(s.node).label : undefined);
      // The other elements picked with shift.
      for (const extra of s.nodes ?? []) if (extra !== s.node) for (const cell of cells) add(cell.key, extra, true, cell === active ? nodeMeta(extra).label : undefined);
    }
    // Mark changes: what a variant changes, on its own screens (or, inside a variant, on this canvas's).
    if (marksRef.current) {
      for (const g of groupsRef.current) {
        const cells = g.group.kind === 'variant' ? g.screens.flatMap((x) => x.cells) : screensRef.current.filter((x) => g.group.routes.includes(x.frame.route)).flatMap((x) => x.cells);
        for (const cell of cells) {
          if (g.group.whole) items.push({ r: { x: cell.x, y: cell.y, w: cell.w, h: cell.h }, sel: 'mark' });
          else for (const n of g.group.marks) add(cell.key, n, 'mark');
        }
      }
    }
    // The handle that starts a link from the selected element sits on the tagged outline.
    const tagged = items.find((it) => it.tag);
    const nh = nodeHandleRef.current;
    if (nh) {
      nh.style.display = tagged ? '' : 'none';
      if (tagged) {
        nh.dataset.wx = String(tagged.r.x + tagged.r.w);
        nh.dataset.wy = String(tagged.r.y + tagged.r.h / 2);
      }
    }
    // Where the links that start at an element start.
    anchors.current.clear();
    for (const l of linksRef.current) {
      if (!l.node) continue;
      const cells = cellsOf(l.a);
      const cell = cells.find((x) => x.viewport === 'desktop') ?? cells[0];
      const fe = cell ? stage.querySelector(`[data-cell="${CSS.escape(cell.key)}"] [data-app-frame]`) : null;
      const r = fe ? nodeRect(fe, l.node) : null;
      if (r && (r.width || r.height)) anchors.current.set(l.id, { x: (r.left - sr.left - c.x) / c.z, y: (r.top - sr.top - c.y) / c.z, w: r.width / c.z, h: r.height / c.z });
    }
    const h = hover.current;
    if (h && h.node !== s.node) {
      if (h.cell) add(h.cell, h.node, false);
      else if (h.frame) for (const cell of cellsOf(h.frame)) add(cell.key, h.node, false);
    }
    while (box.children.length > items.length) box.lastElementChild?.remove();
    items.forEach((it, i) => {
      let el = box.children[i] as HTMLElement | undefined;
      if (!el) {
        el = document.createElement('div');
        el.dataset.pin = '';
        el.appendChild(document.createElement('span'));
        box.appendChild(el);
      }
      el.dataset.wx = String(it.r.x);
      el.dataset.wy = String(it.r.y);
      el.dataset.ww = String(it.r.w);
      el.dataset.wh = String(it.r.h);
      el.className = it.sel === 'mark' ? MARK_BOX : it.sel ? SEL_BOX : HOVER_BOX;
      if (it.sel === 'mark') el.dataset.changeMark = '';
      else delete el.dataset.changeMark;
      const tag = el.firstElementChild as HTMLElement;
      tag.textContent = it.tag ?? '';
      tag.className = it.tag ? TAG : 'hidden';
    });
    applyView();
  }, [applyView]);

  // After every render: labels to their places, outlines to their elements, new frames told about their shadows.
  useLayoutEffect(() => {
    applyShadows(true);
    syncOutlines();
  });
  useEffect(() => {
    hover.current = props.hoverNode && sel.frames[0] ? { node: props.hoverNode, frame: sel.frames[0] } : null;
    syncOutlines();
  }, [props.hoverNode, sel.frames, syncOutlines]);

  // A screen that got a column or a row (from the header, the panes or a new state) is checked once it has settled.
  const grid = useRef(new Map<string, { cols: number; rows: number }>());
  useEffect(() => {
    for (const s of screens) {
      const was = grid.current.get(s.id);
      if (was && (s.cols.length > was.cols || s.rows.length > was.rows)) needFit.current = { id: s.id, until: Date.now() + 1200 };
      grid.current.set(s.id, { cols: s.cols.length, rows: s.rows.length });
    }
  }, [screens]);
  // Fit when a page is first shown, and after a size or a state was added to a screen that no longer fits.
  const layoutSig = screens.map((s) => `${s.id}:${s.x},${s.y},${s.w},${s.h}`).join(';');
  useEffect(() => {
    const t = window.setTimeout(() => {
      if (autoFit.current > Date.now()) fit(false);
      else if (needFit.current && needFit.current.until > Date.now() && !visible(needFit.current.id)) fit(false);
    }, 70);
    return () => clearTimeout(t);
  }, [layoutSig, fit, visible]);
  useEffect(() => {
    if (props.focus) {
      autoFit.current = 0;
      const t = window.setTimeout(() => centre(props.focus!.frame), 160);
      return () => clearTimeout(t);
    }
  }, [props.focus?.n, centre]);
  // A group asked for (just made, or from an old Variants address): it and the screens it varies, with their other groups.
  useEffect(() => {
    const want = props.showGroup;
    if (!want) return;
    autoFit.current = 0;
    // The group's frames report their heights first.
    const t = window.setTimeout(() => {
      const g = groupsRef.current.find((x) => x.group.id === want.id) ?? groupsRef.current[0];
      if (!g) return;
      const routes = g.group.routes;
      const near = groupsRef.current.filter((x) => x.group.routes.some((r) => routes.includes(r)));
      const rect = bounds([...screensRef.current.filter((s) => routes.includes(s.frame.route)), ...near.map((x) => ({ x: x.x - GROUP_PAD, y: x.y - GROUP_PAD, w: x.w + 2 * GROUP_PAD, h: x.h + 2 * GROUP_PAD }))]);
      if (rect) fit(true, rect);
    }, 260);
    return () => clearTimeout(t);
  }, [props.showGroup?.n, fit]);

  // Wheel: pinch (ctrl+wheel) zooms to the cursor, anything else pans. Only the transform changes.
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const onWheel = (e: WheelEvent) => {
      if ((e.target as HTMLElement).closest?.('[data-scroll]')) return;
      e.preventDefault();
      const b = stageBox.current;
      const c = cam.current;
      if (e.ctrlKey || e.metaKey) {
        const d = Math.max(-40, Math.min(40, e.deltaY));
        zoomTo(c.z * Math.exp(-d * 0.012), { x: e.clientX - b.left, y: e.clientY - b.top });
      } else {
        c.x -= e.shiftKey && !e.deltaX ? e.deltaY : e.deltaX;
        c.y -= e.shiftKey && !e.deltaX ? 0 : e.deltaY;
        moved();
      }
    };
    const onResize = () => syncOutlines();
    stage.addEventListener('wheel', onWheel, { passive: false });
    window.addEventListener('resize', onResize);
    return () => {
      stage.removeEventListener('wheel', onWheel);
      window.removeEventListener('resize', onResize);
    };
  }, [zoomTo, moved, syncOutlines]);

  // ── pointer
  const startPan = (e: ReactPointerEvent) => {
    const c = cam.current;
    const sx = c.x;
    const sy = c.y;
    stageRef.current?.style.setProperty('cursor', 'grabbing');
    track(e, (dx, dy) => {
      c.x = sx + dx;
      c.y = sy + dy;
      moved();
    }, () => stageRef.current?.style.removeProperty('cursor'));
  };
  const toWorld = (clientX: number, clientY: number) => ({ x: (clientX - stageBox.current.left - cam.current.x) / cam.current.z, y: (clientY - stageBox.current.top - cam.current.y) / cam.current.z });

  // ── connecting screens
  /** The screen a link would end on with the pointer here. */
  const linkTargetAt = (clientX: number, clientY: number, el?: Element | null): string | null => {
    const from = linkFrom.current;
    if (!from) return null;
    const header = el?.closest<HTMLElement>('[data-header]')?.dataset.header;
    if (header) return header === from.frame ? null : header;
    const p = toWorld(clientX, clientY);
    const pad = 10 / cam.current.z;
    return screensRef.current.find((s) => s.id !== from.frame && p.x >= s.x - pad && p.x <= s.x + s.w + pad && p.y >= s.y - pad && p.y <= s.y + s.h + pad)?.id ?? null;
  };
  const drawRubber = (clientX: number, clientY: number, el?: Element | null) => {
    const from = linkFrom.current;
    const path = rubberRef.current;
    if (!from || !path) return;
    const { z, x, y } = cam.current;
    path.setAttribute('d', `M${from.wx * z + x},${from.wy * z + y} L${clientX - stageBox.current.left},${clientY - stageBox.current.top}`);
    const target = linkTargetAt(clientX, clientY, el);
    setLinking((l) => (l && l.target !== target ? { ...l, target } : l));
  };
  const endLink = (target: string | null) => {
    const from = linkFrom.current;
    linkFrom.current = null;
    setLinking(null);
    setArmed(false);
    rubberRef.current?.setAttribute('d', '');
    if (!from || !target) return;
    // The label starts as the words on the element the link starts from.
    const text = from.node ? String(nodeProps(spec, from.node).text ?? '').trim() : '';
    const id = newId('l');
    ops.addLink({ id, from: from.node ? { frame: from.frame, node: from.node } : { frame: from.frame }, to: { frame: target }, ...(text ? { label: text } : {}) });
    onSel({ frames: [], link: id });
    setLinkEdit(id);
  };
  /** Starts a link at a handle: drag to a screen, or click the handle and then the screen. */
  const beginLink = (e: ReactPointerEvent, from: { frame: string; node?: NodeId }) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    const sr = stageRef.current!.getBoundingClientRect();
    stageBox.current = { left: sr.left, top: sr.top, w: sr.width, h: sr.height };
    const r = e.currentTarget.getBoundingClientRect();
    const w = toWorld(r.left + r.width / 2, r.top + r.height / 2);
    linkFrom.current = { ...from, wx: w.x, wy: w.y };
    setLinking({ from: from.frame, target: null });
    track(e, (_dx, _dy, ev) => drawRubber(ev.clientX, ev.clientY, ev.target as Element), (_dx, _dy, wasMoved, ev) => {
      if (!wasMoved) return setArmed(true);
      endLink(linkTargetAt(ev.clientX, ev.clientY, ev.target as Element));
    });
  };
  /** "Link to…" from a screen's menu: the next click on a screen ends the link there. */
  const armLink = (s: ScreenBox) => {
    const sr = stageRef.current!.getBoundingClientRect();
    stageBox.current = { left: sr.left, top: sr.top, w: sr.width, h: sr.height };
    linkFrom.current = { frame: s.id, wx: s.x + s.w, wy: s.y + s.h / 2 };
    setLinking({ from: s.id, target: null });
    setArmed(true);
  };
  useEffect(() => {
    if (!armed) return;
    const move = (ev: PointerEvent) => drawRubber(ev.clientX, ev.clientY, ev.target as Element);
    window.addEventListener('pointermove', move);
    return () => window.removeEventListener('pointermove', move);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [armed]);

  const onPointerDown = (e: ReactPointerEvent) => {
    const t = e.target as HTMLElement;
    // A menu opened from the canvas lives outside it in the page; its clicks still bubble up here through React.
    if (!stageRef.current?.contains(t)) return;
    if (armed && e.button === 0) {
      // The click that ends a link: on a screen it is made, anywhere else it is dropped.
      if (t.closest('[data-link-handle]')) return;
      e.preventDefault();
      return endLink(t.closest('[data-ui]') && !t.closest('[data-header]') ? null : linkTargetAt(e.clientX, e.clientY, t));
    }
    if (t.closest('[data-ui]') || typing(t)) return;
    if (e.button === 1 || (e.button === 0 && (space.current || tool === 'hand'))) {
      e.preventDefault();
      return startPan(e);
    }
    if (e.button !== 0) return;
    const sr = stageRef.current!.getBoundingClientRect();
    stageBox.current = { left: sr.left, top: sr.top, w: sr.width, h: sr.height };
    const header = t.closest<HTMLElement>('[data-header]');
    const cellEl = t.closest<HTMLElement>('[data-cell]');
    const noteEl = t.closest<HTMLElement>('[data-note]');
    if (tool === 'interact') {
      if (!cellEl && !header && !noteEl) startPan(e);
      return;
    }
    // A variant's screens are for looking: a drag on them pans, a click selects nothing.
    if (cellEl && isGroupCell(cellEl.dataset.cell)) return startPan(e);
    if (tool === 'comment') {
      if (!cellEl || !commentApi) return;
      const r = cellEl.getBoundingClientRect();
      const fe = cellEl.querySelector('[data-app-frame]');
      setOpenPin(null);
      setComposer({ cell: cellEl.dataset.cell!, fx: (e.clientX - r.left) / r.width, fy: (e.clientY - r.top) / r.height, node: (fe && nodeAt(fe, e.clientX, e.clientY)) || undefined, text: '' });
      return;
    }
    if (header) {
      const id = header.dataset.header!;
      const picked = e.shiftKey ? (sel.frames.includes(id) ? sel.frames.filter((x) => x !== id) : [...sel.frames, id]) : sel.frames.includes(id) && !sel.node ? sel.frames : [id];
      onSel({ frames: picked });
      const ids = picked.includes(id) ? picked : [id];
      const base = Object.fromEntries(screensRef.current.map((s) => [s.id, { x: s.x, y: s.y, w: s.w, h: s.h }]));
      track(e, (dx, dy) => setDrag({ ids, dx: dx / cam.current.z, dy: dy / cam.current.z }), (dx, dy, wasMoved) => {
        setDrag(null);
        if (!wasMoved) return;
        const z = cam.current.z;
        // One edit on drop. The screens land where they were let go; the neighbours make room when they are drawn.
        ops.moveFrames(Object.fromEntries(ids.filter((i) => base[i]).map((i) => [i, { x: Math.round(base[i].x + dx / z), y: Math.round(base[i].y + dy / z) }])));
      });
      return;
    }
    if (noteEl) {
      const id = noteEl.dataset.note!;
      // A note that is part of the selection moves with the others; any other note becomes the selection.
      const ids = e.shiftKey ? (selNotes.includes(id) ? selNotes.filter((x) => x !== id) : [...selNotes, id]) : selNotes.includes(id) ? selNotes : [id];
      onSel(selNotes.includes(id) || e.shiftKey ? { ...sel, node: undefined, link: undefined, notes: ids } : { frames: [], notes: ids });
      const moving = ids.includes(id) ? ids : [id];
      track(e, (dx, dy) => setNoteDrag({ ids: moving, dx: dx / cam.current.z, dy: dy / cam.current.z }), (dx, dy, wasMoved) => {
        setNoteDrag(null);
        if (wasMoved) ops.setNotes(notes.map((n) => (moving.includes(n.id) ? { ...n, x: Math.round(n.x + dx / cam.current.z), y: Math.round(n.y + dy / cam.current.z) } : n)), moving.length === 1 ? 'Move a note on the canvas' : `Move ${moving.length} notes on the canvas`);
      });
      return;
    }
    if (cellEl) {
      const key = cellEl.dataset.cell!;
      const frame = frameOfCell(key);
      const fe = cellEl.querySelector('[data-app-frame]');
      const node = fe ? nodeAt(fe, e.clientX, e.clientY) : null;
      // Shift on another element of the screen whose element is selected picks that one too; else it adds or drops the screen.
      if (e.shiftKey && sel.node && node && frame === sel.frames[0] && node !== sel.node) {
        const extra = sel.nodes ?? [];
        return onSel({ ...sel, nodes: extra.includes(node) ? extra.filter((x) => x !== node) : [...extra, node] });
      }
      if (e.shiftKey) return onSel({ frames: sel.frames.includes(frame) ? sel.frames.filter((x) => x !== frame) : [...sel.frames, frame] });
      return onSel({ frames: [frame], node: node ?? undefined, cell: key });
    }
    // Empty canvas: a rectangle selects the screens and the notes it touches; a plain click clears the selection.
    const m = marqueeRef.current;
    const ox = e.clientX - sr.left;
    const oy = e.clientY - sr.top;
    const keep = e.shiftKey ? sel.frames : [];
    const keepNotes = e.shiftKey ? selNotes : [];
    track(e, (dx, dy) => {
      if (!m) return;
      m.style.display = 'block';
      m.style.left = `${Math.min(ox, ox + dx)}px`;
      m.style.top = `${Math.min(oy, oy + dy)}px`;
      m.style.width = `${Math.abs(dx)}px`;
      m.style.height = `${Math.abs(dy)}px`;
    }, (dx, dy, wasMoved) => {
      if (m) m.style.display = 'none';
      if (!wasMoved) return onSel({ frames: [] });
      const a = toWorld(Math.min(e.clientX, e.clientX + dx), Math.min(e.clientY, e.clientY + dy));
      const b = toWorld(Math.max(e.clientX, e.clientX + dx), Math.max(e.clientY, e.clientY + dy));
      const r = { x: a.x, y: a.y, w: b.x - a.x, h: b.y - a.y };
      const hit = screensRef.current.filter((s) => intersects(s, r)).map((s) => s.id);
      const hitNotes = noteRectsRef.current.filter((n) => intersects(n, r)).map((n) => n.id);
      const pickedNotes = [...new Set([...keepNotes, ...hitNotes])];
      onSel({ frames: [...new Set([...keep, ...hit])], ...(pickedNotes.length ? { notes: pickedNotes } : {}) });
    });
  };

  const hoverRaf = useRef<number | null>(null);
  const onPointerMove = (e: ReactPointerEvent) => {
    if (tool !== 'select' || e.buttons) return;
    const target = e.target as HTMLElement;
    const x = e.clientX;
    const y = e.clientY;
    if (hoverRaf.current != null) return;
    hoverRaf.current = requestAnimationFrame(() => {
      hoverRaf.current = null;
      const found = target.closest?.<HTMLElement>('[data-cell]');
      const cellEl = found && !isGroupCell(found.dataset.cell) ? found : null;
      const fe = cellEl?.querySelector('[data-app-frame]');
      const node = fe ? nodeAt(fe, x, y) : null;
      const next = node && cellEl ? { node, cell: cellEl.dataset.cell! } : null;
      const cur = hover.current;
      if (cur?.frame && !next) return; // a layer is hovered: leave it
      if ((cur?.node ?? null) === (next?.node ?? null) && (cur?.cell ?? null) === (next?.cell ?? null)) return;
      hover.current = next;
      syncOutlines();
    });
  };
  const onDoubleClick = (e: React.MouseEvent) => {
    if (tool !== 'select') return;
    const t = e.target as HTMLElement;
    const noteEl = t.closest<HTMLElement>('[data-note]');
    if (noteEl) return setNoteEdit(noteEl.dataset.note!);
    const cellEl = t.closest<HTMLElement>('[data-cell]');
    if (isGroupCell(cellEl?.dataset.cell)) return;
    const fe = cellEl?.querySelector('[data-app-frame]');
    const node = fe ? nodeAt(fe, e.clientX, e.clientY) : null;
    if (!node || !fe || !cellEl || !nodeMeta(node).fields.some((f) => f.key === 'text')) return;
    const r = nodeRect(fe, node);
    const el = Array.from(fe.querySelectorAll<HTMLElement>('[data-node]')).find((x) => x.getAttribute('data-node') === node);
    if (!r || !el) return;
    const cs = getComputedStyle(el);
    const c = cam.current;
    const sr = stageRef.current!.getBoundingClientRect();
    onSel({ frames: [frameOfCell(cellEl.dataset.cell!)], node, cell: cellEl.dataset.cell });
    setEditing({ node, rect: { x: (r.left - sr.left - c.x) / c.z, y: (r.top - sr.top - c.y) / c.z, w: r.width / c.z, h: r.height / c.z }, text: String(nodeProps(spec, node).text ?? ''), size: parseFloat(cs.fontSize) || 14, weight: cs.fontWeight, align: cs.textAlign });
  };

  // ── keys
  const selected = screens.filter((s) => sel.frames.includes(s.id));
  const duplicate = (src: ScreenFrame[]) => {
    if (!src.length) return;
    const right = Math.max(...screens.map((s) => s.x + s.w), 0);
    const left = Math.min(...src.map((f) => f.x));
    const top = Math.min(...screens.map((s) => s.y), 0);
    const copies = src.map((f) => ({ ...f, id: newId('f'), viewports: [...f.viewports], states: [...f.states], x: Math.round(right + GAP_X + (f.x - left)), y: Math.round(screens.length ? top + (f.y - Math.min(...src.map((g) => g.y))) : f.y) }));
    ops.addFrames(copies);
    onSel({ frames: copies.map((f) => f.id) });
    needFit.current = { id: copies[copies.length - 1].id, until: Date.now() + 900 };
  };
  const remove = () => {
    if (sel.link) {
      ops.removeLink(sel.link);
      return onSel({ frames: [] });
    }
    if (sel.node || (!selNotes.length && !sel.frames.length)) return;
    // What the rectangle selected goes together: the notes, then the screens.
    if (selNotes.length) ops.setNotes(notes.filter((n) => !selNotes.includes(n.id)), selNotes.length === 1 ? 'Remove a note from the canvas' : `Remove ${selNotes.length} notes from the canvas`);
    if (sel.frames.length) ops.removeFrames(sel.frames);
    onSel({ frames: [] });
  };
  const keys = { preventDefault: false } as const;
  useHotkey(['v', 'h', 'c', 'i'], (e) => onTool(e.key === 'v' ? 'select' : e.key === 'h' ? 'hand' : e.key === 'c' ? (commentApi ? 'comment' : tool) : 'interact'), keys);
  useHotkey('escape', () => {
    if (linking) return endLink(null);
    if (linkEdit) return setLinkEdit(null);
    if (editing) return setEditing(null);
    if (composer) return setComposer(null);
    if (openPin) return setOpenPin(null);
    if (document.querySelector('[data-ui-layer]')) return;
    if (sel.node) {
      const parent = props.parentOf(sel.node);
      return onSel(parent ? { ...sel, node: parent } : { frames: sel.frames });
    }
    if (sel.frames.length || selNotes.length || sel.link) onSel({ frames: [] });
  }, keys);
  useHotkey(['arrowleft', 'arrowright', 'arrowup', 'arrowdown', 'shift+arrowleft', 'shift+arrowright', 'shift+arrowup', 'shift+arrowdown'], (e) => {
    if (typing(e.target) || !selected.length || sel.node || (e.target as HTMLElement).closest?.('[role=tree],[role=radiogroup],[role=tablist],[role=menu],[role=listbox]')) return;
    e.preventDefault();
    const step = e.shiftKey ? 10 : 1;
    const dx = e.key === 'ArrowLeft' ? -step : e.key === 'ArrowRight' ? step : 0;
    const dy = e.key === 'ArrowUp' ? -step : e.key === 'ArrowDown' ? step : 0;
    ops.moveFrames(Object.fromEntries(selected.map((s) => [s.id, { x: s.x + dx, y: s.y + dy }])));
  }, keys);
  useHotkey(['mod+c', 'mod+v', 'mod+d', 'backspace', 'delete'], (e) => {
    if (typing(e.target) || window.getSelection()?.toString()) return;
    const k = e.key.toLowerCase();
    if (k === 'c') {
      if (selected.length && !sel.node) clipboard.frames = selected.map((s) => ({ ...s.frame, x: s.x, y: s.y }));
      return;
    }
    e.preventDefault();
    if (k === 'v') duplicate(clipboard.frames);
    else if (k === 'd') duplicate(selected.map((s) => ({ ...s.frame, x: s.x, y: s.y })));
    else remove();
  }, keys);
  useEffect(() => {
    const down = (e: KeyboardEvent) => {
      if (e.key !== ' ' || typing(e.target) || (e.target as HTMLElement).closest?.('button,[role=button],[role=menu],[role=listbox]')) return;
      e.preventDefault();
      if (!space.current) {
        space.current = true;
        stageRef.current?.style.setProperty('cursor', 'grab');
      }
    };
    const up = (e: KeyboardEvent) => {
      if (e.key !== ' ' || !space.current) return;
      space.current = false;
      stageRef.current?.style.removeProperty('cursor');
    };
    window.addEventListener('keydown', down);
    window.addEventListener('keyup', up);
    return () => {
      window.removeEventListener('keydown', down);
      window.removeEventListener('keyup', up);
    };
  }, []);

  // ── screen operations
  const toggleSize = (s: ScreenBox, v: Viewport) => {
    const has = s.frame.viewports.includes(v);
    if (has && s.frame.viewports.length === 1) return;
    ops.patchFrame(s.id, { viewports: has ? s.frame.viewports.filter((x) => x !== v) : sortViewports([...s.frame.viewports, v]) });
    if (!has) needFit.current = { id: s.id, until: Date.now() + 900 };
  };
  const setStates = (s: ScreenBox, states: StateId[]) => {
    if (!states.length) return;
    const grew = states.length > s.frame.states.length;
    ops.patchFrame(s.id, { states });
    if (grew) needFit.current = { id: s.id, until: Date.now() + 900 };
  };
  const addScreen = (route: string) => {
    const right = screens.length ? Math.max(...screens.map((s) => s.x + s.w)) + GAP_X : 0;
    const top = screens.length ? Math.min(...screens.map((s) => s.y)) : 0;
    const f: ScreenFrame = { id: newId('f'), route, x: Math.round(right), y: Math.round(top), viewports: ['desktop'], states: ['default'] };
    ops.addFrames([f]);
    onSel({ frames: [f.id] });
    needFit.current = { id: f.id, until: Date.now() + 900 };
  };
  const addNote = () => {
    const stage = stageRef.current;
    const at = toWorld(stageBox.current.left + (stage?.clientWidth ?? 600) / 2 - 120, stageBox.current.top + (stage?.clientHeight ?? 400) / 2 - 75);
    const n: StickyNote = { id: newId('n'), x: Math.round(at.x), y: Math.round(at.y), text: 'Note', color: DEFAULT_SWATCHES[14] };
    ops.setNotes([...notes, n], 'Add a note to the canvas');
    onSel({ frames: [], notes: [n.id] });
    setNoteEdit(n.id);
  };
  const resetFrames = () => reg.handles.forEach((h) => h.reset());
  if (props.api) props.api.current = { fit: () => fit(), zoomTo: (z) => zoomTo(z), openAddScreen: () => addScreenRef.current?.querySelector('button')?.click() };

  // ── the context menu: what is under the pointer becomes the selection (unless it is part of it), then the menu opens there
  const [menuAt, setMenuAt] = useState<{ x: number; y: number } | null>(null);
  const onContextMenu = (e: React.MouseEvent) => {
    const t = e.target as HTMLElement;
    if (!stageRef.current?.contains(t) || typing(t) || t.closest('[data-ui]')) return;
    e.preventDefault();
    const header = t.closest<HTMLElement>('[data-header]');
    const cellEl = t.closest<HTMLElement>('[data-cell]');
    if (header) {
      const id = header.dataset.header!;
      if (!sel.frames.includes(id) || sel.node) onSel({ frames: [id] });
    } else if (cellEl && !isGroupCell(cellEl.dataset.cell)) {
      const key = cellEl.dataset.cell!;
      const frame = frameOfCell(key);
      const fe = cellEl.querySelector('[data-app-frame]');
      const node = fe ? nodeAt(fe, e.clientX, e.clientY) : null;
      const inSel = node ? frame === sel.frames[0] && (sel.node === node || !!sel.nodes?.includes(node)) : sel.frames.includes(frame) && !sel.node;
      if (!inSel) onSel({ frames: [frame], node: node ?? undefined, cell: key });
    }
    setMenuAt({ x: e.clientX, y: e.clientY });
  };
  const menuItems: MenuItem[] = [
    { id: 'variant', label: props.variantOf ? `Make a variant of ${props.variantOf.label}` : 'Make a variant', icon: GitFork, disabled: !props.variantOf, onSelect: () => props.variantOf?.run() },
    { type: 'separator' },
    ...(selected.length && !sel.node
      ? ([
        { id: 'duplicate', label: 'Duplicate', icon: Copy, shortcut: 'mod+d', onSelect: () => duplicate(selected.map((s) => ({ ...s.frame, x: s.x, y: s.y }))) },
        { id: 'remove', label: selected.length > 1 ? `Remove ${selected.length} screens from page` : 'Remove from page', icon: Trash2, danger: true, onSelect: () => { ops.removeFrames(selected.map((s) => s.id)); onSel({ frames: [] }); } },
        { type: 'separator' },
      ] satisfies MenuItem[])
      : []),
    { id: 'note', label: 'Add a note', icon: NoteIcon, onSelect: addNote },
    { id: 'fit', label: 'Fit the canvas', icon: Maximize, onSelect: () => fit() },
  ];

  // ── drawing
  const cellEls = useMemo(
    () => screens.flatMap((s) => s.cells.map((c) => (
      <Cell
        key={c.key}
        k={c.key}
        x={c.x}
        y={c.y}
        spec={c.side === 'before' && before ? before.spec : spec}
        rows={c.side === 'before' && before ? before.rows : rows}
        route={s.frame.route}
        state={c.state}
        viewport={c.viewport}
        interactive={interactive}
        reg={reg}
        missing={c.side !== 'before' || !before ? undefined : !(s.frame.route in before.spec.routes) ? 'New on this branch' : c.state !== 'default' && !before.spec.studio.states[c.state] ? 'This state is new on this branch' : undefined}
      />
    ))).concat(groupBoxes.flatMap((g) => g.screens.flatMap((s) => s.cells.map((c) => (
      <Cell
        key={c.key}
        k={c.key}
        x={c.x}
        y={c.y}
        spec={g.group.spec}
        rows={g.group.rows}
        route={s.frame.route}
        state={c.state}
        viewport={c.viewport}
        interactive={interactive}
        reg={reg}
        missing={!(s.frame.route in g.group.spec.routes) ? `Not on ${g.group.branch}` : c.state !== 'default' && !g.group.spec.studio.states[c.state] ? `This state is not on ${g.group.branch}` : undefined}
      />
    ))))),
    [screens, spec, before, rows, interactive, reg, groupBoxes],
  );
  const titleOf = (frameId: string): string => {
    const route = frames.find((f) => f.id === frameId)?.route ?? '';
    return spec.routes[route]?.title ?? (route || 'a screen');
  };
  const stateName = (id: StateId) => spec.studio.states[id]?.name ?? id;
  const stateColor = (id: StateId) => spec.studio.states[id]?.color ?? DEFAULT_SWATCHES[2];
  const personOf = (id: string) => props.people.find((p) => p.id === id);
  const pinAt = (c: CanvasComment): { x: number; y: number } | null => {
    for (const s of screens) {
      if (s.frame.route !== c.route) continue;
      const cell = s.cells.find((x) => x.state === (c.state ?? 'default') && x.viewport === (c.viewport ?? x.viewport)) ?? s.cells[0];
      if (cell) return { x: cell.x + c.x * cell.w, y: cell.y + c.y * cell.h };
    }
    return null;
  };
  const composerAt = (() => {
    if (!composer) return null;
    const cell = screens.flatMap((s) => s.cells).find((c) => c.key === composer.cell);
    return cell ? { x: cell.x + composer.fx * cell.w, y: cell.y + composer.fy * cell.h, cell } : null;
  })();

  return (
    <div
      ref={stageRef}
      data-canvas-stage=""
      data-tool={tool}
      className={cn('group/stage canvas-dots relative min-w-0 flex-1 select-none overflow-hidden', tool === 'hand' && 'cursor-grab', tool === 'comment' && 'cursor-crosshair')}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerLeave={() => {
        if (hover.current && !hover.current.frame) {
          hover.current = null;
          syncOutlines();
        }
      }}
      onDoubleClick={onDoubleClick}
      onContextMenu={onContextMenu}
    >
      <div ref={worldRef} className="absolute left-0 top-0 h-0 w-0 origin-top-left" style={{ willChange: 'transform' }}>
        {/* Each variant sits on a tinted ground of its own, so it reads as one thing beside the originals. */}
        {groupBoxes.map((g) => !g.group.parked && (
          <div key={`ground:${g.group.id}`} data-variant-group={g.group.id} className={cn('absolute rounded-[32px] border-2', g.group.kind === 'variant' ? 'border-violet-line bg-violet-soft' : 'border-line bg-panel-2')} style={{ left: g.x - GROUP_PAD, top: g.y - GROUP_PAD, width: g.w + 2 * GROUP_PAD, height: g.h + 2 * GROUP_PAD }} />
        ))}
        {cellEls}
        {notes.map((n) => {
          const r = noteRects.find((x) => x.id === n.id)!;
          return (
            <div key={n.id} data-note={n.id} className={cn('absolute flex flex-col rounded-md p-4 shadow-pop', selNotes.includes(n.id) && 'outline outline-2 outline-blue')} style={{ left: r.x, top: r.y, width: r.w, minHeight: r.h, background: n.color, color: DEFAULT_SWATCHES[0], fontSize: 18, lineHeight: '26px' }}>
              {noteEdit === n.id ? (
                <textarea
                  autoFocus
                  defaultValue={n.text}
                  aria-label="Note text"
                  className="min-h-28 w-full flex-1 resize-none bg-transparent outline-none"
                  onFocus={(e) => e.target.select()}
                  onBlur={(e) => {
                    setNoteEdit(null);
                    if (e.target.value !== n.text) ops.setNotes(notes.map((x) => (x.id === n.id ? { ...x, text: e.target.value } : x)), 'Change a note on the canvas');
                  }}
                  onKeyDown={(e) => {
                    if (e.key === 'Escape') (e.target as HTMLTextAreaElement).blur();
                  }}
                />
              ) : (
                <span className="whitespace-pre-wrap break-words">{n.text}</span>
              )}
            </div>
          );
        })}
      </div>

      <div ref={hudRef} className="pointer-events-none absolute inset-0 overflow-hidden">
        <svg className="absolute inset-0 h-full w-full" aria-hidden>
          {links.map((l) => (
            <g key={l.id} className={l.own ? (sel.link === l.id ? 'text-blue' : 'text-muted') : 'text-line-strong'}>
              <path data-link={l.id} fill="none" stroke="currentColor" strokeWidth={l.own ? 1.75 : 1.25} strokeDasharray={l.own ? undefined : '5 4'} />
              <path data-head={l.id} fill="currentColor" />
            </g>
          ))}
          <path ref={rubberRef} data-rubber="" fill="none" strokeWidth={1.75} strokeDasharray="6 4" className="stroke-blue" />
        </svg>
        {links.map((l) => (l.own && linkEdit === l.id ? (
          <input
            key={l.id}
            data-ui=""
            data-link-label={l.id}
            autoFocus
            aria-label="Link label"
            placeholder="Label"
            defaultValue={l.label}
            onFocus={(e) => e.target.select()}
            onKeyDown={(e) => {
              if (e.key === 'Enter') (e.target as HTMLInputElement).blur();
              if (e.key === 'Escape') {
                e.stopPropagation();
                setLinkEdit(null);
              }
            }}
            onBlur={(e) => {
              setLinkEdit(null);
              if (e.target.value.trim() !== l.label) ops.labelLink(l.id, e.target.value.trim());
            }}
            className="pointer-events-auto absolute left-0 top-0 z-10 h-6 w-36 select-text rounded-sm border-[1.5px] border-blue bg-panel px-1.5 text-center text-xs text-ink outline-none"
          />
        ) : (l.own || l.label) && (
          <button
            key={l.id}
            type="button"
            data-ui=""
            data-link-label={l.id}
            data-empty={l.label ? '0' : '1'}
            aria-label={l.label ? `Link: ${l.label}` : `Link from ${titleOf(l.a)} to ${titleOf(l.b)}, no label`}
            aria-pressed={l.own ? sel.link === l.id : undefined}
            onClick={() => l.own && onSel({ frames: [], link: l.id })}
            onDoubleClick={() => l.own && setLinkEdit(l.id)}
            className={cn(
              'group/link pointer-events-auto absolute left-0 top-0 flex h-[18px] items-center overflow-hidden rounded-full border bg-panel px-2 text-2xs hover:z-10 data-[tiny=1]:border-transparent data-[tiny=1]:bg-transparent data-[tiny=1]:px-0 hover:data-[tiny=1]:border-line-strong hover:data-[tiny=1]:bg-panel hover:data-[tiny=1]:px-2',
              l.own ? (sel.link === l.id ? 'border-blue text-blue-ink' : 'border-line-strong text-ink') : 'border-line text-muted',
            )}
          >
            <span className={cn('hidden size-2 shrink-0 rounded-full group-data-[tiny=1]/link:block group-hover/link:group-data-[tiny=1]/link:hidden', l.own ? (sel.link === l.id ? 'bg-blue' : 'bg-muted') : 'bg-line-strong')} />
            <span className={cn('truncate whitespace-nowrap group-data-[tiny=1]/link:hidden group-hover/link:group-data-[tiny=1]/link:inline', !l.label && 'text-muted')}>{l.label || 'No label'}</span>
          </button>
        )))}

        {selected.map((s) => !sel.node && (
          <div key={s.id} data-pin="" data-wx={s.x} data-wy={s.y} data-ww={s.w} data-wh={s.h} data-dx={-6} data-dy={-6} data-grow={12} className="absolute left-0 top-0 rounded-sm border-[1.5px] border-blue" />
        ))}
        {/* One screen selected: a handle on each side starts a link to another screen. */}
        {tool === 'select' && selected.length === 1 && !sel.node && !linking && LINK_SIDES.map((h) => {
          const s = selected[0];
          return (
            <button
              key={h.side}
              type="button"
              data-pin=""
              data-ui=""
              data-link-handle={h.side}
              data-wx={s.x + s.w * h.fx}
              data-wy={s.y + s.h * h.fy}
              data-dx={h.dx}
              data-dy={h.dy}
              data-ax={0.5}
              data-ay={0.5}
              aria-label={`Link ${titleOf(s.id)} to another screen, from its ${h.side} side`}
              title="Drag to another screen to link them"
              onPointerDown={(e) => beginLink(e, { frame: s.id })}
              className="pointer-events-auto absolute left-0 top-0 size-3 cursor-crosshair rounded-full border-[1.5px] border-blue bg-panel hover:bg-blue"
            />
          );
        })}
        {linking?.target && screens.filter((s) => s.id === linking.target).map((s) => (
          <div key={s.id} data-pin="" data-link-target={s.id} data-wx={s.x} data-wy={s.y} data-ww={s.w} data-wh={s.h} data-dx={-6} data-dy={-6} data-grow={12} className="absolute left-0 top-0 rounded-sm border-2 border-blue bg-blue/10" />
        ))}
        <div ref={outlinesRef} />
        {tool === 'select' && sel.node && sel.frames[0] && (
          <button
            ref={nodeHandleRef}
            type="button"
            data-pin=""
            data-ui=""
            data-link-handle="element"
            data-wx={0}
            data-wy={0}
            data-dx={9}
            data-ax={0.5}
            data-ay={0.5}
            aria-label={`Link ${nodeMeta(sel.node).label} to a screen`}
            title="Drag to a screen to link this element to it"
            onPointerDown={(e) => beginLink(e, { frame: sel.frames[0], node: sel.node })}
            style={{ display: 'none' }}
            className="pointer-events-auto absolute left-0 top-0 size-3 cursor-crosshair rounded-full border-[1.5px] border-blue bg-panel hover:bg-blue"
          />
        )}
        {/* The colour of the selected notes. */}
        {tool === 'select' && selNotes.length > 0 && !noteDrag && !noteEdit && noteRects.filter((r) => r.id === selNotes[0]).map((r) => (
          <div key={r.id} data-pin="" data-ui="" data-wx={r.x} data-wy={r.y} data-ay={1} data-dy={-6} role="group" aria-label="Note colour" className="pointer-events-auto absolute left-0 top-0 flex items-center gap-1 rounded-md border border-line bg-panel p-1 shadow-pop">
            {NOTE_COLORS.map((color, i) => {
              const on = notes.filter((n) => selNotes.includes(n.id)).every((n) => n.color === color);
              return (
                <button
                  key={color}
                  type="button"
                  aria-label={`${NOTE_COLOR_NAMES[i]} note`}
                  aria-pressed={on}
                  onClick={() => ops.setNotes(notes.map((n) => (selNotes.includes(n.id) ? { ...n, color } : n)), selNotes.length === 1 ? 'Change the colour of a note' : `Change the colour of ${selNotes.length} notes`)}
                  className={cn('size-4 rounded-full border', on ? 'border-blue outline outline-2 outline-blue' : 'border-line-strong')}
                  style={{ background: color }}
                />
              );
            })}
          </div>
        ))}

        {screens.map((s) => {
          const offered = statesFor(spec, s.frame.route);
          const isSel = sel.frames.includes(s.id);
          // A chip has to stay out of the screen on its left. With nothing there it can be as wide as its name.
          const free = !screens.some((o) => o.id !== s.id && o.x + o.w <= s.x && o.y < s.y + s.h && s.y < o.y + o.h);
          const stateItems: MenuItem[] = [
            { type: 'section', label: 'States as rows' },
            ...offered.map<MenuItem>((id) => ({ id, label: stateName(id), checked: s.frame.states.includes(id), keepOpen: true, disabled: s.frame.states.length === 1 && s.frame.states[0] === id, onSelect: () => setStates(s, s.frame.states.includes(id) ? s.frame.states.filter((x) => x !== id) : [...s.frame.states, id]) })),
            { type: 'separator' },
            { id: 'all', label: 'Show all states', keepOpen: true, disabled: offered.every((id) => s.frame.states.includes(id)), onSelect: () => setStates(s, [...s.frame.states, ...offered.filter((id) => !s.frame.states.includes(id))]) },
            { id: 'new', label: 'New state', icon: Plus, onSelect: () => ops.newState(s.id) },
            { type: 'separator' },
            { id: 'done', label: 'Done', icon: Check },
          ];
          return (
            <div key={s.id}>
              {/* Far out, a header that is cut down to its name (or to nothing) says the whole name on hover. */}
              <Tooltip content={<>{spec.routes[s.frame.route]?.title ?? s.frame.route} <span className="font-mono opacity-70">{s.frame.route}</span></>} disabled={!collapsed.has(s.id)} delay={150}>
              <div
                data-pin=""
                data-fit=""
                data-header={s.id}
                data-wx={s.x}
                data-wy={s.y}
                data-ww={s.w}
                data-minw={HEADER_MIN}
                data-ay={1}
                data-top={s.cols.some((c) => c.side === 'before') ? 38 : 22}
                data-dy={s.cols.some((c) => c.side === 'before') ? -38 : -22}
                aria-label={`Screen ${spec.routes[s.frame.route]?.title ?? s.frame.route}`}
                className="group/hdr pointer-events-auto absolute left-0 top-0 flex cursor-grab flex-wrap items-center gap-x-1.5 gap-y-1 pb-0.5 data-[bare=1]:h-2 data-[bare=1]:pb-0"
              >
                <span className={cn('max-w-full truncate text-xs font-semibold group-data-[bare=1]/hdr:hidden', isSel ? 'text-blue-ink' : 'text-ink')}>{spec.routes[s.frame.route]?.title ?? s.frame.route}</span>
                <span className="max-w-full truncate font-mono text-2xs text-faint group-data-[compact=1]/hdr:hidden">{s.frame.route}</span>
                <span data-ui="" role="group" aria-label="Sizes" className="inline-flex shrink-0 rounded-sm border border-line bg-panel p-px group-data-[compact=1]/hdr:hidden">
                  {VIEWPORT_ORDER.map((v) => {
                    const on = s.frame.viewports.includes(v);
                    return (
                      <button key={v} type="button" aria-label={VIEWPORTS[v].label} aria-pressed={on} title={`${on ? 'Hide' : 'Show'} ${VIEWPORTS[v].label.toLowerCase()}`} onClick={() => toggleSize(s, v)} className={cn('h-[18px] w-5 rounded-xs text-2xs font-semibold', on ? 'bg-ink text-panel' : 'text-muted hover:bg-hover hover:text-ink')}>
                        {VIEWPORTS[v].short}
                      </button>
                    );
                  })}
                </span>
                <span data-ui="" className="inline-flex shrink-0 group-data-[compact=1]/hdr:hidden">
                  <Menu
                    aria-label="States of this screen"
                    minWidth={196}
                    items={stateItems}
                    trigger={
                      <button type="button" aria-label="Add state" className="inline-flex h-5 items-center gap-0.5 rounded-sm border border-line bg-panel pl-1 pr-1.5 text-2xs font-medium text-ink hover:bg-panel-2">
                        <Plus className="size-3" aria-hidden />
                        State
                      </button>
                    }
                  />
                </span>
                {unsaved.has(s.id) ? (
                  <button type="button" data-ui="" onClick={() => ops.keepFrame(s.id)} className="inline-flex h-5 shrink-0 items-center rounded-sm border border-blue-line bg-blue-soft px-1.5 text-2xs font-medium text-blue-ink group-data-[compact=1]/hdr:hidden">
                    Add to page
                  </button>
                ) : (
                  <span data-ui="" className="inline-flex shrink-0 group-data-[compact=1]/hdr:hidden">
                    <Menu
                      aria-label={`Screen ${titleOf(s.id)}`}
                      minWidth={176}
                      items={[
                        { id: 'link', label: 'Link to…', icon: Spline, disabled: screens.length < 2, onSelect: () => armLink(s) },
                        { id: 'duplicate', label: 'Duplicate', icon: Copy, shortcut: 'mod+d', onSelect: () => duplicate([{ ...s.frame, x: s.x, y: s.y }]) },
                        { type: 'separator' },
                        { id: 'remove', label: 'Remove from page', icon: Trash2, danger: true, onSelect: () => { ops.removeFrames([s.id]); onSel({ frames: [] }); } },
                      ]}
                      trigger={
                        <button type="button" aria-label={`Screen options: ${titleOf(s.id)}`} className="inline-flex size-5 items-center justify-center rounded-sm border border-line bg-panel text-muted hover:bg-panel-2 hover:text-ink">
                          <Ellipsis className="size-3" aria-hidden />
                        </button>
                      }
                    />
                  </span>
                )}
              </div>
              </Tooltip>
              {s.cols.map((c) => (
                <div key={`${c.side}${c.viewport}`} data-pin="" data-fit="" data-col-of={s.id} data-wx={c.x} data-wy={s.y} data-ww={c.w} data-ay={1} data-dy={-4} className="absolute left-0 top-0 truncate whitespace-nowrap text-2xs leading-4 text-muted">
                  {VIEWPORTS[c.viewport].label} <span className="text-faint">{VIEWPORTS[c.viewport].width}</span>
                </div>
              ))}
              {/* Compared with main: whose app each group of columns is. */}
              {s.cols.some((c) => c.side === 'before') && (['before', 'after'] as const).map((side) => {
                const cols = s.cols.filter((c) => c.side === side);
                if (!cols.length) return null;
                const x0 = Math.min(...cols.map((c) => c.x));
                const x1 = Math.max(...cols.map((c) => c.x + c.w));
                return (
                  <div key={side} data-pin="" data-fit="" data-col-of={s.id} data-side={side} data-wx={x0} data-wy={s.y} data-ww={x1 - x0} data-ay={1} data-dy={-20} className={cn('absolute left-0 top-0 truncate whitespace-nowrap font-mono text-2xs font-semibold leading-4', side === 'before' ? 'text-warn-ink' : 'text-ok-ink')}>
                    {side === 'before' ? props.baseName : props.branchName}
                  </div>
                );
              })}
              {s.rows.map((r) => {
                const others = offered.filter((id) => id === r.state || !s.frame.states.includes(id));
                return (
                  <div key={r.state} data-pin="" data-fit="" data-wx={s.x} data-wy={r.y} data-ax={1} data-dx={-10} className="absolute left-0 top-0 hover:z-10">
                    <Menu
                      aria-label={`State of this row: ${stateName(r.state)}`}
                      placement="bottom-end"
                      items={[
                        { type: 'section', label: 'Show this row as' },
                        ...others.map<MenuItem>((id) => ({ id, label: stateName(id), checked: id === r.state, onSelect: () => id !== r.state && setStates(s, s.frame.states.map((x) => (x === r.state ? id : x))) })),
                        { type: 'separator' },
                        { id: 'remove', label: 'Remove this row', icon: Trash2, disabled: s.frame.states.length < 2, onSelect: () => setStates(s, s.frame.states.filter((x) => x !== r.state)) },
                      ]}
                      trigger={
                        <button
                          type="button"
                          data-ui=""
                          data-chip=""
                          aria-label={`${stateName(r.state)} state`}
                          className={cn(free ? 'max-w-44' : 'max-w-(--chip-max)', 'group/chip pointer-events-auto flex h-5 items-center gap-1 overflow-hidden rounded-full border border-line bg-panel px-1.5 text-2xs font-medium text-ink shadow-raise hover:max-w-none group-data-[dots=1]/stage:h-3.5 group-data-[dots=1]/stage:border-transparent group-data-[dots=1]/stage:bg-transparent group-data-[dots=1]/stage:px-0.5 group-data-[dots=1]/stage:shadow-none hover:group-data-[dots=1]/stage:h-5 hover:group-data-[dots=1]/stage:border-line hover:group-data-[dots=1]/stage:bg-panel hover:group-data-[dots=1]/stage:px-1.5')}
                        >
                          <span className="size-2 shrink-0 rounded-full group-data-[dots=1]/stage:size-2.5" style={{ background: stateColor(r.state) }} />
                          <span className="truncate group-data-[dots=1]/stage:hidden group-hover/chip:group-data-[dots=1]/stage:inline">{stateName(r.state)}</span>
                        </button>
                      }
                    />
                  </div>
                );
              })}
            </div>
          );
        })}

        {groupBoxes.map((g) => {
          const v = g.group;
          const variant = v.kind === 'variant';
          const buttons = (
            <span className="flex shrink-0 items-center gap-1">
              {v.actions.map((a) => (
                <button
                  key={a.label}
                  type="button"
                  aria-label={a.name}
                  onClick={a.run}
                  className={cn('inline-flex h-5 items-center rounded-sm border px-1.5 text-2xs font-medium', a.primary ? 'border-violet bg-violet text-on-solid hover:opacity-90' : 'border-line bg-panel text-ink hover:bg-panel-2', a.danger && 'text-bad-ink')}
                >
                  {a.label}
                </button>
              ))}
            </span>
          );
          if (v.parked) {
            return (
              <div key={`parked:${v.id}`} data-pin="" data-fit="" data-ui="" data-wx={g.x - GROUP_PAD} data-wy={g.y} role="group" aria-label={`Parked variant ${v.title}`} title={v.branch} className="pointer-events-auto absolute left-0 top-0 flex items-center gap-2 whitespace-nowrap rounded-full border border-violet-line bg-panel py-1 pl-2.5 pr-1 shadow-raise">
                <Pause className="size-3.5 shrink-0 text-violet-ink" aria-hidden />
                <span className="text-xs font-semibold text-ink">{v.title}</span>
                <span className="text-2xs text-muted">Parked</span>
                {buttons}
              </div>
            );
          }
          return (
            <div key={`group:${v.id}`}>
              <div
                data-pin=""
                data-fit=""
                data-ui=""
                data-group-header={v.id}
                data-wx={g.x - GROUP_PAD}
                data-wy={g.y}
                data-ww={g.w + 2 * GROUP_PAD}
                data-minw={180}
                data-ay={1}
                data-dx={6}
                data-dy={-26}
                role="group"
                aria-label={`${variant ? 'Variant' : 'Original'} ${v.title}`}
                className="pointer-events-auto absolute left-0 top-0 flex flex-wrap items-center gap-x-1.5 gap-y-1"
              >
                <span className={cn('shrink-0 rounded-xs px-1.5 text-2xs font-semibold leading-[18px]', variant ? 'bg-violet text-on-solid' : 'bg-panel-3 text-muted')}>{variant ? 'Variant' : 'Original'}</span>
                <span className="min-w-0 max-w-full truncate text-xs font-semibold text-ink">{v.title}</span>
                <span className="min-w-0 max-w-full truncate font-mono text-2xs text-muted">{v.branch}</span>
                <span className="min-w-0 max-w-full truncate text-2xs text-muted">{v.meta}</span>
                {buttons}
              </div>
              {g.screens.flatMap((s) => s.cols.map((c, i) => (
                <div key={`${s.id}:${c.viewport}`} data-pin="" data-wx={c.x} data-wy={s.y} data-ww={c.w} data-ay={1} data-dy={-4} className="absolute left-0 top-0 truncate whitespace-nowrap text-2xs leading-4 text-muted">
                  {g.screens.length > 1 && i === 0 && <span className="font-medium text-ink">{v.spec.routes[s.frame.route]?.title ?? s.frame.route} · </span>}
                  {VIEWPORTS[c.viewport].label} <span className="text-faint">{VIEWPORTS[c.viewport].width}</span>
                </div>
              )))}
            </div>
          );
        })}

        {editing && (
          <input
            data-pin=""
            data-ui=""
            data-wx={editing.align === 'center' ? editing.rect.x + editing.rect.w / 2 : editing.rect.x}
            data-wy={editing.rect.y}
            data-ax={editing.align === 'center' ? 0.5 : 0}
            data-ww={editing.rect.w}
            data-wh={editing.rect.h}
            data-minw={Math.max(140, Math.ceil(editing.text.length * Math.max(11, editing.size * cam.current.z) * 0.62) + 28)}
            autoFocus
            aria-label={`${nodeMeta(editing.node).label} text`}
            defaultValue={editing.text}
            onFocus={(e) => e.target.select()}
            onKeyDown={(e) => {
              if (e.key === 'Enter') (e.target as HTMLInputElement).blur();
              if (e.key === 'Escape') {
                e.stopPropagation();
                setEditing(null);
              }
            }}
            onBlur={(e) => {
              const text = e.target.value;
              const was = editing;
              setEditing(null);
              if (was && text !== was.text) ops.editText(was.node, text);
            }}
            className="pointer-events-auto absolute left-0 top-0 min-h-6 select-text rounded-xs border-[1.5px] border-blue bg-panel px-1 text-ink outline-none"
            style={{ fontSize: Math.max(11, editing.size * cam.current.z), fontWeight: editing.weight, textAlign: editing.align as 'left' }}
          />
        )}

        {comments.map((c, i) => {
          const at = pinAt(c);
          if (!at) return null;
          const who = personOf(c.by);
          return (
            <div key={c.id} data-pin="" data-wx={at.x} data-wy={at.y} data-ay={1} className="absolute left-0 top-0">
              <button type="button" data-ui="" aria-label={`Comment ${i + 1} by ${who?.name ?? 'someone'}`} onClick={() => setOpenPin(openPin === c.id ? null : c.id)} className={cn('pointer-events-auto flex size-6 items-center justify-center rounded-full rounded-bl-none border-2 border-panel text-2xs font-semibold text-on-solid shadow-pop', c.resolved ? 'bg-faint' : 'bg-accent')}>
                {i + 1}
              </button>
              {openPin === c.id && (
                <div data-ui="" data-scroll="" className="pointer-events-auto absolute left-7 top-0 z-20 flex w-64 select-text flex-col gap-2 rounded-md border border-line bg-panel p-2.5 shadow-pop">
                  {[{ by: c.by, text: c.text }, ...(c.replies ?? [])].map((m, k) => (
                    <div key={k} className="flex gap-2">
                      <Avatar name={personOf(m.by)?.name ?? '?'} color={personOf(m.by)?.color} size="xs" />
                      <div className="min-w-0 flex-1">
                        <div className="text-xs font-medium">{personOf(m.by)?.name ?? 'Someone'}</div>
                        <div className="whitespace-pre-wrap break-words text-sm">{m.text}</div>
                      </div>
                    </div>
                  ))}
                  {commentApi && (
                    <>
                      <Textarea aria-label="Reply" placeholder="Reply" value={reply} onValueChange={setReply} minRows={1} autoGrow />
                      <div className="flex items-center gap-1">
                        <Button size="sm" variant="ghost" onClick={() => commentApi.remove(c.id)}>Delete</Button>
                        <span className="flex-1" />
                        <Button size="sm" onClick={() => commentApi.resolve(c.id, !c.resolved)}>{c.resolved ? 'Reopen' : 'Resolve'}</Button>
                        <Button size="sm" variant="primary" disabled={!reply.trim()} onClick={() => {
                          commentApi.reply(c.id, reply.trim());
                          setReply('');
                        }}>Reply</Button>
                      </div>
                    </>
                  )}
                </div>
              )}
            </div>
          );
        })}
        {composer && composerAt && commentApi && (
          <div data-pin="" data-ui="" data-wx={composerAt.x} data-wy={composerAt.y} className="pointer-events-auto absolute left-0 top-0 z-20 flex w-64 select-text flex-col gap-2 rounded-md border border-line bg-panel p-2.5 shadow-pop">
            <Textarea autoFocus aria-label="Comment" placeholder="Add a comment" value={composer.text} onValueChange={(text) => setComposer({ ...composer, text })} minRows={2} autoGrow />
            <div className="flex justify-end gap-1">
              <Button size="sm" variant="ghost" onClick={() => setComposer(null)}>Cancel</Button>
              <Button size="sm" variant="primary" disabled={!composer.text.trim()} onClick={() => {
                const s = screens.find((x) => x.id === composerAt.cell.frame);
                if (s) commentApi.add({ text: composer.text.trim(), route: s.frame.route, state: composerAt.cell.state, viewport: composerAt.cell.viewport, node: composer.node, x: composer.fx, y: composer.fy });
                setComposer(null);
              }}>Comment</Button>
            </div>
          </div>
        )}
        <div ref={marqueeRef} className="absolute hidden border border-blue bg-blue/10" />
      </div>

      {!frames.length && (
        <div className="pointer-events-none absolute inset-0 grid place-items-center">
          {page || !props.empty ? (
            <div className="text-center text-sm text-muted">This page has no screens yet. Add one with <span className="font-medium text-ink">Screen</span>, top left.</div>
          ) : (
            <div className="flex flex-col items-center gap-1 text-center text-sm text-muted">
              <span className="font-medium text-ink">{props.empty.title}</span>
              <span>{props.empty.text}</span>
              {props.empty.action && <Button size="sm" className="pointer-events-auto mt-1.5" onClick={props.empty.action.onClick}>{props.empty.action.label}</Button>}
            </div>
          )}
        </div>
      )}

      <div data-ui="" ref={addScreenRef as never} className={cn(FLOAT, 'left-3 top-3')}>
        <Menu
          aria-label="Add a screen"
          items={Object.entries(spec.routes).map<MenuItem>(([route, r]) => ({ id: route, label: r.title, hint: <span className="font-mono">{route}</span>, onSelect: () => addScreen(route) }))}
          trigger={<Button size="sm" variant="ghost" icon={Plus}>Screen</Button>}
        />
      </div>
      {/* Toasts appear at the top, in the middle of the window: what the canvas says and offers there sits in the bottom row instead. */}
      {before && (
        <div data-ui="" className={cn(FLOAT, 'bottom-3 right-3 gap-2 pl-2.5')}>
          <span className="whitespace-nowrap text-xs text-muted">Compare with <span className="font-mono text-2xs">{props.baseName}</span></span>
          <Segmented size="sm" aria-label={`Compare with ${props.baseName}`} value={compare} onChange={props.onCompare} options={[{ value: 'before', label: 'Before' }, { value: 'after', label: 'After' }, { value: 'split', label: 'Split' }]} />
        </div>
      )}
      {props.onMarks && groupBoxes.some((g) => !g.group.parked) && (
        <div data-ui="" className={cn(FLOAT, before ? 'bottom-14' : 'bottom-3', 'right-3 px-2 py-1')}>
          <Switch size="sm" label="Mark changes" aria-label="Mark changes" checked={!!props.marks} onChange={props.onMarks} />
        </div>
      )}
      {menuAt && <div data-ui=""><MenuPanel open onClose={() => setMenuAt(null)} anchor={menuAt} items={menuItems} aria-label="Canvas" minWidth={208} /></div>}
      {(armed || (compare === 'split' && !sel.frames[0])) && (
        <div data-ui="" role="status" className={cn(FLOAT, 'bottom-14 left-1/2 -translate-x-1/2 whitespace-nowrap px-2.5 py-1.5 text-xs text-ink')}>
          {armed ? 'Click the screen this one leads to. Esc cancels.' : `Select a screen to see it on ${props.baseName} and on this branch side by side.`}
        </div>
      )}
      <div data-ui="" data-docked="" className={cn(FLOAT, 'bottom-3 left-3')}>
        <IconButton size="sm" label="Zoom out" icon={Minus} onClick={() => zoomTo(cam.current.z / 1.25)} tooltipPlacement="top" />
        <span ref={zoomRef} className="w-10 text-center text-xs text-ink tnum" aria-label="Zoom">100%</span>
        <IconButton size="sm" label="Zoom in" icon={Plus} onClick={() => zoomTo(cam.current.z * 1.25)} tooltipPlacement="top" />
        <Divider vertical className="mx-0.5 h-4" />
        <Button size="sm" variant="ghost" icon={Maximize} onClick={() => fit()}>Fit</Button>
        <Button size="sm" variant="ghost" onClick={() => zoomTo(1)}>100%</Button>
      </div>
      <div data-ui="" role="toolbar" aria-label="Canvas tools" className={cn(FLOAT, 'bottom-3 left-1/2 -translate-x-1/2')}>
        <IconButton label="Select" shortcut="V" icon={MousePointer2} pressed={tool === 'select'} onClick={() => onTool('select')} tooltipPlacement="top" />
        <IconButton label="Hand" shortcut="H" icon={Hand} pressed={tool === 'hand'} onClick={() => onTool('hand')} tooltipPlacement="top" />
        {commentApi ? (
          <IconButton label="Comment" shortcut="C" icon={MessageCircle} pressed={tool === 'comment'} onClick={() => onTool('comment')} tooltipPlacement="top" />
        ) : (
          <Tooltip content="Comments are not available in this build yet" placement="top">
            <button type="button" aria-label="Comment" aria-disabled className="inline-flex size-7 items-center justify-center rounded-sm text-faint">
              <MessageCircle className="size-4" aria-hidden />
            </button>
          </Tooltip>
        )}
        <IconButton label="Interact" shortcut="I" icon={Play} pressed={interactive} onClick={() => onTool('interact')} tooltipPlacement="top" />
        {interactive && <Button size="sm" variant="ghost" icon={RotateCcw} onClick={resetFrames}>Reset</Button>}
        <Divider vertical className="mx-0.5 h-4" />
        <IconButton label="Add a note" icon={NoteIcon} onClick={addNote} tooltipPlacement="top" />
      </div>
    </div>
  );
}
