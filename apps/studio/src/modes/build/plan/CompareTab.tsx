/**
 * Build · Compare: Now · Planned · Built for the screens this work affects, with numbered
 * differences, the drift between plan and reality, and the data and API differences as text.
 */
import { useMemo, useState } from 'react';
import { Bot, CircleCheck, GitCompareArrows, Hammer, Monitor, Plus, Smartphone, Tablet, Trash2 } from 'lucide-react';
import { drift, itemStatus } from '@/model/plan';
import { deepEqual } from '@/model/spec';
import type { ApiSpec, AppSpec, Change, PlanItem, RoutePath, StateId, Viewport } from '@/model/types';
import { setParams, useRoute } from '@/shell/router';
import type { World } from '@/shell/world';
import { statesFor } from '@/sim/app';
import { migrationsBetween } from '@/sim/backend';
import { Badge, Banner, Button, EmptyState, Segmented, Select, cn } from '@/ui';
import { itemFromChange } from './planEdit';
import { ScreenLink } from './PlanTab';
import { NumberDot, Section, StatusMark, Still, StillGap, allRoutes, askAgent, changeRoutes, itemRoutes, markerNodes, plural, screenDiffers, usePlanEdit, usePlanView, useWidth } from './shared';
import type { PlanView, StillMark } from './shared';

/** The widest a still is drawn, per size. Narrower when the column is. */
const WIDTHS: Record<Viewport, number> = { phone: 170, tablet: 250, desktop: 360 };

interface Callout {
  n: number;
  text: string;
  /** Where it comes from, in words. */
  from: string;
  item?: PlanItem;
  change?: Change;
  effects: { path: (string | number)[] }[];
}

function calloutsFor(view: PlanView, route: RoutePath): Callout[] {
  const { plan, planned, now, built, changes } = view;
  const out: Callout[] = [];
  for (const item of plan?.items ?? []) {
    if (!itemRoutes(planned.spec, now.spec, item).includes(route)) continue;
    out.push({ n: out.length + 1, text: item.title, from: 'Plan item', item, effects: item.effects });
  }
  const extra = plan ? drift(plan, built.spec, changes).extra : changes.filter((c) => c.layer === 'screen' || c.layer === 'tokens' || c.layer === 'route');
  for (const change of extra) {
    if (!changeRoutes(built.spec, change).includes(route)) continue;
    out.push({ n: out.length + 1, text: change.title.replace(/^Turn on: /, ''), from: plan ? 'Built, not in the plan' : 'Change on this branch', change, effects: [change] });
  }
  return out;
}

