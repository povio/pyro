import { describe, expect, test } from 'bun:test';
import { buildAcme } from '@/sim/world/acme';
import { nodeMeta, NODE_IDS } from '@/sim/app/nodes';
import { FEATURES } from '@/sim/world/base';
import { APPROVED_COMMENT, PLAN_REOPENED, addTicketComment, advanceRun, approvePlan, attachTicket, buildChanges, carryRuns, columnOf, commitChanges, createTicket, discardWorkspace, draftMessage, draftTestsFromCriteria, envWhere, finishChecks, keepVariant, makeChange, moveTicket, person, planReopen, recordRun, relatedPlans, requestPlanChanges, reviewPr, routesTouched, runTestsNow, sendBack, setAssignees, setPriority, settleChecks, share, sharedBody, signOff, signOffWarnings, ticketFromLog } from './actions';
import { saveWorking, specAt, workspaceChanges, workspaceSpec } from './git';
import { planOf } from './plan';
import { getAt } from './spec';
import type { Author } from './types';
import { runStale, startWorkspace } from './workspace';

const NOW = 1_800_000_000_000;
const ME = 'u-urban';
const me: Author = person(ME);
const acme = () => buildAcme(NOW);

describe('changes and messages', () => {
  test('makeChange fills in before, title, layer and files, and repeated edits read from where they started', () => {
    let p = acme();
    p = makeChange(p, 'acme-142', { path: ['nodes', 'pricing.card.pro', 'padding'], value: 20 }, me, NOW);
    p = makeChange(p, 'acme-142', { path: ['nodes', 'pricing.card.pro', 'padding'], value: 16 }, me, NOW + 1);
    const [c] = p.workspaces['acme-142']!.working;
    expect(p.workspaces['acme-142']!.working).toHaveLength(1);
    expect(c).toMatchObject({ before: 24, after: 16, layer: 'screen', by: me });
    expect(c!.title).toContain('24');
    expect(c!.title).toContain('16');
    expect(c!.files.length).toBeGreaterThan(0);
    expect(makeChange(p, 'acme-142', { path: ['nodes', 'pricing.card.pro', 'padding'], value: 24 }, me, NOW + 2).workspaces['acme-142']!.working).toHaveLength(0);
    expect(makeChange(p, 'acme-142', { path: ['tokens', '--radius-md'], value: '8px', title: 'Rounder corners' }, me, NOW).workspaces['acme-142']!.working[1]).toMatchObject({ title: 'Rounder corners', layer: 'tokens', before: '10px' });
  });
  test('buildChanges drops edits that change nothing and lets each see the ones before', () => {
    const spec = specAt(acme(), '9a37cff');
    const changes = buildChanges(spec, [{ path: ['nodes', 'pricing.grid', 'gap'], value: 24 }, { path: ['nodes', 'pricing.grid', 'gap'], value: 16 }, { path: ['nodes', 'pricing.grid', 'gap'], value: 12 }], me, NOW);
    expect(changes.map((c) => [c.before, c.after])).toEqual([[24, 16], [16, 12]]);
  });
  test('draftMessage: one line for one change, a summary and bullets for more', () => {
    expect(draftMessage([{ title: 'Pro card padding 24 → 16' }])).toBe('Pro card padding 24 → 16');
    expect(draftMessage([{ title: 'A' }, { title: 'B' }, { title: 'C' }])).toBe('A and 2 more changes\n\n- A\n- B\n- C');
    expect(draftMessage([{ title: 'A' }, { title: 'B' }]).split('\n')[0]).toBe('A and 1 more change');
  });
});

