/**
 * Build · Map: the whole app of the current workspace as pictures that are generated, never
 * hand-placed: the sitemap, a user flow, the data model, and a freeform whiteboard.
 * Now · Planned · Compare shows the same picture for main, for the plan (or the branch when
 * there is no plan), and the two together with what changes marked.
 */
import { useMemo, useState } from 'react';
import { Database, Globe, Lock, Network, Shapes, Waypoints } from 'lucide-react';
import type { CanvasPage, Moment, RoutePath } from '@/model/types';
import { go, setParams, useRoute } from '@/shell/router';
import type { To } from '@/shell/router';
import type { World } from '@/shell/world';
import { dispatch, initialMoment, linksOf, nameOf, render, settle, walk } from '@/sim/app';
import type { AppLink, El } from '@/sim/app';
import { Badge, Segmented, Select, cn } from '@/ui';
import { DataDiagram } from './DataDiagram';
import type { Show } from './DataDiagram';
import { TableDialog } from './editors';
import { place } from './route';
import type { LinkIn, Placed as PlacedOf } from './route';
import { Surface } from './Surface';
import { Still, allRoutes, changeRoutes, itemRoutes, screenDiffers, useEditGate, usePlanView } from './shared';
import type { PlanView } from './shared';
import { Whiteboard } from './Whiteboard';

type Mark = 'same' | 'new' | 'changed' | 'removed';
interface GNode { id: string; route: RoutePath; world: World; mark: Mark; badge?: string; notes?: string[]; /** Where a walk through the flow has got to on this screen. */ moment?: Moment }
type GEdge = LinkIn;
type Placed = PlacedOf<GNode>;
const links = new WeakMap<World, AppLink[]>();
const linksFor = (world: World): AppLink[] => {
  let l = links.get(world);
  if (!l) links.set(world, (l = linksOf(world.spec, { rows: world.rows })));
  return l;
};
/** One edge per pair of screens, with the names of the buttons that lead there. */
function mergeEdges(list: { from: string; to: string; label: string; isNew?: boolean }[]): GEdge[] {
  const out = new Map<string, GEdge & { labels: string[] }>();
  for (const e of list) {
    const key = `${e.from}→${e.to}`;
    const hit = out.get(key);
    if (!hit) out.set(key, { ...e, labels: e.label ? [e.label] : [] });
    else if (e.label && !hit.labels.includes(e.label)) hit.labels.push(e.label);
  }
  return [...out.values()].map(({ labels, ...e }) => ({ ...e, label: labels.length > 2 ? `${labels.slice(0, 2).join(' · ')} +${labels.length - 2}` : labels.join(' · ') }));
}

const design = (route: RoutePath): To => ({ mode: 'design', sub: [], params: { screen: route } });
const RING: Record<Mark, string> = { same: 'border-line-strong', new: 'border-ok ring-2 ring-ok-line', changed: 'border-warn ring-2 ring-warn-line', removed: 'border-bad opacity-70' };

function Graph({ g, still, x = 0, y = 0 }: { g: Placed; still: number; x?: number; y?: number }) {
  return (
    <div className="absolute" style={{ left: x, top: y, width: g.width, height: g.height }}>
      <svg width={g.width} height={g.height} className="pointer-events-none absolute left-0 top-0 overflow-visible" aria-hidden>
        {g.edges.map((e) => (
          <g key={e.key}>
            <path d={e.d} fill="none" stroke={e.isNew ? 'var(--color-ok)' : 'var(--color-faint)'} strokeWidth={1.5} strokeDasharray={e.back ? '5 4' : undefined} />
            <path d={e.head} fill={e.isNew ? 'var(--color-ok)' : 'var(--color-faint)'} />
          </g>
        ))}
      </svg>
      {g.nodes.map((n) => {
        const spec = n.world.spec.routes[n.route];
        return (
          <div key={n.id} className="absolute" style={{ left: n.x, top: n.y, width: still + 12 }}>
            <div
              role="link"
              tabIndex={0}
              aria-label={`${spec?.title ?? n.route} ${n.route}: open in Design`}
              onClick={() => go(design(n.route))}
              onKeyDown={(e) => { if (e.key === 'Enter') go(design(n.route)); }}
              className={cn('block cursor-pointer rounded-md border bg-panel p-[5px] shadow-raise hover:border-blue', RING[n.mark])}
            >
              <Still world={n.world} route={n.route} width={still} className="rounded-sm" moment={n.moment} />
              <div className="flex items-center gap-1.5 px-1 pt-1.5">
                <span className="min-w-0 flex-1 truncate text-sm font-medium text-ink">{spec?.title ?? n.route}</span>
                {n.badge && <Badge tone={n.mark === 'new' ? 'ok' : n.mark === 'removed' ? 'bad' : 'warn'}>{n.badge}</Badge>}
              </div>
              <div className="flex items-center gap-1 px-1 pb-0.5 text-xs text-muted">
                {spec?.auth === 'public' ? <Globe className="size-3" aria-hidden /> : <Lock className="size-3" aria-hidden />}
                <span className="min-w-0 flex-1 truncate font-mono">{n.route}</span>
                <span className="shrink-0 text-faint">{spec?.auth === 'public' ? 'public' : 'signed in'}</span>
              </div>
            </div>
            {!!n.notes?.length && (
              <ul className="mt-1.5 flex flex-col gap-0.5 rounded-md border border-warn-line bg-warn-soft px-2 py-1 text-xs text-warn-ink">
                {n.notes.map((t) => <li key={t}>{t}</li>)}
              </ul>
            )}
          </div>
        );
      })}
      {g.edges.filter((e) => e.label).map((e) => (
        <span key={e.key} className={cn('absolute max-w-[190px] -translate-x-1/2 -translate-y-1/2 truncate rounded-full border bg-panel px-2 py-0.5 text-xs shadow-raise', e.isNew ? 'border-ok-line text-ok-ink' : 'border-line text-muted')} style={{ left: e.lx, top: e.ly }}>
          {e.label}
        </span>
      ))}
    </div>
  );
}

