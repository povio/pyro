/**
 * The middle pane: one plan. Its steps in plain words, each with its result in the open run and
 * its Playwright line one click away; the explanation and the fix under a failed step; editing.
 */
import { useEffect, useRef, useState } from 'react';
import { ArrowDown, ArrowRight, ArrowUp, Check, Code, Copy, Ellipsis, Flag, GitCommitHorizontal, Pencil, Play, Plus, Sparkles, Ticket, Trash2, Wrench, X } from 'lucide-react';
import { deepEqual } from '@/model/spec';
import type { Json, TestPlan, TestStep } from '@/model/types';
import { shell } from '@/shell/api';
import { go } from '@/shell/router';
import { fileText } from '@/sim/files';
import * as actions from '@/store/actions';
import { Badge, Banner, Button, CodeBlock, EmptyState, IconButton, Input, Menu, ScrollArea, Segmented, Tag, cn, confirm, toast } from '@/ui';
import { StepForm } from './StepForm';
import { StatusIcon } from './bits';
import { ago, byOf, explain, freshStep, linesOfStep, makeStep, markOf, ms, plural, short, sizeLabel, stampOf } from './data';
import type { Explained } from './data';
import type { Model, PendingEditor } from './model';

type StepStatus = 'pass' | 'fail' | 'skipped' | 'changed' | 'none';

/** What happened, why, who is on it, and the two ways to fix it. */
function Explanation({ m, plan, index, info, onEdit }: { m: Model; plan: TestPlan; index: number; info: Explained; onEdit: () => void }) {
  const { here } = m;
  const sug = info.suggestion;
  const step = plan.steps[index];
  const [busy, setBusy] = useState(false);
  const update = async () => {
    if (!sug || !step) return;
    setBusy(true);
    await m.edit({ path: ['tests', plan.id, 'steps', sug.step], value: makeStep(sug.text, sug.action, step.id) as unknown as Json }, { label: `Update the test "${plan.title}"` });
    setBusy(false);
  };
  const t = info.ticket;
  const same = t && here.ctx.ticket?.key === t.ticket.key;
  // Another ticket is on it: going there is the next step, and a fix made here would be a second copy of it.
  const elsewhere = !!t && !same;
  return (
    <section aria-label="Why it failed" className="flex flex-col gap-2.5 rounded-md border border-bad-line bg-panel p-3">
      <div>
        <h3 className="text-2xs font-semibold uppercase tracking-wide text-bad-ink">What happened</h3>
        <p className="mt-0.5 text-sm">{info.summary}</p>
      </div>
      {info.why && (
        <div className="flex items-start gap-2 text-sm">
          <GitCommitHorizontal className="mt-0.5 size-3.5 shrink-0 text-muted" aria-hidden />
          <p>
            {info.why.unsaved ? (
              <>{info.why.verb} in the unsaved changes on this branch: {info.why.message}.</>
            ) : (
              <>{info.why.verb} in <span className="font-mono text-xs">{short(info.why.commit)}</span>, {info.why.message}, by {info.why.by}.</>
            )}
          </p>
        </div>
      )}
      {t && (
        <div className="flex items-center gap-2 rounded-sm bg-blue-soft px-2 py-1.5 text-sm">
          <Ticket className="size-3.5 shrink-0 text-blue-ink" aria-hidden />
          <span className="min-w-0 flex-1">
            <span className="font-medium">{t.ticket.key}</span> {same ? 'is this workspace: the fix belongs here.' : 'is fixing this.'}
            {!same && t.column && <span className="text-muted"> {t.column}.</span>}
          </span>
          {!same && (
            <Button size="sm" variant="primary" icon={ArrowRight} onClick={() => go({ w: t.workspace ?? t.ticket.key.toLowerCase(), mode: 'test', params: { plan: plan.id } })}>
              Open {t.ticket.key}
            </Button>
          )}
        </div>
      )}
      <div className="flex flex-col gap-1.5 border-t border-line pt-2.5">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-xs font-medium text-muted">Fix it</span>
          {sug ? (
            <Button size="sm" variant={elsewhere ? 'default' : 'primary'} icon={Wrench} loading={busy} onClick={update}>{elsewhere ? 'Update the test here' : 'Update the test'}</Button>
          ) : (
            <Button size="sm" icon={Pencil} onClick={onEdit}>Edit this step</Button>
          )}
          <Button size="sm" icon={Sparkles} onClick={() => shell.openSpotlight(info.ask)}>Fix the app instead</Button>
        </div>
        {sug && <p className="text-xs text-muted">Updating the test {elsewhere ? 'here ' : ''}changes step {sug.step + 1} to "{sug.text}".</p>}
      </div>
    </section>
  );
}

