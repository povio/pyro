/**
 * Shared by the Plan and Compare tabs and the Map: the plan of the ticket in focus, the three
 * worlds (Now · Planned · Built), and the small pieces every view draws the same way.
 * Nothing in here is typed in by hand: statuses, differences and pictures are computed.
 */
import { useCallback, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode, Ref, RefObject } from 'react';
import { AppWindow, Braces, CircleCheck, CircleDashed, CircleDot, Database, FlaskConical, Minus, Pencil, Plus, Signpost, Workflow } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { routesTouched } from '@/model/actions';
import { branchOf, chain, isBase, workspaceChanges } from '@/model/git';
import { planOf } from '@/model/plan';
import { getAt, netChanges, setAt } from '@/model/spec';
import { VIEWPORTS } from '@/model/types';
import type { AppSpec, Author, Change, ChangeLayer, ChangePlan, Effect, Json, Moment, NodeId, PersonId, PlanItem, PlanItemStatus, PlanLayer, Project, RoutePath, StateId, Ticket, Viewport, Workspace } from '@/model/types';
import { runsFor, workspaceOfTicket } from '@/model/workspace';
import { initialMoment, NODE_IDS, nodeMeta, render } from '@/sim/app';
import type { El } from '@/sim/app';
import { AppFrame, nodeRect } from '@/sim/app/view';
import type { AppFrameHandle } from '@/sim/app/view';
import { unlock, useEdit } from '@/shell/api';
import { useHere } from '@/shell/here';
import type { Here } from '@/shell/here';
import { go } from '@/shell/router';
import { useWorld } from '@/shell/world';
import type { World } from '@/shell/world';
import { getState } from '@/store';
import * as actions from '@/store/actions';
import { Badge, cn, toast } from '@/ui';
import type { Tone } from '@/ui';

// ───────────────────────────── words ─────────────────────────────

export const LAYERS: { id: PlanLayer; label: string; one: string; icon: LucideIcon; empty: string }[] = [
  { id: 'data', label: 'Data', one: 'data change', icon: Database, empty: 'No change to the database.' },
  { id: 'api', label: 'API', one: 'API change', icon: Braces, empty: 'No change to the API.' },
  { id: 'route', label: 'Routes', one: 'page', icon: Signpost, empty: 'No new pages.' },
  { id: 'flow', label: 'Flows', one: 'flow', icon: Workflow, empty: 'No flow is described.' },
  { id: 'screen', label: 'Screens', one: 'screen change', icon: AppWindow, empty: 'No screen changes.' },
  { id: 'test', label: 'Tests', one: 'test', icon: FlaskConical, empty: 'No tests are planned.' },
];
export const layerOf = (id: PlanLayer) => LAYERS.find((l) => l.id === id) ?? LAYERS[0]!;

export const plural = (n: number, one: string, many = `${one}s`): string => `${n} ${n === 1 ? one : many}`;
export const firstName = (p: Project, id: PersonId | undefined): string => (p.people.find((x) => x.id === id)?.name ?? 'a teammate').split(' ')[0]!;
export const personName = (p: Project, id: PersonId | undefined): string => p.people.find((x) => x.id === id)?.name ?? 'A teammate';

const OPS: Record<PlanItem['op'], { label: string; tone: Tone; icon: LucideIcon }> = {
  add: { label: 'Add', tone: 'ok', icon: Plus },
  change: { label: 'Change', tone: 'warn', icon: Pencil },
  remove: { label: 'Remove', tone: 'bad', icon: Minus },
};
export function OpMark({ op }: { op: PlanItem['op'] }) {
  const o = OPS[op];
  return <Badge tone={o.tone} icon={o.icon} className="w-[74px] shrink-0 justify-start">{o.label}</Badge>;
}

const STATUS: Record<PlanItemStatus, { label: string; tone: Tone; icon: LucideIcon }> = {
  built: { label: 'Built', tone: 'ok', icon: CircleCheck },
  partly: { label: 'Partly built', tone: 'warn', icon: CircleDot },
  'not-built': { label: 'Not built yet', tone: 'neutral', icon: CircleDashed },
  'manual-done': { label: 'Done', tone: 'ok', icon: CircleCheck },
  'manual-open': { label: 'To do', tone: 'neutral', icon: CircleDashed },
};
export function StatusMark({ status, className }: { status: PlanItemStatus; className?: string }) {
  const s = STATUS[status];
  return <Badge tone={s.tone} icon={s.icon} className={className}>{s.label}</Badge>;
}

