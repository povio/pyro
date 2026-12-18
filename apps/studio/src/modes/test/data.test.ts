import { describe, expect, test } from 'bun:test';
import { makeChange, person, runTestsNow } from '@/model/actions';
import { specAt } from '@/model/git';
import type { Project } from '@/model/types';
import { resolveContext, summarize } from '@/model/workspace';
import { buildAcme } from '@/sim/world/acme';
import { ME } from '@/sim/world/base';
import { explain, failingOnBase, headOf, linesOfStep, markOf, outcomeOf, rowsOfRun, runsOf, specOfRun, staleFor, staleOf, staleReason } from './data';
import { discardWorking, redoWorking, saveWorking, undoWorking } from '@/model/git';
import { fileText } from '@/sim/files';

const NOW = 1_800_000_000_000;
const acme = (): Project => buildAcme(NOW);
const outcomes = (p: Project, wsId: string) => {
  const ws = p.workspaces[wsId]!;
  const head = headOf(p, ws, ME);
  const ctx = resolveContext(p, wsId, ME);
  // As Test mode does: a run is checked against the commit and the unsaved changes the workspace shows now.
  const stale = staleFor(head);
  return { head, ctx, stale, runs: runsOf(p, wsId), of: (id: string) => outcomeOf(runsOf(p, wsId), id, stale) };
};

