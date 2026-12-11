/**
 * The demo world through the store: every bullet under "What must be true" in sim/WORLD.md,
 * and every button at least once. No DOM: the store keeps its state in memory under bun.
 */
import { beforeEach, describe, expect, test } from 'bun:test';
import { editWords, relatedPlans } from '@/model/actions';
import { behindCommits, branchCommits, conflictsWithBase, lastChangeOf, lastEdit, specAt, workspaceChanges } from '@/model/git';
import { drift, itemStatus, planOf } from '@/model/plan';
import { getAt } from '@/model/spec';
import type { Author, Json, PlanResult, TestRun } from '@/model/types';
import { overlaps } from '@/model/workspace';
import { envFor, hasSampleData, pendingMigrations } from '@/sim/backend';
import { conflictWords } from '@/sim/files';
import { explainFailure } from '@/sim/run';
import { step } from '@/sim/world/base';
import * as act from './actions';
import { tick } from './agent';
import { ask, findNode } from './assistant';
import { VERSION, contextFor, getState, latestRun, loadState, resetDemo, seedState, summariesFor, summaryFor, waitingFor } from './index';

const P = 'acme-web';
const proj = () => getState().projects[P]!;
const me = () => getState().me;
const ctx = (ws?: string, ticket?: string) => contextFor(proj(), me(), ws, ticket);
const sum = (ws: string) => summaryFor(proj(), me(), ws)!;
const thread = (ws: string) => Object.values(proj().threads).find((t) => t.workspace === ws)!;
/** Runs tests to the end (the demo speed is `fast` in these tests) and returns the run. */
const run = (ws: string, plans?: string[] | 'related' | 'all'): TestRun => {
  const id = act.runTests(P, ws, { plans })!;
  return proj().runs[id]!;
};
const result = (r: TestRun, plan: string): PlanResult => r.results.find((x) => x.plan === plan)!;
const counts = (r: TestRun) => ({ pass: r.results.filter((x) => x.status === 'pass').length, fail: r.results.filter((x) => x.status === 'fail').length });
const playOut = (ws: string) => {
  for (let i = 0; i < 20 && thread(ws).status === 'working'; i++) tick(Date.now() + i * 10_000);
};
const branch = (ws: string) => proj().branches[proj().workspaces[ws]!.branch]!;
const headOf = (ws: string) => proj().commits[branch(ws).head]!;
/** Lets the clock run as it does live: one step per tick, until the thread stops working. */
const playLive = (ws: string) => {
  let now = Date.now();
  for (let i = 0; i < 60 && thread(ws).status === 'working'; i++) tick((now += 2000));
};
const answer155 = (option: string) => {
  const q = thread('acme-155').messages.find((m) => m.kind === 'question')!;
  expect(act.answerQuestion(P, 'acme-155', q.id, option).ok).toBe(true);
  playOut('acme-155');
};

beforeEach(() => {
  resetDemo();
  act.setAgentSpeed('fast');
});

describe('what must be true (WORLD.md)', () => {
  test('switching workspace changes what every mode resolves: screens, tests, schema, changes', () => {
    const main = ctx('main');
    const w142 = ctx('acme-142');
    const w151 = ctx('acme-151');
    expect(main.spec.features.annualBilling).toBe(false);
    expect(w142.spec.features.annualBilling).toBe(true);
    expect(w151.spec.features.bulkInvites).toBe(true);
    expect(w142.spec.features.bulkInvites).toBe(false);
    expect(Object.keys(main.spec.tests)).toHaveLength(6);
    expect(Object.keys(w142.spec.tests)).toHaveLength(8);
    expect(main.spec.data.tables.plans!.columns.price_yearly).toBeUndefined();
    expect(w142.spec.data.tables.plans!.columns.price_yearly).toBeDefined();
    expect(workspaceChanges(proj(), main.workspace)).toHaveLength(0);
    expect(workspaceChanges(proj(), w142.workspace).length).toBeGreaterThan(5);
    expect(getAt(w151.spec, ['nodes', 'team.invite.submit', 'text'])).toBe('Send invites');
    expect(getAt(main.spec, ['nodes', 'team.invite.submit', 'text'])).toBe('Send invite');
    // "Now" is main at the fork point for both.
    expect(w142.now).toBe(specAt(proj(), '9a37cff'));
    // A screen that exists on one branch only.
    act.playAhead(P, 'acme-163');
    expect(ctx('acme-163').spec.routes['/usage']).toBeDefined();
    expect(ctx('main').spec.routes['/usage']).toBeUndefined();
  });

  test('main: 6 test plans, 5 pass, upgrade-to-pro fails at step 3 with found "Upgrade to Pro"', () => {
    const seeded = latestRun(proj(), 'main')!;
    expect(seeded.by).toEqual({ kind: 'ci' });
    for (const r of [seeded, run('main')]) {
      expect(counts(r)).toEqual({ pass: 5, fail: 1 });
      const up = result(r, 'upgrade-to-pro');
      expect(up.status).toBe('fail');
      expect(up.failedAt).toBe(2);
      expect(up.steps[2]!.found).toBe('Upgrade to Pro');
    }
  });

  test('acme-142: 8 test plans; related: 3 pass, 1 fail; Pro shows $23 on Yearly and $29 on Monthly', () => {
    expect(Object.keys(ctx('acme-142').spec.tests)).toHaveLength(8);
    expect(relatedPlans(proj(), 'acme-142', me())).toEqual(['upgrade-to-pro', 'pricing-three-plans', 'yearly-billing', 'checkout-yearly']);
    const r = run('acme-142', 'related');
    expect(r.target).toBe('local:acme-142');
    expect(counts(r)).toEqual({ pass: 3, fail: 1 });
    // It fails where it fails on main and nowhere else: step 3, the button that was renamed.
    const up = result(r, 'upgrade-to-pro');
    expect(up).toMatchObject({ status: 'fail', failedAt: 2 });
    expect(up.steps[2]!.found).toBe('Upgrade to Pro');
    // ACME-142's test commit changed step 7 of it and nothing else: Yearly is the default, so Pay carries $276.
    const tests = branchCommits(proj(), 'studio/acme-142-annual-billing').find((c) => c.message === 'Tests for yearly billing')!;
    expect(tests.changes.map((c) => c.path)).toEqual([['tests', 'yearly-billing'], ['tests', 'checkout-yearly'], ['tests', 'upgrade-to-pro', 'steps', 6]]);
    expect(getAt(ctx('acme-142').spec, ['tests', 'upgrade-to-pro', 'steps', 6])).toMatchObject({ text: 'Pay $276', do: { kind: 'click', role: 'button', name: 'Pay $276' } });
    expect(getAt(ctx('main').spec, ['tests', 'upgrade-to-pro', 'steps', 6, 'do', 'name'])).toBe('Pay $29');
    expect(ctx('acme-142').spec.tests['upgrade-to-pro']!.steps.filter((st, i) => st !== ctx('main').spec.tests['upgrade-to-pro']!.steps[i])).toHaveLength(1);
    // yearly-billing: "$23" with Yearly selected, "billed yearly", click Monthly, "$29".
    const yearly = result(r, 'yearly-billing');
    expect(yearly.status).toBe('pass');
    expect(yearly.steps).toHaveLength(5);
    expect(result(r, 'checkout-yearly').status).toBe('pass');
    // The seeded run by the agent says the same, and the pull request's E2E check is made from it.
    expect(sum('acme-142').tests).toMatchObject({ pass: 3, fail: 1 });
    expect(proj().prs[128]!.checks.find((c) => c.name === 'E2E')).toEqual({ name: 'E2E', status: 'fail', detail: '1 of 4 related tests fails: Upgrade to Pro from pricing, also failing on main' });
  });

  test('acme-155: the test answer fixes the test there only; after sign-off main passes and acme-142 catches up', () => {
    answer155('test');
    expect(thread('acme-155').status).toBe('done');
    // Its commit has the same id on every fresh demo (WORLD.md).
    expect(headOf('acme-155')).toMatchObject({ id: '99491d9', message: 'Update Upgrade test for the new button name' });
    expect(result(run('acme-155', ['upgrade-to-pro']), 'upgrade-to-pro').status).toBe('pass');
    expect(result(run('main', ['upgrade-to-pro']), 'upgrade-to-pro').status).toBe('fail');
    expect(result(run('acme-142', ['upgrade-to-pro']), 'upgrade-to-pro').status).toBe('fail');

    expect(act.signOff(P, 'acme-155').ok).toBe(true);
    expect(result(run('main', ['upgrade-to-pro']), 'upgrade-to-pro').status).toBe('pass');
    expect(sum('acme-142').behind).toBe(1);
    expect(result(run('acme-142', ['upgrade-to-pro']), 'upgrade-to-pro').status).toBe('fail');

    const updated = act.updateFromMain(P, 'acme-142');
    expect(updated).toEqual({ ok: true, count: 1 });
    expect(sum('acme-142').behind).toBe(0);
    // The fixed step 3 is on acme-142 now: the test gets past the button it could not find before.
    const up = result(run('acme-142', ['upgrade-to-pro']), 'upgrade-to-pro');
    expect(up.steps[2]!.status).toBe('pass');
  });

  test('WORLD.md: after signing off acme-155 and "Update from main", acme-142 passes all 4 related tests', () => {
    answer155('test');
    // The fix changes step 3 of the test and nothing else, so it meets ACME-142's change to step 7 without a conflict.
    expect(headOf('acme-155').changes.map((c) => c.path)).toEqual([['tests', 'upgrade-to-pro', 'steps', 2]]);
    expect(act.signOff(P, 'acme-155').ok).toBe(true);
    expect(conflictsWithBase(proj(), 'acme-142')).toHaveLength(0);
    expect(act.updateFromMain(P, 'acme-142')).toEqual({ ok: true, count: 1 });
    const r = run('acme-142', 'related');
    expect(r.results.map((x) => x.plan)).toEqual(['upgrade-to-pro', 'pricing-three-plans', 'yearly-billing', 'checkout-yearly']);
    expect(counts(r)).toEqual({ pass: 4, fail: 0 });
    // The pull request followed the update: its checks ran again on the pushed branch, and E2E passes now.
    expect(sum('acme-142')).toMatchObject({ behind: 0, unpushed: 0 });
    tick();
    expect(proj().prs[128]!.checks.find((c) => c.name === 'E2E')).toEqual({ name: 'E2E', status: 'pass', detail: '4 related tests pass' });
    expect(act.signOffWarnings(P, 'acme-142').map((w) => w.kind)).toEqual(['plan-extra']);
  });

  test('acme-151: the schema has invites, main does not; its local database has the table, and a new column is pending there only', () => {
    expect(ctx('acme-151').spec.data.tables.invites).toBeDefined();
    expect(ctx('main').spec.data.tables.invites).toBeUndefined();
    // The agent applied the invites migration to this workspace's local database.
    expect(proj().envs['local:acme-151']!.schema.tables.invites).toBeDefined();
    expect(proj().envs['local:acme-151']!.rows.invites).toEqual([]);
    expect(proj().envs['local:acme-155']!.rows.invites).toBeUndefined();
    const pending = () => Object.fromEntries(Object.keys(proj().envs).map((id) => [id, pendingMigrations(proj(), id, me()).length]));
    const none = { 'local:acme-142': 0, 'local:acme-151': 0, 'local:acme-155': 0, 'local:main': 0, 'preview:128': 0, 'preview:131': 0, production: 0, staging: 0 };
    expect(pending()).toEqual(none);
    // ACME-142's databases were migrated when the world was built.
    expect(proj().envs['local:acme-142']!.rows.plans!.find((r) => r.id === 'pro')!.price_yearly).toBe(276);

    expect(act.change(P, 'acme-151', { path: ['data', 'tables', 'invites', 'columns', 'expires_at'], value: { type: 'timestamp', nullable: true } })).toEqual({ ok: true });
    expect(pending()).toEqual({ ...none, 'local:acme-151': 1 });
    expect(pendingMigrations(proj(), 'local:acme-151', me()).map((m) => m.title)).toEqual(['Add column expires_at to invites']);
    // Applying it changes that one environment: every other one is the very same object afterwards.
    const others = Object.entries(proj().envs).filter(([id]) => id !== 'local:acme-151');
    expect(act.applyMigrations(P, 'local:acme-151')).toEqual({ ok: true, applied: 1 });
    expect(proj().envs['local:acme-151']!.schema.tables.invites!.columns.expires_at).toEqual({ type: 'timestamp', nullable: true });
    for (const [id, env] of others) expect(proj().envs[id]).toBe(env);
    expect(pending()).toEqual(none);
  });

  test('acme-149 and acme-142 both touch PlanCard.tsx, and do not conflict', () => {
    const shared = overlaps(proj(), 'acme-142').find((o) => o.workspace === 'acme-149');
    expect(shared).toBeDefined();
    expect(shared!.files.some((f) => f.endsWith('routes/pricing/PlanCard.tsx'))).toBe(true);
    expect(conflictsWithBase(proj(), 'acme-142')).toHaveLength(0);
    expect(conflictsWithBase(proj(), 'acme-149')).toHaveLength(0);
  });

  test('Now · Planned · Built for acme-142: every plan item built; 1 extra, 0 missing', () => {
    const c = ctx('acme-142');
    const plan = planOf(c.spec, 'ACME-142')!;
    expect(plan.status).toBe('approved');
    expect(plan.approvedBy).toBe('u-ana');
    expect(plan.items).toHaveLength(8);
    expect(plan.items.every((i) => itemStatus(i, c.spec) === 'built')).toBe(true);
    expect(plan.items.every((i) => itemStatus(i, c.now) !== 'built')).toBe(true);
    const d = drift(plan, c.spec, workspaceChanges(proj(), c.workspace));
    expect(d.missing).toHaveLength(0);
    expect(d.extra.map((x) => x.path.join('/'))).toEqual(['features/yearlySavingLine']);
  });

  test('an edit is refused on main (start a branch), on acme-160 and acme-149 (open locally) and on acme-163 (cloud)', () => {
    const edit = { path: ['nodes', 'pricing.card.pro', 'padding'], value: 16 };
    expect(act.change(P, 'main', edit)).toEqual({ ok: false, editable: { ok: false, reason: 'base', offer: 'start-branch' } });
    expect(act.change(P, 'acme-160', edit)).toEqual({ ok: false, editable: { ok: false, reason: 'preview', offer: 'open-locally' } });
    expect(act.change(P, 'acme-149', edit)).toEqual({ ok: false, editable: { ok: false, reason: 'preview', offer: 'open-locally' } });
    expect(act.change(P, 'acme-163', edit)).toEqual({ ok: false, editable: { ok: false, reason: 'cloud', offer: 'open-locally' } });
    for (const ws of ['main', 'acme-160', 'acme-149', 'acme-163']) expect(proj().workspaces[ws]!.working).toHaveLength(0);
    // A ticket whose work has not started, looked at on base.
    expect(ctx(undefined, 'ACME-166').editable).toEqual({ ok: false, reason: 'not-started', offer: 'start-work' });
    expect(act.change(P, 'acme-142', edit)).toEqual({ ok: true });
  });
});

describe('the world as it opens', () => {
  test('waiting for you, in order', () => {
    expect(waitingFor(proj(), me()).map((w) => [w.ticket, w.waiting.kind])).toEqual([
      ['ACME-155', 'answer'], ['ACME-160', 'approve-plan'], ['ACME-142', 'sign-off'], ['ACME-149', 'review'], ['ACME-169', 'triage'],
    ]);
  });
  test('workspaces, branches, pull requests and environments are the ones of WORLD.md', () => {
    const p = proj();
    expect(p.branches.main!.head).toBe('9a37cff');
    expect(Object.keys(p.commits)).toEqual(expect.arrayContaining(['4e1f9a2', 'a1b2c3d', '9a37cff']));
    expect(Object.keys(p.tickets)).toHaveLength(10);
    expect(Object.fromEntries(['acme-142', 'acme-151', 'acme-155', 'acme-160', 'acme-163', 'acme-149'].map((id) => [id, p.workspaces[id]!.branch]))).toEqual({
      'acme-142': 'studio/acme-142-annual-billing', 'acme-151': 'studio/acme-151-bulk-invites', 'acme-155': 'studio/acme-155-upgrade-test',
      'acme-160': 'studio/acme-160-onboarding-checklist', 'acme-163': 'robodev/acme-163', 'acme-149': 'studio/acme-149-dense-cards',
    });
    expect(Object.fromEntries(summariesFor(p, me()).map((s) => [s.id, s.runs]))).toMatchObject({ main: 'local', 'acme-142': 'local', 'acme-151': 'local', 'acme-155': 'local', 'acme-160': 'preview', 'acme-149': 'preview', 'acme-163': 'cloud' });
    expect(sum('acme-142')).toMatchObject({ unpushed: 0, pr: { number: 128, state: 'open', review: 'approved' }, plan: 'approved', agent: { kind: 'claude-code', status: 'done' } });
    expect(sum('acme-151')).toMatchObject({ unsaved: 0, plan: 'approved', agent: { kind: 'claude-code', status: 'working' } });
    // Save and agent turns push, so each of your branches is on GitHub as it is here.
    for (const id of ['acme-142', 'acme-151', 'acme-155']) {
      expect(branch(id).remoteHead).toBe(branch(id).head);
      expect(sum(id)).toMatchObject({ unpushed: 0, incoming: 0 });
    }
    expect(sum('acme-151').pr).toBeUndefined();
    expect(sum('acme-155')).toMatchObject({ ahead: 0, agent: { status: 'question' } });
    expect(sum('acme-160')).toMatchObject({ plan: 'draft', ahead: 1 });
    expect(sum('acme-163')).toMatchObject({ plan: 'approved', agent: { kind: 'robodev', status: 'working' } });
    // WORLD.md says #131's checks pass. Computed, its E2E fails like #128's: both branches fork from 9a37cff,
    // both touch /pricing, and "Upgrade to Pro from pricing" fails on main.
    expect(sum('acme-149')).toMatchObject({ pr: { number: 131, checks: 'fail', review: 'requested' } });
    expect(p.prs[131]!.checks.map((c) => c.status)).toEqual(['pass', 'pass', 'fail', 'pass']);
    expect(p.prs[131]!.checks[2]!.detail).toBe('1 of 2 related tests fails: Upgrade to Pro from pricing, also failing on main');
    expect(p.prs[128]!.checks.map((c) => c.status)).toEqual(['pass', 'pass', 'fail', 'pending']);
    expect(p.prs[128]!.reviews).toMatchObject([{ by: 'u-ana', state: 'approved' }]);
    expect(p.workspaces['acme-158']!.status).toBe('merged');
    expect(p.next.pr).toBe(135);
    expect(Object.keys(p.envs).sort()).toEqual(['local:acme-142', 'local:acme-151', 'local:acme-155', 'local:main', 'preview:128', 'preview:131', 'production', 'staging']);
    expect(p.envs.staging!.commit).toBe('9a37cff');
    expect(p.envs.production!.commit).toBe('4e1f9a2');
    expect(p.envs['preview:128']!.logs.some((l) => l.status === 500 && l.path === '/api/plans' && l.ticket === 'ACME-169')).toBe(true);
    // pr-131 has the sample data (Maya loaded it); pr-128 has none, which is where ACME-169 comes from.
    expect(p.envs['preview:131']!.rows.plans).toHaveLength(3);
    expect(p.envs['preview:128']!.rows.plans).toHaveLength(0);
    expect(p.activity.length).toBeGreaterThanOrEqual(20);
    expect(p.activity.every((a, i) => i === 0 || p.activity[i - 1]!.at >= a.at)).toBe(true);
    expect(Object.keys(getState().projects)).toEqual(['acme-web', 'acme-dashboard', 'portfolio-site']);
  });
  test('the turn in progress on acme-151 plays to the end and builds what the plan still lacks', () => {
    const work = thread('acme-151').messages.at(-1)!;
    expect(work).toMatchObject({ kind: 'work', title: 'Pending invites list', status: 'running' });
    expect(work.kind === 'work' && work.steps.map((s) => s.status)).toEqual(['done', 'running', 'todo', 'todo']);
    const before = ctx('acme-151');
    expect(drift(planOf(before.spec, 'ACME-151'), before.spec, workspaceChanges(proj(), before.workspace)).missing).toHaveLength(2);
    playOut('acme-151');
    expect(thread('acme-151').status).toBe('done');
    const after = ctx('acme-151');
    expect(after.spec.features.pendingInvites).toBe(true);
    expect(drift(planOf(after.spec, 'ACME-151'), after.spec, workspaceChanges(proj(), after.workspace))).toEqual({ missing: [], extra: [] });
    expect(proj().commits[proj().branches['studio/acme-151-bulk-invites']!.head]!.author).toEqual({ kind: 'agent', agent: 'claude-code' });
  });
  test('the cloud run on acme-163 ends with pull request and preview', () => {
    playOut('acme-163');
    expect(thread('acme-163').status).toBe('done');
    const pr = proj().workspaces['acme-163']!.pr!;
    expect(proj().prs[pr]).toMatchObject({ state: 'open', preview: `preview:${pr}` });
    expect(proj().envs[`preview:${pr}`]).toBeDefined();
    expect(proj().tickets['ACME-163']!.column).toBe('c-review');
    expect(sum('acme-163').waiting?.kind).toBe('sign-off');
  });
});