function ScreenRow({ view, route, viewport, room }: { view: PlanView; route: RoutePath; viewport: Viewport; room: number }) {
  const { plan, now, planned, built, hasBuilt } = view;
  const [state, setState] = useState<StateId>('default');
  const cols = plan ? 3 : 2;
  // Stills in one row; the list of differences beside them when there is room, else under them.
  const beside = room >= 980;
  const width = Math.max(120, Math.min(WIDTHS[viewport], Math.floor((room - (beside ? 280 : 0) - cols * 18) / cols)));
  const states = useMemo(() => [...new Set([...statesFor(now.spec, route), ...statesFor(planned.spec, route), ...statesFor(built.spec, route)])], [now, planned, built, route]);
  const callouts = useMemo(() => calloutsFor(view, route), [view, route]);
  const marks = (world: World, which: 'planned' | 'built'): StillMark[] =>
    callouts
      .filter((c) => (which === 'planned' ? !!c.item : c.change || (c.item && itemStatus(c.item, built.spec) !== 'not-built')))
      .map((c) => ({ n: c.n, nodes: markerNodes(world, route, state, viewport, c.effects), tone: c.change && plan ? 'warn' as const : 'accent' as const }))
      .filter((m) => m.nodes.length);
  const st = state === 'default' ? undefined : state;
  const title = (built.spec.routes[route] ?? planned.spec.routes[route] ?? now.spec.routes[route])?.title ?? route;
  const col = 'flex flex-col gap-1';
  const cap = 'flex items-center gap-1.5 text-2xs font-semibold uppercase tracking-wide';
  return (
    <div className="border-t border-line p-3 first:border-t-0" role="group" aria-label={`Screen ${route}`}>
      <div className="mb-2 flex flex-wrap items-center gap-2">
        <span className="text-sm font-semibold text-ink">{title}</span>
        <ScreenLink route={route} />
        {!now.spec.routes[route] && <Badge tone="ok">New page</Badge>}
        <span className="flex-1" />
        {states.length > 1 && (
          <Select size="sm" variant="ghost" aria-label={`State of ${route}`} value={state} onChange={setState} options={states.map((s) => ({ value: s, label: (built.spec.studio.states[s] ?? planned.spec.studio.states[s] ?? now.spec.studio.states[s])?.name ?? s }))} />
        )}
      </div>
      <div className={cn('flex items-start gap-x-4 gap-y-3', !beside && 'flex-wrap')}>
        <div className={col}>
          <div className={cn(cap, 'text-muted')}>Now</div>
          {now.spec.routes[route] ? <Still world={now} route={route} state={st} viewport={viewport} width={width} label={`${route} now`} /> : <StillGap viewport={viewport} width={width}>Not in the app today</StillGap>}
        </div>
        {plan && (
          <div className={col}>
            <div className={cn(cap, 'text-accent-ink')}>Planned</div>
            {planned.spec.routes[route] ? <Still world={planned} route={route} state={st} viewport={viewport} width={width} marks={marks(planned, 'planned')} label={`${route} planned`} /> : <StillGap viewport={viewport} width={width}>The plan removes this page</StillGap>}
          </div>
        )}
        <div className={col}>
          <div className={cn(cap, 'text-ok-ink')}>Built</div>
          {!hasBuilt ? <StillGap viewport={viewport} width={width}><span className="font-medium text-ink">Not built yet</span><br />This branch has not changed the app.</StillGap>
            : built.spec.routes[route] ? <Still world={built} route={route} state={st} viewport={viewport} width={width} marks={marks(built, 'built')} label={`${route} built`} />
            : <StillGap viewport={viewport} width={width}>Not built yet</StillGap>}
        </div>
        <ol className={cn('flex flex-col gap-1.5', beside ? 'min-w-[220px] flex-1 pt-5' : 'w-full')} aria-label={`Differences on ${route}`}>
          {!callouts.length && <li className="text-xs text-muted">This screen looks different because of a data or API change below.</li>}
          {callouts.map((c) => (
            <li key={c.n} className="flex items-start gap-2 text-xs">
              <NumberDot n={c.n} tone={c.change && plan ? 'warn' : 'accent'} />
              <span className="min-w-0 flex-1">
                <span className="text-sm text-ink">{c.text}</span>
                <span className="mt-0.5 flex flex-wrap items-center gap-1.5 text-muted">
                  {c.from}
                  {c.item && <StatusMark status={itemStatus(c.item, built.spec)} />}
                  {c.change && plan && <Badge tone="warn">Not planned</Badge>}
                </span>
              </span>
            </li>
          ))}
        </ol>
      </div>
      {!plan && <p className="mt-2 text-xs text-muted">No Planned column: this work has no plan to compare against.</p>}
    </div>
  );
}

// ───────────────────────────── data and API as text ─────────────────────────────

interface TextDiff { key: string; kind: 'Data' | 'API'; text: string; planned?: string; built?: string }

function apiDiffs(a: AppSpec, b: AppSpec): Map<string, { text: string; sig: string }> {
  const out = new Map<string, { text: string; sig: string }>();
  const show = (v: unknown) => (Array.isArray(v) ? v.join(', ') || 'nothing' : typeof v === 'object' ? JSON.stringify(v) : String(v));
  for (const id of new Set([...Object.keys(a.api), ...Object.keys(b.api)])) {
    const was = a.api[id];
    const is = b.api[id];
    if (deepEqual(was, is)) continue;
    if (!was && is) out.set(id, { text: `New endpoint ${id}: ${is.summary}`, sig: JSON.stringify(is) });
    else if (was && !is) out.set(id, { text: `${id} is removed`, sig: 'removed' });
    else if (was && is) {
      const keys = (['summary', 'auth', 'reads', 'writes', 'usedBy', 'flags'] as (keyof ApiSpec)[]).filter((k) => !deepEqual(was[k], is[k]));
      out.set(id, { text: `${id}: ${keys.map((k) => `${k === 'usedBy' ? 'used by' : k} ${show(was[k])} → ${show(is[k])}`).join('; ')}`, sig: JSON.stringify(is) });
    }
  }
  return out;
}

