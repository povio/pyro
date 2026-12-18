/**
 * The preview: the app of this workspace, live. Before is base where this branch last met it,
 * After is this workspace, Split shows both at the same scroll. Every frame is <AppFrame>.
 */
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { RefObject } from 'react';
import { ChevronDown, Monitor, PanelBottom, PanelRightClose, RotateCcw, Smartphone } from 'lucide-react';
import { routesTouched } from '@/model/actions';
import { workspaceChanges } from '@/model/git';
import { planOf } from '@/model/plan';
import { VIEWPORTS } from '@/model/types';
import type { RoutePath, StateId } from '@/model/types';
import { runsFor } from '@/model/workspace';
import { useHere } from '@/shell/here';
import { setParams } from '@/shell/router';
import { useWorld } from '@/shell/world';
import type { World } from '@/shell/world';
import { statesFor } from '@/sim/app';
import { AppFrame } from '@/sim/app/view';
import type { AppFrameHandle } from '@/sim/app/view';
import { setUi, useUi } from '@/store';
import { Button, IconButton, Menu, Segmented, cn } from '@/ui';
import type { MenuItem } from '@/ui';
import { detailsOf } from './lib';

type View = 'before' | 'after' | 'split';
type Size = 'phone' | 'desktop';

function useBox(ref: RefObject<HTMLElement | null>): { w: number; h: number } {
  const [box, setBox] = useState({ w: 0, h: 0 });
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => setBox((b) => (b.w === el.clientWidth && b.h === el.clientHeight ? b : { w: el.clientWidth, h: el.clientHeight }));
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [ref]);
  return box;
}

const PAD = 16;
const GAP = 14;
const LABEL = 24;

function Shot({ label, hint, world, route, state, size, scale, handle, onRoute }: { label: string; hint: string; world: World; route: RoutePath; /** Undefined = the screen as it first opens. */ state?: StateId; size: Size; scale: number; handle: RefObject<AppFrameHandle | null>; onRoute?: (route: RoutePath) => void }) {
  const { width, height } = VIEWPORTS[size];
  const exists = !!world.spec.routes[route];
  return (
    <figure className="m-0 flex flex-col" style={{ width: Math.round(width * scale) }}>
      <figcaption className="flex items-center gap-1.5 text-xs" style={{ height: LABEL }}>
        <span className="font-semibold text-ink">{label}</span>
        <span className="min-w-0 flex-1 truncate text-faint">{hint}</span>
      </figcaption>
      <div className="overflow-hidden rounded-md border border-line-strong bg-panel shadow-raise" style={{ width: Math.round(width * scale), height: Math.round(height * scale) }}>
        {exists ? (
          <AppFrame ref={handle} spec={world.spec} rows={world.rows} route={route} state={state} viewport={size} interactive scale={scale} onMoment={onRoute ? (m) => onRoute(m.route) : undefined} />
        ) : (
          <div className="flex h-full items-center justify-center px-4 text-center text-xs text-muted">This screen does not exist {label === 'Before' ? 'before this branch' : 'on this branch'}.</div>
        )}
      </div>
    </figure>
  );
}

