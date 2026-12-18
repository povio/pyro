/**
 * The left pane: this branch's plans with their latest result here, its drafts, and its runs.
 */
import { useMemo, useState } from 'react';
import { Plus, Sparkles } from 'lucide-react';
import { draftTestsFromCriteria } from '@/model/actions';
import { VIEWPORTS } from '@/model/types';
import type { Json, TestPlan, TestRun } from '@/model/types';
import { routesOf } from '@/sim/run';
import * as actions from '@/store/actions';
import { Badge, Banner, Button, Dialog, EmptyState, Field, Input, ScrollArea, SearchInput, Segmented, Select, Tabs, cn, toast } from '@/ui';
import { StatusIcon } from './bits';
import { ago, byOf, countsOf, markOf, newPlan, plural, short, targetName } from './data';
import type { Model, Tab } from './model';

type Filter = 'all' | 'failing' | 'changed';

function PlanRow({ m, plan }: { m: Model; plan: TestPlan }) {
  const { ctx, project } = m.here;
  const o = m.outcomes.get(plan.id);
  const status = o?.status ?? 'none';
  const mark = markOf(ctx, plan);
  const base = ctx.workspace.kind === 'base';
  const screens = routesOf(plan).map((r) => ctx.spec.routes[r]?.title ?? r);
  const failedAt = o?.result?.failedAt;
  const selected = m.plan?.id === plan.id;
  const alsoOnBase = !base && m.onBase.has(plan.id) && (status === 'fail' || status === 'none');
  const badges = status === 'fail' || !!o?.stale || !!plan.flaky || !!mark || alsoOnBase;
  return (
    <button
      type="button"
      onClick={() => m.openPlan(plan.id)}
      aria-current={selected ? 'true' : undefined}
      className={cn('flex w-full gap-2 rounded-sm px-2 py-1.5 text-left focus-ring-inset', selected ? 'bg-blue-soft' : 'hover:bg-hover')}
    >
      <span className="mt-px flex h-[18px] items-center">
        <StatusIcon status={status} stale={!!o?.stale} />
      </span>
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className={cn('truncate font-medium', o?.stale && 'text-muted')}>{plan.title}</span>
        <span className="truncate text-xs text-muted">
          {plural(plan.steps.length, 'step')}
          {screens.length ? ` · ${screens.join(', ')}` : ''}
        </span>
        {badges && (
          <span className="mt-0.5 flex flex-wrap gap-1">
            {status === 'fail' && failedAt !== undefined && <Badge tone={o?.stale ? 'neutral' : 'bad'}>fails at step {failedAt + 1}</Badge>}
            {o?.stale && <Badge tone="neutral" title={o.stale.text}>stale</Badge>}
            {alsoOnBase && <Badge tone="neutral">{status === 'fail' ? 'also failing' : 'failing'} on {project.baseBranch}</Badge>}
            {mark === 'new' && <Badge tone="blue">new on this branch</Badge>}
            {mark === 'changed' && <Badge tone="violet">changed on this branch</Badge>}
            {plan.flaky && <Badge tone="warn">flaky</Badge>}
          </span>
        )}
      </span>
    </button>
  );
}

function RunRow({ m, run }: { m: Model; run: TestRun }) {
  const { project } = m.here;
  const c = countsOf(run);
  const stale = m.stale(run);
  const open = m.lens?.id === run.id;
  return (
    <button
      type="button"
      onClick={() => m.openRun(open ? undefined : run.id)}
      aria-current={open ? 'true' : undefined}
      className={cn('flex w-full gap-2 rounded-sm px-2 py-1.5 text-left focus-ring-inset', open ? 'bg-blue-soft' : 'hover:bg-hover')}
    >
      <span className="mt-px flex h-[18px] items-center">
        <StatusIcon status={run.status === 'running' ? 'running' : run.status} stale={!!stale} />
      </span>
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="flex items-baseline gap-2">
          <span className={cn('truncate font-medium', stale && 'text-muted')}>
            {run.status === 'running' ? `Running ${c.done} of ${c.total}` : `${c.pass} passed${c.fail ? `, ${c.fail} failed` : ''}`}
          </span>
          <span className="ml-auto shrink-0 text-xs text-muted">{ago(run.startedAt)}</span>
        </span>
        <span className="truncate text-xs text-muted">
          <span className="font-mono text-[11.5px]">{short(run.commit)}</span>
          {run.dirty ? ' with unsaved changes' : ''} · {targetName(project, run.target)} · {run.viewports.map((v) => VIEWPORTS[v].label).join(', ')}
        </span>
        <span className="flex flex-wrap items-center gap-1 text-xs text-muted">
          <span>by {byOf(project, run)}</span>
          {stale && <Badge tone="neutral" title={stale.text}>stale: {stale.why === 'moved' ? 'the branch moved' : stale.why === 'unsaved' ? 'unsaved changes since' : 'a change was undone'}</Badge>}
          {m.runs[0]?.id === run.id && <Badge tone="blue">latest</Badge>}
        </span>
      </span>
    </button>
  );
}