describe('the buttons', () => {
  test('unsaved changes stay in their workspace when switching', () => {
    expect(act.change(P, 'acme-142', { path: ['nodes', 'pricing.card.pro', 'padding'], value: 20 }).ok).toBe(true);
    expect(act.change(P, 'acme-151', [{ path: ['nodes', 'team.invite.submit', 'variant'], value: 'primary' }, { path: ['nodes', 'team.title', 'text'], value: 'Your team' }]).ok).toBe(true);
    expect(sum('acme-142').unsaved).toBe(1);
    expect(sum('acme-151').unsaved).toBe(2);
    expect(getAt(ctx('acme-142').spec, ['nodes', 'pricing.card.pro', 'padding'])).toBe(20);
    expect(getAt(ctx('acme-151').spec, ['nodes', 'pricing.card.pro', 'padding'])).toBe(24);
    expect(getAt(ctx('main').spec, ['nodes', 'pricing.card.pro', 'padding'])).toBe(24);
    expect(getAt(ctx('acme-142').spec, ['nodes', 'team.invite.submit', 'variant'])).toBe('outline');
    const change = proj().workspaces['acme-142']!.working[0]!;
    expect(change.before).toBe(24);
    expect(change.files[0]!.file.endsWith('routes/pricing/PlanCard.tsx')).toBe(true);
    // The same Context object comes back while nothing changes (hooks depend on it).
    expect(ctx('acme-142')).toBe(ctx('acme-142'));
    expect(sum('acme-151')).toBe(sum('acme-151'));
    // The two values were set in one edit, so they undo and redo as one step.
    act.undo(P, 'acme-151');
    expect(sum('acme-151').unsaved).toBe(0);
    act.redo(P, 'acme-151');
    expect(sum('acme-151').unsaved).toBe(2);
    act.discardChanges(P, 'acme-151', [proj().workspaces['acme-151']!.working[1]!.id]);
    expect(sum('acme-151').unsaved).toBe(1);
    act.discardChanges(P, 'acme-151');
    expect(sum('acme-151').unsaved).toBe(0);
    expect(sum('acme-142').unsaved).toBe(1);
  });

  test('start work on ACME-166 creates acme-166 and moves the card; with Robodev it runs in the cloud', () => {
    const res = act.startWork(P, 'ACME-166', { agent: 'robodev' });
    expect(res).toMatchObject({ ok: true, workspace: 'acme-166', created: true });
    expect(proj().workspaces['acme-166']).toMatchObject({ kind: 'ticket', branch: 'robodev/acme-166', cloud: true, ticket: 'ACME-166' });
    expect(proj().tickets['ACME-166']).toMatchObject({ column: 'c-progress', branch: 'robodev/acme-166' });
    expect(act.startWork(P, 'ACME-166')).toMatchObject({ ok: true, workspace: 'acme-166', created: false });
    // The agent proposes a plan and waits.
    playOut('acme-166');
    expect(thread('acme-166').status).toBe('plan-review');
    expect(sum('acme-166')).toMatchObject({ plan: 'draft', waiting: { kind: 'approve-plan' } });
    expect(act.requestPlanChanges(P, 'acme-166', 'Also cover the declined card.')).toBe(true);
    expect(sum('acme-166').plan).toBe('changes-requested');
    expect(thread('acme-166').status).toBe('plan-review');
    expect(act.approvePlan(P, 'acme-166')).toBe(true);
    expect(sum('acme-166').plan).toBe('approved');
    playOut('acme-166');
    expect(thread('acme-166').status).toBe('done');
    expect(ctx('acme-166').spec.features.checkoutSpinner).toBe(true);
    expect(ctx('acme-166').spec.tests['checkout-spinner']).toBeDefined();
    expect(sum('acme-166').pr).toMatchObject({ state: 'open' });
    expect(planOf(ctx('acme-166').spec, 'ACME-166')!.items.every((i) => itemStatus(i, ctx('acme-166').spec) === 'built')).toBe(true);
  });

  test('starting ACME-169 with Claude Code plays its scripted fix; a ticket without a script gets the honest generic one', () => {
    expect(act.startWork(P, 'ACME-169', { agent: 'claude-code' })).toMatchObject({ ok: true, workspace: 'acme-169' });
    expect(proj().envs['local:acme-169']).toBeDefined();
    playOut('acme-169');
    expect(thread('acme-169').status).toBe('done');
    expect(getAt(ctx('acme-169').spec, ['api', 'GET /api/plans', 'flags', 'handlesEmpty'])).toBe(true);
    expect(ctx('acme-169').spec.tests['plans-empty-api']).toBeDefined();
    expect(waitingFor(proj(), me()).some((w) => w.waiting.kind === 'triage')).toBe(false);

    expect(act.startWork(P, 'ACME-167', { agent: 'claude-code' })).toMatchObject({ ok: true, workspace: 'acme-167' });
    playOut('acme-167');
    expect(thread('acme-167').status).toBe('plan-review');
    expect(planOf(ctx('acme-167').spec, 'ACME-167')!.items).toHaveLength(3);
    act.approvePlan(P, 'acme-167');
    playOut('acme-167');
    const last = thread('acme-167').messages.at(-1)!;
    expect(last.kind === 'agent' && last.text).toContain('demo agent');
    expect(last.kind === 'agent' && last.text).toContain('ACME-155');
  });

  test('share then sign off on a fresh scratch workspace puts the change on main and leaves the others 1 behind', () => {
    const started = act.startScratch(P, 'Pricing polish', [{ path: ['nodes', 'pricing.title', 'text'], value: 'Pricing that grows with you' }]);
    expect(started).toEqual({ ok: true, workspace: 'pricing-polish' });
    const ws = 'pricing-polish';
    expect(proj().workspaces[ws]).toMatchObject({ kind: 'scratch', branch: 'studio/pricing-polish' });
    expect(sum(ws).unsaved).toBe(1);
    expect(act.share(P, ws)).toMatchObject({ ok: false, reason: 'unsaved' });
    expect(act.signOff(P, ws)).toMatchObject({ ok: false, reason: 'not-shared' });
    expect(branch(ws).remoteHead).toBeNull();
    const saved = act.save(P, ws);
    // The first Save puts the branch on GitHub; Share then only opens the pull request.
    expect(saved).toMatchObject({ ok: true, pushed: true });
    expect(saved.ok && saved.message).toBe(proj().commits[proj().branches['studio/pricing-polish']!.head]!.message);
    expect(branch(ws).remoteHead).toBe(branch(ws).head);
    expect(sum(ws).pr).toBeUndefined();
    const shared = act.share(P, ws);
    expect(shared).toEqual({ ok: true, pr: 135, opened: true, pushed: 0 });
    expect(act.share(P, ws)).toEqual({ ok: true, pr: 135, opened: false, pushed: 0 });
    expect(proj().prs[135]).toMatchObject({ state: 'open', title: 'Pricing polish', preview: 'preview:135' });
    expect(proj().prs[135]!.checks.map((c) => [c.name, c.status])).toEqual([['Build', 'pending'], ['Unit tests', 'pending'], ['E2E', 'pending'], ['Preview deploy', 'pending']]);
    tick();
    expect(proj().prs[135]!.checks.find((c) => c.name === 'Build')!.status).toBe('pass');
    expect(act.signOffWarnings(P, ws).filter((w) => w.blocking)).toHaveLength(0);
    // An unsaved change blocks, and a later Save pushes because the branch is shared.
    act.change(P, ws, { path: ['nodes', 'pricing.subtitle', 'text'], value: 'Start free.' });
    expect(act.signOff(P, ws)).toMatchObject({ ok: false, reason: 'blocked' });
    expect(act.save(P, ws, 'Shorter subtitle')).toMatchObject({ ok: true, pushed: true, message: 'Shorter subtitle' });
    expect(sum(ws).unpushed).toBe(0);

    const done = act.signOff(P, ws);
    expect(done).toMatchObject({ ok: true, pr: 135 });
    const p = proj();
    expect(getAt(specAt(p, p.branches.main!.head), ['nodes', 'pricing.title', 'text'])).toBe('Pricing that grows with you');
    expect(p.commits[p.branches.main!.head]).toMatchObject({ message: 'Pricing polish (#135)', merged: { pr: 135, branch: 'studio/pricing-polish' } });
    expect(p.prs[135]).toMatchObject({ state: 'merged', mergeCommit: p.branches.main!.head });
    expect(p.workspaces[ws]!.status).toBe('merged');
    expect(p.envs['local:pricing-polish']).toBeUndefined();
    expect(p.envs['preview:135']).toBeUndefined();
    for (const other of ['acme-142', 'acme-151', 'acme-155', 'acme-160', 'acme-163', 'acme-149']) expect(behindCommits(p, p.workspaces[other]!.branch)).toHaveLength(1);
    // They still show the old title until they update.
    expect(getAt(ctx('acme-151').spec, ['nodes', 'pricing.title', 'text'])).toBe('Simple pricing for every team');
    expect(act.updateFromMain(P, 'acme-151')).toEqual({ ok: true, count: 1 });
    expect(getAt(ctx('acme-151').spec, ['nodes', 'pricing.title', 'text'])).toBe('Pricing that grows with you');
    expect(act.change(P, ws, { path: ['nodes', 'pricing.title', 'text'], value: 'x' })).toEqual({ ok: false, editable: { ok: false, reason: 'merged', offer: 'none' } });
  });

  test('the agent player plays ACME-155\'s test answer to the end', () => {
    const q = thread('acme-155').messages.find((m) => m.kind === 'question')!;
    act.setAgentSpeed('paused');
    expect(act.answerQuestion(P, 'acme-155', q.id, 'Update the test').ok).toBe(true);
    expect(thread('acme-155').status).toBe('working');
    tick();
    expect(thread('acme-155').messages.at(-1)!.kind).toBe('question');
    // Live: one step at a time, never ahead of the clock.
    act.setAgentSpeed('live');
    let now = Date.now();
    tick(now);
    expect(thread('acme-155').messages.at(-1)).toMatchObject({ kind: 'agent', text: 'I will keep the new button name and update the test.' });
    tick(now + 10);
    expect(thread('acme-155').messages.at(-1)!.kind).toBe('agent');
    for (let i = 0; i < 30 && thread('acme-155').status === 'working'; i++) tick((now += 2000));
    const t = thread('acme-155');
    expect(t.status).toBe('done');
    expect(t.script).toHaveLength(0);
    expect(t.messages.map((m) => m.kind)).toEqual(['note', 'user', 'work', 'question', 'agent', 'work', 'tests', 'note', 'agent']);
    const work = t.messages[5]!;
    expect(work).toMatchObject({ kind: 'work', status: 'done', title: 'Update the Upgrade test' });
    const p = proj();
    const head = p.commits[p.branches['studio/acme-155-upgrade-test']!.head]!;
    expect(work.kind === 'work' && work.commit).toBe(head.id);
    expect(head).toMatchObject({ message: 'Update Upgrade test for the new button name', author: { kind: 'agent', agent: 'claude-code' } });
    expect(getAt(ctx('acme-155').spec, ['tests', 'upgrade-to-pro', 'steps', 2, 'do', 'name'])).toBe('Upgrade to Pro');
    expect(getAt(ctx('main').spec, ['tests', 'upgrade-to-pro', 'steps', 2, 'do', 'name'])).toBe('Upgrade');
    // The number is the one set aside for ACME-155, whether or not the cloud agent on ACME-163 finished first.
    expect(p.workspaces['acme-155']!.pr).toBe(132);
    expect(p.prs[132]).toMatchObject({ state: 'open', branch: 'studio/acme-155-upgrade-test', title: 'Upgrade test fails after button rename' });
    expect(p.tickets['ACME-155']!.column).toBe('c-review');
    const tests = t.messages[6]!;
    expect(tests.kind === 'tests' && p.runs[tests.run]).toMatchObject({ status: 'pass', by: { kind: 'agent', agent: 'claude-code' } });
    expect(sum('acme-155').waiting?.kind).toBe('sign-off');
  });

  test('the other answer renames the button back instead', () => {
    answer155('app');
    expect(getAt(ctx('acme-155').spec, ['nodes', 'pricing.card.pro.cta', 'text'])).toBe('Upgrade');
    expect(proj().commits[proj().branches['studio/acme-155-upgrade-test']!.head]!.message).toBe('Rename the Pro button back to Upgrade');
  });

  test('plan approval on a branch you have not checked out is a commit on the remote branch', () => {
    const before = proj().branches['studio/acme-160-onboarding-checklist']!;
    expect(act.approvePlan(P, 'acme-160')).toBe(true);
    const b = proj().branches['studio/acme-160-onboarding-checklist']!;
    expect(b.remoteHead).not.toBe(before.remoteHead);
    expect(proj().commits[b.remoteHead!]).toMatchObject({ parent: before.remoteHead, author: { kind: 'person', id: 'u-urban' }, message: 'Approve the change plan' });
    expect(sum('acme-160')).toMatchObject({ plan: 'approved', ahead: 2 });
    expect(planOf(ctx('acme-160').spec, 'ACME-160')).toMatchObject({ status: 'approved', approvedBy: 'u-urban' });
    expect(waitingFor(proj(), me()).some((w) => w.ticket === 'ACME-160')).toBe(false);
  });

  test('review, send back, open locally, park and resume, variants, discard', () => {
    expect(act.reviewPr(P, 'acme-149', 'changes-requested', 'Try 20 instead of 16.')).toBe(true);
    expect(sum('acme-149').pr!.review).toBe('changes-requested');
    expect(proj().tickets['ACME-149']!.column).toBe('c-progress');
    expect(act.reviewPr(P, 'acme-149', 'approved')).toBe(true);
    expect(sum('acme-149').pr!.review).toBe('approved');

    expect(act.sendBack(P, 'acme-142', 'Remove the saving line, it was not planned.')).toBe(true);
    expect(proj().tickets['ACME-142']!.column).toBe('c-progress');
    expect(sum('acme-142').pr!.review).toBe('changes-requested');
    expect(thread('acme-142').messages.at(-1)).toMatchObject({ kind: 'user', text: 'Remove the saving line, it was not planned.' });
    expect(sum('acme-142').waiting).toBeUndefined();

    expect(act.openLocally(P, 'acme-149').ok).toBe(true);
    expect(sum('acme-149').runs).toBe('local');
    expect(proj().envs['local:acme-149']).toBeDefined();
    expect(act.change(P, 'acme-149', { path: ['nodes', 'pricing.card.pro', 'padding'], value: 20 })).toEqual({ ok: true });
    // Both branches now change the Pro card's padding in different ways: no conflict with main yet, but one after the other merges.
    act.change(P, 'acme-151', { path: ['nodes', 'pricing.card.pro', 'padding'], value: 12 });

    expect(act.park(P, 'acme-151')).toMatchObject({ ok: false, reason: 'unsaved' });
    expect(act.save(P, 'acme-151')).toMatchObject({ ok: true, pushed: true });
    expect(act.park(P, 'acme-151')).toMatchObject({ ok: true });
    expect(act.change(P, 'acme-151', { path: ['nodes', 'team.title', 'text'], value: 'x' })).toEqual({ ok: false, editable: { ok: false, reason: 'parked', offer: 'resume' } });
    expect(act.resume(P, 'acme-151')).toBe(true);
    expect(proj().workspaces['acme-151']!.devPort).toBeDefined();

    const variant = act.startVariant(P, 'acme-142', 'Dense cards', [{ path: ['nodes', 'pricing.card.pro', 'padding'], value: 16 }]);
    expect(variant).toMatchObject({ ok: true, workspace: 'dense-cards' });
    expect(proj().workspaces['dense-cards']).toMatchObject({ kind: 'variant', parent: 'acme-142', branch: 'variant/dense-cards' });
    expect(proj().branches['variant/dense-cards']!.base).toBe('studio/acme-142-annual-billing');
    expect(ctx('dense-cards').spec.features.annualBilling).toBe(true);
    expect(pendingMigrations(proj(), 'local:dense-cards', me())).toHaveLength(0);
    expect(act.keepVariant(P, 'dense-cards')).toBe(true);
    expect(proj().workspaces['dense-cards']!.status).toBe('merged');
    expect(getAt(ctx('acme-142').spec, ['nodes', 'pricing.card.pro', 'padding'])).toBe(16);
    expect(sum('acme-142').unpushed).toBe(0);
    expect(getAt(ctx('main').spec, ['nodes', 'pricing.card.pro', 'padding'])).toBe(24);

    // A variant remembers what it varies: the selection it was made from on the parent's canvas, where it is drawn.
    const varies = { routes: ['/pricing'], nodes: ['pricing.card.pro'], label: 'Pro card' };
    const third = act.startVariant(P, 'acme-142', 'Dense again', [{ path: ['nodes', 'pricing.grid', 'gap'], value: 12 }], undefined, varies);
    expect(third.ok && proj().workspaces[third.workspace]).toMatchObject({ kind: 'variant', parent: 'acme-142', branch: 'variant/dense-again', varies, working: [{ by: { kind: 'person', id: 'u-urban' } }] });
    expect(third.ok && act.discardWorkspace(P, third.workspace)).toBe(true);
    const second = act.startVariant(P, 'acme-142', 'Bold title');
    expect(second.ok && act.discardWorkspace(P, second.workspace)).toBe(true);
    expect(act.discardWorkspace(P, 'acme-155')).toBe(true);
    expect(proj().workspaces['acme-155']!.status).toBe('discarded');
    expect(proj().tickets['ACME-155']).toMatchObject({ column: 'c-todo' });
    expect(proj().tickets['ACME-155']!.branch).toBeUndefined();
    expect(proj().envs['local:acme-155']).toBeUndefined();
  });

  test('a conflict is listed, blocks signing off, and either side can win', () => {
    // ACME-149 sets the Pro card padding to 16; ACME-142 polishes it to 20.
    act.change(P, 'acme-142', { path: ['nodes', 'pricing.card.pro', 'padding'], value: 20 });
    expect(act.save(P, 'acme-142').ok).toBe(true);
    expect(act.teammate(P, 'maya-signs-off-149')).toEqual({ ok: true });
    expect(sum('acme-142')).toMatchObject({ behind: 1, waiting: { kind: 'conflict' } });
    const warnings = act.signOffWarnings(P, 'acme-142');
    expect(warnings.find((w) => w.kind === 'conflict')).toMatchObject({ blocking: true });
    expect(act.signOff(P, 'acme-142')).toMatchObject({ ok: false, reason: 'blocked' });
    const blocked = act.updateFromMain(P, 'acme-142');
    expect(blocked.ok).toBe(false);
    if (blocked.ok) return;
    expect(blocked.conflicts).toHaveLength(1);
    expect(blocked.conflicts[0]).toMatchObject({ base: 24, mine: 20, theirs: 16 });
    expect(act.updateFromMain(P, 'acme-142', { [act.conflictKey(blocked.conflicts[0]!)]: 'mine' })).toEqual({ ok: true, count: 1 });
    expect(getAt(ctx('acme-142').spec, ['nodes', 'pricing.card.pro', 'padding'])).toBe(20);
    expect(ctx('acme-142').spec.features.denseCards).toBe(true);
    expect(act.signOffWarnings(P, 'acme-142').some((w) => w.blocking)).toBe(false);
  });

  test('scratch work can get a ticket; tests can be drafted from criteria and accepted', () => {
    const a = act.startScratch(P, 'Checkout copy');
    const b = act.startScratch(P, 'Footer links');
    if (!a.ok || !b.ok) throw new Error('scratch');
    expect(act.attachTicket(P, a.workspace, 'ACME-142')).toMatchObject({ ok: false, reason: 'ticket-taken' });
    expect(act.attachTicket(P, a.workspace, 'ACME-167')).toEqual({ ok: true });
    expect(proj().workspaces[a.workspace]).toMatchObject({ id: 'checkout-copy', kind: 'ticket', ticket: 'ACME-167' });
    expect(proj().tickets['ACME-167']).toMatchObject({ column: 'c-progress', branch: 'studio/checkout-copy' });
    const made = act.createTicketFromWorkspace(P, b.workspace);
    expect(made).toEqual({ ok: true, key: 'ACME-170' });
    expect(proj().workspaces[b.workspace]).toMatchObject({ kind: 'ticket', ticket: 'ACME-170' });
    expect(proj().next.ticket).toBe(171);

    const drafted = act.draftTests(P, 'acme-151');
    expect(drafted).toMatchObject({ ok: true });
    expect(drafted.ok && drafted.added).toHaveLength(4);
    const id = drafted.ok ? drafted.added[0]! : '';
    const draft = ctx('acme-151').spec.tests[id]!;
    expect(draft).toMatchObject({ draft: true, origin: { ticket: 'ACME-151', criterion: 0 } });
    expect(draft.steps.length).toBeGreaterThanOrEqual(3);
    expect(draft.steps[0]!.do).toEqual({ kind: 'goto', route: '/settings/team' });
    expect(run('acme-151', 'all').results.some((r) => r.plan === id)).toBe(false);
    expect(act.acceptDraft(P, 'acme-151', id)).toEqual({ ok: true });
    expect(ctx('acme-151').spec.tests[id]!.draft).toBeUndefined();
    expect(act.draftTests(P, 'acme-151')).toMatchObject({ ok: true, added: [] });
    expect(act.draftTests(P, 'acme-160')).toMatchObject({ ok: false, editable: { offer: 'open-locally' } });
    // ACME-142 has tests for criteria 1 and 3 already.
    const d142 = act.draftTests(P, 'acme-142');
    expect(d142.ok && d142.added).toEqual(['acme-142-criterion-2', 'acme-142-criterion-4']);
  });

  test('a running test run fills in plan by plan', () => {
    act.setAgentSpeed('live');
    const id = act.runTests(P, 'main')!;
    expect(proj().runs[id]).toMatchObject({ status: 'running', results: [], workspace: 'main', branch: 'main', commit: '9a37cff', dirty: false, target: 'local:main' });
    let now = Date.now();
    tick(now);
    expect(proj().runs[id]!.results).toHaveLength(1);
    for (let i = 0; i < 10; i++) tick((now += 1000));
    expect(proj().runs[id]!.status).not.toBe('running');
    expect(proj().runs[id]!.results).toHaveLength(6);
    expect(proj().runs[id]!.queue).toBeUndefined();
    // Unsaved changes are part of what runs, and the run says so.
    act.change(P, 'acme-142', { path: ['nodes', 'pricing.title', 'text'], value: 'Plans' });
    act.setAgentSpeed('fast');
    expect(run('acme-142', ['pricing-three-plans'])).toMatchObject({ dirty: true, target: 'local:acme-142', viewports: ['desktop'] });
  });

  test('Boards', () => {
    expect(act.moveTicket(P, 'ACME-167', 'c-planning')).toBe(true);
    expect(proj().tickets['ACME-167']!.column).toBe('c-planning');
    expect(act.addTicketComment(P, 'ACME-167', 'Start with pricing.')).toBe(true);
    expect(proj().tickets['ACME-167']!.comments.at(-1)).toMatchObject({ by: { kind: 'person', id: 'u-urban' }, text: 'Start with pricing.' });
    expect(act.setAssignees(P, 'ACME-169', ['u-urban'])).toBe(true);
    expect(waitingFor(proj(), me()).some((w) => w.waiting.kind === 'triage')).toBe(false);
    expect(act.setPriority(P, 'ACME-167', 'high')).toBe(true);
    expect(proj().tickets['ACME-167']!.priority).toBe('high');
    expect(act.createTicket(P, { title: 'Receipts by email', type: 'feature' })).toEqual({ ok: true, key: 'ACME-170' });
    expect(proj().tickets['ACME-170']).toMatchObject({ column: 'c-todo', reporter: 'u-urban' });
    expect(proj().activity[0]).toMatchObject({ kind: 'board', ticket: 'ACME-170' });
  });

  test('Backend', () => {
    expect(act.setRow(P, 'local:acme-142', 'plans', 'pro', { price_monthly: 35 })).toEqual({ ok: true });
    expect(proj().envs['local:acme-142']!.rows.plans!.find((r) => r.id === 'pro')!.price_monthly).toBe(35);
    expect(proj().envs['local:acme-155']!.rows.plans!.find((r) => r.id === 'pro')!.price_monthly).toBe(29);
    expect(act.setRow(P, 'staging', 'plans', 'pro', { price_monthly: 35 }).ok).toBe(false);
    expect(act.addRow(P, 'local:acme-142', 'plans', { id: 'max', name: 'Max', price_monthly: 99, price_yearly: 948, features: [], sort: 4 })).toEqual({ ok: true });
    expect(act.deleteRow(P, 'local:acme-142', 'plans', 'max')).toEqual({ ok: true });
    const logs = proj().envs['preview:128']!.logs.length;
    const answer = act.tryApi(P, 'preview:128', 'GET /api/plans');
    expect(answer.status).toBe(500);
    expect(proj().envs['preview:128']!.logs).toHaveLength(logs + 1);
    expect(proj().envs['preview:128']!.logs.at(-1)).toMatchObject({ status: 500, method: 'GET', path: '/api/plans' });
    expect(act.tryApi(P, 'local:acme-142', 'GET /api/plans').status).toBe(200);
    expect(act.deletePreview(P, 'acme-142')).toBe(true);
    expect(proj().envs['preview:128']).toBeUndefined();
    expect(act.createPreview(P, 'acme-142')).toEqual({ ok: true, env: 'preview:128' });
    expect(act.createPreview(P, 'acme-151')).toMatchObject({ ok: false, reason: 'not-shared' });
    expect(act.deploy(P, 'staging')).toMatchObject({ ok: false, reason: 'up-to-date' });
    expect(act.deploy(P, 'production')).toEqual({ ok: true, commit: '9a37cff' });
    expect(proj().envs.production!.commit).toBe('9a37cff');
    const backup = act.addBackup(P, 'staging');
    expect(backup.ok && proj().backend.backups[0]).toMatchObject({ env: 'staging', kind: 'manual' });
    expect(backup.ok && act.restoreBackup(P, backup.id)).toEqual({ ok: true });
  });

  test('projects home', () => {
    const id = act.addProject({ name: 'Field notes', source: 'github', repo: 'povio/field-notes', group: 'Clients' });
    expect(id).toBe('field-notes');
    const s = getState();
    expect(s.projectOrder[0]).toBe('field-notes');
    expect(s.groups).toContain('Clients');
    const p = s.projects[id]!;
    expect(p.board).toBeNull();
    expect(Object.keys(p.tickets)).toHaveLength(0);
    expect(p.backend.linked).toBe(false);
    expect(Object.keys(p.envs)).toHaveLength(0);
    // Studio's setup is saved and pushed on its own branch; main is the repository as it was, read-only.
    const spec = contextFor(p, me(), 'setup').spec;
    expect(Object.keys(spec.routes)).toEqual(['/']);
    expect(spec.nodes['home.title']!.text).toBe('Welcome to Field notes');
    expect(Object.keys(spec.tests)).toEqual(['home-loads']);
    expect(Object.keys(spec.data.tables)).toHaveLength(0);
    expect(Object.keys(contextFor(p, me()).spec.tests)).toEqual([]);
    expect(Object.values(p.commits).map((c) => c.message)).toEqual(['Initial commit', 'Add Pyro Studio']);
    expect(summaryFor(p, me(), 'setup')).toMatchObject({ branch: 'studio/setup', runs: 'local', ahead: 1, behind: 0, unsaved: 0 });
    expect(act.change(id, 'main', { path: ['nodes', 'home.title', 'text'], value: 'Hello' })).toMatchObject({ ok: false, editable: { offer: 'start-branch' } });
    // Share opens its pull request; Sign off puts the setup on main for the whole team.
    expect(act.share(id, 'setup')).toEqual({ ok: true, pr: 1, opened: true, pushed: 0 });
    expect(act.signOff(id, 'setup')).toMatchObject({ ok: true, pr: 1 });
    const merged = getState().projects[id]!;
    expect(merged.workspaces.setup!.status).toBe('merged');
    expect(Object.keys(contextFor(merged, me()).spec.tests)).toEqual(['home-loads']);
    expect(Object.keys(contextFor(merged, me()).spec.studio.pages)).toEqual(['home']);
    expect(merged.commits[merged.branches.main!.head]!.message).toBe('Add Pyro Studio (#1)');
    expect(act.addProject({ name: 'Field notes', source: 'folder' })).toBe('field-notes-2');
    expect(act.renameProject(id, 'Field notebook')).toBe(true);
    expect(act.addGroup('Archive')).toBe(true);
    expect(act.setProjectGroup(id, 'Archive')).toBe(true);
    expect(act.renameGroup('Archive', 'Old')).toBe(true);
    expect(getState().projects[id]).toMatchObject({ name: 'Field notebook', group: 'Old' });
    expect(act.removeGroup('Old')).toBe(true);
    expect(getState().projects[id]!.group).toBeUndefined();
    expect(act.touchProject(id)).toBe(true);
    expect(act.connectBoard(id)).toEqual({ ok: true });
    expect(Object.keys(getState().projects[id]!.tickets)).toHaveLength(4);
    expect(act.connectBoard(id).ok).toBe(false);
    expect(act.startWork(id, 'FIEL-1', { agent: 'claude-code' })).toMatchObject({ ok: true, workspace: 'fiel-1' });
    expect(act.removeProject('field-notes-2')).toBe(true);
    expect(getState().projectOrder).not.toContain('field-notes-2');
    // The Robodev-linked starter has its users table, the shared environments and main's local database.
    const dash = getState().projects['acme-dashboard']!;
    expect(dash.backend.linked).toBe(true);
    expect(Object.keys(contextFor(dash, me()).spec.data.tables)).toEqual(['users']);
    expect(Object.keys(dash.envs).sort()).toEqual(['local:main', 'production', 'staging']);
  });

  test('stopping the agent holds its turn until it is told to continue', () => {
    act.setAgentSpeed('live');
    expect(act.stopAgent(P, 'acme-151')).toBe(true);
    expect(thread('acme-151').status).toBe('stopped');
    expect(thread('acme-151').messages.at(-1)).toMatchObject({ kind: 'work', status: 'stopped' });
    const count = thread('acme-151').messages.length;
    tick(Date.now() + 60_000);
    expect(thread('acme-151').messages).toHaveLength(count);
    act.setAgentSpeed('fast');
    expect(act.sendMessage(P, 'acme-151', 'continue').ok).toBe(true);
    playOut('acme-151');
    expect(thread('acme-151').status).toBe('done');
    expect(ctx('acme-151').spec.features.pendingInvites).toBe(true);
  });
});