const stillHeight = (w: number) => Math.round((800 * w) / 1280) + 2;

/** What marks a screen in Compare, and why. */
function useScreenMarks(view: PlanView, after: World) {
  const { now, built, plan, planned, changes } = view;
  return useMemo(() => {
    const marks = new Map<RoutePath, { mark: Mark; badge?: string; notes: string[] }>();
    for (const r of allRoutes(now, after, built)) {
      const notes: string[] = [];
      for (const item of plan?.items ?? []) if (itemRoutes(planned.spec, now.spec, item).includes(r)) notes.push(item.title);
      if (!plan) for (const c of changes) if (changeRoutes(built.spec, c).includes(r)) notes.push(c.title.replace(/^Turn on: /, ''));
      const isNew = !now.spec.routes[r];
      const gone = !after.spec.routes[r] && !built.spec.routes[r];
      const changed = !isNew && !gone && (screenDiffers(now, after, r) || notes.length > 0);
      marks.set(r, isNew ? { mark: 'new', badge: built.spec.routes[r] ? 'New' : 'Planned', notes } : gone ? { mark: 'removed', badge: 'Removed', notes } : changed ? { mark: 'changed', badge: 'Changes', notes } : { mark: 'same', notes: [] });
    }
    return marks;
  }, [now, after, built, plan, planned, changes]);
}

function Sitemap({ view, show, after }: { view: PlanView; show: Show; after: World }) {
  const { now, built } = view;
  const marks = useScreenMarks(view, after);
  const g = useMemo(() => {
    const world = show === 'now' ? now : after;
    const routes = show === 'compare' ? allRoutes(now, after, built) : Object.keys(world.spec.routes);
    const pick = (r: RoutePath): World => (show !== 'compare' ? world : after.spec.routes[r] ? after : built.spec.routes[r] ? built : now);
    const nodes: GNode[] = routes.map((r) => ({ id: r, route: r, world: pick(r), mark: show === 'compare' ? marks.get(r)!.mark : 'same', badge: show === 'compare' ? marks.get(r)!.badge : undefined }));
    const was = new Set(linksFor(now).map((l) => `${l.from}→${l.to}`));
    const all = show === 'compare' ? [...linksFor(now), ...linksFor(after), ...linksFor(built)] : linksFor(world);
    const edges = mergeEdges(all.map((l) => ({ from: l.from, to: l.to, label: l.label, isNew: show === 'compare' && !was.has(`${l.from}→${l.to}`) })));
    const entry = routes.filter((r) => pick(r).spec.routes[r]?.auth === 'public');
    return place(nodes, edges, { dir: 'down', w: 212, h: stillHeight(200) + 56, main: 78, cross: 44, entry });
  }, [now, after, built, show, marks]);
  return (
    <Surface width={g.width + 48} height={g.height + 24} label="Sitemap" wheelZoom fitKey={`sitemap:${show}:${g.nodes.length}:${g.width}`} className="flex-1" overlay={<Legend show={show} text="Every screen of the app and the buttons that lead from one to the next. Click a screen to open it in Design." />}>
      <Graph g={g} still={200} x={24} y={12} />
    </Surface>
  );
}