function NewPlanDialog({ m, open, onClose }: { m: Model; open: boolean; onClose: () => void }) {
  const { ctx } = m.here;
  const routes = Object.entries(ctx.spec.routes);
  const [title, setTitle] = useState('');
  const [route, setRoute] = useState(routes[0]?.[0] ?? '/');
  const create = async () => {
    if (!title.trim()) return;
    const plan = newPlan(ctx.spec, title, route);
    onClose();
    setTitle('');
    if (await m.edit({ path: ['tests', plan.id], value: plan as unknown as Json }, { label: `Test ${plan.title}` })) m.openPlan(plan.id, 'plans');
  };
  return (
    <Dialog
      open={open}
      onClose={onClose}
      size="sm"
      title="New test"
      description={`It is added to ${ctx.workspace.branch} as an unsaved change.`}
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>Cancel</Button>
          <Button variant="primary" disabled={!title.trim()} onClick={create}>Create test</Button>
        </>
      }
    >
      <div className="flex flex-col gap-3">
        <Field label="What it checks">
          <Input value={title} onValueChange={setTitle} placeholder="Billing shows the current plan" data-autofocus onKeyDown={(e) => e.key === 'Enter' && create()} />
        </Field>
        <Field label="It starts on" hint="The first step opens this screen. Add the rest after.">
          <Select value={route} onChange={setRoute} options={routes.map(([path, r]) => ({ value: path, label: r.title, hint: path }))} />
        </Field>
      </div>
    </Dialog>
  );
}