describe('results belong to the workspace', () => {
  test('main: 6 plans, upgrade-to-pro fails at step 3, nothing is stale', () => {
    const p = acme();
    const o = outcomes(p, 'main');
    const plans = Object.values(o.ctx.spec.tests);
    expect(plans.length).toBe(6);
    expect(plans.filter((t) => o.of(t.id).status === 'fail').map((t) => t.id)).toEqual(['upgrade-to-pro']);
    expect(o.of('upgrade-to-pro').result?.failedAt).toBe(2);
    expect(o.of('upgrade-to-pro').stale).toBeUndefined();
    expect([...failingOnBase(p, ME)]).toEqual(['upgrade-to-pro']);
  });

  test('acme-155 has no results of its own: main\'s run is never shown as this branch\'s', () => {
    const o = outcomes(acme(), 'acme-155');
    expect(o.runs.length).toBe(0);
    expect(o.of('upgrade-to-pro').status).toBe('none');
  });

  test('acme-142: two tests are new on this branch, one is changed', () => {
    const o = outcomes(acme(), 'acme-142');
    const marks = Object.fromEntries(Object.values(o.ctx.spec.tests).map((t) => [t.id, markOf(o.ctx, t)]));
    expect(marks['yearly-billing']).toBe('new');
    expect(marks['checkout-yearly']).toBe('new');
    expect(marks['upgrade-to-pro']).toBe('changed');
    expect(marks['sign-in']).toBeUndefined();
  });

  test('a result turns stale when there are unsaved changes the run did not include, and after a later edit', () => {
    let p = acme();
    expect(outcomes(p, 'acme-142').of('yearly-billing').stale).toBeUndefined();
    p = makeChange(p, 'acme-142', { path: ['nodes', 'pricing.card.pro', 'padding'], value: 12 }, person(ME), NOW + 1000);
    expect(outcomes(p, 'acme-142').of('yearly-billing').stale?.text).toContain('without your unsaved changes');
    expect(outcomes(p, 'acme-142').of('yearly-billing').stale?.why).toBe('unsaved');
    // A run that includes them is current...
    p = runTestsNow(p, 'acme-142', { plans: ['yearly-billing'], by: person(ME), at: NOW + 2000 }).project;
    expect(outcomes(p, 'acme-142').of('yearly-billing').stale).toBeUndefined();
    // ...until the next edit.
    p = makeChange(p, 'acme-142', { path: ['nodes', 'pricing.grid', 'gap'], value: 12 }, person(ME), NOW + 3000);
    const run = runsOf(p, 'acme-142')[0]!;
    expect(staleReason(run, headOf(p, p.workspaces['acme-142']!, ME))).toContain('before your latest unsaved changes');
  });

  test('the reason is the real one: the branch moved, or the unsaved changes are not what ran', () => {
    let p = acme();
    const first = runsOf(p, 'acme-142')[0]!;
    // An unsaved change the run did not include.
    p = makeChange(p, 'acme-142', { path: ['nodes', 'pricing.card.pro', 'padding'], value: 12 }, person(ME), NOW + 1000);
    expect(staleOf(first, headOf(p, p.workspaces['acme-142']!, ME))?.badge).toBe('you have unsaved changes since this ran');
    // The branch at another commit than the one that ran.
    const moved = { ...headOf(p, p.workspaces['acme-142']!, ME), commit: 'fffffff', working: [], dirty: false };
    expect(staleOf(first, moved)?.why).toBe('moved');
    expect(staleOf(first, moved)?.badge).toBe('the branch has moved since this ran');
  });

  test('an undo after a run that included unsaved changes makes its result stale', () => {
    let p = acme();
    // Two unsaved changes: one the test depends on (the Pro button's name), one it does not.
    p = makeChange(p, 'acme-142', { path: ['nodes', 'pricing.title', 'text'], value: 'Pricing' }, person(ME), NOW + 1000);
    p = makeChange(p, 'acme-142', { path: ['nodes', 'pricing.card.pro.cta', 'text'], value: 'Upgrade' }, person(ME), NOW + 1100);
    p = runTestsNow(p, 'acme-142', { plans: ['upgrade-to-pro', 'pricing-three-plans'], by: person(ME), at: NOW + 2000 }).project;
    let o = outcomes(p, 'acme-142');
    expect(o.runs[0]!.dirty).toBe(true);
    expect(o.runs[0]!.dirtyIds).toEqual(o.head.working.map((c) => c.id));
    expect(o.of('upgrade-to-pro').status).toBe('pass');
    expect(o.of('upgrade-to-pro').stale).toBeUndefined();
    // While it is current, the stills are drawn from the workspace as it is.
    expect(specOfRun(p, o.runs[0]!, o.ctx, o.head, o.stale(o.runs[0]!))).toBe(o.ctx.spec);

    // Undo the rename: nothing newer was changed, one unsaved change is still there, and the result is no longer true.
    p = undoWorking(p, 'acme-142');
    o = outcomes(p, 'acme-142');
    expect(o.head.working.length).toBe(1);
    expect(o.of('upgrade-to-pro').stale?.why).toBe('undone');
    expect(o.of('upgrade-to-pro').stale?.text).toContain('has been undone since');
    expect(summarize(p, p.workspaces['acme-142']!, ME).tests).toMatchObject({ stale: true, run: o.runs[0]!.id });
    // Redo brings the same change back: the run describes the workspace again.
    p = redoWorking(p, 'acme-142');
    o = outcomes(p, 'acme-142');
    expect(o.of('upgrade-to-pro').stale).toBeUndefined();
    expect(summarize(p, p.workspaces['acme-142']!, ME).tests?.stale).toBe(false);
    // Discarding everything it ran with: the changes are gone.
    p = discardWorking(p, 'acme-142');
    o = outcomes(p, 'acme-142');
    expect(o.of('upgrade-to-pro').stale?.why).toBe('undone');
    expect(o.of('upgrade-to-pro').stale?.text).toContain('are gone now');
  });

  test('a run remembers the unsaved changes it ran with, and the summary and Test mode agree on what is stale', () => {
    let p = acme();
    const stale = (x: Project) => ({ summary: summarize(x, x.workspaces['acme-142']!, ME).tests!.stale, test: !!staleOf(runsOf(x, 'acme-142')[0]!, headOf(x, x.workspaces['acme-142']!, ME)) });
    // The seeded run is on the branch head with nothing unsaved: it records no ids and is current.
    expect(runsOf(p, 'acme-142')[0]!.dirtyIds).toBeUndefined();
    expect(stale(p)).toEqual({ summary: false, test: false });
    p = makeChange(p, 'acme-142', { path: ['nodes', 'pricing.card.pro', 'padding'], value: 12 }, person(ME), NOW + 1000);
    expect(stale(p)).toEqual({ summary: true, test: true });
    p = runTestsNow(p, 'acme-142', { plans: ['yearly-billing'], by: person(ME), at: NOW + 2000 }).project;
    const run = runsOf(p, 'acme-142')[0]!;
    expect(run.dirtyIds).toEqual(p.workspaces['acme-142']!.working.map((c) => c.id));
    expect(stale(p)).toEqual({ summary: false, test: false });
    // Editing the same value again keeps the change's id: it is still a change the run did not see.
    const again = makeChange(p, 'acme-142', { path: ['nodes', 'pricing.card.pro', 'padding'], value: 8 }, person(ME), NOW + 3000);
    expect(again.workspaces['acme-142']!.working.map((c) => c.id)).toEqual(run.dirtyIds!);
    expect(stale(again)).toEqual({ summary: true, test: true });
    // Saving moves the branch head.
    const saved = saveWorking(p, 'acme-142', { message: 'Tighter Pro card', author: person(ME), at: NOW + 4000 }).project;
    expect(stale(saved)).toEqual({ summary: true, test: true });
    expect(staleOf(run, headOf(saved, saved.workspaces['acme-142']!, ME))?.why).toBe('moved');
    // CI's run on a teammate's branch is checked against what GitHub has.
    expect(summarize(p, p.workspaces['acme-149']!, ME).tests?.stale).toBe(false);
  });
});