describe('the assistant', () => {
  test('Cmd K changes a named element as unsaved changes, and says what it did', () => {
    const before = branch('acme-151').head;
    expect(ask(P, 'acme-151', 'make the invite button primary')).toMatchObject({ changes: 1, did: ['Invite button variant outline → primary'] });
    expect(getAt(ctx('acme-151').spec, ['nodes', 'team.invite.submit', 'variant'])).toBe('primary');
    const change = proj().workspaces['acme-151']!.working[0]!;
    expect(change.by).toEqual({ kind: 'agent', agent: 'claude-code' });
    expect(change.files[0]!.file.endsWith('routes/settings/InviteForm.tsx')).toBe(true);
    // Unsaved until you press Save: nothing was committed.
    expect(sum('acme-151').unsaved).toBe(1);
    expect(branch('acme-151').head).toBe(before);

    expect(ask(P, 'acme-142', 'pro card padding 16')).toMatchObject({ changes: 1 });
    expect(getAt(ctx('acme-142').spec, ['nodes', 'pricing.card.pro', 'padding'])).toBe(16);
    expect(ask(P, 'acme-142', 'rename the Pro button to Get Pro')).toMatchObject({ changes: 1 });
    expect(getAt(ctx('acme-142').spec, ['nodes', 'pricing.card.pro.cta', 'text'])).toBe('Get Pro');
    expect(ask(P, 'acme-142', 'hide the badge')).toMatchObject({ changes: 1 });
    expect(getAt(ctx('acme-142').spec, ['nodes', 'pricing.card.pro.badge', 'hidden'])).toBe(true);
    expect(ask(P, 'acme-142', 'padding 12', { node: 'pricing.card.team' })).toMatchObject({ changes: 1 });
    expect(getAt(ctx('acme-142').spec, ['nodes', 'pricing.card.team', 'padding'])).toBe(12);
    expect(sum('acme-142').unsaved).toBe(4);
  });
  test('changes tokens and data, starts a variant, runs and drafts tests', () => {
    expect(ask(P, 'acme-142', 'primary colour #7C3AED')).toMatchObject({ changes: 1 });
    expect(ctx('acme-142').spec.tokens['--color-primary']).toBe('#7c3aed');
    expect(ask(P, 'acme-142', 'radius 8')).toMatchObject({ changes: 1 });
    expect(ctx('acme-142').spec.tokens['--radius-md']).toBe('8px');
    expect(ask(P, 'acme-151', 'add a column expires_at timestamp to invites')).toMatchObject({ changes: 1, goto: { mode: 'backend' } });
    expect(ctx('acme-151').spec.data.tables.invites!.columns.expires_at).toMatchObject({ type: 'timestamp' });
    expect(pendingMigrations(proj(), 'local:acme-151', me())).toHaveLength(1);
    expect(ask(P, 'acme-151', 'add a table notes with title text, pinned boolean')).toMatchObject({ changes: 1 });
    expect(Object.keys(ctx('acme-151').spec.data.tables.notes!.columns)).toEqual(['id', 'title', 'pinned', 'created_at']);
    const variant = ask(P, 'acme-142', 'try a denser variant');
    // A variant shows on the parent's canvas, beside the screen it changes.
    expect(variant.goto).toMatchObject({ workspace: 'acme-142', mode: 'design' });
    expect(ctx('dense-cards').spec.features.denseCards).toBe(true);
    expect(ctx('acme-142').spec.features.denseCards).toBe(false);
    // A theme change reaches every screen, so every plan that opens a screen as it is counts as related now.
    const ran = ask(P, 'acme-142', 'run related tests');
    expect(proj().runs[ran.goto!.run!]!.results).toHaveLength(6);
    const ran149 = ask(P, 'acme-149', 'run related tests');
    // A teammate's branch runs against its preview. pr-131 has the sample data, so only the Upgrade test fails there, as on main.
    expect(proj().runs[ran149.goto!.run!]).toMatchObject({ target: 'preview:131', status: 'fail' });
    expect(counts(proj().runs[ran149.goto!.run!]!)).toEqual({ pass: 1, fail: 1 });
    expect(proj().runs[ran149.goto!.run!]!.results).toHaveLength(2);
    const all = ask(P, 'main', 'run the tests');
    expect(proj().runs[all.goto!.run!]!.results).toHaveLength(6);
    expect(ask(P, 'acme-151', 'draft tests from the criteria')).toMatchObject({ changes: 4, goto: { mode: 'test' } });
  });
  test('offers what to do instead where the workspace cannot be edited', () => {
    const res = ask(P, 'main', 'pro card padding 16');
    expect(res).toMatchObject({ editable: { ok: false, reason: 'base', offer: 'start-branch' }, carry: [{ path: ['nodes', 'pricing.card.pro', 'padding'], value: 16 }] });
    expect(res.changes).toBeUndefined();
    expect(proj().workspaces.main!.working).toHaveLength(0);
    expect(ask(P, 'acme-149', 'hide the badge')).toMatchObject({ editable: { offer: 'open-locally' } });
    expect(ask(P, 'acme-163', 'primary colour #000000')).toMatchObject({ editable: { reason: 'cloud' } });
  });
  test('answers questions from the model, and is honest about the rest', () => {
    expect(ask(P, 'acme-142', 'what changed here?').answer).toContain('against main');
    expect(ask(P, 'acme-142', 'why is the test failing?').answer).toContain('Upgrade to Pro from pricing');
    const touching = ask(P, 'main', 'which tickets touch pricing?').answer;
    expect(touching).toContain('ACME-142');
    expect(touching).toContain('ACME-149');
    expect(touching).not.toContain('ACME-151');
    const waiting = ask(P, 'main', 'what is waiting for me?');
    expect(waiting.answer).toContain('5 things are waiting');
    expect(waiting.goto).toMatchObject({ workspace: 'acme-155' });
    const other = ask(P, 'acme-142', 'write me a poem about pricing');
    expect(other.answer).toContain('demo agent');
    expect(other.changes).toBeUndefined();
  });
});

