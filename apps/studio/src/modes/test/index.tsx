/**
 * Test mode: this branch's end-to-end test plans in plain words mapped to Playwright code,
 * runs you can scrub through, and one-click fixes.
 *
 *   #/p/<project>/w/<workspace>/test?plan=<id>&run=<runId>&step=<n>&tab=plans|drafts|runs
 *
 * The rule: a run is "these tests, on this branch at this commit, against this target".
 * Plans are the workspace's (unsaved edits included), results are the workspace's runs, and a
 * result made before the branch moved is shown as stale. Nothing here is another branch's.
 */
import { useEffect, useState } from 'react';
import { useSpotlightSource } from '@/shell/api';
import type { SpotlightItem } from '@/shell/api';
import { go } from '@/shell/router';
import { Film } from './Film';
import { Header } from './Header';
import { PlanView } from './PlanView';
import { Plans } from './Plans';
import { useModel } from './model';

export default function TestMode() {
  const m = useModel();
  const [creating, setCreating] = useState(false);
  const { ctx } = m.here;
  const running = m.runs.some((r) => r.status === 'running');
  // New test opens through the gate too: on a branch you cannot edit, the way in is offered first.
  const newTest = m.openEditor;
  useEffect(() => {
    if (m.pending?.what.kind !== 'new') return;
    m.tookEditor();
    if (m.tab !== 'plans') m.setTab('plans');
    setCreating(true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [m.pending]);

  // Cmd K while Test is on screen: the run buttons and a new test, for this workspace.
  useSpotlightSource('test', () => {
    const where = ctx.workspace.kind === 'base' ? ctx.project.baseBranch : (ctx.workspace.ticket ?? ctx.workspace.title);
    const items: SpotlightItem[] = [];
    if (m.plans.length && !running) items.push({ id: 'test:run-all', group: 'Actions', title: `Run all ${m.plans.length} tests on ${where}`, keywords: 'run all tests e2e', run: () => { go({ mode: 'test' }); m.run('all'); } });
    if (m.related.length && !running) items.push({ id: 'test:run-related', group: 'Actions', title: `Run the ${m.related.length} related ${m.related.length === 1 ? 'test' : 'tests'} on ${where}`, keywords: 'run related tests e2e', hint: 'The tests that touch what this branch changed', run: () => { go({ mode: 'test' }); m.run('related'); } });
    items.push({ id: 'test:new', group: 'Actions', title: 'New test', keywords: 'new add create test plan', hint: `On ${ctx.workspace.branch}`, run: () => newTest({ kind: 'new' }) });
    return items;
  }, [m.plans.length, m.related.length, running, ctx.workspace, m.run, newTest]);

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <Header m={m} />
      <div className="flex min-h-0 flex-1">
        <Plans m={m} creating={creating} onCreating={(open) => (open ? newTest({ kind: 'new' }) : setCreating(false))} />
        <PlanView key={`${m.here.wsId}:${m.plan?.id ?? ''}`} m={m} />
        <Film m={m} />
      </div>
    </div>
  );
}