describe('share, checks, sign off', () => {
  function scratch() {
    const started = startWorkspace(acme(), { kind: 'scratch', title: 'Pricing polish', owner: ME, at: NOW });
    const p = makeChange(started.project, started.workspace.id, { path: ['nodes', 'pricing.title', 'text'], value: 'Plans' }, me, NOW);
    return { p, ws: started.workspace.id };
  }
  test('share is refused with unsaved changes or nothing saved, then opens the pull request with pending checks', () => {
    const { p, ws } = scratch();
    expect(share(p, ws, ME, NOW)).toMatchObject({ ok: false, reason: 'unsaved' });
    expect(share(acme(), 'acme-155', ME, NOW)).toMatchObject({ ok: false, reason: 'nothing' });
    expect(share(p, 'main', ME, NOW)).toMatchObject({ ok: false, reason: 'not-shareable' });
    const saved = saveWorking(p, ws, { message: 'Shorter title', author: me, at: NOW }).project;
    const res = share(saved, ws, ME, NOW + 1);
    if (!res.ok) throw new Error(res.text);
    expect(res).toMatchObject({ pr: 135, opened: true, pushed: 1 });
    const pr = res.project.prs[135]!;
    expect(pr).toMatchObject({ title: 'Pricing polish', author: ME, state: 'open', preview: 'preview:135' });
    expect(pr.body).toContain('- ');
    expect(pr.checks).toEqual(['Build', 'Unit tests', 'E2E', 'Preview deploy'].map((name) => ({ name, status: 'pending' })));
    expect(res.project.next.pr).toBe(136);
    expect(res.project.envs['preview:135']).toBeDefined();
    expect(res.project.activity[0]).toMatchObject({ kind: 'pr', workspace: ws });
    // Sharing again only pushes.
    expect(share(res.project, ws, ME, NOW + 2)).toMatchObject({ ok: true, pr: 135, opened: false, pushed: 0 });
    // A ticket's card goes to Review.
    const t = share(acme(), 'acme-151', ME, NOW);
    expect(t.ok && t.project.tickets['ACME-151']!.column).toBe('c-review');
    expect(t.ok && t.project.prs[135]!.title).toBe('Invite several teammates at once');
  });
  test('settleChecks reads E2E from the latest run and says when main fails the same test', () => {
    let p = acme();
    expect(p.prs[128]!.checks.find((c) => c.name === 'Preview deploy')!.status).toBe('pending');
    p = settleChecks(p, 128, NOW);
    expect(p.prs[128]!.checks).toMatchObject([{ name: 'Build', status: 'pass' }, { name: 'Unit tests', status: 'pass' }, { name: 'E2E', status: 'fail', detail: '1 of 4 related tests fails: Upgrade to Pro from pricing, also failing on main' }, { name: 'Preview deploy', status: 'pass' }]);
    expect(settleChecks(p, 128, NOW)).toBe(p);
    // A run of everything that passes turns the check green and drops the word "related".
    const run = { ...Object.values(p.runs).find((r) => r.workspace === 'main')!, id: 'run-x', workspace: 'acme-142', commit: p.branches['studio/acme-142-annual-billing']!.head, startedAt: NOW + 5 };
    p = recordRun(p, { ...run, status: 'pass', results: Object.keys(workspaceSpec(p, p.workspaces['acme-142']!).tests).map((plan) => ({ plan, viewport: 'desktop' as const, status: 'pass' as const, steps: [], ms: 1 })) });
    expect(settleChecks(p, 128, NOW).prs[128]!.checks[2]).toEqual({ name: 'E2E', status: 'pass', detail: '8 tests pass' });
  });
  test('signOffWarnings: only unsaved changes and conflicts block', () => {
    let p = acme();
    const kinds = (x = p) => signOffWarnings(x, 'acme-142', ME).map((w) => `${w.kind}${w.blocking ? '!' : ''}`);
    expect(kinds()).toEqual(['checks-pending', 'checks-failing', 'plan-extra']);
    p = makeChange(p, 'acme-142', { path: ['nodes', 'pricing.title', 'text'], value: 'Plans' }, me, NOW);
    expect(kinds()).toEqual(['unsaved!', 'checks-pending', 'checks-failing', 'tests-stale', 'plan-extra']);
    expect(signOff(p, 'acme-142', ME, NOW)).toMatchObject({ ok: false, reason: 'blocked' });
    expect(signOffWarnings(acme(), 'acme-151', ME).map((w) => w.kind)).toEqual(['tests-stale', 'plan-missing']);
    expect(signOffWarnings(acme(), 'acme-149', ME).map((w) => w.kind)).toContain('review');
    expect(signOff(acme(), 'acme-151', ME, NOW)).toMatchObject({ ok: false, reason: 'not-shared' });
  });
  test('signOffWarnings name a failing test once, and say when main fails it too', () => {
    const texts = (x: ReturnType<typeof acme>, ws: string) => signOffWarnings(x, ws, ME).map((w) => w.text);
    const naming = (x: ReturnType<typeof acme>, ws: string) => texts(x, ws).filter((t) => t.includes('Upgrade to Pro from pricing'));
    // #128's E2E check fails for the one test the latest run reports: one line, not two.
    let p = acme();
    expect(naming(p, 'acme-142')).toEqual(['E2E is failing: 1 of 4 related tests fails: Upgrade to Pro from pricing, also failing on main.']);
    // The same on a teammate's pull request.
    expect(naming(p, 'acme-149')).toEqual(['E2E is failing: 1 of 2 related tests fails: Upgrade to Pro from pricing, also failing on main.']);
    // While the checks are still running the run speaks for itself, with the same words about main.
    p = { ...p, prs: { ...p.prs, 128: { ...p.prs[128]!, checks: p.prs[128]!.checks.map((c) => ({ name: c.name, status: 'pending' as const })) } } };
    expect(naming(p, 'acme-142')).toEqual(['1 test fails: Upgrade to Pro from pricing, also failing on main.']);
    // A newer run that fails something else than the check reported: both are news, so both are said.
    p = acme();
    const head = p.branches['studio/acme-142-annual-billing']!.head;
    const old = Object.values(p.runs).find((r) => r.workspace === 'acme-142')!;
    p = recordRun(p, { ...old, id: 'run-newer', commit: head, startedAt: NOW + 5, results: [...old.results.map((r) => ({ ...r, status: 'pass' as const, failedAt: undefined })).filter((r) => r.plan !== 'yearly-billing'), { plan: 'yearly-billing', viewport: 'desktop' as const, status: 'fail' as const, failedAt: 1, steps: [], ms: 1 }] });
    const both = texts(p, 'acme-142');
    expect(both).toContain('E2E is failing: 1 of 4 related tests fails: Upgrade to Pro from pricing, also failing on main.');
    expect(both).toContain('1 test fails: Pricing shows yearly prices by default.');
    // No pull request: the run's line is the only one.
    const noPr = runTestsNow(acme(), 'acme-155', { plans: ['upgrade-to-pro'], by: me, at: NOW + 10 }).project;
    expect(texts(noPr, 'acme-155').filter((t) => t.includes('Upgrade to Pro from pricing'))).toEqual(['1 test fails: Upgrade to Pro from pricing, also failing on main.']);
  });
  test('signOff merges, closes the pull request and the workspace, removes its environments, finishes its threads', () => {
    const res = signOff(acme(), 'acme-142', ME, NOW);
    if (!res.ok) throw new Error(res.text);
    const p = res.project;
    expect(p.branches.main!.head).toBe(res.commit);
    expect(p.commits[res.commit]).toMatchObject({ message: 'Annual billing toggle on pricing (#128)', parent: '9a37cff', author: me, merged: { pr: 128, branch: 'studio/acme-142-annual-billing', ticket: 'ACME-142' } });
    expect(specAt(p, res.commit).features.annualBilling).toBe(true);
    expect(p.prs[128]).toMatchObject({ state: 'merged', mergedAt: NOW, mergeCommit: res.commit });
    expect(p.prs[128]!.reviews.find((r) => r.by === ME)!.state).toBe('approved');
    expect(p.tickets['ACME-142']!.column).toBe('c-done');
    expect(p.workspaces['acme-142']).toMatchObject({ status: 'merged', working: [] });
    expect(p.envs['local:acme-142']).toBeUndefined();
    expect(p.envs['preview:128']).toBeUndefined();
    expect(p.threads['th-acme-142']).toMatchObject({ status: 'done', script: [] });
    // CI follows the merge: main goes to staging (its migrations with it), then main's tests start there at the merge commit.
    expect(p.activity.slice(0, 2).map((a) => a.text)).toEqual([`Deployed ${res.commit} to Staging`, 'Signed off #128 Annual billing toggle on pricing: merged into main']);
    expect(p.envs.staging!.commit).toBe(res.commit);
    expect(p.envs.staging!.schema.tables.plans!.columns.price_yearly).toEqual({ type: 'integer' });
    expect(p.envs.production!.commit).toBe('4e1f9a2');
    const ci = p.runs[res.ci!]!;
    expect(ci).toMatchObject({ workspace: 'main', branch: 'main', commit: res.commit, dirty: false, target: 'staging', by: { kind: 'ci' }, status: 'running', results: [] });
    expect(ci.queue).toEqual(Object.keys(specAt(p, res.commit).tests));
    const done = advanceRun(p, ci.id, NOW + 4000, Number.POSITIVE_INFINITY).runs[ci.id]!;
    // The yearly tests pass on main against staging's migrated rows; the Upgrade test still fails there until ACME-155 is in.
    expect(done.results.filter((r) => r.status === 'fail').map((r) => r.plan)).toEqual(['upgrade-to-pro']);
    expect(done.results.filter((r) => r.status === 'pass').map((r) => r.plan)).toContain('yearly-billing');
  });
  test('sendBack and reviewPr', () => {
    let p = sendBack(acme(), 'acme-142', ME, 'Drop the saving line.', NOW);
    expect(p.tickets['ACME-142']!.column).toBe('c-progress');
    expect(p.prs[128]!.reviews.find((r) => r.by === ME)).toMatchObject({ state: 'changes-requested', note: 'Drop the saving line.' });
    expect(p.threads['th-acme-142']!.messages.at(-1)).toMatchObject({ kind: 'user', by: ME, text: 'Drop the saving line.' });
    // No thread you can see: the owner reads the note on the card.
    p = sendBack(acme(), 'acme-149', ME, 'Too tight on desktop.', NOW);
    expect(p.tickets['ACME-149']!.comments.at(-1)).toMatchObject({ text: 'Too tight on desktop.' });
    p = reviewPr(acme(), 'acme-149', ME, 'approved', undefined, NOW);
    expect(p.prs[131]!.reviews).toEqual([{ by: ME, state: 'approved', at: NOW }]);
    expect(p.tickets['ACME-149']!.column).toBe('c-review');
  });
});