export function Preview({ onCollapse }: { onCollapse: () => void }) {
  const { project, ctx, me, route } = useHere();
  const built = useWorld('built');
  const now = useWorld('now');
  const ws = ctx.workspace;
  const isBase = ws.kind === 'base';
  const storedView = useUi<View>('build.view', 'after');
  const view: View = isBase ? 'after' : storedView;
  const size = useUi<Size>('build.viewport', 'desktop');
  const details = detailsOf(route.params);

  const changed = useMemo(() => (isBase ? [] : routesTouched(ctx.spec, workspaceChanges(project, ws), planOf(ctx.spec, ctx.ticket?.key))), [isBase, project, ws, ctx.spec, ctx.ticket?.key]);
  const all = useMemo(() => [...new Set([...Object.keys(ctx.spec.routes), ...Object.keys(ctx.now.routes)])], [ctx.spec.routes, ctx.now.routes]);
  const screen: RoutePath = route.params.screen && all.includes(route.params.screen) ? route.params.screen : (changed[0] ?? (all.includes('/pricing') ? '/pricing' : all[0]!));
  const title = (r: RoutePath) => ctx.spec.routes[r]?.title ?? ctx.now.routes[r]?.title ?? r;

  // The situation the screen is shown in ("No plans", "Server error"): the states this branch, or main, offers for it.
  const states = useMemo(() => [...new Set([...statesFor(ctx.spec, screen), ...statesFor(ctx.now, screen)])], [ctx.spec, ctx.now, screen]);
  const stateDef = (id: StateId) => ctx.spec.studio.states[id] ?? ctx.now.studio.states[id];
  const state: StateId = route.params.state && states.includes(route.params.state) ? route.params.state : 'default';
  const shown = state === 'default' ? undefined : state;

  // Where the running app is, after clicking around in it.
  const [at, setAt] = useState<RoutePath>(screen);
  useEffect(() => setAt(screen), [screen, ws.id]);

  const stage = useRef<HTMLDivElement>(null);
  const box = useBox(stage);
  const { width: vw, height: vh } = VIEWPORTS[size];
  const availW = Math.max(40, box.w - PAD * 2);
  const availH = Math.max(40, box.h - PAD * 2);
  const one = Math.min(1, availW / vw, (availH - LABEL) / vh);
  const side = Math.min(1, (availW - GAP) / 2 / vw, (availH - LABEL) / vh);
  const stacked = Math.min(1, availW / vw, ((availH - GAP) / 2 - LABEL) / vh);
  const split = view === 'split';
  const stack = split && stacked > side;
  const scale = split ? Math.max(side, stacked) : one;

  const before = useRef<AppFrameHandle>(null);
  const after = useRef<AppFrameHandle>(null);
  // Split: scrolling one side scrolls the other.
  useEffect(() => {
    if (!split) return;
    const a = before.current?.el?.firstElementChild as HTMLElement | null | undefined;
    const b = after.current?.el?.firstElementChild as HTMLElement | null | undefined;
    if (!a || !b) return;
    let lock = false;
    const link = (from: HTMLElement, to: HTMLElement) => () => {
      if (lock) return;
      lock = true;
      to.scrollTop = from.scrollTop;
      requestAnimationFrame(() => { lock = false; });
    };
    const ab = link(a, b);
    const ba = link(b, a);
    a.addEventListener('scroll', ab);
    b.addEventListener('scroll', ba);
    return () => {
      a.removeEventListener('scroll', ab);
      b.removeEventListener('scroll', ba);
    };
  }, [split, size, screen, shown, built.spec, now.spec, box.w > 0]);

  const local = runsFor(ws, me) === 'local';
  const pr = ws.pr !== undefined ? project.prs[ws.pr] : undefined;
  const previewEnv = pr?.preview ? project.envs[pr.preview] : undefined;
  const address = local && ws.status === 'active' && ws.devPort ? `localhost:${ws.devPort}` : previewEnv && pr?.state === 'open' ? previewEnv.url.replace(/^https?:\/\//, '') : null;

  // Another screen starts as it first opens: a state belongs to the screen it was picked on.
  const item = (r: RoutePath): MenuItem => ({ id: r, label: title(r), hint: r, checked: r === screen, onSelect: () => setParams({ screen: r, state: undefined }) });
  const stateItems: MenuItem[] = states.map((id) => ({ id, label: stateDef(id)?.name ?? id, hint: stateDef(id)?.description, checked: id === state, onSelect: () => setParams({ state: id === 'default' ? undefined : id }) }));
  const rest = all.filter((r) => !changed.includes(r));
  const screens: MenuItem[] = changed.length ? [{ type: 'section', label: 'Changed on this branch' }, ...changed.map(item), ...(rest.length ? [{ type: 'section', label: 'Other screens' } as MenuItem, ...rest.map(item)] : [])] : rest.map(item);
  const base = project.baseBranch;
  const forkAt = project.branches[ws.branch]?.forkPoint;

  return (
    <section aria-label="Preview" className="flex min-h-0 min-w-0 flex-1 flex-col bg-panel">
      <div className="flex h-10 shrink-0 items-center gap-2 border-b border-line pl-3 pr-1.5">
        <h2 className="text-sm font-semibold">Preview</h2>
        <span className={cn('min-w-0 flex-1 truncate font-mono text-xs', address ? 'text-muted' : 'text-faint')} title="The address of the running app">{address ? `${address}${at}` : 'not running'}</span>
        <Button size="sm" variant="ghost" icon={PanelBottom} pressed={!!details} onClick={() => setParams({ details: details ? undefined : 'changes' })}>Details</Button>
        <IconButton label="Hide the preview" icon={PanelRightClose} variant="ghost" size="sm" onClick={onCollapse} />
      </div>
      <div className="flex h-10 shrink-0 items-center gap-2 overflow-hidden border-b border-line px-2">
        {!isBase && <Segmented size="sm" aria-label="Before or after" value={view} onChange={(v: View) => setUi('build.view', v)} options={[{ value: 'before', label: 'Before' }, { value: 'after', label: 'After' }, { value: 'split', label: 'Split' }]} />}
        <Segmented size="sm" aria-label="Size" value={size} onChange={(v: Size) => setUi('build.viewport', v)} options={[{ value: 'phone', icon: Smartphone, ariaLabel: 'Phone' }, { value: 'desktop', icon: Monitor, ariaLabel: 'Desktop' }]} />
        <Menu aria-label="Screen" items={screens} trigger={<Button size="sm" variant="ghost" iconRight={ChevronDown} aria-label={`Screen: ${title(screen)}`} className="min-w-0 shrink"><span className="truncate">{title(screen)}</span></Button>} />
        {states.length > 1 && (
          <Menu
            aria-label="State"
            items={stateItems}
            trigger={
              <Button size="sm" variant="ghost" iconRight={ChevronDown} aria-label={`State: ${stateDef(state)?.name ?? state}`} className="min-w-0 shrink">
                {shown && <span className="size-2 shrink-0 rounded-full" style={{ backgroundColor: stateDef(state)?.color }} aria-hidden />}
                <span className={cn('truncate', !shown && 'text-muted')}>{stateDef(state)?.name ?? state}</span>
              </Button>
            }
          />
        )}
        <span className="flex-1" />
        <IconButton label="Reset the preview" icon={RotateCcw} variant="ghost" size="sm" onClick={() => { before.current?.reset(); after.current?.reset(); }} />
      </div>
      <div ref={stage} className="relative min-h-0 flex-1 overflow-hidden bg-canvas">
        {box.w > 0 && (
          <div className={cn('absolute inset-0 flex', stack ? 'flex-col items-center justify-start' : 'flex-row items-start justify-center')} style={{ padding: PAD, gap: GAP }}>
            {(view === 'before' || split) && <Shot key="before" label="Before" hint={`${base} at ${forkAt ?? ''}`} world={now} route={screen} state={shown} size={size} scale={scale} handle={before} onRoute={view === 'before' ? setAt : undefined} />}
            {(view === 'after' || split) && <Shot key="after" label={isBase ? base : 'After'} hint={isBase ? 'read-only' : `${ws.branch}${local && ws.working.length ? ' with unsaved changes' : ''}`} world={built} route={screen} state={shown} size={size} scale={scale} handle={after} onRoute={setAt} />}
          </div>
        )}
      </div>
      {built.borrowed && !local && view !== 'before' && <div className="shrink-0 border-t border-line px-3 py-1 text-2xs text-faint">Shown with sample data: this branch has no running app of its own.</div>}
    </section>
  );
}