function Legend({ show, text }: { show: Show; text: string }) {
  return (
    <div className="flex max-w-[640px] flex-wrap items-center gap-1.5 rounded-md border border-line bg-panel px-2 py-1 text-xs text-muted shadow-raise">
      <span>{text}</span>
      {show === 'compare' && <><Badge tone="ok">New</Badge><Badge tone="warn">Changes</Badge><Badge tone="bad">Removed</Badge></>}
    </div>
  );
}

// ───────────────────────────── user flow ─────────────────────────────

interface FlowDef { id: string; name: string; page?: CanvasPage }
const flowsOf = (world: World): FlowDef[] => [...Object.values(world.spec.studio.pages).filter((p) => p.links.length > 0).map((p) => ({ id: p.id, name: p.name, page: p })), { id: 'all', name: 'All links' }];

/** One lane of a flow: its screens in order and the buttons between them, as this world has them. */
function lane(world: World, flow: FlowDef, mark: (r: RoutePath) => Pick<GNode, 'mark' | 'badge' | 'notes'>, notes = 0): Placed {
  const live = linksFor(world);
  // Room under each card for what changes on it, where that is shown.
  const o = { dir: 'right' as const, w: 312, h: stillHeight(300) + 56, main: 150, cross: 56 + notes, clear: notes };
  if (!flow.page) {
    const routes = Object.keys(world.spec.routes);
    const nodes: GNode[] = routes.map((r) => ({ id: r, route: r, world, ...mark(r) }));
    return place(nodes, mergeEdges(live.map((l) => ({ from: l.from, to: l.to, label: l.label }))), { ...o, entry: routes.filter((r) => world.spec.routes[r]?.auth === 'public') });
  }
  const frames = flow.page.frames.filter((f) => world.spec.routes[f.route]);
  const byId = new Map(frames.map((f) => [f.id, f]));
  const wired = flow.page.links.filter((l) => byId.has(l.from.frame) && byId.has(l.to.frame));
  const targets = new Set(wired.map((l) => l.to.frame));
  // Walk the flow as a person would: press the button of each step and see where the app is then.
  // So a later step shows what was chosen before it (the yearly plan in the order summary).
  const app = { spec: world.spec, rows: world.rows, viewport: 'desktop' as const };
  const moments = new Map<string, Moment>();
  for (const f of frames) if (!targets.has(f.id)) moments.set(f.id, initialMoment(app, f.route, f.states[0] === 'default' ? undefined : f.states[0]));
  const edges: GEdge[] = [];
  for (let pass = 0; pass < frames.length; pass++) {
    for (const l of wired) {
      const from = byId.get(l.from.frame)!;
      const to = byId.get(l.to.frame)!;
      const m = moments.get(from.id);
      if (!m || edges.some((e) => e.from === from.id && e.to === to.id)) continue;
      let button: El | undefined;
      walk(render(app, m), (el, parents) => {
        if (button || !el.act || el.hidden || parents.some((p) => p.hidden)) return;
        const node = el.node ?? [...parents].reverse().find((p) => p.node)?.node;
        const leads = 'goto' in el.act ? el.act.goto : 'submit' in el.act ? el.act.to : undefined;
        if (l.from.node ? node === l.from.node : leads === to.route) button = el;
      });
      if (!moments.has(to.id)) {
        let next = button ? settle(app, dispatch(app, m, { click: button })) : m;
        // A step the click alone does not reach (a form that needs filling in): go there, keeping what was chosen.
        if (next.route !== to.route) next = dispatch(app, m, { goto: to.route });
        moments.set(to.id, next);
      }
      edges.push({ from: from.id, to: to.id, label: (button ? nameOf(button) : '') || live.find((x) => x.from === from.route && x.to === to.route)?.label || l.label || '' });
    }
  }
  const nodes: GNode[] = frames.map((f) => ({ id: f.id, route: f.route, world, moment: moments.get(f.id), ...mark(f.route) }));
  return place(nodes, edges, { ...o, entry: frames.filter((f) => !targets.has(f.id)).map((f) => f.id) });
}