export function Plans({ m, creating, onCreating: setCreating }: { m: Model; /** The New test dialog is open (the mode owns it, so Cmd K can open it too). */ creating: boolean; onCreating: (open: boolean) => void }) {
  const { here, plans, drafts, runs, tab } = m;
  const { ctx, project, projectId, wsId } = here;
  const [filter, setFilter] = useState<Filter>('all');
  const [query, setQuery] = useState('');

  const failing = useMemo(() => plans.filter((p) => m.outcomes.get(p.id)?.status === 'fail'), [plans, m.outcomes]);
  const changed = useMemo(() => plans.filter((p) => markOf(ctx, p)), [plans, ctx]);
  const shown = useMemo(() => {
    const q = query.trim().toLowerCase();
    const from = filter === 'failing' ? failing : filter === 'changed' ? changed : plans;
    return q ? from.filter((p) => p.title.toLowerCase().includes(q) || p.id.includes(q) || p.steps.some((s) => s.text.toLowerCase().includes(q))) : from;
  }, [plans, failing, changed, filter, query]);

  const draft = async () => {
    const res = actions.draftTests(projectId, wsId);
    if (res.ok) {
      if (!res.added.length) return void toast('Every acceptance criterion already has a test.');
      toast(`Drafted ${plural(res.added.length, 'test')} from the criteria of ${ctx.workspace.ticket}.`, { tone: 'ok' });
      return m.openPlan(res.added[0]!, 'drafts');
    }
    // Not editable here: offer the way in, and carry the drafts over.
    const inputs = draftTestsFromCriteria(project, wsId);
    if (inputs.length && (await m.edit(inputs, { label: 'Draft tests' }))) m.openPlan(String(inputs[0]!.path[1]), 'drafts');
  };

  return (
    <aside className="flex w-80 shrink-0 flex-col border-r border-line bg-panel" aria-label="Test plans">
      <Tabs
        size="sm"
        stretch
        aria-label="Tests"
        value={tab}
        onChange={(t: Tab) => m.setTab(t)}
        items={[
          { value: 'plans', label: 'Plans', count: plans.length },
          { value: 'drafts', label: 'Drafts', count: drafts.length },
          { value: 'runs', label: 'Runs', count: runs.length },
        ]}
        className="shrink-0 px-1"
      />
      {m.lens && (
        <Banner flush tone="info" action={<Button size="sm" onClick={() => m.openRun(undefined)}>Latest results</Button>}>
          Showing the run of {ago(m.lens.startedAt)} on <span className="font-mono text-xs">{short(m.lens.commit)}</span>.
        </Banner>
      )}

      {tab === 'plans' && (
        <>
          <div className="flex shrink-0 flex-col gap-2 border-b border-line p-2">
            <SearchInput size="sm" value={query} onValueChange={setQuery} placeholder={`Search ${plural(plans.length, 'test')}`} />
            <Segmented
              size="sm"
              block
              aria-label="Show"
              value={filter}
              onChange={setFilter}
              options={[
                { value: 'all', label: 'All' },
                { value: 'failing', label: `Failing${failing.length ? ` ${failing.length}` : ''}` },
                { value: 'changed', label: `Changed here${changed.length ? ` ${changed.length}` : ''}` },
              ]}
            />
          </div>
          <ScrollArea className="min-h-0 flex-1 p-1">
            {shown.map((p) => <PlanRow key={p.id} m={m} plan={p} />)}
            {!shown.length && (
              <EmptyState
                compact
                title={query ? 'No test matches' : filter === 'failing' ? 'Nothing is failing here' : filter === 'changed' ? 'No test changed on this branch' : 'No tests on this branch'}
                text={filter === 'changed' && !query ? `The tests here are the same as on ${project.baseBranch}.` : undefined}
              />
            )}
          </ScrollArea>
          <div data-docked="" className="shrink-0 border-t border-line p-2">
            <Button size="sm" block icon={Plus} onClick={() => setCreating(true)}>New test</Button>
          </div>
        </>
      )}

      {tab === 'drafts' && (
        <>
          <div className="flex shrink-0 flex-col gap-2 border-b border-line p-2">
            {ctx.workspace.ticket ? (
              <Button size="sm" block icon={Sparkles} onClick={draft}>Draft from criteria</Button>
            ) : (
              <p className="px-1 text-xs text-muted">Drafts are written from a ticket's acceptance criteria. This work has no ticket.</p>
            )}
            <p className="px-1 text-xs text-muted">Drafts are not part of Run all. Accept the ones worth keeping.</p>
          </div>
          <ScrollArea className="min-h-0 flex-1 p-1">
            {drafts.map((p) => {
              const selected = m.plan?.id === p.id;
              const o = m.outcomes.get(p.id);
              return (
                <button
                  key={p.id}
                  type="button"
                  onClick={() => m.openPlan(p.id, 'drafts')}
                  aria-current={selected ? 'true' : undefined}
                  className={cn('flex w-full gap-2 rounded-sm px-2 py-1.5 text-left focus-ring-inset', selected ? 'bg-blue-soft' : 'hover:bg-hover')}
                >
                  <span className="mt-px flex h-[18px] items-center"><StatusIcon status={o?.status ?? 'none'} stale={!!o?.stale} /></span>
                  <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                    <span className="line-clamp-2 font-medium">{p.title}</span>
                    <span className="truncate text-xs text-muted">
                      {p.origin ? `${p.origin.ticket}, criterion ${p.origin.criterion + 1} · ` : ''}
                      {plural(p.steps.length, 'step')}
                    </span>
                  </span>
                </button>
              );
            })}
            {!drafts.length && <EmptyState compact title="No drafts" text={ctx.workspace.ticket ? `Draft a test for each acceptance criterion of ${ctx.workspace.ticket}, then keep the good ones.` : undefined} />}
          </ScrollArea>
        </>
      )}

      {tab === 'runs' && (
        <ScrollArea className="min-h-0 flex-1 p-1">
          {runs.map((r) => <RunRow key={r.id} m={m} run={r} />)}
          {!runs.length && <EmptyState compact title="No runs on this branch" text="Run all, or run one test, to see results here." />}
        </ScrollArea>
      )}
      <NewPlanDialog m={m} open={creating} onClose={() => setCreating(false)} />
    </aside>
  );
}