export function PlanView({ m }: { m: Model }) {
  const { plan, outcome, result, here } = m;
  const { project, ctx, projectId, wsId } = here;
  const [view, setView] = useState<'words' | 'code'>('words');
  const [codeOpen, setCodeOpen] = useState<Record<string, boolean>>({});
  const [editing, setEditing] = useState<string | null>(null);
  /** Where a new step is being written: after this index (-1 = first), or null. */
  const [adding, setAdding] = useState<number | null>(null);
  const [title, setTitle] = useState<string | null>(null);

  const remove = async (p: TestPlan) => {
    if (!(await confirm({ title: `Delete the test "${p.title}"?`, body: `${p.file} is removed from ${ctx.workspace.branch}. It stays on other branches.`, confirmLabel: 'Delete test', tone: 'danger' }))) return;
    await m.edit({ path: ['tests', p.id], value: undefined }, { label: `Delete the test "${p.title}"` });
  };
  // Editors open through the mode's gate (m.openEditor): once the branch can be edited, the one asked for opens here.
  const want = m.pending;
  // Once per request, also when an effect runs twice on mount (StrictMode): a delete asks only once.
  const took = useRef<PendingEditor | undefined>(undefined);
  useEffect(() => {
    if (!want || took.current === want || want.what.kind === 'new' || !plan || want.plan !== plan.id) return;
    took.current = want;
    const what = want.what;
    m.tookEditor();
    if (what.kind === 'rename') setTitle(plan.title);
    else if (what.kind === 'edit') {
      setAdding(null);
      setEditing(what.step);
    } else if (what.kind === 'add') {
      setView('words');
      setEditing(null);
      setAdding(what.after);
    } else void remove(plan);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [want, plan?.id]);

  if (!plan) {
    return (
      <section className="flex min-w-0 flex-1 flex-col bg-panel">
        <EmptyState title="No tests on this branch" text="Add a test by hand, or draft tests from a ticket's acceptance criteria." />
      </section>
    );
  }

  const run = outcome.run;
  const base = ctx.workspace.kind === 'base';
  const mark = markOf(ctx, plan);
  const touched = m.head.working.some((c) => c.path[0] === 'tests' && c.path[1] === plan.id);
  const ranPlan = m.ran?.plan;
  const info = run && result && result.status === 'fail' && m.ran ? explain(project, m.ran.spec, ranPlan ?? plan, result, run, m.who) : undefined;
  const lines = fileText(ctx.spec, plan.file);
  const path = (...rest: (string | number)[]) => ['tests', plan.id, ...rest];
  const label = `Edit the test "${plan.title}"`;

  const statusOf = (s: TestStep, i: number): StepStatus => {
    const r = result?.steps[i];
    if (!r) return 'none';
    const same = ranPlan ? !!ranPlan.steps[i] && deepEqual(ranPlan.steps[i]!.do, s.do) : true;
    return same ? r.status : 'changed';
  };
  const setSteps = (steps: TestStep[]) => m.edit({ path: path('steps'), value: steps as unknown as Json }, { label });
  const move = (i: number, by: number) => {
    const next = [...plan.steps];
    const [s] = next.splice(i, 1);
    next.splice(i + by, 0, s!);
    void setSteps(next);
  };
  const insert = (after: number, s: TestStep) => {
    const next = [...plan.steps];
    next.splice(after + 1, 0, s);
    return after + 1 === plan.steps.length ? m.edit({ path: path('steps', after + 1), value: s as unknown as Json }, { label }) : setSteps(next);
  };
  const rename = async () => {
    const next = title?.trim();
    setTitle(null);
    if (next && next !== plan.title) await m.edit({ path: path('title'), value: next }, { label });
  };
  const accept = async () => {
    const res = actions.acceptDraft(projectId, wsId, plan.id);
    if (res.ok || (await m.edit({ path: path('draft'), value: undefined }, { label }))) {
      toast(`"${plan.title}" is a test on this branch now.`, { tone: 'ok' });
      m.openPlan(plan.id, 'plans');
    }
  };
  const criterion = plan.origin ? project.tickets[plan.origin.ticket]?.brief.criteria[plan.origin.criterion] : undefined;

  return (
    <section className="flex min-w-0 flex-1 flex-col bg-panel" aria-label="Test plan">
      <div className="flex shrink-0 flex-col gap-2 border-b border-line px-4 py-3">
        <div className="flex items-start gap-2">
          <div className="min-w-0 flex-1">
            {title !== null ? (
              <div className="flex items-center gap-1.5">
                <Input value={title} aria-label="Test title" autoFocus onValueChange={setTitle} onKeyDown={(e) => (e.key === 'Enter' ? void rename() : e.key === 'Escape' ? setTitle(null) : undefined)} className="flex-1" />
                <IconButton label="Save the title" icon={Check} onClick={rename} />
                <IconButton label="Cancel" icon={X} onClick={() => setTitle(null)} />
              </div>
            ) : (
              <div className="flex items-start gap-1.5">
                <h2 className="line-clamp-2 min-w-0 text-lg font-semibold leading-6">{plan.title}</h2>
                <IconButton size="sm" label="Rename this test" icon={Pencil} onClick={() => m.openEditor({ kind: 'rename' })} />
              </div>
            )}
            <div className="mt-1 flex flex-wrap items-center gap-1.5">
              <span className="truncate font-mono text-xs text-muted">{plan.file}</span>
              {plan.draft && <Badge tone="violet">draft</Badge>}
              {plan.flaky && <Badge tone="warn">flaky</Badge>}
              {mark === 'new' && <Badge tone="blue">new on this branch</Badge>}
              {mark === 'changed' && <Badge tone="violet">changed on this branch</Badge>}
              {!base && m.onBase.has(plan.id) && outcome.status === 'fail' && <Badge tone="neutral">also failing on {project.baseBranch}</Badge>}
            </div>
          </div>
          <Button size="sm" icon={Play} disabled={outcome.status === 'running' || outcome.status === 'queued'} onClick={() => m.run([plan.id])}>
            {plan.draft ? 'Try this draft' : run ? 'Run again' : 'Run this test'}
          </Button>
          <Menu
            aria-label="More for this test"
            placement="bottom-end"
            trigger={<IconButton label="More for this test" icon={Ellipsis} />}
            items={[
              { label: 'Rename', icon: Pencil, onSelect: () => m.openEditor({ kind: 'rename' }) },
              { label: plan.flaky ? 'No longer flaky' : 'Mark as flaky', icon: Flag, onSelect: () => void m.edit({ path: path('flaky'), value: plan.flaky ? undefined : true }, { label }) },
              { label: 'Add a step', icon: Plus, onSelect: () => m.openEditor({ kind: 'add', after: plan.steps.length - 1 }) },
              { type: 'separator' },
              { label: plan.draft ? 'Discard this draft' : 'Delete this test', icon: Trash2, danger: true, onSelect: () => m.openEditor({ kind: 'delete' }) },
            ]}
          />
        </div>

        {run && result && (
          <div className="flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-xs text-muted">
            <StatusIcon status={result.status} stale={!!outcome.stale} className="size-3.5" />
            <span className={cn('font-medium', outcome.stale ? 'text-muted' : result.status === 'fail' ? 'text-bad-ink' : 'text-ok-ink')}>
              {result.status === 'pass' ? 'Passed' : `Failed at step ${(result.failedAt ?? 0) + 1}`}
            </span>
            <span>in {ms(result.ms)} · {sizeLabel(result.viewport)} · {stampOf(project, run)} · by {byOf(project, run)}, {ago(run.endedAt ?? run.startedAt)}</span>
          </div>
        )}
        <div className="flex items-center gap-3">
          <Segmented size="sm" aria-label="Show the steps as" value={view} onChange={setView} options={[{ value: 'words', label: 'Plain words' }, { value: 'code', label: 'Code', icon: Code }]} />
          <div className="flex-1 text-right text-xs text-muted">{outcome.status === 'running' ? 'Running now' : outcome.status === 'queued' ? 'Waiting to run' : plural(plan.steps.length, 'step')}</div>
        </div>

        {plan.draft && (
          <Banner
            tone="info"
            icon={Sparkles}
            action={
              <>
                <Button size="sm" variant="ghost" onClick={() => void m.edit({ path: path(), value: undefined }, { label })}>Discard</Button>
                <Button size="sm" variant="primary" icon={Check} onClick={accept}>Accept</Button>
              </>
            }
          >
            {plan.origin ? <>Drafted from {plan.origin.ticket}, criterion {plan.origin.criterion + 1}{criterion ? <>: <span className="text-muted">"{criterion}"</span></> : '.'}</> : 'A draft. It runs with the others once you accept it.'}
          </Banner>
        )}
        {outcome.stale && (
          <Banner tone="warn" action={<Button size="sm" variant="primary" icon={Play} onClick={() => m.run([plan.id])}>Run again</Button>}>
            {outcome.stale.text} {outcome.stale.why === 'moved' ? 'This result is of the older commit.' : outcome.stale.why === 'unsaved' ? 'This result does not include them.' : 'This result still includes it.'}
          </Banner>
        )}
        {outcome.status === 'none' && !plan.draft && (
          <Banner tone="info" action={<Button size="sm" variant="primary" icon={Play} onClick={() => m.run([plan.id])}>{touched ? 'Run again' : 'Run this test'}</Button>}>
            {m.lens ? 'This test was not part of this run.' : touched ? 'You changed this test. It has not run on this branch since.' : `Not run on ${ctx.workspace.branch} yet.`}
            {!base && m.onBase.has(plan.id) ? ` On ${project.baseBranch} it is failing.` : ''}
          </Banner>
        )}
      </div>

      <ScrollArea className="min-h-0 flex-1">
        {view === 'code' ? (
          <div className="p-4">
            <CodeBlock title={plan.file} code={lines.join('\n')} lineNumbers highlight={linesOfStep(lines, plan, m.step)} />
          </div>
        ) : (
          <ol className="flex flex-col gap-0.5 p-2" aria-label="Steps">
            {adding === -1 && <li className="p-2"><StepForm spec={ctx.spec} applyLabel="Add step" onCancel={() => setAdding(null)} onApply={(s) => { setAdding(null); void insert(-1, s); }} /></li>}
            {plan.steps.map((s, i) => {
              const status = outcome.status === 'running' || outcome.status === 'queued' ? 'none' : statusOf(s, i);
              const r = result?.steps[i];
              const selected = m.step === i;
              const failed = status === 'fail';
              const showCode = !!codeOpen[s.id];
              return (
                <li key={`${s.id}:${i}`} className={cn('rounded-md', selected && 'bg-blue-soft', failed && !selected && 'bg-bad-soft')}>
                  <div className="flex items-start gap-1 pr-1">
                    <button type="button" onClick={() => m.openStep(i)} aria-current={selected ? 'step' : undefined} className="flex min-w-0 flex-1 items-start gap-2 rounded-md px-2 py-1.5 text-left focus-ring-inset">
                      <span className="flex h-5 items-center"><StatusIcon status={status === 'changed' ? 'none' : status} stale={!!outcome.stale} /></span>
                      <span className="w-4 shrink-0 text-right leading-5 text-muted tnum">{i + 1}</span>
                      <span className={cn('min-w-0 flex-1 leading-5', status === 'skipped' && 'text-muted', failed && 'font-medium')}>{s.text}</span>
                      <span className="shrink-0 text-xs leading-5 text-muted tnum">
                        {status === 'changed' ? 'changed since this run' : status === 'skipped' ? 'not reached' : r && status !== 'none' ? ms(r.ms) : ''}
                      </span>
                    </button>
                    <IconButton size="sm" label={`${showCode ? 'Hide' : 'Show'} the code of step ${i + 1}`} icon={Code} pressed={showCode} onClick={() => setCodeOpen({ ...codeOpen, [s.id]: !showCode })} className="mt-1" />
                    <Menu
                      aria-label={`More for step ${i + 1}`}
                      placement="bottom-end"
                      trigger={<IconButton size="sm" label={`More for step ${i + 1}`} icon={Ellipsis} className="mt-1" />}
                      items={[
                        { label: 'Edit', icon: Pencil, onSelect: () => m.openEditor({ kind: 'edit', step: s.id }) },
                        { label: 'Duplicate', icon: Copy, onSelect: () => void insert(i, freshStep(s)) },
                        { label: 'Add a step below', icon: Plus, onSelect: () => m.openEditor({ kind: 'add', after: i }) },
                        { type: 'separator' },
                        { label: 'Move up', icon: ArrowUp, disabled: i === 0, onSelect: () => move(i, -1) },
                        { label: 'Move down', icon: ArrowDown, disabled: i === plan.steps.length - 1, onSelect: () => move(i, 1) },
                        { type: 'separator' },
                        { label: 'Delete', icon: Trash2, danger: true, disabled: plan.steps.length < 2, onSelect: () => void m.edit({ path: path('steps', i), value: undefined }, { label }) },
                      ]}
                    />
                  </div>
                  {showCode && editing !== s.id && (
                    <code className="mb-1.5 ml-[52px] mr-2 block overflow-x-auto whitespace-nowrap rounded-sm border border-line bg-panel px-2 py-1 font-mono text-xs scroll-thin">{s.code}</code>
                  )}
                  {failed && r && editing !== s.id && (
                    <div className="flex flex-col gap-2 pb-2 pl-[52px] pr-2">
                      {!info && <p className="text-sm text-bad-ink">{r.message}{r.found !== undefined ? ` Found "${r.found}".` : ''}</p>}
                      {info && !outcome.stale && <Explanation m={m} plan={plan} index={i} info={info} onEdit={() => m.openEditor({ kind: 'edit', step: s.id })} />}
                      {info && outcome.stale && <p className="text-sm text-muted">{info.summary}</p>}
                    </div>
                  )}
                  {editing === s.id && (
                    <div className="pb-2 pl-[52px] pr-2">
                      <StepForm spec={ctx.spec} step={s} onCancel={() => setEditing(null)} onApply={(next) => { setEditing(null); if (!deepEqual(next, s)) void m.edit({ path: path('steps', i), value: next as unknown as Json }, { label }); }} />
                    </div>
                  )}
                  {adding === i && (
                    <div className="pb-2 pl-[52px] pr-2 pt-1">
                      <StepForm spec={ctx.spec} applyLabel="Add step" onCancel={() => setAdding(null)} onApply={(next) => { setAdding(null); void insert(i, next); }} />
                    </div>
                  )}
                </li>
              );
            })}
            <li className="px-2 pb-2 pt-1.5">
              {adding === null && <Button size="sm" variant="ghost" icon={Plus} onClick={() => m.openEditor({ kind: 'add', after: plan.steps.length - 1 })}>Add a step</Button>}
            </li>
          </ol>
        )}
      </ScrollArea>
      {plan.origin && !plan.draft && (
        <div className="flex shrink-0 items-center gap-2 border-t border-line px-4 py-1.5 text-xs text-muted">
          <Tag>{plan.origin.ticket}</Tag>
          <span className="truncate">Checks criterion {plan.origin.criterion + 1}{criterion ? `: ${criterion}` : ''}</span>
        </div>
      )}
    </section>
  );
}