describe('why a step failed', () => {
  test('main: the rename commit, the ticket, the fix and the ask', () => {
    const p = acme();
    const run = runsOf(p, 'main')[0]!;
    const spec = specAt(p, run.commit);
    const result = run.results.find((r) => r.plan === 'upgrade-to-pro')!;
    const info = explain(p, spec, spec.tests['upgrade-to-pro']!, result, run)!;
    expect(info.summary).toBe('No button named "Upgrade" in the Pro card. There is one named "Upgrade to Pro".');
    expect(info.why).toEqual({ commit: 'a1b2c3d', message: 'Clearer CTA on the Pro card', by: 'Maya Kovac', verb: 'Renamed' });
    expect(info.ticket?.ticket.key).toBe('ACME-155');
    expect(info.ticket?.workspace).toBe('acme-155');
    expect(info.suggestion?.text).toBe('Click Upgrade to Pro on the Pro card');
    expect(info.ask).toBe('rename the Pro button to Upgrade');
  });

  test('the lines of a step in its file', () => {
    const spec = specAt(acme(), '9a37cff');
    const plan = spec.tests['upgrade-to-pro']!;
    const lines = fileText(spec, plan.file);
    const [comment, code] = linesOfStep(lines, plan, 2);
    expect(lines[comment! - 1]).toBe('  // Click Upgrade on the Pro card');
    expect(lines[code! - 1]).toBe(`  ${plan.steps[2]!.code}`);
  });
});

describe('a run outlives its target', () => {
  test('pictures of a run whose database is gone are drawn with sample data, not with nothing', () => {
    let p = acme();
    p = runTestsNow(p, 'acme-151', { plans: ['invite-teammate'], by: person(ME), at: NOW + 1000 }).project;
    const run = runsOf(p, 'acme-151')[0]!;
    expect(run.target).toBe('local:acme-151');
    const spec = specAt(p, run.commit);
    // While the local database is there, its rows are the ones drawn.
    expect(rowsOfRun(p, run, spec)).toBe(p.envs['local:acme-151']!.rows);
    // Parked (or merged): the local database is freed.
    const { ['local:acme-151']: _gone, ...envs } = p.envs;
    const parked: Project = { ...p, envs };
    const rows = rowsOfRun(parked, run, spec);
    expect(rows.plans?.length).toBe(3);
    // Fitted to the app that ran: the branch's own table is there.
    expect(rows.invites).toEqual([]);
    expect(rowsOfRun(parked, run, spec)).toBe(rows);
  });
});