function Flow({ view, show, after, afterLabel, flowId }: { view: PlanView; show: Show; after: World; afterLabel: string; flowId: string }) {
  const { now } = view;
  const marks = useScreenMarks(view, after);
  const LABEL = 30;
  const NOTES = show === 'compare' ? 70 : 0;
  const lanes = useMemo(() => {
    const plain = () => ({ mark: 'same' as Mark });
    const find = (w: World) => flowsOf(w).find((f) => f.id === flowId) ?? flowsOf(w)[0]!;
    const out: { label: string; g: Placed; tone: string }[] = [];
    if (show !== 'planned') out.push({ label: 'Now', tone: 'text-muted', g: lane(now, find(now), plain) });
    if (show !== 'now') out.push({ label: afterLabel, tone: 'text-accent-ink', g: lane(after, find(after), show === 'compare' ? (r) => { const m = marks.get(r); return m ? { mark: m.mark, badge: m.badge, notes: m.notes } : { mark: 'same' }; } : plain, NOTES) });
    return out;
  }, [now, after, afterLabel, show, flowId, marks, NOTES]);
  let y = 0;
  const rows = lanes.map((l) => {
    const top = y;
    y += LABEL + l.g.height + 28;
    return { ...l, top };
  });
  const width = Math.max(...lanes.map((l) => l.g.width), 400) + 48;
  return (
    <Surface width={width} height={y} label="User flow" wheelZoom fitKey={`flow:${flowId}:${show}:${width}`} className="flex-1" overlay={<Legend show={show} text={show === 'compare' ? `The same flow before and after. Steps that change are marked, with what changes.` : 'The steps of the flow, with the button that leads on.'} />}>
      {rows.map((l) => (
        <div key={l.label} className="absolute left-0" style={{ top: l.top, width }}>
          <div className={cn('pl-6 text-sm font-semibold uppercase tracking-wide', l.tone)} style={{ height: LABEL }}>{l.label}</div>
          <Graph g={l.g} still={300} x={24} y={LABEL} />
        </div>
      ))}
    </Surface>
  );
}

// ───────────────────────────── the map ─────────────────────────────

type MapTab = 'sitemap' | 'flow' | 'data' | 'board';
const TABS: { value: MapTab; label: string; icon: typeof Network }[] = [
  { value: 'sitemap', label: 'Sitemap', icon: Network },
  { value: 'flow', label: 'User flow', icon: Waypoints },
  { value: 'data', label: 'Data model', icon: Database },
  { value: 'board', label: 'Whiteboard', icon: Shapes },
];

export function MapView() {
  const view = usePlanView();
  const { here, ticket, plan, now, planned, built, hasBuilt } = view;
  const params = useRoute().params;
  const tab: MapTab = TABS.find((t) => t.value === params.map)?.value ?? 'sitemap';
  const [table, setTable] = useState<string | undefined>(undefined);
  const gate = useEditGate();
  // With a plan the second picture is the plan; without one it is the branch itself.
  const after = plan ? planned : built;
  const afterLabel = plan ? 'Planned' : 'Built';
  const hasAfter = !!plan || hasBuilt;
  const show: Show = hasAfter && (params.show === 'planned' || params.show === 'compare') ? params.show : 'now';
  const flows = useMemo(() => flowsOf(after), [after]);
  const flowId = flows.some((f) => f.id === params.flow) ? params.flow! : flows[0]!.id;
  const ws = here.ctx.workspace;

  return (
    <div className="flex min-h-0 flex-1 flex-col bg-bg">
      <div className="flex min-h-10 flex-wrap items-center gap-x-3 gap-y-1.5 border-b border-line bg-panel px-3 py-1.5">
        <Segmented size="sm" aria-label="Map" value={tab} onChange={(v: MapTab) => setParams({ map: v === 'sitemap' ? undefined : v })} options={TABS} />
        {tab === 'flow' && <Select size="sm" aria-label="Flow" value={flowId} onChange={(v) => setParams({ flow: v })} options={flows.map((f) => ({ value: f.id, label: f.name }))} className="w-44" />}
        <span className="min-w-0 flex-1 truncate text-xs text-muted">
          {ws.kind === 'base' ? `The app on ${ws.branch}` : <>The app of <span className="font-mono">{ws.branch}</span>{ticket ? ` · ${ticket.key}` : ''}</>}
        </span>
        {tab !== 'board' && (
          hasAfter ? (
            <Segmented size="sm" aria-label="Which version" value={show} onChange={(v: Show) => setParams({ show: v })} options={[{ value: 'now', label: 'Now' }, { value: 'planned', label: afterLabel }, { value: 'compare', label: 'Compare' }]} />
          ) : <span className="text-xs text-muted">{ws.kind === 'base' ? 'Nothing is planned or built here: this is main.' : 'Nothing is planned or built on this branch yet.'}</span>
        )}
      </div>
      {tab === 'sitemap' && <Sitemap view={view} show={show} after={after} />}
      {tab === 'flow' && <Flow view={view} show={show} after={after} afterLabel={afterLabel} flowId={flowId} />}
      {tab === 'data' && <DataDiagram now={now.spec.data} planned={after.spec.data} show={show} afterLabel={afterLabel} wheelZoom onTable={ticket && ws.kind !== 'base' ? (name) => gate(() => setTable(name)) : undefined} className="flex-1" />}
      {tab === 'board' && <Whiteboard />}
      {table !== undefined && <TableDialog table={table || undefined} onClose={() => setTable(undefined)} />}
    </div>
  );
}