describe('save pushes, share opens the pull request', () => {
  test('every Save commits and pushes; with a teammate\'s commits incoming it commits here and says to Pull first', () => {
    act.change(P, 'acme-155', { path: ['nodes', 'pricing.title', 'text'], value: 'Plans' });
    const first = act.save(P, 'acme-155');
    expect(first).toMatchObject({ ok: true, pushed: true });
    expect(first.ok && first.text).toBeUndefined();
    expect(branch('acme-155').remoteHead).toBe(first.ok ? first.commit : '');
    expect(sum('acme-155')).toMatchObject({ unsaved: 0, unpushed: 0, ahead: 1 });
    // Share only opens the pull request, and refuses what cannot be shared.
    act.change(P, 'acme-155', { path: ['nodes', 'pricing.subtitle', 'text'], value: 'Start free.' });
    expect(act.share(P, 'acme-155')).toMatchObject({ ok: false, reason: 'unsaved' });
    act.discardChanges(P, 'acme-155');
    expect(act.share(P, 'acme-155')).toMatchObject({ ok: true, opened: true, pushed: 0 });
    const empty = act.startScratch(P, 'Empty idea');
    expect(empty.ok && act.share(P, empty.workspace)).toMatchObject({ ok: false, reason: 'nothing' });
    expect(act.save(P, 'acme-155')).toMatchObject({ ok: false, reason: 'nothing' });

    // Maya pushes to ACME-151. Your next Save is a commit on your machine only, until you Pull.
    expect(act.teammate(P, 'maya-pushes-151')).toEqual({ ok: true });
    act.change(P, 'acme-151', { path: ['nodes', 'team.title', 'text'], value: 'Your team' });
    const held = act.save(P, 'acme-151');
    expect(held).toMatchObject({ ok: true, pushed: false });
    expect(held.ok && held.text).toBe('Saved on this machine, not pushed yet. Maya pushed 1 commit to this branch. Pull first.');
    expect(headOf('acme-151')).toMatchObject({ author: { kind: 'person', id: 'u-urban' }, message: 'Team title text "Team" → "Your team"' });
    expect(sum('acme-151')).toMatchObject({ unsaved: 0, unpushed: 1, incoming: 1 });
    expect(act.share(P, 'acme-151')).toMatchObject({ ok: false, reason: 'incoming' });
    // Pull brings her commit in under yours, and yours is pushed.
    expect(act.pull(P, 'acme-151')).toEqual({ ok: true, count: 1, pushed: 1 });
    expect(sum('acme-151')).toMatchObject({ unpushed: 0, incoming: 0 });
    expect(getAt(ctx('acme-151').spec, ['nodes', 'team.invite', 'gap'])).toBe(12);
    expect(getAt(ctx('acme-151').spec, ['nodes', 'team.title', 'text'])).toBe('Your team');
    expect(act.share(P, 'acme-151')).toMatchObject({ ok: true, opened: true, pushed: 0 });
  });

  test('a Save on a shared branch re-runs the checks, and an agent turn pushes its commit', () => {
    tick();
    expect(proj().prs[128]!.checks.every((c) => c.status !== 'pending')).toBe(true);
    act.change(P, 'acme-142', { path: ['nodes', 'pricing.card.pro', 'padding'], value: 12 });
    expect(act.save(P, 'acme-142')).toMatchObject({ ok: true, pushed: true });
    expect(proj().prs[128]!.checks.every((c) => c.status === 'pending')).toBe(true);
    expect(proj().envs['preview:128']!.commit).toBe(branch('acme-142').head);
    playOut('acme-151');
    expect(headOf('acme-151')).toMatchObject({ message: 'Pending invites list with Resend and Revoke', author: { kind: 'agent', agent: 'claude-code' } });
    expect(branch('acme-151').remoteHead).toBe(branch('acme-151').head);
  });
});

describe('the chat in Build is an agent', () => {
  const B151 = 'studio/acme-151-bulk-invites';
  test('a follow-up is an agent turn: work with steps, a pushed commit by the agent, closing words', () => {
    playOut('acme-151');
    const before = branch('acme-151').head;
    const count = thread('acme-151').messages.length;
    const res = act.sendMessage(P, 'acme-151', 'make the invite button primary');
    expect(res.ok && res.reply).toMatchObject({ changes: 1, did: ['Invite button variant outline → primary'] });
    expect(res.ok && res.turn?.startsWith('chat-')).toBe(true);
    const t = thread('acme-151');
    expect(t.status).toBe('done');
    expect(t.script).toHaveLength(0);
    expect(t.messages.slice(count).map((m) => m.kind)).toEqual(['user', 'work', 'agent']);
    const head = headOf('acme-151');
    expect(head).toMatchObject({ parent: before, message: 'Invite button variant outline → primary', author: { kind: 'agent', agent: 'claude-code' } });
    expect(head.changes.map((c) => c.path.join('/'))).toEqual(['nodes/team.invite.submit/variant']);
    expect(head.changes[0]!.files[0]!.file.endsWith('routes/settings/InviteForm.tsx')).toBe(true);
    const work = t.messages.at(-2)!;
    expect(work).toMatchObject({ kind: 'work', status: 'done', commit: head.id, title: 'Invite button variant outline → primary' });
    expect(work.kind === 'work' && work.steps.map((x) => [x.text, x.status])).toEqual([['Read InviteForm.tsx', 'done'], ['Invite button variant outline → primary', 'done'], ['Check that it still builds', 'done']]);
    expect(work.kind === 'work' && work.raw.map((x) => x.tool)).toEqual(['Read', 'Edit', 'Bash']);
    const last = t.messages.at(-1)!;
    expect(last.kind === 'agent' && last.text).toBe(`Done: Invite button variant outline → primary. It is one commit on ${B151}.`);
    // Committed and pushed: nothing is left unsaved, and GitHub has it.
    expect(sum('acme-151')).toMatchObject({ unsaved: 0, unpushed: 0 });
    expect(branch('acme-151').remoteHead).toBe(head.id);
    expect(getAt(ctx('acme-151').spec, ['nodes', 'team.invite.submit', 'variant'])).toBe('primary');
    expect(proj().activity.some((a) => a.kind === 'commit' && a.text === 'Invite button variant outline → primary' && a.by.kind === 'agent')).toBe(true);
    // Asking for what is already there changes nothing.
    const again = act.sendMessage(P, 'acme-151', 'make the invite button primary');
    expect(again.ok && again.reply).toMatchObject({ changes: 0 });
    expect(again.ok && again.turn).toBeUndefined();
    expect(branch('acme-151').head).toBe(head.id);
    // Several changes are one commit; a data change says what it means for the database.
    const col = act.sendMessage(P, 'acme-151', 'add a column expires_at timestamp to invites', ['route:/settings/team']);
    expect(col.ok && col.reply).toMatchObject({ changes: 1, goto: { workspace: 'acme-151', mode: 'backend' } });
    expect(headOf('acme-151').message).toBe('Add column expires_at (timestamp) to invites');
    expect(pendingMigrations(proj(), 'local:acme-151', me())).toHaveLength(1);
    const drafts = act.sendMessage(P, 'acme-151', 'draft tests from the criteria');
    expect(drafts.ok && drafts.reply).toMatchObject({ changes: 4 });
    expect(headOf('acme-151').changes).toHaveLength(4);
    expect(headOf('acme-151').message.split('\n')[0]).toContain('and 3 more changes');
    // Questions and requests that are not edits are answered in one message, as Cmd K answers them.
    const asked = act.sendMessage(P, 'acme-151', 'what changed here?');
    expect(asked.ok && asked.reply!.answer).toContain('against main');
    expect(thread('acme-151').messages.slice(-2).map((m) => m.kind)).toEqual(['user', 'agent']);
    // Your own unsaved edit stays unsaved on top of what the agent commits.
    act.change(P, 'acme-151', { path: ['nodes', 'team.title', 'text'], value: 'Your team' });
    expect(act.sendMessage(P, 'acme-151', 'hide the team subtitle').ok).toBe(true);
    expect(sum('acme-151')).toMatchObject({ unsaved: 1, unpushed: 0 });
    expect(getAt(ctx('acme-151').spec, ['nodes', 'team.subtitle', 'hidden'])).toBe(true);
    expect(getAt(ctx('acme-151').spec, ['nodes', 'team.title', 'text'])).toBe('Your team');
  });

  test('a follow-up plays over time, waits behind the turn in progress, and hands the thread back to an open question', () => {
    act.setAgentSpeed('live');
    // The agent on ACME-151 is busy with "Pending invites list": the follow-up is queued behind it.
    const res = act.sendMessage(P, 'acme-151', 'make the invite button primary');
    expect(thread('acme-151').script.map((x) => x.id)).toEqual(['acme-151-pending', res.ok ? res.turn! : '']);
    expect(branchCommits(proj(), B151)).toHaveLength(4);
    tick();
    expect(thread('acme-151').status).toBe('working');
    playLive('acme-151');
    expect(thread('acme-151').status).toBe('done');
    expect(branchCommits(proj(), B151).slice(-2).map((c) => c.message)).toEqual(['Pending invites list with Resend and Revoke', 'Invite button variant outline → primary']);
    expect(thread('acme-151').messages.filter((m) => m.kind === 'work').every((m) => m.kind === 'work' && m.status === 'done')).toBe(true);

    // The agent on ACME-155 waits for an answer. A follow-up plays step by step, then the question is open again.
    act.sendMessage(P, 'acme-155', 'pro card padding 20');
    expect(thread('acme-155').status).toBe('working');
    tick(Date.now() + 5000);
    expect(thread('acme-155').messages.at(-1)).toMatchObject({ kind: 'work', status: 'running' });
    expect(branchCommits(proj(), 'studio/acme-155-upgrade-test')).toHaveLength(0);
    playLive('acme-155');
    expect(thread('acme-155').status).toBe('question');
    expect(headOf('acme-155').message).toBe('Pro card padding 24 → 20');
    expect(waitingFor(proj(), me())[0]).toMatchObject({ ticket: 'ACME-155', waiting: { kind: 'answer' } });
    // An answer given while another follow-up is still in flight does not cut it in half.
    act.sendMessage(P, 'acme-155', 'hide the badge');
    answer155('test');
    expect(thread('acme-155').status).toBe('done');
    expect(branchCommits(proj(), 'studio/acme-155-upgrade-test').map((c) => c.message)).toEqual(['Pro card padding 24 → 20', 'Hide Pro badge', 'Update Upgrade test for the new button name']);
    expect(thread('acme-155').messages.some((m) => m.kind === 'work' && m.status === 'running')).toBe(false);
  });

  test('where the workspace cannot be edited the reply says why and what to press, and nothing changes', () => {
    const untouched = proj().branches;
    const main = act.sendMessage(P, 'main', 'pro card padding 16');
    expect(main.ok && main.reply).toMatchObject({ editable: { ok: false, reason: 'base', offer: 'start-branch' }, carry: [{ path: ['nodes', 'pricing.card.pro', 'padding'], value: 16 }] });
    expect(main.ok && main.reply!.answer).toContain('Start a branch');
    expect(main.ok && main.turn).toBeUndefined();
    expect(thread('main').messages.map((m) => m.kind)).toEqual(['user', 'agent']);
    const theirs = act.sendMessage(P, 'acme-149', 'hide the badge');
    expect(theirs.ok && theirs.reply).toMatchObject({ editable: { reason: 'preview', offer: 'open-locally' } });
    expect(theirs.ok && theirs.reply!.answer).toContain('Open locally');
    const cloud = act.sendMessage(P, 'acme-163', 'primary colour #000000');
    expect(cloud.ok && cloud.reply).toMatchObject({ editable: { reason: 'cloud', offer: 'open-locally' } });
    expect(act.park(P, 'acme-155').ok).toBe(true);
    const parked = act.sendMessage(P, 'acme-155', 'pro card padding 16');
    expect(parked.ok && parked.reply).toMatchObject({ editable: { reason: 'parked', offer: 'resume' } });
    expect(parked.ok && parked.reply!.answer).toContain('Resume');
    expect(proj().branches).toBe(untouched);
    for (const ws of ['main', 'acme-149', 'acme-163', 'acme-155']) expect(proj().workspaces[ws]!.working).toHaveLength(0);
  });
});

describe('sample data', () => {
  test('pr-131 has it and pr-128 does not until it is loaded; a cloud agent loads it into the preview it creates', () => {
    const rows = (env: string, table: string) => proj().envs[env]!.rows[table]!.length;
    expect(hasSampleData(proj().envs['preview:131'])).toBe(true);
    expect(hasSampleData(proj().envs['preview:128'])).toBe(false);
    expect([rows('preview:128', 'users'), rows('preview:128', 'plans'), rows('preview:128', 'teams')]).toEqual([6, 0, 0]);
    expect(act.tryApi(P, 'preview:128', 'GET /api/plans').status).toBe(500);
    expect(act.loadSampleData(P, 'staging')).toMatchObject({ ok: false, reason: 'read-only' });
    expect(act.loadSampleData(P, 'preview:999')).toMatchObject({ ok: false });
    const staging = proj().envs.staging;
    expect(act.loadSampleData(P, 'preview:128')).toEqual({ ok: true, added: 17 });
    // Fixture rows for every table, fitted to this branch's schema: the yearly price is backfilled, the interval gets its default.
    expect(Object.fromEntries(Object.entries(proj().envs['preview:128']!.rows).map(([t, r]) => [t, r.length]))).toEqual({ users: 6, teams: 2, team_members: 6, plans: 3, subscriptions: 2, invoices: 4 });
    expect(proj().envs['preview:128']!.rows.plans!.find((r) => r.id === 'pro')).toMatchObject({ price_monthly: 29, price_yearly: 276 });
    expect(proj().envs['preview:128']!.rows.subscriptions![0]!.interval).toBe('month');
    expect(hasSampleData(proj().envs['preview:128'])).toBe(true);
    expect(act.tryApi(P, 'preview:128', 'GET /api/plans').status).toBe(200);
    expect(proj().envs['preview:128']!.logs.some((l) => l.message.startsWith('Loaded sample data: teams 2'))).toBe(true);
    expect(proj().activity.some((a) => a.text === 'Loaded sample data into pr-128' && a.kind === 'deploy')).toBe(true);
    expect(proj().envs.staging).toBe(staging);
    expect(act.loadSampleData(P, 'preview:128')).toEqual({ ok: true, added: 0 });
    // A row someone changed is kept: loading again only adds what is missing.
    expect(act.setRow(P, 'preview:128', 'plans', 'pro', { price_monthly: 35 }).ok).toBe(true);
    expect(act.deleteRow(P, 'preview:128', 'plans', 'team').ok).toBe(true);
    expect(act.loadSampleData(P, 'preview:128')).toEqual({ ok: true, added: 1 });
    expect(proj().envs['preview:128']!.rows.plans!.find((r) => r.id === 'pro')!.price_monthly).toBe(35);

    // The Robodev agent on ACME-163: its last turn opens the pull request and fills the preview.
    playOut('acme-163');
    const pr = proj().workspaces['acme-163']!.pr!;
    expect(hasSampleData(proj().envs[`preview:${pr}`])).toBe(true);
    expect(proj().envs[`preview:${pr}`]!.rows.teams![0]).toMatchObject({ name: 'Acme', storage_used: 0 });
    const work = thread('acme-163').messages.findLast((m) => m.kind === 'work')!;
    expect(work.kind === 'work' && work.steps.at(-1)).toMatchObject({ text: 'Load sample data into the preview', status: 'done' });
    // The same ticket script started with a local agent does not claim it.
    act.startWork(P, 'ACME-166', { agent: 'robodev' });
    expect(thread('acme-166').script[1]!.work!.steps.at(-1)!.text).toBe('Load sample data into the preview');
    act.startWork(P, 'ACME-169', { agent: 'claude-code' });
    expect(thread('acme-169').script.some((turn) => turn.work?.steps.some((x) => x.text.includes('sample data')))).toBe(false);
  });
});