// ───────────────────────────── the plan in focus ─────────────────────────────

/** Layers of a change that are the app itself (the plan file and Studio's own files are not "built"). */
const APP_LAYERS: ChangeLayer[] = ['screen', 'tokens', 'data', 'api', 'route', 'test'];

/** Every change the workspace makes against Now, as the viewer sees the branch (GitHub's copy when it is not checked out). */
export function shownChanges(p: Project, ws: Workspace, me: PersonId): Change[] {
  const b = branchOf(p, ws);
  if (!b || isBase(p, ws.branch)) return [];
  if (runsFor(ws, me) === 'local') return workspaceChanges(p, ws);
  return netChanges(chain(p, b.remoteHead ?? b.head, b.forkPoint).flatMap((c) => c.changes));
}

export interface PlanView {
  here: Here;
  ticket?: Ticket;
  plan?: ChangePlan;
  now: World;
  planned: World;
  built: World;
  /** Everything this branch changes against Now. */
  changes: Change[];
  /** True when the branch changes the app itself, not only the plan file. */
  hasBuilt: boolean;
  /** True when the ticket in focus has a workspace (or this is work without a ticket). */
  started: boolean;
  /** Who wrote the plan first. */
  author?: Author;
}
export function usePlanView(): PlanView {
  const here = useHere();
  const { project, ctx, me } = here;
  const now = useWorld('now');
  const planned = useWorld('planned');
  const built = useWorld('built');
  const ticket = ctx.ticket;
  const plan = planOf(ctx.spec, ticket?.key);
  const ws = ctx.workspace;
  const branch = project.branches[ws.branch];
  // Commits never change, so the list depends on the branch record and the workspace only.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const changes = useMemo(() => shownChanges(project, ws, me), [branch, ws, me]);
  const hasBuilt = useMemo(() => changes.some((c) => APP_LAYERS.includes(c.layer)), [changes]);
  // Who wrote the plan: the author of the first commit on the branch that has the plan file.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const author = useMemo(() => {
    if (!branch || isBase(project, ws.branch) || !ticket) return undefined;
    const head = runsFor(ws, me) === 'local' ? branch.head : (branch.remoteHead ?? branch.head);
    const first = chain(project, head, branch.forkPoint).find((c) => c.changes.some((x) => x.path[0] === 'studio' && x.path[1] === 'plans' && x.path[2] === ticket.key));
    return first?.author ?? ws.working.find((x) => x.layer === 'plan')?.by;
  }, [branch, ws, me, ticket?.key]);
  return { here, ticket, plan, now, planned, built, changes, hasBuilt, author, started: ws.kind !== 'base' };
}

/** Effects as changes against `now`, for the model's functions that read changes. */
export const effectChanges = (now: AppSpec, effects: readonly Effect[]): Change[] =>
  effects.map((e, i) => ({ id: `effect-${i}`, path: e.path, before: getAt(now, e.path), after: e.value, title: '', layer: 'screen' as const, files: [], by: { kind: 'ci' as const }, at: 0 }));

const VISIBLE = ['features', 'nodes', 'tokens', 'routes'];
/** The screens one plan item is about: its target, and the screens its effects reach on the page itself. */
export function itemRoutes(spec: AppSpec, now: AppSpec, item: PlanItem): RoutePath[] {
  // An item that names its screen is about that screen, even when its switch also shows elsewhere.
  if ((item.layer === 'screen' || item.layer === 'route') && item.target.startsWith('/')) return [item.target];
  return routesTouched(spec, effectChanges(now, item.effects.filter((e) => VISIBLE.includes(String(e.path[0])))));
}
/** The screens one change of the branch shows on. */
export const changeRoutes = (spec: AppSpec, change: Change): RoutePath[] => (VISIBLE.includes(String(change.path[0])) ? routesTouched(spec, [change]) : []);

// ───────────────────────────── screens as data: what differs ─────────────────────────────