describe('plans, variants, tickets, tests', () => {
  test('approvePlan and requestPlanChanges commit the plan file on the branch as the person', () => {
    const before = acme().tickets['ACME-160']!.comments;
    let p = approvePlan(acme(), 'acme-160', ME, NOW);
    const b = p.branches['studio/acme-160-onboarding-checklist']!;
    expect(b.head).toBe(b.remoteHead!);
    expect(p.commits[b.head]).toMatchObject({ author: me, message: 'Approve the change plan' });
    expect(planOf(specAt(p, b.head), 'ACME-160')).toMatchObject({ status: 'approved', approvedBy: ME, approvedAt: NOW });
    // The card says so too: one comment from you, and the activity line is the approval's only.
    expect(p.tickets['ACME-160']!.comments).toHaveLength(before.length + 1);
    expect(p.tickets['ACME-160']!.comments.at(-1)).toMatchObject({ by: me, at: NOW, text: APPROVED_COMMENT });
    expect(APPROVED_COMMENT).toBe('Approved the change plan.');
    expect(p.activity.filter((a) => a.at === NOW).map((a) => a.text)).toEqual(['Approved the change plan for ACME-160']);
    p = requestPlanChanges(acme(), 'acme-160', ME, 'One table per team is enough.', NOW);
    expect(planOf(specAt(p, p.branches['studio/acme-160-onboarding-checklist']!.head), 'ACME-160')).toMatchObject({ status: 'changes-requested', note: 'One table per team is enough.' });
    expect(p.tickets['ACME-160']!.comments.at(-1)!.text).toContain('One table per team');
    const untouched = acme();
    expect(approvePlan(untouched, 'acme-155', ME, NOW)).toBe(untouched);
  });
  test('keepVariant squashes into the parent branch; discardWorkspace frees the card', () => {
    const v = startWorkspace(acme(), { kind: 'variant', title: 'Dense cards', owner: ME, at: NOW, parent: 'acme-151' });
    let p = makeChange(v.project, v.workspace.id, { path: ['nodes', 'team.title', 'text'], value: 'People' }, me, NOW);
    const before = p.branches['studio/acme-151-bulk-invites']!.head;
    p = keepVariant(p, v.workspace.id, ME, NOW + 1);
    const head = p.branches['studio/acme-151-bulk-invites']!.head;
    expect(p.commits[head]).toMatchObject({ parent: before, message: 'Keep variant: Dense cards' });
    expect(getAt(workspaceSpec(p, p.workspaces['acme-151']!), ['nodes', 'team.title', 'text'])).toBe('People');
    expect(p.workspaces[v.workspace.id]!.status).toBe('merged');
    expect(p.branches.main!.head).toBe('9a37cff');
    p = discardWorkspace(p, 'acme-151', NOW + 2);
    expect(p.workspaces['acme-151']!.status).toBe('discarded');
    expect(p.tickets['ACME-151']).toMatchObject({ column: 'c-todo' });
    expect(p.threads['th-acme-151']).toMatchObject({ status: 'stopped', script: [] });
    expect(p.envs['local:acme-151']).toBeUndefined();
  });
  test('tickets and Boards', () => {
    let p = acme();
    const made = createTicket(p, { title: 'Receipts by email', reporter: ME, at: NOW });
    expect(made.ticket).toMatchObject({ key: 'ACME-170', column: 'c-todo', priority: 'medium', type: 'feature' });
    p = made.project;
    expect(p.next.ticket).toBe(171);
    const s = startWorkspace(p, { kind: 'scratch', title: 'Receipts', owner: ME, at: NOW });
    const attached = attachTicket(s.project, s.workspace.id, 'ACME-170');
    expect(attached.ok && attached.project.workspaces[s.workspace.id]).toMatchObject({ id: 'receipts', kind: 'ticket', ticket: 'ACME-170' });
    expect(attached.ok && attached.project.tickets['ACME-170']).toMatchObject({ branch: 'studio/receipts', column: 'c-progress' });
    expect(attachTicket(p, 'acme-142', 'ACME-170')).toMatchObject({ ok: false, reason: 'not-scratch' });
    p = moveTicket(p, 'ACME-170', 'c-planning', me, NOW);
    p = addTicketComment(p, 'ACME-170', me, 'For finance.', NOW);
    p = setAssignees(p, 'ACME-170', ['u-jon'], me, NOW);
    p = setPriority(p, 'ACME-170', 'low', me, NOW);
    expect(p.tickets['ACME-170']).toMatchObject({ column: 'c-planning', assignees: ['u-jon'], priority: 'low' });
    expect(p.tickets['ACME-170']!.comments).toHaveLength(1);
    expect(p.activity.slice(0, 4).map((a) => a.kind)).toEqual(['board', 'board', 'comment', 'board']);
    expect(columnOf(p, 'review')).toBe('c-review');
  });
  test('runTestsNow stamps branch, commit, target and who ran it; related tests follow the work', () => {
    const p = acme();
    const ci = runTestsNow(p, 'acme-149', { plans: 'related', by: { kind: 'ci' }, at: NOW });
    // #131 is open: CI tests its preview.
    expect(ci.run).toMatchObject({ workspace: 'acme-149', branch: 'studio/acme-149-dense-cards', commit: p.branches['studio/acme-149-dense-cards']!.remoteHead!, dirty: false, target: 'preview:131', by: { kind: 'ci' }, viewports: ['desktop'] });
    expect(ci.run!.results.map((r) => r.plan)).toEqual(['upgrade-to-pro', 'pricing-three-plans']);
    expect(ci.run!.endedAt).toBeGreaterThan(NOW);
    const two = runTestsNow(p, 'main', { plans: ['sign-in'], viewports: ['phone', 'desktop'], by: me, at: NOW }).run!;
    expect(two.results.map((r) => r.viewport)).toEqual(['phone', 'desktop']);
    // Your own run on main goes against main's local database; CI's stays on staging.
    expect(two).toMatchObject({ status: 'pass', target: 'local:main' });
    expect(runTestsNow(p, 'main', { plans: ['sign-in'], by: { kind: 'ci' }, at: NOW }).run).toMatchObject({ status: 'pass', target: 'staging' });
    expect(relatedPlans(p, 'acme-151', ME)).toEqual(['invite-teammate', 'sign-in'].filter((id) => relatedPlans(p, 'acme-151', ME).includes(id)));
    expect(relatedPlans(p, 'acme-151', ME)).toContain('invite-teammate');
    expect(relatedPlans(p, 'acme-155', ME)).toEqual([]);
  });
  test('CI never tests against a database on your machine: the open pull request\'s preview, else staging', () => {
    const p = acme();
    const ci: Author = { kind: 'ci' };
    // ACME-142 is checked out here and shared as #128: CI goes to pr-128, you go to your local database.
    expect(runTestsNow(p, 'acme-142', { plans: 'related', by: ci, at: NOW }).run!.target).toBe('preview:128');
    expect(runTestsNow(p, 'acme-142', { plans: 'related', by: me, at: NOW }).run!.target).toBe('local:acme-142');
    // No pull request yet: staging, for CI and for a cloud agent alike.
    expect(runTestsNow(p, 'acme-155', { plans: ['upgrade-to-pro'], by: ci, at: NOW }).run!.target).toBe('staging');
    expect(runTestsNow(p, 'acme-163', { plans: 'related', by: { kind: 'agent', agent: 'robodev' }, at: NOW }).run!.target).toBe('staging');
    // pr-128 has no app rows: CI loads the sample data before it tests there, so it tests the branch and not an empty database.
    expect(p.envs['preview:128']!.rows.plans).toHaveLength(0);
    const r = runTestsNow(p, 'acme-142', { plans: 'related', by: ci, at: NOW });
    expect(r.project.envs['preview:128']!.rows.plans).toHaveLength(3);
    expect(r.run!.results.filter((x) => x.status === 'fail').map((x) => x.plan)).toEqual(['upgrade-to-pro']);
    expect(r.project.activity.find((a) => a.kind === 'deploy' && a.at === NOW)).toMatchObject({ by: ci, text: 'Loaded sample data into pr-128 to test it', ticket: 'ACME-142' });
    // A push to #128 that nobody has tested: CI runs on pr-128, and the E2E check reads as it did.
    const b = 'studio/acme-142-annual-billing';
    let q = commitChanges(p, b, [{ path: ['nodes', 'pricing.card.pro', 'padding'], value: 12 }], { message: 'Tighter Pro card', author: me, at: NOW }).project;
    q = { ...q, branches: { ...q.branches, [b]: { ...q.branches[b]!, remoteHead: q.branches[b]!.head } } };
    q = finishChecks(q, 128, NOW + 1000);
    const latest = Object.values(q.runs).filter((x) => x.workspace === 'acme-142').sort((x, y) => y.startedAt - x.startedAt)[0]!;
    expect(latest).toMatchObject({ by: ci, target: 'preview:128', commit: q.branches[b]!.head });
    expect(q.prs[128]!.checks.find((c) => c.name === 'E2E')).toEqual({ name: 'E2E', status: 'fail', detail: '1 of 4 related tests fails: Upgrade to Pro from pricing, also failing on main' });
  });
  test('a run with unsaved changes stays current after a Save of exactly those changes', () => {
    let p = makeChange(acme(), 'acme-155', { path: ['tests', 'upgrade-to-pro', 'steps', 2, 'do', 'name'], value: 'Upgrade to Pro' }, me, NOW);
    const ran = runTestsNow(p, 'acme-155', { plans: ['upgrade-to-pro'], by: me, at: NOW + 1 });
    p = ran.project;
    expect(ran.run).toMatchObject({ commit: '9a37cff', dirty: true, status: 'pass' });
    const saved = saveWorking(p, 'acme-155', { message: 'Fix the Upgrade test', author: me, at: NOW + 2 });
    const head = saved.commit!.id;
    const after = carryRuns(p, saved.project, 'acme-155', head);
    const run = after.runs[ran.run!.id]!;
    expect(run.savedAs).toBe(head);
    expect(runStale(run, head, [])).toBeUndefined();
    // Something new on top makes it stale again, as any run.
    expect(runStale(run, head, [{ id: 'x', at: NOW + 3 }])).toBe('unsaved');
    expect(runStale(run, 'abcdef0', [])).toBe('moved');
    // Without carrying (a Save of only part of the changes) it is the older commit's result.
    expect(runStale(saved.project.runs[ran.run!.id]!, head, [])).toBe('moved');
    // A change edited again after the run is not what ran: nothing is carried.
    let edited = makeChange(p, 'acme-155', { path: ['tests', 'upgrade-to-pro', 'steps', 2, 'do', 'name'], value: 'Upgrade' }, me, NOW + 5);
    edited = makeChange(edited, 'acme-155', { path: ['tests', 'upgrade-to-pro', 'steps', 2, 'do', 'name'], value: 'Upgrade to Pro' }, me, NOW + 6);
    const resaved = saveWorking(edited, 'acme-155', { message: 'Fix', author: me, at: NOW + 7 });
    expect(carryRuns(edited, resaved.project, 'acme-155', resaved.commit!.id).runs[ran.run!.id]!.savedAs).toBeUndefined();
  });
  test('draftTestsFromCriteria: one draft per criterion without a test', () => {
    const p = acme();
    const drafts = draftTestsFromCriteria(p, 'acme-151');
    expect(drafts.map((d) => d.path)).toEqual([1, 2, 3, 4].map((n) => ['tests', `acme-151-criterion-${n}`]));
    const first = drafts[0]!.value as any;
    expect(first).toMatchObject({ draft: true, origin: { ticket: 'ACME-151', criterion: 0 }, file: 'tests/e2e/acme-151-criterion-1.spec.ts' });
    expect(first.steps.map((s: any) => s.do.kind)).toEqual(['goto', 'expectUrl', 'expectText']);
    expect(first.steps[0].code).toBe("await page.goto('/settings/team');");
    expect(draftTestsFromCriteria(p, 'acme-142').map((d) => d.path[1])).toEqual(['acme-142-criterion-2', 'acme-142-criterion-4']);
    expect(draftTestsFromCriteria(p, 'main')).toEqual([]);
    const committed = commitChanges(p, 'studio/acme-151-bulk-invites', drafts, { message: 'Draft tests', author: me, at: NOW }).project;
    expect(draftTestsFromCriteria(committed, 'acme-151')).toEqual([]);
  });
});