describe('teammates (the one-seat demo)', () => {
  const ids = ['maya-pushes-151', 'maya-signs-off-149', 'ana-reviews-142', 'ci-finishes'];
  const can = (id: string) => act.teammateActionsFor(P).find((a) => a.id === id)!;
  test('the list says who does what and whether it can happen now', () => {
    expect(act.TEAMMATE_ACTIONS.map((a) => [a.id, a.who])).toEqual([[ids[0], 'u-maya'], [ids[1], 'u-maya'], [ids[2], 'u-ana'], [ids[3], 'ci']]);
    expect(act.TEAMMATE_ACTIONS.every((a) => a.label.length > 5)).toBe(true);
    expect(act.teammateActionsFor(P).map((a) => [a.id, a.available, a.why])).toEqual(ids.map((id) => [id, true, undefined]));
    expect(act.teammate(P, 'nope')).toMatchObject({ ok: false, reason: 'unknown' });
    expect(act.teammateActionsFor('portfolio-site').every((a) => !a.available && !!a.why)).toBe(true);
    expect(act.teammate('portfolio-site', 'ci-finishes')).toMatchObject({ ok: false });
  });
  test('Maya pushes to ACME-151: 1 incoming until Pull, and the agent keeps working meanwhile', () => {
    const before = branch('acme-151');
    expect(act.teammate(P, ids[0]!)).toEqual({ ok: true });
    const b = branch('acme-151');
    expect(b.head).toBe(before.head);
    expect(b.remoteHead).not.toBe(before.remoteHead);
    const hers = proj().commits[b.remoteHead!]!;
    expect(hers).toMatchObject({ parent: before.head, message: 'Tighten the invite form', author: { kind: 'person', id: 'u-maya' } });
    expect(hers.changes).toMatchObject([{ path: ['nodes', 'team.invite', 'gap'], after: 12, title: 'Invite form gap 16 → 12', layer: 'screen' }]);
    expect(hers.changes[0]!.files[0]!.file.endsWith('routes/settings/InviteForm.tsx')).toBe(true);
    expect(sum('acme-151')).toMatchObject({ incoming: 1, unpushed: 0 });
    expect(getAt(ctx('acme-151').spec, ['nodes', 'team.invite', 'gap'])).toBeUndefined();
    expect(proj().activity[0]).toMatchObject({ by: { kind: 'person', id: 'u-maya' }, kind: 'commit', workspace: 'acme-151', ticket: 'ACME-151', text: 'Pushed "Tighten the invite form" to studio/acme-151-bulk-invites' });
    expect(can(ids[0]!)).toMatchObject({ available: false, why: 'Maya has pushed that commit already.' });
    expect(act.teammate(P, ids[0]!)).toMatchObject({ ok: false, reason: 'unavailable' });
    // The agent's turn ends in a commit that cannot be pushed yet.
    playOut('acme-151');
    expect(sum('acme-151')).toMatchObject({ incoming: 1, unpushed: 1 });
    expect(act.pull(P, 'acme-151')).toEqual({ ok: true, count: 1, pushed: 1 });
    expect(sum('acme-151')).toMatchObject({ incoming: 0, unpushed: 0 });
    expect(getAt(ctx('acme-151').spec, ['nodes', 'team.invite', 'gap'])).toBe(12);
    expect(ctx('acme-151').spec.features.pendingInvites).toBe(true);
    expect(can(ids[0]!).available).toBe(false);
    // Parked or gone, there is nothing to push to.
    resetDemo();
    act.setAgentSpeed('fast');
    act.park(P, 'acme-151');
    expect(can(ids[0]!)).toMatchObject({ available: false, why: 'ACME-151 has no active workspace.' });
  });
  test('Maya signs off ACME-149: you only review it; her merge leaves the others 1 behind', () => {
    const refused = act.signOff(P, 'acme-149');
    expect(refused).toMatchObject({ ok: false, reason: 'not-yours' });
    expect(!refused.ok && refused.text).toBe('This is Maya\'s pull request, so Maya signs it off. Approve it or request changes instead.');
    expect(proj().prs[131]!.state).toBe('open');
    expect(act.reviewPr(P, 'acme-149', 'approved')).toBe(true);
    expect(waitingFor(proj(), me()).some((w) => w.ticket === 'ACME-149')).toBe(false);
    expect(act.teammate(P, ids[1]!)).toEqual({ ok: true });
    const p = proj();
    expect(p.prs[131]).toMatchObject({ state: 'merged', mergeCommit: p.branches.main!.head });
    expect(p.commits[p.branches.main!.head]).toMatchObject({ author: { kind: 'person', id: 'u-maya' }, message: 'Dense plan cards (#131)', merged: { pr: 131, ticket: 'ACME-149' } });
    expect(p.tickets['ACME-149']!.column).toBe('c-done');
    expect(p.workspaces['acme-149']!.status).toBe('merged');
    expect(p.envs['preview:131']).toBeUndefined();
    for (const other of ['acme-142', 'acme-151', 'acme-155', 'acme-163', 'acme-160']) expect(sum(other).behind).toBe(1);
    const signed = p.activity.find((a) => a.kind === 'pr' && a.ticket === 'ACME-149')!;
    expect(signed).toMatchObject({ by: { kind: 'person', id: 'u-maya' } });
    expect(signed.text).toContain('Signed off #131');
    // CI follows her merge as it follows yours: main's tests ran at the merge commit, and only the Upgrade test fails there.
    expect(latestRun(p, 'main')).toMatchObject({ by: { kind: 'ci' }, commit: p.branches.main!.head, target: 'staging', status: 'fail' });
    expect(p.activity.slice(0, 3).map((a) => a.text)).toEqual(['1 of 6 tests failed on main', `Deployed ${p.branches.main!.head} to Staging`, signed.text]);
    expect(can(ids[1]!)).toMatchObject({ available: false, why: 'ACME-149 is not open any more.' });
    expect(act.teammate(P, ids[1]!)).toMatchObject({ ok: false, reason: 'unavailable' });
    // Your own pull request is yours to sign off, and so is the one of a cloud agent you started.
    expect(act.signOff(P, 'acme-142').ok).toBe(true);
    playOut('acme-163');
    expect(act.signOff(P, 'acme-163').ok).toBe(true);
  });
  test('Ana reviews ACME-142: a comment on the card and a change requested on #128', () => {
    expect(sum('acme-142').waiting?.kind).toBe('sign-off');
    expect(act.teammate(P, ids[2]!)).toEqual({ ok: true });
    const p = proj();
    expect(p.prs[128]!.reviews).toMatchObject([{ by: 'u-ana', state: 'changes-requested', note: 'Show the saving in the toggle label too' }]);
    expect(p.tickets['ACME-142']!.comments.at(-1)).toMatchObject({ by: { kind: 'person', id: 'u-ana' } });
    expect(p.tickets['ACME-142']!.comments.at(-1)!.text).toContain('Show the saving in the toggle label too');
    expect(p.tickets['ACME-142']!.column).toBe('c-progress');
    expect(sum('acme-142')).toMatchObject({ pr: { review: 'changes-requested' } });
    expect(sum('acme-142').waiting).toBeUndefined();
    expect(p.activity.slice(0, 2).map((a) => [a.kind, a.by])).toEqual([['pr', { kind: 'person', id: 'u-ana' }], ['comment', { kind: 'person', id: 'u-ana' }]]);
    expect(act.signOffWarnings(P, 'acme-142').find((w) => w.kind === 'review')!.text).toBe('Ana asked for changes: Show the saving in the toggle label too.');
    expect(can(ids[2]!)).toMatchObject({ available: false, why: 'Ana has asked for that change already.' });
  });
  test('CI finishes: every pending check gets its outcome now', () => {
    expect(proj().prs[128]!.checks.map((c) => c.status)).toEqual(['pass', 'pass', 'fail', 'pending']);
    expect(act.teammate(P, ids[3]!)).toEqual({ ok: true });
    expect(proj().prs[128]!.checks.map((c) => c.status)).toEqual(['pass', 'pass', 'fail', 'pass']);
    expect(proj().activity[0]).toMatchObject({ by: { kind: 'ci' }, kind: 'pr', ticket: 'ACME-142', text: 'Checks finished on #128: 1 of 4 fails' });
    expect(can(ids[3]!)).toMatchObject({ available: false, why: 'No checks are running.' });
    expect(act.teammate(P, ids[3]!)).toMatchObject({ ok: false, reason: 'unavailable' });
    // A new pull request's checks are pending until CI is done with them.
    act.setAgentSpeed('paused');
    act.change(P, 'acme-155', { path: ['nodes', 'pricing.title', 'text'], value: 'Plans' });
    act.save(P, 'acme-155');
    const shared = act.share(P, 'acme-155');
    expect(can(ids[3]!).available).toBe(true);
    expect(act.teammate(P, ids[3]!)).toEqual({ ok: true });
    expect(shared.ok && proj().prs[shared.pr]!.checks.map((c) => c.status)).toEqual(['pass', 'pass', 'fail', 'pass']);
    expect(proj().activity[0]).toMatchObject({ by: { kind: 'ci' }, kind: 'pr', ticket: 'ACME-155' });
  });
});

describe('start work, park, and the smaller actions', () => {
  test('"Plan first": the card goes to Planning, no agent starts, and the plan is an empty draft on the pushed branch', () => {
    const res = act.startWork(P, 'ACME-167', { agent: 'claude-code', planOnly: true });
    expect(res).toMatchObject({ ok: true, workspace: 'acme-167', created: true });
    expect(res.ok && res.thread).toBeUndefined();
    const ws = proj().workspaces['acme-167']!;
    expect(ws).toMatchObject({ kind: 'ticket', cloud: false, threads: [], checkedOutBy: ['u-urban'] });
    expect(proj().tickets['ACME-167']).toMatchObject({ column: 'c-planning', branch: ws.branch });
    expect(planOf(ctx('acme-167').spec, 'ACME-167')).toEqual({ ticket: 'ACME-167', status: 'draft', items: [] });
    expect(headOf('acme-167')).toMatchObject({ message: 'Plan: dark mode for pricing and checkout', author: { kind: 'person', id: 'u-urban' } });
    expect(sum('acme-167')).toMatchObject({ plan: 'draft', ahead: 1, unpushed: 0, unsaved: 0 });
    expect(sum('acme-167').agent).toBeUndefined();
    expect(sum('acme-167').waiting).toBeUndefined();
    expect(proj().envs['local:acme-167']).toBeDefined();
    // The plan is there to edit, like any file on the branch.
    expect(act.change(P, 'acme-167', { path: ['studio', 'plans', 'ACME-167', 'items'], value: [{ id: 'dark', layer: 'screen', op: 'change', target: '/pricing', title: 'Dark values for the colour tokens', effects: [] }] })).toEqual({ ok: true });
    expect(planOf(ctx('acme-167').spec, 'ACME-167')!.items).toHaveLength(1);
    // Without the option the card goes to In Progress, as before.
    expect(act.startWork(P, 'ACME-166')).toMatchObject({ ok: true, created: true });
    expect(proj().tickets['ACME-166']!.column).toBe('c-progress');
    expect(planOf(ctx('acme-166').spec, 'ACME-166')).toBeUndefined();
    // A board without a column titled "Planning": the card stays where it is.
    const id = act.addProject({ name: 'Field notes', source: 'folder' });
    act.connectBoard(id);
    expect(act.startWork(id, 'FIEL-1', { planOnly: true })).toMatchObject({ ok: true, created: true });
    expect(getState().projects[id]!.tickets['FIEL-1']).toMatchObject({ column: 'c-todo' });
    expect(Object.keys(contextFor(getState().projects[id]!, me(), 'fiel-1').spec.studio.plans)).toEqual(['FIEL-1']);
  });

  test('park refuses unsaved changes, stops the agent and frees the local database; resume brings it back migrated', () => {
    act.change(P, 'acme-151', { path: ['nodes', 'team.title', 'text'], value: 'Your team' });
    const refused = act.park(P, 'acme-151');
    expect(refused).toEqual({ ok: false, reason: 'unsaved', text: 'Save or discard your 1 unsaved change first.' });
    expect(proj().workspaces['acme-151']!.status).toBe('active');
    expect(proj().envs['local:acme-151']).toBeDefined();
    act.discardChanges(P, 'acme-151');
    expect(thread('acme-151').status).toBe('working');
    expect(act.park(P, 'acme-151')).toEqual({ ok: true, stopped: true });
    expect(proj().workspaces['acme-151']).toMatchObject({ status: 'parked' });
    expect(proj().workspaces['acme-151']!.devPort).toBeUndefined();
    expect(thread('acme-151').status).toBe('stopped');
    expect(thread('acme-151').messages.at(-1)).toMatchObject({ kind: 'note' });
    expect(proj().envs['local:acme-151']).toBeUndefined();
    expect(sum('acme-151').status).toBe('parked');
    tick(Date.now() + 60_000);
    expect(thread('acme-151').status).toBe('stopped');
    expect(act.park(P, 'acme-151')).toMatchObject({ ok: false, reason: 'not-active' });
    expect(act.park(P, 'main')).toMatchObject({ ok: false, reason: 'base' });
    expect(act.park(P, 'acme-149')).toMatchObject({ ok: false, reason: 'not-local' });
    expect(act.park(P, 'nope')).toMatchObject({ ok: false, reason: 'missing' });
    // What is on GitHub and Robodev stays: the pull request and its preview.
    expect(act.park(P, 'acme-142')).toEqual({ ok: true, stopped: false });
    expect(proj().prs[128]!.state).toBe('open');
    expect(proj().envs['preview:128']).toBeDefined();
    expect(proj().envs['local:acme-142']).toBeUndefined();

    expect(act.resume(P, 'acme-151')).toBe(true);
    expect(act.resume(P, 'acme-151')).toBe(false);
    const env = proj().envs['local:acme-151']!;
    expect(env.schema.tables.invites).toBeDefined();
    expect(env.rows.invites).toEqual([]);
    expect(pendingMigrations(proj(), 'local:acme-151', me())).toHaveLength(0);
    expect(proj().workspaces['acme-151']).toMatchObject({ status: 'active' });
    expect(env.url).toBe(`http://localhost:${proj().workspaces['acme-151']!.devPort}`);
    // The agent stays stopped until it is told to go on.
    expect(thread('acme-151').status).toBe('stopped');
    expect(act.sendMessage(P, 'acme-151', 'continue').ok).toBe(true);
    playOut('acme-151');
    expect(thread('acme-151').status).toBe('done');
    expect(act.resume(P, 'acme-142')).toBe(true);
    expect(proj().envs['local:acme-142']!.rows.plans!.find((r) => r.id === 'pro')!.price_yearly).toBe(276);
    expect(pendingMigrations(proj(), 'local:acme-142', me())).toHaveLength(0);
  });

  test('updateTicket, canvas comments, who changed what, theme', () => {
    expect(act.updateTicket(P, 'ACME-166', { title: 'Spinner on Pay', design: 'requested', milestone: undefined })).toBe(true);
    expect(proj().tickets['ACME-166']).toMatchObject({ title: 'Spinner on Pay', design: 'requested', type: 'feature' });
    expect('milestone' in proj().tickets['ACME-166']!).toBe(false);
    expect(proj().activity[0]).toMatchObject({ kind: 'board', ticket: 'ACME-166', text: 'Edited ACME-166: title, milestone, design review', by: { kind: 'person', id: 'u-urban' } });
    expect(act.updateTicket(P, 'ACME-166', { title: 'Spinner on Pay' })).toBe(false);
    expect(act.updateTicket(P, 'ACME-999', { title: 'x' })).toBe(false);
    const brief = { ...proj().tickets['ACME-142']!.brief, criteria: ['Pricing shows a Monthly/Yearly switch.'] };
    expect(act.updateTicket(P, 'ACME-142', { title: 'Yearly billing', summary: 'Pay yearly.', brief, type: 'plan', milestone: 'm-25' })).toBe(true);
    expect(proj().tickets['ACME-142']).toMatchObject({ title: 'Yearly billing', summary: 'Pay yearly.', type: 'plan', milestone: 'm-25', column: 'c-review' });
    expect(proj().tickets['ACME-142']!.brief.criteria).toHaveLength(1);
    expect(proj().workspaces['acme-142']!.title).toBe('Yearly billing');

    // Comments are allowed on a teammate's branch: commenting is not editing.
    const id = act.addComment(P, 'acme-149', { text: 'Too tight on desktop?', route: '/pricing', viewport: 'desktop', node: 'pricing.card.pro', x: 0.5, y: 0.4 });
    expect(id).not.toBe('');
    const list = () => proj().workspaces['acme-149']!.comments;
    expect(list()).toMatchObject([{ id, by: 'u-urban', text: 'Too tight on desktop?', route: '/pricing', viewport: 'desktop', node: 'pricing.card.pro', x: 0.5, y: 0.4 }]);
    expect(proj().activity[0]).toMatchObject({ kind: 'comment', workspace: 'acme-149', ticket: 'ACME-149', text: 'Commented on ACME-149 (#131): Too tight on desktop?' });
    expect(act.replyComment(P, 'acme-149', id, ' Try 20. ')).toBe(true);
    expect(list()[0]!.replies).toMatchObject([{ by: 'u-urban', text: 'Try 20.' }]);
    expect(act.resolveComment(P, 'acme-149', id, true)).toBe(true);
    expect(list()[0]!.resolved).toBe(true);
    expect(act.resolveComment(P, 'acme-149', id, true)).toBe(false);
    expect(act.resolveComment(P, 'acme-149', id, false)).toBe(true);
    expect(act.replyComment(P, 'acme-149', 'nope', 'x')).toBe(false);
    expect(act.replyComment(P, 'acme-149', id, '  ')).toBe(false);
    expect(act.addComment(P, 'acme-149', { text: '  ', route: '/pricing', x: 0, y: 0 })).toBe('');
    expect(act.addComment(P, 'nope', { text: 'x', route: '/pricing', x: 0, y: 0 })).toBe('');
    const second = act.addComment(P, 'acme-149', { text: 'And the gap?', route: '/pricing', x: 0.2, y: 0.2 });
    expect(act.deleteComment(P, 'acme-149', id)).toBe(true);
    expect(list().map((c) => c.id)).toEqual([second]);
    expect(act.deleteComment(P, 'acme-149', id)).toBe(false);
    expect(proj().workspaces['acme-149']!.working).toHaveLength(0);

    // Who changed this value last: the commit, and who made it.
    const cta = ['nodes', 'pricing.card.pro.cta', 'text'];
    expect(act.whoChanged(P, 'main', cta)).toMatchObject({ commit: { id: 'a1b2c3d', message: 'Clearer CTA on the Pro card' }, author: 'Maya Kovac' });
    expect(act.whoChanged(P, 'main', cta)!.unsaved).toBeUndefined();
    expect(lastChangeOf(proj(), '9a37cff', cta)!.id).toBe('a1b2c3d');
    expect(lastChangeOf(proj(), '9a37cff', ['nodes', 'pricing.card.pro.cta'])!.id).toBe('a1b2c3d');
    expect(lastChangeOf(proj(), '4e1f9a2', cta)).toBeUndefined();
    expect(lastChangeOf(proj(), null, cta)).toBeUndefined();
    expect(act.whoChanged(P, 'main', ['tokens', '--radius-lg'])).toMatchObject({ commit: { id: '9a37cff' }, author: 'Urban L.' });
    expect(act.whoChanged(P, 'main', ['nodes', 'pricing.title', 'text'])).toBeUndefined();
    // On a branch: its own commits come first, then main's history under it.
    expect(act.whoChanged(P, 'acme-142', ['features', 'annualBilling'])).toMatchObject({ commit: { message: 'Billing toggle on pricing, yearly by default' }, author: 'Claude Code' });
    expect(act.whoChanged(P, 'acme-142', cta)!.commit.id).toBe('a1b2c3d');
    expect(act.whoChanged(P, 'acme-149', ['nodes', 'pricing.grid', 'gap'])).toMatchObject({ commit: { message: 'Denser plan cards' }, author: 'Maya Kovac' });
    // An unsaved change is the newest one: it is yours and not a commit yet.
    act.change(P, 'acme-142', { path: cta, value: 'Get Pro' });
    expect(act.whoChanged(P, 'acme-142', cta)).toMatchObject({ unsaved: true, author: 'Urban L.', commit: { id: 'unsaved', parent: branch('acme-142').head } });
    expect(act.whoChanged(P, 'acme-142', cta)!.commit.changes).toHaveLength(1);

    expect(getState().ui.theme).toBeUndefined();
    act.setTheme('dark');
    expect(getState().ui.theme).toBe('dark');
    act.setTheme('system');
    expect(JSON.parse(JSON.stringify(getState())).ui.theme).toBe('system');
  });
});