const trees = new WeakMap<World, Map<string, El>>();
/** The element tree of a screen as it first opens. Cached per world. */
export function treeOf(world: World, route: RoutePath, state?: StateId, viewport: Viewport = 'desktop'): El {
  let m = trees.get(world);
  if (!m) trees.set(world, (m = new Map()));
  const key = `${route}|${state ?? ''}|${viewport}`;
  let tree = m.get(key);
  if (!tree) {
    const app = { spec: world.spec, rows: world.rows, viewport };
    m.set(key, (tree = render(app, initialMoment(app, route, state))));
  }
  return tree;
}
const texts = new WeakMap<El, string>();
const textOfTree = (el: El): string => {
  let s = texts.get(el);
  if (s === undefined) texts.set(el, (s = JSON.stringify(el)));
  return s;
};
/** True when the screen looks different in the two worlds (or exists in one only). */
export function screenDiffers(a: World, b: World, route: RoutePath, state?: StateId, viewport: Viewport = 'desktop'): boolean {
  const inA = !!a.spec.routes[route];
  const inB = !!b.spec.routes[route];
  if (inA !== inB) return true;
  if (!inA) return false;
  return textOfTree(treeOf(a, route, state, viewport)) !== textOfTree(treeOf(b, route, state, viewport));
}
/** Every route of either world, in the app's order, new ones last. */
export const allRoutes = (...worlds: World[]): RoutePath[] => [...new Set(worlds.flatMap((w) => Object.keys(w.spec.routes)))];

/** The deepest editable elements of `b` that are new or different compared with `a`, in document order. */
function differingNodes(a: El, b: El): NodeId[] {
  const before = new Map<NodeId, string>();
  const collect = (el: El) => {
    if (el.node && !el.hidden) before.set(el.node, JSON.stringify(el));
    el.children?.forEach(collect);
  };
  collect(a);
  const out: NodeId[] = [];
  const visit = (el: El): boolean => {
    if (el.hidden) return false;
    let inner = false;
    for (const k of el.children ?? []) inner = visit(k) || inner;
    if (!el.node) return inner;
    if (inner) return true;
    if (before.get(el.node) === JSON.stringify(el)) return false;
    out.push(el.node);
    return true;
  };
  visit(b);
  return out;
}
/**
 * Where on a screen an effect shows: the elements to try for a numbered marker, best first.
 * A changed element is itself; a feature is the elements it adds, then the elements that look
 * different with it on.
 */
export function markerNodes(world: World, route: RoutePath, state: StateId | undefined, viewport: Viewport, effects: readonly { path: Effect['path'] }[]): NodeId[] {
  const out: NodeId[] = [];
  for (const e of effects) {
    const [head, id] = e.path as [string, string];
    if (head === 'nodes' && id) out.push(id);
    if (head !== 'features' || !id) continue;
    for (const n of NODE_IDS) {
      const meta = nodeMeta(n);
      if (meta.feature === id && (meta.route === route || meta.route === '*')) out.push(n);
    }
    if (!world.spec.routes[route]) continue;
    const on = world.spec.features[id] === true;
    const other: World = { ...world, spec: setAt(world.spec, ['features', id], !on) };
    const app = (w: World) => ({ spec: w.spec, rows: w.rows, viewport });
    const without = render(app(on ? other : world), initialMoment(app(on ? other : world), route, state));
    const withIt = on ? treeOf(world, route, state, viewport) : render(app(other), initialMoment(app(other), route, state));
    out.push(...differingNodes(without, withIt));
  }
  return [...new Set(out)];
}

// ───────────────────────────── pictures ─────────────────────────────

/** Half of a numbered dot with its ring, in px: how far its centre stays from an edge. */
const MARK_R = 11;
export interface StillMark {
  n: number;
  /** Elements to place the marker on, best first. */
  nodes: NodeId[];
  tone?: 'accent' | 'warn';
}
/**
 * One screen of the app as a still picture, `width` px wide. Marks are numbered dots placed at the
 * top-left corner of the element they are about, when that element is on the screen.
 */