describe('related screens, plan edits, tickets from logs (fix round)', () => {
  const MAIN = specAt(acme(), '9a37cff');
  const one = (path: (string | number)[], value: unknown, spec = MAIN) => routesTouched(spec, buildChanges(spec, [{ path, value: value as never }], me, NOW));
  test('on acme-151 the touched screens are exactly /settings/team', () => {
    const p = acme();
    const ws = p.workspaces['acme-151']!;
    const spec = workspaceSpec(p, ws);
    expect(routesTouched(spec, workspaceChanges(p, ws), planOf(spec, 'ACME-151'))).toEqual(['/settings/team']);
    expect(routesTouched(spec, workspaceChanges(p, ws))).toEqual(['/settings/team']);
    // Change by change: the invite form is in routes/settings next to billing.tsx, and is on the team screen only.
    for (const c of workspaceChanges(p, ws)) expect([c.title, routesTouched(spec, [c]).filter((r) => r !== '/settings/team')]).toEqual([c.title, []]);
    expect(relatedPlans(p, 'acme-151', ME)).toEqual(['invite-teammate']);
  });
  test('a change reaches the screens that draw its element or show its feature, never a neighbour in the folder', () => {
    expect(one(['nodes', 'team.invite.submit', 'variant'], 'primary')).toEqual(['/settings/team']);
    expect(one(['nodes', 'team.invite', 'gap'], 12)).toEqual(['/settings/team']);
    expect(one(['nodes', 'billing.change', 'text'], 'Switch plan')).toEqual(['/settings/billing']);
    expect(one(['nodes', 'checkout.pay', 'text'], 'Buy')).toEqual(['/checkout']);
    expect(one(['nodes', 'pricing.card.enterprise', 'padding'], 16)).toEqual(['/pricing']);
    expect(one(['nodes', 'nowhere.thing', 'text'], 'x')).toEqual([]);
    expect(one(['features', 'bulkInvites'], true)).toEqual(['/settings/team']);
    expect(one(['features', 'pendingInvites'], true)).toEqual(['/settings/team']);
    expect(one(['features', 'annualBilling'], true)).toEqual(['/pricing', '/checkout']);
    expect(one(['features', 'checkoutSpinner'], true)).toEqual(['/checkout']);
    expect(one(['features', 'onboardingChecklist'], true)).toEqual(['/dashboard']);
    // The Usage screen is only where its route is.
    expect(one(['features', 'usagePage'], true)).toEqual([]);
    // Every feature block names screens the world has, and the elements it brings are on them.
    for (const [id, f] of Object.entries(FEATURES)) {
      for (const r of f.screens) expect([id, r, r in MAIN.routes || r === '/usage']).toEqual([id, r, true]);
      for (const node of NODE_IDS) if (nodeMeta(node).feature === id) expect([node, (f.screens as readonly string[]).includes(nodeMeta(node).route)]).toEqual([node, true]);
    }
  });
  test('shared elements reach every screen that draws them; tokens every screen; data and APIs through usedBy', () => {
    expect(one(['nodes', 'app.logo', 'text'], 'Acme Inc').sort()).toEqual(Object.keys(MAIN.routes).sort());
    expect(one(['nodes', 'app.signin', 'text'], 'Log in')).toEqual(['/pricing']);
    expect(one(['nodes', 'app.error.title', 'text'], 'Oops').sort()).toEqual(['/dashboard', '/pricing', '/settings/team']);
    expect(one(['tokens', '--radius-lg'], '8px')).toEqual(Object.keys(MAIN.routes));
    expect(one(['api', 'GET /api/team/members', 'summary'], 'Members of the team')).toEqual(['/settings/team']);
    expect(one(['data', 'tables', 'invoices', 'columns', 'note'], { type: 'text', nullable: true })).toEqual(['/checkout', '/settings/billing']);
    expect(one(['tests', 'sign-in', 'title'], 'Sign in')).toEqual([]);
  });

  const KEY = 'ACME-151';
  const items = ['studio', 'plans', KEY, 'items'];
  /** ACME-151's approved plan with one free-text item at the end. */
  const planned = () => commitChanges(acme(), 'studio/acme-151-bulk-invites', [
    { path: [...items, 6], value: { id: 'copy', layer: 'flow', op: 'change', target: 'Invite form', title: 'Check the copy with Ana', effects: [] } },
    { path: ['studio', 'plans', KEY, 'status'], value: 'approved' },
  ], { message: 'Plan: a note', author: me, at: NOW }).project;
  const planIn = (p: ReturnType<typeof acme>) => planOf(workspaceSpec(p, p.workspaces['acme-151']!), KEY)!;
  const working = (p: ReturnType<typeof acme>) => p.workspaces['acme-151']!.working;
  test('editing an approved plan puts it back to draft as a second change', () => {
    let p = planned();
    expect(planIn(p).status).toBe('approved');
    p = makeChange(p, 'acme-151', { path: [...items, 0, 'title'], value: 'Add the invites table' }, me, NOW + 1);
    expect(working(p).map((c) => [c.path.join('/'), c.title, c.layer])).toEqual([
      [`studio/plans/${KEY}/items/0/title`, 'Plan: change "Add table invites"', 'plan'],
      [`studio/plans/${KEY}/status`, PLAN_REOPENED, 'plan'],
    ]);
    expect(PLAN_REOPENED).toBe('Plan changed, needs approval again');
    expect(working(p)[1]).toMatchObject({ before: 'approved', after: 'draft', by: me });
    expect(planIn(p)).toMatchObject({ status: 'draft', approvedBy: ME });
    // Typing on in the same field is still that one edit, and a second edit elsewhere needs no second "back to draft".
    p = makeChange(p, 'acme-151', { path: [...items, 0, 'title'], value: 'Add the invites table.' }, me, NOW + 2);
    expect(working(p).map((c) => c.after)).toEqual(['Add the invites table.', 'draft']);
    p = makeChange(p, 'acme-151', { path: [...items, 1, 'title'], value: 'POST /api/team/invites' }, me, NOW + 3);
    expect(working(p)).toHaveLength(3);
    // Approving again saves the edited plan: nothing of it is left unsaved, and it is approved.
    p = approvePlan(p, 'acme-151', ME, NOW + 4);
    expect(working(p)).toHaveLength(0);
    expect(planIn(p)).toMatchObject({ status: 'approved', approvedAt: NOW + 4 });
    expect(planIn(p).items[0]!.title).toBe('Add the invites table.');
  });
  test('taking the edit back leaves the plan approved; replacing the whole list counts as an edit', () => {
    let p = makeChange(planned(), 'acme-151', { path: [...items, 0, 'title'], value: 'x' }, me, NOW + 1);
    p = makeChange(p, 'acme-151', { path: [...items, 0, 'title'], value: 'Add table invites' }, me, NOW + 2);
    expect(working(p)).toHaveLength(0);
    expect(planIn(p).status).toBe('approved');
    const list = planIn(p).items;
    p = makeChange(p, 'acme-151', { path: items, value: [...list.slice(1), list[0]!] as never }, me, NOW + 3);
    expect(working(p).map((c) => c.title)).toEqual([expect.any(String), PLAN_REOPENED]);
    expect(planIn(p).status).toBe('draft');
    // A commit that edits an approved plan carries the same second change.
    const spec = workspaceSpec(planned(), planned().workspaces['acme-151']!);
    expect(buildChanges(spec, [{ path: [...items, 2], value: undefined }], me, NOW).map((c) => c.title)).toEqual(['Plan: remove "GET /api/team/invites lists pending invites"', PLAN_REOPENED]);
  });
  test('ticking a free-text item done is not a change to the plan; a draft plan stays a draft with one change', () => {
    let p = makeChange(planned(), 'acme-151', { path: [...items, 6, 'done'], value: true }, me, NOW + 1);
    expect(working(p).map((c) => c.title)).toEqual(['Plan: tick "Check the copy with Ana"']);
    expect(planIn(p)).toMatchObject({ status: 'approved' });
    expect(planIn(p).items[6]!.done).toBe(true);
    p = makeChange(p, 'acme-151', { path: [...items, 6, 'done'], value: false }, me, NOW + 2);
    expect(planIn(p).status).toBe('approved');
    // The same item replaced whole, with only its tick different.
    p = makeChange(planned(), 'acme-151', { path: [...items, 6], value: { ...planIn(planned()).items[6]!, done: true } as never }, me, NOW + 3);
    expect(working(p)).toHaveLength(1);
    expect(planIn(p).status).toBe('approved');
    expect(planReopen(workspaceSpec(planned(), planned().workspaces['acme-151']!), { path: [...items, 6, 'title'], value: 'Check the copy' })).toMatchObject({ path: ['studio', 'plans', KEY, 'status'], value: 'draft' });
    // ACME-160's plan is a draft: an edit is one change.
    const draft = makeChange(acme(), 'acme-160', { path: ['studio', 'plans', 'ACME-160', 'items', 0, 'title'], value: 'Steps table' }, me, NOW);
    expect(draft.workspaces['acme-160']!.working).toHaveLength(1);
  });

  test('a ticket filed from a log entry says what failed, where and why, and takes the same errors with it', () => {
    let p = acme();
    const env = () => p.envs['preview:128']!;
    const crash = env().logs.find((l) => l.status === 500 && l.path === '/api/plans')!;
    // It is ACME-169 already: not filed twice.
    expect(ticketFromLog(p, 'preview:128', crash.id, ME, NOW)).toMatchObject({ ok: false, reason: 'filed', text: 'This is already filed as ACME-169.' });
    expect(ticketFromLog(p, 'preview:128', 'nope', ME, NOW)).toMatchObject({ ok: false, reason: 'missing' });
    // The same log before anyone filed it.
    p = { ...p, envs: { ...p.envs, 'preview:128': { ...env(), logs: env().logs.map(({ ticket: _t, ...l }) => l) } } };
    const res = ticketFromLog(p, 'preview:128', crash.id, ME, NOW);
    if (!res.ok) throw new Error(res.text);
    expect(res.ticket).toMatchObject({ key: 'ACME-170', title: 'Server error on GET /api/plans in pr-128', type: 'error', priority: 'high', reporter: ME, assignees: [], column: 'c-todo', related: ['ACME-142'] });
    expect(res.ticket.summary).toBe("GET /api/plans returns 500 in pr-128: Cannot read properties of undefined (reading 'price_monthly').");
    const problem = res.ticket.brief.problem;
    for (const part of ['GET /api/plans answered 500 in pr-128 (https://pr-128.acme-web.robodev.dev), 3 times.', "The error: \"Cannot read properties of undefined (reading 'price_monthly')\".", 'The call came from the Pricing screen (/pricing).', 'apps/robodev-be/src/api/plans/list.ts:14:28', 'pr-128 has no rows in plans.']) expect(problem).toContain(part);
    expect(res.ticket.brief.criteria).toEqual(['GET /api/plans answers without a server error in pr-128.', 'Pricing (/pricing) loads in pr-128.']);
    expect(res.ticket.brief.stories).toHaveLength(1);
    // The entry and the other 500s of that endpoint are linked; nothing else is.
    const logs = res.project.envs['preview:128']!.logs;
    expect(res.linked).toBe(3);
    expect(logs.filter((l) => l.ticket === 'ACME-170').every((l) => l.path === '/api/plans' && l.status === 500)).toBe(true);
    expect(logs.filter((l) => l.ticket).length).toBe(3);
    expect(res.project.activity[0]).toMatchObject({ kind: 'board', ticket: 'ACME-170', text: 'Filed ACME-170 Server error on GET /api/plans in pr-128 from the pr-128 logs', by: me });
    // A refused request is not a server error, and says its status.
    const declined = p.envs.staging!.logs.find((l) => l.status === 402)!;
    const second = ticketFromLog(p, 'staging', declined.id, ME, NOW);
    expect(second.ok && second.ticket.title).toBe('Error 402 on POST /api/checkout on staging');
    expect(envWhere(p.envs['local:acme-151']!)).toBe('in the local database of acme-151');
  });

  test('share keeps the title and the description it is given, and writes them when it is not', () => {
    const started = startWorkspace(acme(), { kind: 'scratch', title: 'Pricing polish', owner: ME, at: NOW });
    let p = makeChange(started.project, started.workspace.id, { path: ['nodes', 'pricing.title', 'text'], value: 'Plans' }, me, NOW);
    p = saveWorking(p, started.workspace.id, { message: 'Shorter title', author: me, at: NOW }).project;
    const body = 'Shorter headline on pricing.\n\nPlease look at it on a phone.';
    const written = share(p, started.workspace.id, ME, NOW + 1, { title: ' Shorter pricing headline ', body: `${body}\n`, reviewers: ['u-maya'] });
    expect(written.ok && written.project.prs[135]).toMatchObject({ title: 'Shorter pricing headline', body, reviews: [{ by: 'u-maya', state: 'requested' }] });
    const drafted = share(p, started.workspace.id, ME, NOW + 1, { title: '', body: '   ' });
    expect(drafted.ok && drafted.project.prs[135]).toMatchObject({ title: 'Pricing polish', body: sharedBody(p, started.workspace.id) });
    expect(sharedBody(p, started.workspace.id)).toBe('Changes\n- Pricing title text "Simple pricing for every team" → "Plans"');
    expect(sharedBody(acme(), 'acme-151').split('\n')[0]).toBe('ACME-151: Admins paste several emails, pick a role and see pending invites in one place.');
  });
});