function textDiffs(view: PlanView): TextDiff[] {
  const { now, planned, built, plan } = view;
  const out = new Map<string, TextDiff>();
  const put = (key: string, kind: TextDiff['kind'], text: string, side: 'planned' | 'built', sig: string) => {
    const row = out.get(key) ?? { key, kind, text };
    out.set(key, { ...row, [side]: sig });
  };
  if (plan) {
    for (const m of migrationsBetween(now.spec.data, planned.spec.data)) put(`data:${m.id}`, 'Data', m.title, 'planned', m.sql.join('\n'));
    for (const [id, d] of apiDiffs(now.spec, planned.spec)) put(`api:${id}`, 'API', d.text, 'planned', d.sig);
  }
  for (const m of migrationsBetween(now.spec.data, built.spec.data)) put(`data:${m.id}`, 'Data', m.title, 'built', m.sql.join('\n'));
  for (const [id, d] of apiDiffs(now.spec, built.spec)) put(`api:${id}`, 'API', d.text, 'built', d.sig);
  return [...out.values()];
}

// ───────────────────────────── the tab ─────────────────────────────

export function CompareTab() {
  const view = usePlanView();
  const { here, ticket, plan, now, planned, built, changes, hasBuilt, started } = view;
  const { saveItems } = usePlanEdit();
  const params = useRoute().params;
  const viewport: Viewport = params.size === 'phone' || params.size === 'tablet' ? params.size : 'desktop';
  const [box, room] = useWidth<HTMLDivElement>();

  const routes = useMemo(() => {
    // The screens the plan names, and every screen that looks different in Planned or Built, in any of its states.
    const named = new Set<RoutePath>();
    for (const item of plan?.items ?? []) if ((item.layer === 'screen' || item.layer === 'route') && item.target.startsWith('/')) named.add(item.target);
    const differs = (r: RoutePath) => [undefined, ...statesFor(built.spec, r).filter((s) => s !== 'default')].some((s) => screenDiffers(now, planned, r, s) || screenDiffers(now, built, r, s));
    return allRoutes(now, planned, built).filter((r) => named.has(r) || differs(r));
  }, [plan, now, planned, built]);
  const gap = useMemo(() => drift(plan, built.spec, changes), [plan, built, changes]);
  const diffs = useMemo(() => textDiffs(view), [view]);

  if (!started) {
    return <div className="flex min-h-0 flex-1 flex-col overflow-y-auto bg-bg"><EmptyState icon={GitCompareArrows} title="Nothing to compare yet" text={ticket ? `Work on ${ticket.key} has not started, so there is no plan and nothing built. Now · Planned · Built appears here once it has a branch.` : 'This is the app as it is on main. Open a ticket or a branch to see what it changes.'} /></div>;
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-y-auto bg-bg">
      <div ref={box} className="mx-auto flex w-full max-w-[1320px] flex-col gap-3 p-3">
        <Section
          title="Screens"
          meta={<><b className="font-medium text-ink">Now</b> is main where this branch started. {plan ? <><b className="font-medium text-ink">Planned</b> is Now with the plan applied. </> : null}<b className="font-medium text-ink">Built</b> is this branch.</>}
          actions={
            <Segmented size="sm" aria-label="Screen size" value={viewport} onChange={(v: Viewport) => setParams({ size: v === 'desktop' ? undefined : v })} options={[{ value: 'phone', label: 'Phone', icon: Smartphone }, { value: 'tablet', label: 'Tablet', icon: Tablet }, { value: 'desktop', label: 'Desktop', icon: Monitor }]} />
          }
        >
          {!routes.length && <p className="p-3 text-sm text-muted">No screen looks different: {hasBuilt || plan ? 'this work changes things that are not on a screen yet.' : 'this branch is the same as main so far.'}</p>}
          {room > 0 && routes.map((r) => <ScreenRow key={r} view={view} route={r} viewport={viewport} room={room - 50} />)}
        </Section>

        {plan && (
          <Section title="Drift" meta="Where the plan and what is built differ. Computed from the branch, nothing is typed in.">
            <div className={cn('grid', room >= 900 ? 'grid-cols-2' : 'grid-cols-1')}>
              <div className={cn('border-line p-3', room >= 900 ? 'border-r' : 'border-b')} role="group" aria-label="Planned, not built yet">
                <h4 className="mb-2 flex items-center gap-2 text-xs font-semibold text-ink">Planned, not built yet <Badge tone={gap.missing.length ? 'warn' : 'ok'}>{gap.missing.length}</Badge></h4>
                {!gap.missing.length && <p className="flex items-center gap-1.5 text-xs text-ok-ink"><CircleCheck className="size-3.5" aria-hidden />Every planned item is built.</p>}
                <ul className="flex flex-col gap-2">
                  {gap.missing.map((item) => (
                    <li key={item.id} className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-2 gap-y-0.5 text-sm">
                      {item.target
                        ? <span className="min-w-0 truncate font-mono text-xs text-muted" title={item.target}>{item.target}</span>
                        : <span className="min-w-0 text-ink">{item.title}</span>}
                      <span className="flex shrink-0 items-center gap-1.5">
                        <StatusMark status={itemStatus(item, built.spec)} />
                        <Button size="sm" icon={Hammer} aria-label={`Ask the agent to build "${item.title}"`} onClick={() => void askAgent(here, `Build the planned item "${item.title}"`)}>Ask the agent to build it</Button>
                      </span>
                      {item.target && <span className="col-span-2 min-w-0 text-ink">{item.title}</span>}
                    </li>
                  ))}
                </ul>
              </div>
              <div className="p-3" role="group" aria-label="Built, not in the plan">
                <h4 className="mb-2 flex items-center gap-2 text-xs font-semibold text-ink">Built, not in the plan <Badge tone={gap.extra.length ? 'warn' : 'ok'}>{gap.extra.length}</Badge></h4>
                {!gap.extra.length && <p className="flex items-center gap-1.5 text-xs text-ok-ink"><CircleCheck className="size-3.5" aria-hidden />Nothing was built beyond the plan.</p>}
                <ul className="flex flex-col gap-2.5">
                  {gap.extra.map((c) => (
                    <li key={c.id} className="flex flex-col gap-1 text-sm">
                      <span className="min-w-0 truncate font-mono text-xs text-muted" title={c.files[0]?.file ?? c.path.join('/')}>{c.files[0]?.file ?? c.path.join('/')}</span>
                      <span className="text-ink">{c.title.replace(/^Turn on: /, '')}</span>
                      <span className="flex flex-wrap items-center gap-1.5 pt-0.5">
                        <Button size="sm" icon={Plus} aria-label={`Add "${c.title.replace(/^Turn on: /, '')}" to the plan`} onClick={() => void saveItems([...plan.items, itemFromChange(built.spec, c)])}>Add to the plan</Button>
                        <Button size="sm" icon={Trash2} aria-label={`Ask the agent to remove "${c.title.replace(/^Turn on: /, '')}"`} onClick={() => void askAgent(here, `Remove what was built beyond the plan: "${c.title.replace(/^Turn on: /, '')}"${c.files[0] ? ` (${c.files[0].file})` : ''}. It is not in the change plan.`)}>Ask the agent to remove it</Button>
                      </span>
                    </li>
                  ))}
                </ul>
              </div>
            </div>
          </Section>
        )}

        <Section title="Data and API" meta="Against the app of today">
          {!diffs.length && <p className="p-3 text-sm text-muted">No table and no endpoint is added or changed.</p>}
          {!!diffs.length && (
            <table className="w-full text-left text-xs">
              <thead>
                <tr className="border-b border-line text-2xs uppercase tracking-wide text-muted">
                  <th className="w-14 px-3 py-1.5 font-semibold" />
                  <th className="px-1 py-1.5 font-semibold">Compared with Now</th>
                  {plan && <th className="w-32 px-2 py-1.5 font-semibold">Planned</th>}
                  <th className="w-36 px-2 py-1.5 font-semibold">Built</th>
                </tr>
              </thead>
              <tbody>
                {diffs.map((d) => (
                  <tr key={d.key} className="border-b border-line align-top last:border-b-0">
                    <td className="px-3 py-1.5 text-muted">{d.kind}</td>
                    <td className="px-1 py-1.5 text-sm text-ink">{d.text}</td>
                    {plan && <td className="px-2 py-1.5">{d.planned !== undefined ? <Badge tone="blue">Planned</Badge> : <Badge tone="warn">Not in the plan</Badge>}</td>}
                    <td className="px-2 py-1.5">{d.built === undefined ? <Badge>Not built yet</Badge> : d.planned !== undefined && d.planned !== d.built ? <Badge tone="warn">Built differently</Badge> : <Badge tone="ok" icon={CircleCheck}>Built</Badge>}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </Section>
        {!plan && ticket && <Banner tone="info" icon={Bot}>{ticket.key} has no plan, so this compares main with the branch only. Start one on the Plan tab to see Planned and drift.</Banner>}
      </div>
    </div>
  );
}