describe('the assistant takes you places', () => {
  test('opens tickets, workspaces and modes with a goto, and changes nothing', () => {
    const before = proj();
    expect(ask(P, 'main', 'open ACME-151').goto).toEqual({ workspace: 'acme-151', ticket: 'ACME-151' });
    expect(ask(P, 'acme-151', 'switch to main')).toMatchObject({ answer: 'Switching to main.', goto: { workspace: 'main' } });
    expect(ask(P, 'acme-151', 'show the data model').goto).toEqual({ workspace: 'acme-151', mode: 'backend' });
    expect(ask(P, 'acme-142', 'open the tests').goto).toEqual({ workspace: 'acme-142', mode: 'test' });
    expect(ask(P, 'main', 'open the tests of ACME-142').goto).toEqual({ workspace: 'acme-142', ticket: 'ACME-142', mode: 'test' });
    expect(ask(P, 'acme-142', 'go to the canvas').goto).toEqual({ workspace: 'acme-142', mode: 'design' });
    expect(ask(P, 'acme-142', 'open the demos').goto).toEqual({ workspace: 'acme-142', mode: 'demo' });
    expect(ask(P, 'main', 'show the tours').goto).toEqual({ workspace: 'main', mode: 'demo' });
    expect(ask(P, 'acme-142', 'open the overview').goto).toEqual({ mode: 'overview' });
    // A ticket whose work has not started opens on main, in focus.
    expect(ask(P, 'acme-142', 'open ACME-166')).toMatchObject({ goto: { ticket: 'ACME-166', mode: 'build' } });
    expect(ask(P, 'acme-142', 'open ACME-166').goto!.workspace).toBeUndefined();
    expect(ask(P, 'main', 'open ACME-999').answer).toBe('There is no ticket ACME-999.');
    expect(proj()).toBe(before);
    // "show the badge" is still about an element, and "show the plan" is a place, not the billing plan card.
    expect(ask(P, 'acme-142', 'hide the badge')).toMatchObject({ changes: 1 });
    expect(ask(P, 'acme-142', 'show the badge').goto).toBeUndefined();
    expect(getAt(ctx('acme-142').spec, ['nodes', 'pricing.card.pro.badge', 'hidden'])).toBe(false);
    expect(ask(P, 'acme-142', 'show the plan').goto).toEqual({ workspace: 'acme-142', mode: 'build' });
    expect(ask(P, 'acme-142', 'show the badge')).toMatchObject({ changes: 0 });
  });
  test('starts work on a ticket, and loads sample data into the preview', () => {
    const started = ask(P, 'main', 'start work on ACME-166');
    expect(started).toMatchObject({ did: ['Started work on ACME-166'], goto: { workspace: 'acme-166', ticket: 'ACME-166', mode: 'build' } });
    expect(proj().workspaces['acme-166']).toMatchObject({ kind: 'ticket', cloud: false, threads: [] });
    expect(proj().tickets['ACME-166']!.column).toBe('c-progress');
    const again = ask(P, 'main', 'start work on ACME-166');
    expect(again.did).toBeUndefined();
    expect(again.goto).toMatchObject({ workspace: 'acme-166' });
    expect(ask(P, 'main', 'start work on ACME-167 with the Robodev agent').goto).toMatchObject({ workspace: 'acme-167' });
    expect(proj().workspaces['acme-167']).toMatchObject({ cloud: true, branch: 'robodev/acme-167' });
    expect(thread('acme-167').agent).toBe('robodev');
    expect(ask(P, 'main', 'start work on ACME-999').answer).toBe('There is no ticket ACME-999.');

    expect(ask(P, 'acme-151', 'load sample data').answer).toContain('no preview yet');
    expect(hasSampleData(proj().envs['preview:128'])).toBe(false);
    const loaded = ask(P, 'acme-142', 'load sample data');
    expect(loaded).toMatchObject({ did: ['Loaded sample data into pr-128'], goto: { workspace: 'acme-142', mode: 'backend' } });
    expect(hasSampleData(proj().envs['preview:128'])).toBe(true);
    expect(ask(P, 'acme-142', 'load sample data').answer).toBe('pr-128 already has the sample data.');
    // The same from the chat, and for a teammate's preview: a preview is shared, loading data is not an edit.
    resetDemo();
    act.setAgentSpeed('fast');
    const res = act.sendMessage(P, 'acme-142', 'load sample data');
    expect(res.ok && res.reply).toMatchObject({ did: ['Loaded sample data into pr-128'] });
    expect(thread('acme-142').messages.slice(-2).map((m) => m.kind)).toEqual(['user', 'agent']);
    expect(hasSampleData(proj().envs['preview:128'])).toBe(true);
  });
});

describe('persistence', () => {
  test('state survives a JSON round trip, and the buttons still work', () => {
    act.change(P, 'acme-142', { path: ['nodes', 'pricing.card.pro', 'padding'], value: 20 });
    const before = getState();
    const copy = JSON.parse(JSON.stringify(before));
    expect(copy).toEqual(JSON.parse(JSON.stringify(before)));
    loadState(copy);
    expect(getState().projects[P]).not.toBe(before.projects[P]);
    expect(getAt(ctx('acme-142').spec, ['nodes', 'pricing.card.pro', 'padding'])).toBe(20);
    expect(sum('acme-142')).toMatchObject({ unsaved: 1, behind: 0, pr: { number: 128 } });
    expect(waitingFor(proj(), me())).toHaveLength(5);
    expect(act.save(P, 'acme-142')).toMatchObject({ ok: true, pushed: true });
    answer155('test');
    expect(thread('acme-155').status).toBe('done');
    playOut('acme-151');
    expect(ctx('acme-151').spec.features.pendingInvites).toBe(true);
    expect(act.signOff(P, 'acme-155').ok).toBe(true);
    expect(act.updateFromMain(P, 'acme-142')).toEqual({ ok: true, count: 1 });
    expect(act.startWork(P, 'ACME-166', { agent: 'robodev' })).toMatchObject({ ok: true, workspace: 'acme-166' });
    expect(run('acme-142', 'related').results).toHaveLength(4);
    // A document from another version is replaced by the seed on load, not read.
    expect(getState().version).toBe(VERSION);
    expect(VERSION).toBeGreaterThan(2);
  });
  test('a queued follow-up, a teammate\'s push, comments and the theme survive the round trip', () => {
    act.setAgentSpeed('paused');
    const queued = act.sendMessage(P, 'acme-155', 'pro card padding 20');
    act.teammate(P, 'maya-pushes-151');
    const comment = act.addComment(P, 'acme-149', { text: 'Too tight?', route: '/pricing', node: 'pricing.card.pro', x: 0.5, y: 0.5 });
    act.setTheme('dark');
    expect(act.startWork(P, 'ACME-167', { planOnly: true }).ok).toBe(true);
    expect(act.park(P, 'acme-142').ok).toBe(true);
    const before = getState();
    const copy = JSON.parse(JSON.stringify(before));
    // Nothing in the document is lost by writing it out: no undefined values, no functions, no cycles.
    const strip = (v: unknown): unknown => (Array.isArray(v) ? v.map(strip) : v && typeof v === 'object' ? Object.fromEntries(Object.entries(v).filter(([, x]) => x !== undefined).map(([k, x]) => [k, strip(x)])) : v);
    expect(copy).toEqual(strip(before));
    loadState(copy);
    expect(getState().ui.theme).toBe('dark');
    expect(sum('acme-151')).toMatchObject({ incoming: 1, unpushed: 0 });
    expect(proj().workspaces['acme-149']!.comments.map((c) => c.id)).toEqual([comment]);
    expect(planOf(ctx('acme-167').spec, 'ACME-167')).toEqual({ ticket: 'ACME-167', status: 'draft', items: [] });
    expect(thread('acme-155').script[0]!.id).toBe(queued.ok ? queued.turn! : '');
    act.setAgentSpeed('fast');
    playOut('acme-155');
    expect(thread('acme-155').status).toBe('question');
    expect(headOf('acme-155')).toMatchObject({ message: 'Pro card padding 24 → 20', author: { kind: 'agent', agent: 'claude-code' } });
    expect(branch('acme-155').remoteHead).toBe(branch('acme-155').head);
    expect(act.pull(P, 'acme-151')).toMatchObject({ ok: true, count: 1 });
    expect(act.resume(P, 'acme-142')).toBe(true);
    expect(pendingMigrations(proj(), 'local:acme-142', me())).toHaveLength(0);
    // Maya has pushed already, and the clock finished the checks while the follow-up played.
    expect(act.teammateActionsFor(P).map((a) => a.available)).toEqual([false, true, true, false]);
  });
});

describe('fix round: accounts, boards, logs, share, variants, main, plans', () => {
  const AGENT: Author = { kind: 'agent', agent: 'claude-code' };
  test('setAccount signs an account in or out; only GitHub has a user name', () => {
    expect(getState().accounts.codex).toEqual({ signedIn: false });
    act.setAccount('codex', true);
    expect(getState().accounts.codex).toEqual({ signedIn: true });
    act.setAccount('github', false);
    expect(getState().accounts.github).toEqual({ signedIn: false });
    act.setAccount('github', true, 'maya-k');
    expect(getState().accounts.github).toEqual({ signedIn: true, user: 'maya-k' });
    act.setAccount('github', false);
    act.setAccount('github', true);
    expect(getState().accounts.github).toEqual({ signedIn: true, user: 'urban-l' });
    act.setAccount('boards', false, 'ignored');
    expect(getState().accounts.boards).toEqual({ signedIn: false });
    // Nothing changes when it is already so, and the others are left alone.
    const before = getState().accounts;
    act.setAccount('claude', true);
    expect(getState().accounts).toBe(before);
    expect(getState().accounts.robodev).toEqual({ signedIn: true });
    expect(JSON.parse(JSON.stringify(getState())).accounts).toEqual(getState().accounts);
  });

  test('connectBoard with a board picked in Boards: its key and title, the same four starter tickets', () => {
    const id = act.addProject({ name: 'Field notes', source: 'folder' });
    expect(act.connectBoard(id, { key: 'web', title: 'Website board' })).toEqual({ ok: true });
    const p = () => getState().projects[id]!;
    expect(p().board).toMatchObject({ key: 'WEB', title: 'Website board' });
    expect(Object.keys(p().tickets)).toEqual(['WEB-1', 'WEB-2', 'WEB-3', 'WEB-4']);
    expect(p().tickets['WEB-1']).toMatchObject({ title: 'A clearer headline on the home page', column: 'c-todo' });
    expect(p().activity[0]!.text).toBe('Connected Povio Boards: Website board (WEB)');
    // New tickets and work on them use the key.
    expect(act.createTicket(id, { title: 'Contact page' })).toEqual({ ok: true, key: 'WEB-5' });
    expect(act.startWork(id, 'WEB-1')).toMatchObject({ ok: true, workspace: 'web-1' });
    expect(p().workspaces['web-1']!.branch).toBe('studio/web-1-clearer-headline-home');
    expect(act.connectBoard(id, { key: 'other', title: 'Other' })).toMatchObject({ ok: false, reason: 'connected' });
    expect(act.connectBoard('nope', { key: 'x', title: 'y' }).ok).toBe(false);
  });

  test('logs: an entry is linked to a ticket with the others like it, or a ticket is filed from it', () => {
    const logs = (env: string) => proj().envs[env]!.logs;
    const declined = logs('staging').find((l) => l.status === 402)!;
    const signIn = logs('staging').find((l) => l.status === 401)!;
    expect(declined.ticket).toBeUndefined();
    expect(act.linkLogToTicket(P, 'staging', declined.id, 'ACME-166')).toBe(true);
    expect(logs('staging').filter((l) => l.ticket === 'ACME-166').map((l) => [l.method, l.path, l.status])).toEqual([['POST', '/api/checkout', 402]]);
    expect(logs('staging').find((l) => l.id === signIn.id)!.ticket).toBeUndefined();
    expect(proj().activity[0]).toMatchObject({ kind: 'board', ticket: 'ACME-166', text: 'Linked 1 log entry of Staging to ACME-166' });
    // Already so, an entry or a ticket that is not there: nothing happens.
    const same = proj();
    expect(act.linkLogToTicket(P, 'staging', declined.id, 'ACME-166')).toBe(false);
    expect(act.linkLogToTicket(P, 'staging', 'nope', 'ACME-166')).toBe(false);
    expect(act.linkLogToTicket(P, 'staging', declined.id, 'ACME-999')).toBe(false);
    expect(act.linkLogToTicket(P, 'nowhere', declined.id, 'ACME-166')).toBe(false);
    expect(proj()).toBe(same);
    // Every entry of that endpoint and status moves together: pr-128's three 500s on /api/plans.
    const crash = logs('preview:128').find((l) => l.status === 500 && l.path === '/api/plans')!;
    expect(act.linkLogToTicket(P, 'preview:128', crash.id, 'ACME-142')).toBe(true);
    expect(logs('preview:128').filter((l) => l.ticket === 'ACME-142')).toHaveLength(3);
    expect(logs('preview:128').some((l) => l.ticket === 'ACME-169')).toBe(false);
    expect(act.linkLogToTicket(P, 'preview:128', crash.id, 'ACME-169')).toBe(true);

    // The same error again is that known ticket: it is not filed twice.
    expect(act.tryApi(P, 'preview:128', 'GET /api/plans').status).toBe(500);
    expect(logs('preview:128').at(-1)!.ticket).toBe('ACME-169');
    expect(act.createTicketFromLog(P, 'preview:128', logs('preview:128').at(-1)!.id)).toMatchObject({ ok: false, reason: 'filed' });
    expect(act.createTicketFromLog(P, 'preview:128', 'nope')).toMatchObject({ ok: false, reason: 'missing' });
    // A new ticket from an entry nobody filed.
    const filed = act.createTicketFromLog(P, 'staging', signIn.id);
    expect(filed).toEqual({ ok: true, key: 'ACME-170' });
    expect(proj().tickets['ACME-170']).toMatchObject({ title: 'Error 401 on POST /api/auth/sign-in on staging', type: 'error', priority: 'high', reporter: 'u-urban', assignees: [], column: 'c-todo' });
    expect(proj().tickets['ACME-170']!.brief.problem).toContain('The error: "Email or password is not right".');
    expect(proj().tickets['ACME-170']!.brief.problem).toContain('The call came from the Sign in screen (/login).');
    expect(logs('staging').find((l) => l.id === signIn.id)!.ticket).toBe('ACME-170');
    expect(waitingFor(proj(), me()).some((w) => w.ticket === 'ACME-170' && w.waiting.kind === 'triage')).toBe(true);
    expect(act.createTicketFromLog(P, 'staging', signIn.id)).toMatchObject({ ok: false, reason: 'filed', text: 'This is already filed as ACME-170.' });
    expect(act.createTicketFromLog('portfolio-site', 'staging', signIn.id).ok).toBe(false);
  });

  test('share keeps the title and the description written in the dialog on the pull request', () => {
    act.change(P, 'acme-155', { path: ['nodes', 'pricing.title', 'text'], value: 'Plans' });
    expect(act.save(P, 'acme-155').ok).toBe(true);
    const body = 'Shorter headline.\n\nPlease check it on a phone.';
    const res = act.share(P, 'acme-155', { title: 'Shorter pricing headline', body, reviewers: ['u-jon'] });
    expect(res).toMatchObject({ ok: true, opened: true });
    expect(res.ok && proj().prs[res.pr]).toMatchObject({ title: 'Shorter pricing headline', body, reviews: [{ by: 'u-jon', state: 'requested' }] });
    // Sharing again answers with the same pull request and leaves what was written.
    expect(act.share(P, 'acme-155', { body: 'Another text' })).toMatchObject({ ok: true, opened: false });
    expect(res.ok && proj().prs[res.pr]!.body).toBe(body);
    // Without a description it is written from the ticket and the changes.
    expect(act.share(P, 'acme-151')).toMatchObject({ ok: true, opened: true });
    expect(proj().prs[proj().workspaces['acme-151']!.pr!]!.body).toContain('ACME-151: Admins paste several emails');
    expect(proj().prs[proj().workspaces['acme-151']!.pr!]!.body).toContain('\n- Turn on: Invite form takes several emails and one role');
  });

  test('the assistant makes a variant from any edit it understands, its changes unsaved as the assistant\'s', () => {
    const renamed = ask(P, 'acme-142', 'try a variant where the Pro button says Get Pro');
    expect(renamed).toMatchObject({ did: ['Made variant "Pro button says Get Pro"'], changes: 1, goto: { workspace: 'acme-142', mode: 'design', route: '/pricing' } });
    expect(renamed.answer).toContain('1 unsaved change: Pro button text "Upgrade to Pro" → "Get Pro"');
    const v = proj().workspaces['pro-button-says-get-pro']!;
    expect(v).toMatchObject({ kind: 'variant', parent: 'acme-142', title: 'Pro button says Get Pro', branch: 'variant/pro-button-says-get-pro', ticket: 'ACME-142', owner: 'u-urban' });
    expect(v.working.map((c) => [c.path.join('/'), c.after, c.by])).toEqual([['nodes/pricing.card.pro.cta/text', 'Get Pro', AGENT]]);
    expect(getAt(ctx('pro-button-says-get-pro').spec, ['nodes', 'pricing.card.pro.cta', 'text'])).toBe('Get Pro');
    // The work it stands next to is untouched.
    expect(getAt(ctx('acme-142').spec, ['nodes', 'pricing.card.pro.cta', 'text'])).toBe('Upgrade to Pro');
    expect(sum('acme-142').unsaved).toBe(0);
    expect(proj().activity[0]).toMatchObject({ kind: 'workspace', by: AGENT, text: 'Started variant "Pro button says Get Pro" of Annual billing toggle on pricing' });
    expect(act.whoChanged(P, 'pro-button-says-get-pro', ['nodes', 'pricing.card.pro.cta', 'text'])).toMatchObject({ unsaved: true, author: 'Claude Code' });

    const violet = ask(P, 'acme-142', 'try a variant with a violet primary colour');
    expect(violet.goto).toMatchObject({ workspace: 'acme-142', mode: 'design' });
    expect(proj().workspaces['violet-primary-colour']).toMatchObject({ kind: 'variant', parent: 'acme-142' });
    expect(ctx('violet-primary-colour').spec.tokens['--color-primary']).toBe('#7c3aed');
    expect(proj().workspaces['violet-primary-colour']!.working.map((c) => [c.title, c.by])).toEqual([['Primary colour #2f6bff → #7c3aed', AGENT]]);
    expect(ctx('acme-142').spec.tokens['--color-primary']).toBe('#2f6bff');

    const dense = ask(P, 'acme-142', 'try a denser variant');
    expect(dense).toMatchObject({ did: ['Made variant "Dense cards"'], changes: 5, goto: { workspace: 'acme-142', mode: 'design', route: '/pricing' } });
    expect(proj().workspaces['dense-cards']!.working.every((c) => c.by.kind === 'agent')).toBe(true);
    // Other ways to say it, and other edits.
    // Each one shows on the parent's canvas (the answer goes there), beside the screen it changes.
    expect(ask(P, 'acme-151', 'a variant: hide the team subtitle').goto).toMatchObject({ workspace: 'acme-151', mode: 'design', route: '/settings/team' });
    expect(proj().workspaces['hide-team-subtitle']).toMatchObject({ kind: 'variant', parent: 'acme-151' });
    expect(ask(P, 'acme-151', 'make an orange variant').goto).toMatchObject({ workspace: 'acme-151', mode: 'design' });
    expect(ctx('orange').spec.tokens['--color-primary']).toBe('#e8590c');
    expect(ask(P, 'acme-151', 'try a variant where the invite button is primary').goto).toMatchObject({ workspace: 'acme-151', mode: 'design', route: '/settings/team' });
    expect(getAt(ctx('invite-button-primary').spec, ['nodes', 'team.invite.submit', 'variant'])).toBe('primary');
    // A kept variant lands on its parent's branch.
    expect(act.keepVariant(P, 'violet-primary-colour')).toBe(true);
    expect(ctx('acme-142').spec.tokens['--color-primary']).toBe('#7c3aed');

    // What it cannot understand makes no workspace, and neither does an edit asked for in place.
    const count = Object.keys(proj().workspaces).length;
    expect(ask(P, 'acme-142', 'try a variant with dancing unicorns').answer).toContain('I could not tell what the variant should change');
    expect(ask(P, 'acme-142', 'try a variant').answer).toContain('Tell me what the variant should change');
    expect(ask(P, 'acme-142', 'try a variant with open ACME-151').goto).toBeUndefined();
    expect(Object.keys(proj().workspaces)).toHaveLength(count);
    // On main it offers a branch and hands the edits over.
    expect(ask(P, 'main', 'try a variant with a red primary colour')).toMatchObject({ editable: { ok: false, offer: 'start-branch' }, carry: [{ path: ['tokens', '--color-primary'], value: '#d8432f' }] });
    expect(Object.keys(proj().workspaces)).toHaveLength(count);
  });

  test('colour names: violet, green, orange, red and black for tokens and "primary colour"', () => {
    const token = (text: string, name: string) => {
      expect(ask(P, 'acme-155', text)).toMatchObject({ changes: 1 });
      return ctx('acme-155').spec.tokens[name];
    };
    expect(token('make the primary colour green', '--color-primary')).toBe('#14803d');
    expect(token('primary colour violet', '--color-primary')).toBe('#7c3aed');
    expect(token('a red primary', '--color-primary')).toBe('#d8432f');
    expect(token('brand colour orange', '--color-primary')).toBe('#e8590c');
    expect(token('background black', '--color-background')).toBe('#16181d');
    // Asking for what is already so changes nothing: main's text colour is that black.
    expect(ask(P, 'acme-155', 'text colour black')).toMatchObject({ changes: 0 });
    expect(token('border colour #AABBCC', '--color-border')).toBe('#aabbcc');
    // "primary" without a colour is still a button's style, and a colour it does not know is asked for.
    expect(ask(P, 'acme-155', 'make the Pro button outline')).toMatchObject({ did: ['Pro button variant primary → outline'] });
    expect(ctx('acme-155').spec.tokens['--color-primary']).toBe('#e8590c');
    expect(ask(P, 'acme-155', 'primary colour teal').answer).toContain('or by name: violet, green, orange, red, black');
    expect(ask(P, 'acme-155', 'the Pro button says Go Pro')).toMatchObject({ did: ['Pro button text "Upgrade to Pro" → "Go Pro"'] });
  });

  test('main has a local database: your tests and Backend start on it, CI stays on staging', () => {
    const local = () => proj().envs['local:main']!;
    expect(local()).toMatchObject({ kind: 'local', name: 'Local', workspace: 'main', branch: 'main', writable: true, url: 'http://localhost:5173', status: 'running' });
    expect(local().schema).toEqual(ctx('main').spec.data);
    expect(Object.fromEntries(Object.entries(local().rows).map(([t, r]) => [t, r.length]))).toEqual({ users: 6, teams: 2, team_members: 6, plans: 3, subscriptions: 2, invoices: 4 });
    expect(local().logs[0]!.message).toBe('Local database created from main at 9a37cff, with sample data');
    expect(envFor(proj(), proj().workspaces.main!, me())!.id).toBe('local:main');
    expect(pendingMigrations(proj(), 'local:main', me())).toHaveLength(0);
    // CI's seeded run is CI's, against staging. Yours goes to Local.
    expect(latestRun(proj(), 'main')).toMatchObject({ by: { kind: 'ci' }, target: 'staging' });
    const mine = run('main');
    expect(mine).toMatchObject({ target: 'local:main', by: { kind: 'person', id: 'u-urban' }, branch: 'main', commit: '9a37cff' });
    expect(counts(mine)).toEqual({ pass: 5, fail: 1 });
    // It is your database: a row changed there is what main shows and tests, and staging is as it was.
    expect(act.setRow(P, 'local:main', 'plans', 'pro', { price_monthly: 35 })).toEqual({ ok: true });
    expect(result(run('main', ['checkout-declined']), 'checkout-declined')).toMatchObject({ status: 'fail', failedAt: 1 });
    expect(proj().envs.staging!.rows.plans!.find((r) => r.id === 'pro')!.price_monthly).toBe(29);
    expect(act.setRow(P, 'local:main', 'plans', 'pro', { price_monthly: 29 })).toEqual({ ok: true });
    expect(act.tryApi(P, 'local:main', 'GET /api/plans').status).toBe(200);
    // main cannot be parked, so its database stays.
    expect(act.park(P, 'main')).toMatchObject({ ok: false, reason: 'base' });
    // Signing work off into main brings its migrations to main's local database; CI deploys main to staging with them.
    expect(pendingMigrations(proj(), 'staging', me())).toHaveLength(0);
    expect(act.signOff(P, 'acme-142').ok).toBe(true);
    expect(pendingMigrations(proj(), 'local:main', me())).toHaveLength(0);
    expect(local().rows.plans!.find((r) => r.id === 'pro')!.price_yearly).toBe(276);
    expect(local().logs.at(-1)!.message).toContain('Applied 2 migrations');
    expect(pendingMigrations(proj(), 'staging', me())).toHaveLength(0);
    expect(proj().envs.staging).toMatchObject({ commit: proj().branches.main!.head });
    expect(proj().envs.staging!.rows.plans!.find((r) => r.id === 'pro')!.price_yearly).toBe(276);
    expect(proj().envs.production!.commit).toBe('4e1f9a2');
    const after = run('main');
    expect(after.target).toBe('local:main');
    expect(result(after, 'yearly-billing').status).toBe('pass');
    expect(result(after, 'checkout-yearly').status).toBe('pass');
    expect(result(after, 'checkout-declined').status).toBe('pass');
  });

  test('editing an approved plan puts it back to draft until it is approved again', () => {
    const KEY = 'ACME-151';
    const plan = () => planOf(ctx('acme-151').spec, KEY)!;
    expect(plan().status).toBe('approved');
    expect(act.change(P, 'acme-151', { path: ['studio', 'plans', KEY, 'items', 0, 'title'], value: 'Add the invites table' })).toEqual({ ok: true });
    expect(proj().workspaces['acme-151']!.working.map((c) => c.title)).toEqual(['Plan: change "Add table invites"', 'Plan changed, needs approval again']);
    expect(plan().status).toBe('draft');
    // Saved, the card's plan needs you again.
    expect(act.save(P, 'acme-151')).toMatchObject({ ok: true });
    expect(sum('acme-151')).toMatchObject({ plan: 'draft', waiting: { kind: 'approve-plan' } });
    expect(act.approvePlan(P, 'acme-151')).toBe(true);
    expect(sum('acme-151').plan).toBe('approved');
    expect(plan().items[0]!.title).toBe('Add the invites table');
    // On a branch you have not checked out nothing is edited at all.
    expect(act.change(P, 'acme-163', { path: ['studio', 'plans', 'ACME-163', 'items', 0, 'title'], value: 'x' })).toMatchObject({ ok: false });
  });
});