export function Still({ world, route, state, viewport = 'desktop', width, marks, className, label, moment }: { world: World; route: RoutePath; state?: StateId; viewport?: Viewport; width: number; marks?: StillMark[]; className?: string; label?: string; /** A moment further into a flow than the screen's first one. */ moment?: Moment }) {
  const vp = VIEWPORTS[viewport];
  const scale = width / vp.width;
  const height = Math.round(vp.height * scale);
  const frame = useRef<AppFrameHandle>(null);
  const [spots, setSpots] = useState<{ n: number; x: number; y: number; tone?: string }[]>([]);
  const exists = !!world.spec.routes[route];
  const key = marks?.map((m) => `${m.n}:${m.nodes.join(',')}`).join('|') ?? '';
  useLayoutEffect(() => {
    if (!marks?.length || !exists) return setSpots([]);
    const place = () => {
      const el = frame.current?.el;
      if (!el) return;
      const box = el.getBoundingClientRect();
      const next: typeof spots = [];
      for (const m of marks) {
        for (const node of m.nodes) {
          const r = nodeRect(el, node);
          if (!r || r.width === 0 || r.top >= box.bottom - 4 || r.left >= box.right - 4) continue;
          // The top-left corner of the element, with the whole dot (and its ring) inside the element and inside
          // the picture: never half over the element's edge, where the next element would cover it.
          const inside = (v: number, max: number) => Math.min(Math.max(v, MARK_R), Math.max(MARK_R, max - MARK_R));
          const y = inside(r.top - box.top + MARK_R, box.height);
          // Marks about the same element line up along its top edge: each takes the first place that is free.
          let x = inside(r.left - box.left + MARK_R, box.width);
          const free = (at: number) => !next.some((s) => Math.abs(s.y - y) < 2 * MARK_R && Math.abs(s.x - at) < 2 * MARK_R);
          while (!free(x) && x + 2 * MARK_R <= box.width - MARK_R) x += 2 * MARK_R;
          next.push({ n: m.n, x, y, tone: m.tone });
          break;
        }
      }
      setSpots((prev) => (JSON.stringify(prev) === JSON.stringify(next) ? prev : next));
    };
    place();
    // Fonts and images settle a moment after the first paint.
    const t = setTimeout(place, 350);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, world, route, state, viewport, width, exists]);
  return (
    <div className={cn('relative shrink-0 overflow-hidden rounded-md border border-line bg-panel', className)} style={{ width: width + 2, height: height + 2 }} role="img" aria-label={label ?? `${route} ${vp.label}`}>
      {exists ? (
        <AppFrame ref={frame as Ref<AppFrameHandle>} spec={world.spec} rows={world.rows} route={route} state={state === 'default' ? undefined : state} viewport={viewport} interactive={false} scale={scale} {...(moment ? { moment } : {})} />
      ) : (
        <div className="grid h-full place-items-center px-3 text-center text-xs text-faint">This screen does not exist here</div>
      )}
      {spots.map((s) => (
        <span key={s.n} className={cn('absolute grid size-[18px] -translate-x-1/2 -translate-y-1/2 place-items-center rounded-full text-2xs font-semibold text-on-solid shadow-raise ring-2 ring-panel', s.tone === 'warn' ? 'bg-warn' : 'bg-accent')} style={{ left: s.x, top: s.y }}>
          {s.n}
        </span>
      ))}
    </div>
  );
}
/** A box the size of a still, for a column that does not apply. */
export function StillGap({ viewport = 'desktop', width, children }: { viewport?: Viewport; width: number; children: ReactNode }) {
  const vp = VIEWPORTS[viewport];
  return (
    <div className="grid shrink-0 place-items-center rounded-md border border-dashed border-line-strong px-3 text-center text-xs text-muted" style={{ width: width + 2, height: Math.round((vp.height * width) / vp.width) + 2 }}>
      <div>{children}</div>
    </div>
  );
}
export function NumberDot({ n, tone = 'accent' }: { n: number; tone?: 'accent' | 'warn' }) {
  return <span className={cn('grid size-[18px] shrink-0 place-items-center rounded-full text-2xs font-semibold text-on-solid', tone === 'warn' ? 'bg-warn' : 'bg-accent')}>{n}</span>;
}

/** The width of an element, kept up to date: the tabs live in a column whose width the user can drag. */
export function useWidth<T extends HTMLElement>(): [RefObject<T | null>, number] {
  const ref = useRef<T>(null);
  const [width, setWidth] = useState(0);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => setWidth(Math.round(el.getBoundingClientRect().width));
    measure();
    window.addEventListener('resize', measure);
    const ro = typeof ResizeObserver === 'undefined' ? undefined : new ResizeObserver(measure);
    ro?.observe(el);
    const timer = ro ? undefined : window.setInterval(measure, 700);
    return () => {
      window.removeEventListener('resize', measure);
      ro?.disconnect();
      if (timer) window.clearInterval(timer);
    };
  }, []);
  return [ref, width];
}

/** A titled block of a tab. */
export function Section({ title, meta, actions, children, className, id }: { title: ReactNode; meta?: ReactNode; actions?: ReactNode; children: ReactNode; className?: string; id?: string }) {
  return (
    <section id={id} className={cn('rounded-md border border-line bg-panel', className)}>
      {/* The words keep a width of their own, so in a narrow column the actions move to a second row instead of squeezing them. */}
      <header className="flex min-h-10 flex-wrap items-center gap-x-3 gap-y-1.5 border-b border-line px-3 py-1.5">
        <h3 className="shrink-0 text-sm font-semibold text-ink">{title}</h3>
        {meta && <span className="min-w-0 flex-1 basis-[240px] text-xs text-muted">{meta}</span>}
        {!meta && <span className="flex-1" />}
        {actions && <div className="ml-auto flex shrink-0 flex-wrap items-center justify-end gap-1.5">{actions}</div>}
      </header>
      {children}
    </section>
  );
}