describe('pull request numbers are reserved (WORLD.md)', () => {
  // One thread at a time (the clock would play both): `playAhead` plays only that workspace's agent.
  const finish163 = () => act.playAhead(P, 'acme-163');
  const finish155 = () => {
    const q = thread('acme-155').messages.find((m) => m.kind === 'question')!;
    expect(act.answerQuestion(P, 'acme-155', q.id, 'test').ok).toBe(true);
    act.playAhead(P, 'acme-155');
  };
  const numbers = () => ({ 155: proj().workspaces['acme-155']!.pr, 163: proj().workspaces['acme-163']!.pr });

  test('ACME-155 is #132 and ACME-163 is #133 when the agent on ACME-155 finishes first', () => {
    finish155();
    expect(numbers()).toEqual({ 155: 132, 163: undefined });
    finish163();
    expect(numbers()).toEqual({ 155: 132, 163: 133 });
    expect(proj().prs[132]).toMatchObject({ branch: 'studio/acme-155-upgrade-test', preview: 'preview:132' });
    expect(proj().prs[133]).toMatchObject({ branch: 'robodev/acme-163', preview: 'preview:133' });
    expect(proj().next.pr).toBe(135);
  });

  test('and the same when the cloud agent on ACME-163 finishes first', () => {
    finish163();
    expect(numbers()).toEqual({ 155: undefined, 163: 133 });
    finish155();
    expect(numbers()).toEqual({ 155: 132, 163: 133 });
    expect(thread('acme-155').messages.some((m) => m.kind === 'note' && m.text === 'Pull request #132 opened')).toBe(true);
    expect(thread('acme-163').messages.some((m) => m.kind === 'note' && m.text === 'Pull request #133 opened')).toBe(true);
  });

  test('ACME-166 gets #134 whenever it is started, and work without a reservation gets the numbers after them', () => {
    // A scratch branch shared before any of the three: it does not take one of their numbers.
    const scratch = act.startScratch(P, 'Pricing polish', [{ path: ['nodes', 'pricing.title', 'text'], value: 'Plans' }]);
    if (!scratch.ok) throw new Error(scratch.text);
    act.save(P, scratch.workspace);
    expect(act.share(P, scratch.workspace)).toMatchObject({ ok: true, pr: 135, opened: true });
    const started = act.startWork(P, 'ACME-166', { agent: 'robodev' });
    if (!started.ok) throw new Error(started.text);
    expect(proj().workspaces['acme-166']!.reservedPr).toBe(134);
    playOut('acme-166');
    expect(act.approvePlan(P, 'acme-166')).toBe(true);
    playOut('acme-166');
    expect(proj().workspaces['acme-166']!.pr).toBe(134);
    expect(proj().prs[134]).toMatchObject({ branch: 'robodev/acme-166', state: 'open' });
    // Sharing ACME-155 by hand uses its own number too.
    finish155();
    expect(numbers()[155]).toBe(132);
    expect(proj().next.pr).toBe(136);
    // Another ticket's pull request comes after everything that exists.
    const other = act.startWork(P, 'ACME-169', { agent: 'claude-code' });
    if (!other.ok) throw new Error(other.text);
    playOut('acme-169');
    expect(act.share(P, 'acme-169')).toMatchObject({ ok: true, pr: 136 });
  });
});

describe('the assistant: an element named in the text beats the selection', () => {
  const at = (ws: string, node: string, prop: string) => getAt(ctx(ws).spec, ['nodes', node, prop]);

  test('with the Sign in screen selected, "the Pro button says Get Pro" renames the Pro button', () => {
    expect(ask(P, 'acme-142', 'the Pro button says Get Pro', { route: '/login' })).toMatchObject({ changes: 1 });
    expect(at('acme-142', 'pricing.card.pro.cta', 'text')).toBe('Get Pro');
    expect(at('acme-142', 'login.submit', 'text')).toBe('Sign in');
    // The same with an element of that screen selected.
    expect(ask(P, 'acme-142', 'the pricing title says Plans', { node: 'login.submit', route: '/login' })).toMatchObject({ changes: 1 });
    expect(at('acme-142', 'pricing.title', 'text')).toBe('Plans');
    expect(ask(P, 'acme-142', 'pro card padding 12', { node: 'login.card', route: '/login' })).toMatchObject({ changes: 1 });
    expect(at('acme-142', 'pricing.card.pro', 'padding')).toBe(12);
    expect(at('acme-142', 'login.card', 'padding')).toBe(32);
    expect(ask(P, 'acme-151', 'make the invite button primary', { node: 'login.submit', route: '/login' })).toMatchObject({ changes: 1 });
    expect(at('acme-151', 'team.invite.submit', 'variant')).toBe('primary');
    expect(at('acme-151', 'login.submit', 'variant')).toBe('primary');
    expect(workspaceChanges(proj(), proj().workspaces['acme-151']!).filter((c) => c.path[1] === 'login.submit')).toHaveLength(0);
    // What the names resolve to, whatever screen is selected.
    const nodes = ctx('acme-142').spec.nodes;
    for (const route of [undefined, '/login', '/pricing', '/settings/team', '/checkout']) {
      expect(findNode(nodes, 'the Pro button', route)).toBe('pricing.card.pro.cta');
      expect(findNode(nodes, 'the invite button', route)).toBe('team.invite.submit');
      expect(findNode(nodes, 'the pricing title', route)).toBe('pricing.title');
      expect(findNode(nodes, 'the Pro card', route)).toBe('pricing.card.pro');
    }
  });

  test('the selection decides only when the text names nothing', () => {
    expect(ask(P, 'acme-142', 'make this primary', { node: 'pricing.card.team.cta', route: '/pricing' })).toMatchObject({ changes: 1, did: [expect.stringContaining('primary')] });
    expect(at('acme-142', 'pricing.card.team.cta', 'variant')).toBe('primary');
    expect(ask(P, 'acme-142', 'padding 16', { node: 'login.card', route: '/login' })).toMatchObject({ changes: 1 });
    expect(at('acme-142', 'login.card', 'padding')).toBe(16);
    // Words that fit several elements equally are settled by the selected screen; without one there is no guess.
    const nodes = ctx('acme-142').spec.nodes;
    expect(findNode(nodes, 'the title')).toBeUndefined();
    expect(findNode(nodes, 'the title', '/checkout')).toBe('checkout.title');
    expect(findNode(nodes, 'the title', '/settings/team')).toBe('team.title');
    // Also an element the stories do not name: the Sign in screen's own title and button.
    expect(findNode(nodes, 'the title', '/login')).toBe('login.title');
    expect(findNode(nodes, 'the button', '/login')).toBe('login.submit');
    expect(findNode(nodes, 'the button', '/checkout')).toBe('checkout.pay');
    expect(ask(P, 'acme-142', 'the title says Pay now', { route: '/checkout' })).toMatchObject({ changes: 1 });
    expect(at('acme-142', 'checkout.title', 'text')).toBe('Pay now');
    // Nothing named and nothing selected: it asks, and changes nothing.
    const before = proj().workspaces['acme-142']!.working.length;
    expect(ask(P, 'acme-142', 'make this primary').answer).toContain('could not tell which element');
    expect(proj().workspaces['acme-142']!.working).toHaveLength(before);
  });
});