// ───────────────────────────── doing ─────────────────────────────

/** Approves the plan of a workspace. Every "Approve plan" button (Plan, the action bar, the chat) ends in this one toast. */
export function approvePlanHere(projectId: string, wsId: string): boolean {
  const ok = actions.approvePlan(projectId, wsId);
  toast(ok ? 'Plan approved. Your approval is a commit on this branch.' : 'The plan could not be approved here.', { tone: ok ? 'ok' : 'warn' });
  return ok;
}

/**
 * Opens an editor only where its Save can work. On a workspace you cannot edit (a teammate's or a
 * cloud agent's branch, main) the first try offers the way in at once, through the shell's edit gate
 * (open locally, start a branch), and the editor opens once that is done; Cancel leaves everything as it was.
 */
export function useEditGate(): (open: () => void, label?: string) => void {
  const here = useHere();
  return useCallback((open: () => void, label = 'Plan') => {
    if (here.ctx.editable.ok) return open();
    // The label names a branch started for it, as the plan's own edits do.
    void unlock(here, here.ctx.editable, [], { label }).then((ok) => {
      if (ok) open();
    });
  }, [here]);
}

/** Where the ticket in focus is worked on now (after "Start work" the workspace is a new one). */
function workspaceNow(here: Here): string {
  const p = getState().projects[here.projectId];
  const ws = p && here.ticketKey ? workspaceOfTicket(p, here.ticketKey) : undefined;
  return ws?.id ?? here.wsId;
}
/** Sends a message to the agent of this workspace (making the workspace yours first when it is not) and opens the chat. */
export async function askAgent(here: Here, text: string): Promise<boolean> {
  if (!here.ctx.editable.ok && !(await unlock(here, here.ctx.editable))) return false;
  const wsId = workspaceNow(here);
  const res = actions.sendMessage(here.projectId, wsId, text);
  if (!res.ok) return void toast(res.text, { tone: 'warn' }), false;
  toast('Sent to the agent. Its answer is in Chat.', { tone: 'ok', action: { label: 'Open Chat', onClick: () => go({ w: wsId, mode: 'build', sub: ['chat'] }) } });
  return true;
}

const asJson = (v: unknown): Json => v as Json;
/** A new, empty draft. The reporter (or a co-assignee) is asked to approve it. */
export function newPlan(ticket: Ticket, me: PersonId): ChangePlan {
  const reviewers = [ticket.reporter, ...ticket.assignees].filter((id, i, all) => id !== me && all.indexOf(id) === i).slice(0, 1);
  return { ticket: ticket.key, status: 'draft', items: [], ...(reviewers.length ? { reviewers } : {}) };
}
/** Edits of the plan file. Each is one change on the ticket's branch, through the guarded edit. */
export function usePlanEdit() {
  const edit = useEdit();
  const { ctx, me } = useHere();
  const ticket = ctx.ticket;
  const plan = planOf(ctx.spec, ticket?.key);
  return useMemo(() => {
    const path = ticket ? ['studio', 'plans', ticket.key] : [];
    const none = Promise.resolve(false);
    return {
      /** Replaces the list of items. A ticket without a plan gets a draft with these items. */
      saveItems: (items: PlanItem[]): Promise<boolean> =>
        !ticket ? none : plan ? edit({ path: [...path, 'items'], value: asJson(items) }, { label: 'Plan' }) : edit({ path, value: asJson({ ...newPlan(ticket, me), items }) }, { label: 'Plan' }),
      /** Creates the plan file: an empty draft. */
      startPlan: (): Promise<boolean> => (ticket && !plan ? edit({ path, value: asJson(newPlan(ticket, me)) }, { label: 'Plan' }) : none),
      setField: (field: 'status' | 'reviewers' | 'note', value: Json | undefined): Promise<boolean> => (ticket && plan ? edit({ path: [...path, field], value }, { label: 'Plan' }) : none),
    };
  }, [edit, ticket, plan, me]);
}

export const newId = (prefix: string): string => `${prefix}-${Math.random().toString(36).slice(2, 8)}`;