describe('the assistant understands plan asks in a ticket\'s chat (the shapes Build sends)', () => {
  const lastAgent = (ws: string) => [...thread(ws).messages].reverse().find((m) => m.kind === 'agent')!;
  const said = (ws: string) => { const m = lastAgent(ws); return m.kind === 'agent' ? m.text : ''; };

  test('"Build the planned item" applies that item\'s effects as one commit by the agent', () => {
    // ACME-160 is Ana's branch: opened locally, its plan has five items and nothing is built.
    expect(act.openLocally(P, 'acme-160').ok).toBe(true);
    const plan = planOf(ctx('acme-160').spec, 'ACME-160')!;
    const item = plan.items.find((i) => i.id === 'checklist')!;
    expect(itemStatus(item, ctx('acme-160').spec)).toBe('not-built');
    const sent = act.sendMessage(P, 'acme-160', `Build the planned item "${item.title}"`);
    expect(sent).toMatchObject({ ok: true, reply: { changes: 1 } });
    expect(sent.ok && sent.turn).toBeTruthy();
    const head = headOf('acme-160');
    expect(head).toMatchObject({ message: `Build: ${item.title}`, author: { kind: 'agent', agent: 'claude-code' } });
    expect(head.changes.map((c) => c.path.join('/'))).toEqual(['features/onboardingChecklist']);
    expect(itemStatus(item, ctx('acme-160').spec)).toBe('built');
    expect(proj().workspaces['acme-160']!.working).toHaveLength(0);
    expect(said('acme-160')).toContain(`Built the planned item: ${item.title}.`);
    expect(said('acme-160')).toContain('one commit');
    // Asked again, it says plainly that it is built, and commits nothing.
    const again = act.sendMessage(P, 'acme-160', `Build the planned item "${item.title}"`);
    expect(again.ok && again.turn).toBeUndefined();
    expect(said('acme-160')).toContain('Already built on this branch');
    expect(headOf('acme-160').id).toBe(head.id);
    // An item with several effects is still one commit.
    const table = plan.items.find((i) => i.id === 'steps-table')!;
    act.sendMessage(P, 'acme-160', `Build the planned item "${table.title}"`);
    expect(ctx('acme-160').spec.data.tables.onboarding_steps).toBeDefined();
    expect(act.sendMessage(P, 'acme-160', 'Build the planned item "Something nobody planned"').ok).toBe(true);
    expect(said('acme-160')).toContain('The change plan has no such item');
  });

  test('a free-text item has nothing to build from, and it says so', () => {
    // ACME-167 has no scripted plan: its drafted plan is free text.
    const started = act.startWork(P, 'ACME-167', { planOnly: true });
    if (!started.ok) throw new Error(started.text);
    act.sendMessage(P, 'acme-167', 'Draft the change plan for ACME-167 "Dark mode for pricing and checkout": the data, API, screens and tests it needs, by layer.');
    const item = planOf(ctx('acme-167').spec, 'ACME-167')!.items[0]!;
    const head = headOf('acme-167').id;
    act.sendMessage(P, 'acme-167', `Build the planned item "${item.title}"`);
    expect(said('acme-167')).toContain('free-text item');
    expect(said('acme-167')).toContain('Nothing was built');
    expect(headOf('acme-167').id).toBe(head);
  });

  test('"Remove what was built beyond the plan" puts the drift\'s extra change back to main\'s value', () => {
    const extra = () => drift(planOf(ctx('acme-142').spec, 'ACME-142'), ctx('acme-142').spec, workspaceChanges(proj(), proj().workspaces['acme-142']!)).extra;
    expect(extra()).toHaveLength(1);
    const c = extra()[0]!;
    expect(ctx('acme-142').spec.features.yearlySavingLine).toBe(true);
    // Exactly what Build's Compare tab sends.
    const text = `Remove what was built beyond the plan: "${c.title.replace(/^Turn on: /, '')}"${c.files[0] ? ` (${c.files[0].file})` : ''}. It is not in the change plan.`;
    const sent = act.sendMessage(P, 'acme-142', text);
    expect(sent).toMatchObject({ ok: true, reply: { changes: 1 } });
    expect(ctx('acme-142').spec.features.yearlySavingLine).toBe(false);
    expect(ctx('acme-142').spec.features.yearlySavingLine).toBe(ctx('acme-142').now.features.yearlySavingLine);
    expect(headOf('acme-142')).toMatchObject({ author: { kind: 'agent', agent: 'claude-code' } });
    expect(headOf('acme-142').message).toContain('(not in the plan)');
    expect(extra()).toHaveLength(0);
    // The rest of the work is untouched.
    expect(ctx('acme-142').spec.features.annualBilling).toBe(true);
    expect(said('acme-142')).toContain('Removed what was built beyond the plan');
    // Nothing is left to remove.
    act.sendMessage(P, 'acme-142', text);
    expect(said('acme-142')).toContain('Nothing on this branch goes beyond the change plan');
  });

  test('"Draft the change plan" writes the scripted plan when the ticket has one, and says which it did', () => {
    const started = act.startWork(P, 'ACME-166', { planOnly: true });
    if (!started.ok) throw new Error(started.text);
    expect(planOf(ctx('acme-166').spec, 'ACME-166')).toMatchObject({ status: 'draft', items: [] });
    const sent = act.sendMessage(P, 'acme-166', 'Draft the change plan for ACME-166 "Checkout shows a spinner while the card is checked": the data, API, screens and tests it needs, by layer.');
    expect(sent).toMatchObject({ ok: true, reply: { changes: 1 } });
    const plan = planOf(ctx('acme-166').spec, 'ACME-166')!;
    expect(plan.status).toBe('draft');
    expect(plan.items.map((i) => i.id)).toEqual(['spinner', 'spinner-test']);
    expect(plan.items.every((i) => i.effects.length > 0)).toBe(true);
    expect(headOf('acme-166')).toMatchObject({ message: 'Plan: checkout shows a spinner while the card is checked', author: { kind: 'agent', agent: 'claude-code' } });
    expect(said('acme-166')).toContain('from the plan this demo has scripted for the ticket');
    // Nothing is built by drafting.
    expect(ctx('acme-166').spec.features.checkoutSpinner).toBe(false);
    // A plan that has items is not drafted over.
    act.sendMessage(P, 'acme-166', 'Draft the change plan for ACME-166 "Checkout shows a spinner while the card is checked": the data, API, screens and tests it needs, by layer.');
    expect(said('acme-166')).toContain('already has a change plan');
  });

  test('without a scripted plan it is one free-text item per acceptance criterion, said honestly', () => {
    const started = act.startWork(P, 'ACME-167', { planOnly: true });
    if (!started.ok) throw new Error(started.text);
    const criteria = proj().tickets['ACME-167']!.brief.criteria;
    act.sendMessage(P, 'acme-167', 'Draft the change plan for ACME-167 "Dark mode for pricing and checkout": the data, API, screens and tests it needs, by layer.');
    const plan = planOf(ctx('acme-167').spec, 'ACME-167')!;
    expect(plan.items.map((i) => i.title)).toEqual(criteria.map((c) => c.replace(/\.$/, '')));
    expect(plan.items.every((i) => i.effects.length === 0)).toBe(true);
    expect(plan.items.map((i) => i.criteria)).toEqual(criteria.map((_, i) => [i]));
    expect(said('acme-167')).toContain(`one item per acceptance criterion (${criteria.length})`);
    expect(said('acme-167')).toContain('free-text items');
    // In another ticket's chat it does not write the plan there.
    act.sendMessage(P, 'acme-151', 'Draft the change plan for ACME-167 "Dark mode for pricing and checkout": the data, API, screens and tests it needs, by layer.');
    expect(said('acme-151')).toContain('open ACME-167 and ask there');
    expect(planOf(ctx('acme-151').spec, 'ACME-167')).toBeUndefined();
  });
});

describe('undo and redo name the edit once', () => {
  const working = () => proj().workspaces['acme-142']!.working;
  const redo = () => proj().workspaces['acme-142']!.redo;

  test('an edit of several values is one step, and reads "… and 2 more"', async () => {
    act.change(P, 'acme-142', { path: ['nodes', 'pricing.title', 'text'], value: 'Plans' });
    // An edit is the changes one author makes in one instant: the next edit is a moment later.
    await new Promise((r) => setTimeout(r, 3));
    // "All 3 plan cards": three changes made in the same instant by the same author.
    act.change(P, 'acme-142', [
      { path: ['nodes', 'pricing.card.pro', 'padding'], value: 12 },
      { path: ['nodes', 'pricing.card.starter', 'padding'], value: 12 },
      { path: ['nodes', 'pricing.card.team', 'padding'], value: 12 },
    ]);
    expect(working()).toHaveLength(4);
    const edit = lastEdit(working());
    expect(edit.map((c) => c.path[1])).toEqual(['pricing.card.pro', 'pricing.card.starter', 'pricing.card.team']);
    expect(editWords(edit)).toBe('Pro card padding 24 → 12 and 2 more');
    // One undo takes the whole edit back, and only that edit.
    expect(act.undo(P, 'acme-142')).toBe(true);
    expect(working().map((c) => c.path[1])).toEqual(['pricing.title']);
    expect(redo()).toHaveLength(3);
    // What redo will bring back reads the same way, in the order it was made.
    expect(editWords(lastEdit(redo()).reverse())).toBe('Pro card padding 24 → 12 and 2 more');
    expect(editWords(lastEdit(working()))).toBe(working()[0]!.title);
    expect(act.redo(P, 'acme-142')).toBe(true);
    expect(working()).toHaveLength(4);
    expect(redo()).toHaveLength(0);
    expect(editWords([])).toBe('');
  });
});

describe('fix round: timing, conflicts, CI on main, saved runs', () => {
  /** Test's "Update the test" on main's failing step 3: the explanation's suggestion, as a step that keeps its id. */
  const quickFix = () => {
    const spec = ctx('main').spec;
    const plan = spec.tests['upgrade-to-pro']!;
    const failed = latestRun(proj(), 'main')!.results.find((x) => x.plan === 'upgrade-to-pro')!;
    const sug = explainFailure(spec, plan, failed).suggestion!;
    return { path: ['tests', 'upgrade-to-pro', 'steps', sug.step], value: step(sug.text, sug.action, plan.steps[sug.step]!.id) as unknown as Json };
  };
  const scratchWith = (title: string, carry: ReturnType<typeof quickFix>[] = []) => {
    const s = act.startScratch(P, title, carry);
    if (!s.ok) throw new Error(s.text);
    return s.workspace;
  };

  test('the agents at work when the demo opens wait for the project, then end about 45 s (ACME-151) and 75 s (ACME-163) later at live speed', () => {
    // A fresh demo (cleared storage), not a reset: nobody has opened Acme web yet.
    loadState(seedState());
    act.setAgentSpeed('live');
    const before = [thread('acme-151').messages.length, thread('acme-163').messages.length];
    tick(Date.now() + 120_000);
    expect([thread('acme-151').messages.length, thread('acme-163').messages.length]).toEqual(before);
    expect([thread('acme-151').status, thread('acme-163').status]).toEqual(['working', 'working']);
    // Opening the project starts them.
    const opened = Date.now();
    act.touchProject(P);
    const ended: Record<string, number> = {};
    for (let t = opened; t <= opened + 120_000 && Object.keys(ended).length < 2; t += 250) {
      tick(t);
      for (const ws of ['acme-151', 'acme-163']) if (ended[ws] === undefined && thread(ws).status === 'done') ended[ws] = t - opened;
    }
    expect(ended['acme-151']).toBeGreaterThanOrEqual(42_000);
    expect(ended['acme-151']).toBeLessThanOrEqual(48_000);
    expect(ended['acme-163']).toBeGreaterThanOrEqual(72_000);
    expect(ended['acme-163']).toBeLessThanOrEqual(78_000);
    expect(proj().workspaces['acme-163']!.pr).toBe(133);
    // Opening it again changes nothing.
    const p = proj();
    act.touchProject(P);
    expect(Object.values(proj().threads).every((t) => !t.cursor?.held)).toBe(true);
    expect(proj().threads).toEqual(p.threads);
  });

  test('"fast" plays the held agents at once, and "paused" still holds them after the project is opened', () => {
    loadState(seedState());
    act.setAgentSpeed('paused');
    act.touchProject(P);
    tick(Date.now() + 300_000);
    expect([thread('acme-151').status, thread('acme-163').status]).toEqual(['working', 'working']);
    act.setAgentSpeed('fast');
    tick();
    expect([thread('acme-151').status, thread('acme-163').status]).toEqual(['done', 'done']);
  });

  test('the quick fix on its own branch and ACME-155\'s answer set the same value: no conflict, and Update from main takes yours as applied', () => {
    const ws = scratchWith('Update test Upgrade to Pro', [quickFix()]);
    answer155('test');
    // The two edits are one value: the same step, with the same words, action and id.
    expect(getAt(ctx(ws).spec, ['tests', 'upgrade-to-pro', 'steps', 2])).toEqual(getAt(ctx('acme-155').spec, ['tests', 'upgrade-to-pro', 'steps', 2]));
    expect(act.signOff(P, 'acme-155').ok).toBe(true);
    expect(sum(ws)).toMatchObject({ behind: 1, unsaved: 1 });
    expect(conflictsWithBase(proj(), ws)).toEqual([]);
    expect(sum(ws).waiting).toBeUndefined();
    expect(act.updateFromMain(P, ws)).toEqual({ ok: true, count: 1 });
    expect(sum(ws)).toMatchObject({ behind: 0, unsaved: 0 });
  });

  test('every branch of yours that conflicts with main is waiting for you, scratch ones too, said in plain words', () => {
    const ws = scratchWith('Pricing polish');
    expect(act.change(P, ws, { path: ['nodes', 'pricing.card.pro', 'padding'], value: 12 })).toEqual({ ok: true });
    expect(act.teammate(P, 'maya-signs-off-149')).toEqual({ ok: true });
    const item = waitingFor(proj(), me()).find((w) => w.workspace === ws);
    expect(item).toEqual({ waiting: { kind: 'conflict', text: 'Conflicts with main' }, workspace: ws });
    const [c] = conflictsWithBase(proj(), ws);
    expect(conflictWords(c!, 'main')).toBe('Both changed the Pro card padding: main has 16, yours 12.');
    // A different value at a test step names the test and both steps' words, with no quotes inside quotes.
    resetDemo();
    act.setAgentSpeed('fast');
    const other = scratchWith('Upgrade test');
    const fix = quickFix();
    expect(act.change(P, other, { ...fix, value: step('Click Upgrade now on the Pro card', { kind: 'click', role: 'button', name: 'Upgrade now', within: 'Pro' }, 'click-upgrade-on-the-pro-card') as unknown as Json })).toEqual({ ok: true });
    answer155('test');
    expect(act.signOff(P, 'acme-155').ok).toBe(true);
    const [s] = conflictsWithBase(proj(), other);
    expect(s).toMatchObject({ name: 'Upgrade to Pro from pricing' });
    expect(conflictWords(s!, 'main')).toBe('Both changed step 3 of Upgrade to Pro from pricing: main has "Click Upgrade to Pro on the Pro card", yours "Click Upgrade now on the Pro card".');
    expect(waitingFor(proj(), me()).find((w) => w.workspace === other)?.waiting.kind).toBe('conflict');
  });

  test('after Sign off, CI runs main\'s tests at the merge commit by itself, and the fixed test passes on main a few seconds later', () => {
    answer155('test');
    act.setAgentSpeed('live');
    expect(act.signOff(P, 'acme-155').ok).toBe(true);
    const head = proj().branches.main!.head;
    const ci = latestRun(proj(), 'main')!;
    expect(ci).toMatchObject({ by: { kind: 'ci' }, branch: 'main', commit: head, target: 'staging', status: 'running', results: [] });
    const start = Date.now();
    let t = start;
    while (t < start + 30_000 && latestRun(proj(), 'main')!.status === 'running') tick((t += 300));
    expect(t - start).toBeLessThanOrEqual(5000);
    const done = latestRun(proj(), 'main')!;
    expect(done.id).toBe(ci.id);
    expect(counts(done)).toEqual({ pass: 6, fail: 0 });
    expect(result(done, 'upgrade-to-pro').status).toBe('pass');
    expect(sum('main').tests).toMatchObject({ pass: 6, fail: 0, stale: false });
    expect(proj().envs.staging!.commit).toBe(head);
  });

  test('a run on "commit X with unsaved changes" stays current after Save when the commit is what ran, and CI takes it for the pull request', () => {
    const ws = scratchWith('Update test Upgrade to Pro', [quickFix()]);
    const ran = run(ws, ['upgrade-to-pro']);
    expect(ran).toMatchObject({ commit: '9a37cff', dirty: true, status: 'pass' });
    expect(sum(ws).tests).toMatchObject({ pass: 1, fail: 0, stale: false });
    expect(act.save(P, ws)).toMatchObject({ ok: true, pushed: true });
    expect(sum(ws).tests).toMatchObject({ pass: 1, stale: false, run: ran.id });
    expect(proj().runs[ran.id]!.savedAs).toBe(branch(ws).head);
    expect(act.signOffWarnings(P, ws).map((w) => w.kind)).not.toContain('tests-stale');
    // Shared, CI finds a run of exactly what was pushed and does not run its own.
    const runsHere = () => Object.values(proj().runs).filter((r) => r.workspace === ws).length;
    const runs = runsHere();
    expect(act.share(P, ws)).toMatchObject({ ok: true, opened: true });
    tick();
    expect(runsHere()).toBe(runs);
    expect(proj().prs[proj().workspaces[ws]!.pr!]!.checks.find((c) => c.name === 'E2E')).toEqual({ name: 'E2E', status: 'pass', detail: '1 related test pass' });
    // An edit after the run, saved, is not what ran: that result is of the older commit.
    act.change(P, ws, { path: ['nodes', 'pricing.title', 'text'], value: 'Plans' });
    act.save(P, ws);
    expect(sum(ws).tests).toMatchObject({ stale: true });
  });

  test('approving a change plan leaves your comment on the card', () => {
    const before = proj().tickets['ACME-160']!.comments.length;
    expect(act.approvePlan(P, 'acme-160')).toBe(true);
    const comments = proj().tickets['ACME-160']!.comments;
    expect(comments).toHaveLength(before + 1);
    expect(comments.at(-1)).toMatchObject({ by: { kind: 'person', id: 'u-urban' }, text: 'Approved the change plan.' });
  });
});

describe('Update from main on a shared branch (W9)', () => {
  test('pushes like a Save: #128 checks again, pr-128 deploys the new head with the fix from main, and the activity says so', () => {
    // ACME-169's fix reaches main: started with Claude Code, shared, signed off.
    expect(act.startWork(P, 'ACME-169', { agent: 'claude-code' })).toMatchObject({ ok: true });
    playOut('acme-169');
    expect(act.share(P, 'acme-169')).toMatchObject({ ok: true, opened: true });
    tick();
    expect(act.signOff(P, 'acme-169').ok).toBe(true);
    tick();
    expect(sum('acme-142').behind).toBe(1);
    const old = proj().envs['preview:128']!;
    const deploys = old.deploys.length;
    expect(getAt(specAt(proj(), old.commit), ['api', 'GET /api/plans', 'flags', 'handlesEmpty'])).toBe(false);

    expect(act.updateFromMain(P, 'acme-142')).toEqual({ ok: true, count: 1 });
    const head = branch('acme-142').head;
    expect(head).not.toBe(old.commit);
    expect(branch('acme-142').remoteHead).toBe(head);
    // The preview runs the updated head, deployed by CI, so it runs the fix too.
    const env = proj().envs['preview:128']!;
    expect(env.commit).toBe(head);
    expect(env.deploys).toHaveLength(deploys + 1);
    expect(env.deploys.at(-1)).toMatchObject({ commit: head, status: 'live', by: { kind: 'ci' } });
    expect(env.logs.some((l) => l.message.startsWith(`Deployed ${head.slice(0, 7)}`))).toBe(true);
    expect(getAt(specAt(proj(), env.commit), ['api', 'GET /api/plans', 'flags', 'handlesEmpty'])).toBe(true);
    // The pull request follows: its checks run again.
    expect(proj().prs[128]!.checks.every((c) => c.status === 'pending')).toBe(true);
    expect(proj().activity.slice(0, 3).map((a) => [a.kind, a.text])).toEqual([
      ['deploy', `Deployed ${head} to pr-128`],
      ['pr', 'Pushed the update from main to #128'],
      ['commit', 'Updated studio/acme-142-annual-billing from main (1 commit)'],
    ]);
    expect(proj().activity[0]).toMatchObject({ by: { kind: 'ci' }, ticket: 'ACME-142', workspace: 'acme-142' });
  });

  test('a branch without a pull request is updated and pushed, with no checks and no preview to follow', () => {
    answer155('test');
    expect(act.signOff(P, 'acme-155').ok).toBe(true);
    const envs = Object.keys(proj().envs).sort();
    expect(act.updateFromMain(P, 'acme-151')).toEqual({ ok: true, count: 1 });
    expect(Object.keys(proj().envs).sort()).toEqual(envs);
    expect(proj().activity[0]).toMatchObject({ kind: 'commit', text: 'Updated studio/acme-151-bulk-invites from main (1 commit)' });
  });
});
