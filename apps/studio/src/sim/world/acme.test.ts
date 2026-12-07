import { describe, expect, test } from 'bun:test';
import { branchCommits, chain, specAt } from '@/model/git';
import { editable } from '@/model/workspace';
import { deepEqual } from '@/model/spec';
import { MAIN_SPEC } from './base';
import { START_SCRIPTS, buildAcme, scriptFor } from './acme';
import { beatsOf } from './play';
import { fileText, repoFiles } from '@/sim/files';
import { FIRST_COMMIT, SETUP_BRANCH, SETUP_COMMIT, SETUP_FILES, SETUP_STEPS, SETUP_WORKSPACE, boardKey, buildStarter, starterBoard, starterSignedOff } from './starter';

const NOW = 1_800_000_000_000;
/** Commit ids WORLD.md quotes for the seeded branches. */
const WORLD_IDS = { plan160: 'f652a7d', plan142: '277a359', dense149: '7ab8c6b' };

describe('buildAcme', () => {
  const p = buildAcme(NOW);
  test('main is the root plus the three commits of WORLD.md, and ends as the app on main', () => {
    expect(chain(p, p.branches.main!.head).map((c) => [c.id, c.message, c.author])).toEqual([
      ['4e1f9a2', 'Empty state when no plans are available (#121)', { kind: 'person', id: 'u-maya' }],
      ['a1b2c3d', 'Clearer CTA on the Pro card', { kind: 'person', id: 'u-maya' }],
      ['9a37cff', 'Bump Povio UI to 6.0', { kind: 'person', id: 'u-urban' }],
    ]);
    expect(deepEqual(specAt(p, '9a37cff'), MAIN_SPEC)).toBe(true);
    expect(p.commits['a1b2c3d']!.changes[0]).toMatchObject({ before: 'Upgrade', after: 'Upgrade to Pro' });
    expect(p.commits['9a37cff']!.changes[0]).toMatchObject({ before: '12px', after: '14px' });
    expect(p.commits['4e1f9a2']!.merged).toEqual({ pr: 121, branch: 'studio/acme-158-empty-plans', ticket: 'ACME-158' });
  });
  test('has the same commit ids on every fresh demo, whatever the moment, like main\'s', () => {
    const later = buildAcme(NOW + 5 * 3_600_000 + 1234);
    expect(Object.keys(later.commits).sort()).toEqual(Object.keys(p.commits).sort());
    for (const b of Object.keys(p.branches)) expect([b, later.branches[b]!.head, later.branches[b]!.remoteHead]).toEqual([b, p.branches[b]!.head, p.branches[b]!.remoteHead]);
    // The ones WORLD.md quotes.
    const id = (branch: string, message: string) => chain(p, p.branches[branch]!.head, '9a37cff').find((c) => c.message === message)?.id;
    expect(id('studio/acme-160-onboarding-checklist', 'Plan: onboarding checklist')).toBe(WORLD_IDS.plan160);
    expect(id('studio/acme-142-annual-billing', 'Plan: annual billing')).toBe(WORLD_IDS.plan142);
    expect(id('studio/acme-149-dense-cards', 'Denser plan cards')).toBe(WORLD_IDS.dense149);
  });
  test('is the same for the same moment, apart from generated ids', () => {
    const strip = (x: unknown) => JSON.stringify(x).replace(/"(id|commit|run|parent|head|remoteHead|forkPoint|mergeCommit)":"[^"]*"/g, '');
    const a = buildAcme(NOW);
    expect(Object.keys(a.tickets)).toEqual(Object.keys(p.tickets));
    expect(strip(a.tickets)).toBe(strip(p.tickets));
    expect(strip(a.workspaces)).toBe(strip(p.workspaces));
  });
  test('every ticket has a full brief; commits on branches are by who WORLD.md says', () => {
    for (const t of Object.values(p.tickets)) {
      expect(t.brief.problem.length).toBeGreaterThan(20);
      expect(t.brief.stories.length).toBeGreaterThanOrEqual(1);
      expect(t.brief.criteria.length).toBeGreaterThanOrEqual(2);
    }
    expect(p.tickets['ACME-142']!.brief.criteria).toHaveLength(4);
    const authors = (branch: string) => chain(p, p.branches[branch]!.head, '9a37cff').map((c) => [c.message, c.author.kind === 'person' ? c.author.id : c.author.kind === 'agent' ? c.author.agent : 'ci']);
    expect(authors('studio/acme-142-annual-billing')).toEqual([['Plan: annual billing', 'claude-code'], ['Approve the change plan', 'u-ana'], ['Yearly prices and billing interval', 'claude-code'], ['Billing toggle on pricing, yearly by default', 'claude-code'], ['Tests for yearly billing', 'claude-code']]);
    expect(authors('studio/acme-151-bulk-invites')).toEqual([['Plan: bulk invites', 'claude-code'], ['Approve the change plan', 'u-urban'], ['invites table and endpoints', 'claude-code'], ['Invite form takes several emails', 'claude-code']]);
    expect(authors('robodev/acme-163')).toEqual([['Plan: usage page', 'robodev'], ['Approve the change plan', 'u-urban'], ['Usage endpoint and storage counter', 'robodev']]);
    expect(authors('studio/acme-149-dense-cards')).toEqual([['Denser plan cards', 'u-maya']]);
    expect(authors('studio/acme-160-onboarding-checklist')).toEqual([['Plan: onboarding checklist', 'u-ana']]);
    // Save and agent turns push: every local branch of yours is on GitHub as it is here.
    for (const b of ['studio/acme-142-annual-billing', 'studio/acme-151-bulk-invites', 'studio/acme-155-upgrade-test']) expect(p.branches[b]!.remoteHead).toBe(p.branches[b]!.head);
    // ACME-142's test commit changes one step of the Upgrade test, and ACME-155's answer another.
    const tests = chain(p, p.branches['studio/acme-142-annual-billing']!.head, '9a37cff').find((c) => c.message === 'Tests for yearly billing')!;
    expect(tests.changes.map((c) => c.path.join('/'))).toEqual(['tests/yearly-billing', 'tests/checkout-yearly', 'tests/upgrade-to-pro/steps/6']);
    expect(tests.changes[2]!.after).toMatchObject({ text: 'Pay $276', do: { kind: 'click', role: 'button', name: 'Pay $276' } });
    expect(p.threads['th-acme-155']!.script[0]!.work!.changes!.map((c) => c.path.join('/'))).toEqual(['tests/upgrade-to-pro/steps/2']);
    // The agent applied the invites migration to ACME-151's local database; pr-131 has sample data, pr-128 has none.
    expect(p.envs['local:acme-151']!.rows.invites).toEqual([]);
    expect(p.envs['preview:131']!.rows.plans).toHaveLength(3);
    expect(p.envs['preview:128']!.rows.plans).toHaveLength(0);
  });
  test('scripts: the scripted starts, and an honest generic one for the rest', () => {
    expect(Object.keys(START_SCRIPTS)).toEqual(['ACME-166', 'ACME-169']);
    expect(scriptFor(p, 'ACME-166').map((t) => t.when)).toEqual(['auto', 'plan-approved']);
    expect(beatsOf(scriptFor(p, 'ACME-166')[1]!)).toEqual(['work', 'step:0', 'step:1', 'step:2', 'commit', 'tests', 'pr', 'done']);
    // A cloud agent also loads sample data into the preview it creates, and says so.
    expect(scriptFor(p, 'ACME-166', 'claude-code')).toEqual(scriptFor(p, 'ACME-166'));
    const cloud = scriptFor(p, 'ACME-166', 'robodev')[1]!;
    expect(cloud.work!.steps.at(-1)).toEqual({ text: 'Load sample data into the preview' });
    expect(cloud.done).toContain('sample data');
    expect(p.threads['th-acme-163']!.script[0]!.work!.steps.at(-1)!.text).toBe('Load sample data into the preview');
    const generic = scriptFor(p, 'ACME-167');
    expect(generic.map((t) => t.when)).toEqual(['auto', 'plan-approved']);
    expect(generic[0]!.proposePlan).toContain('1. Pricing follows the system dark mode setting.');
    expect(generic[1]!.say).toContain('demo agent');
    expect(generic[1]!.say).toContain('ACME-166');
    expect(p.threads['th-acme-155']!.script.map((t) => t.when)).toEqual(['answer:test', 'answer:app']);
  });
});

describe('buildStarter', () => {
  test('a minimal project: one screen, one test, no board, no backend', () => {
    const p = buildStarter({ name: 'Portfolio site', source: 'folder', group: 'Personal' }, NOW);
    const spec = specAt(p, p.branches[SETUP_BRANCH]!.head);
    expect(p).toMatchObject({ id: 'portfolio-site', board: null, group: 'Personal', baseBranch: 'main', backend: { linked: false } });
    expect(spec.routes).toEqual({ '/': { title: 'Home', file: 'apps/fe/src/routes/index.tsx', auth: 'public' } });
    expect(spec.nodes['home.title']!.text).toBe('Welcome to Portfolio site');
    expect(spec.nodes['home.subtitle']!.text).toBe('Edit this page to get started.');
    expect(spec.nodes['home.cta']).toMatchObject({ text: 'Get started', variant: 'primary' });
    expect(spec.tokens).toEqual(MAIN_SPEC.tokens);
    expect(Object.keys(spec.studio.states)).toEqual(['default']);
    expect(spec.studio.pages.home!.frames).toMatchObject([{ route: '/', viewports: ['phone', 'desktop'] }]);
    expect(Object.keys(spec.tests)).toEqual(['home-loads']);
    expect(Object.keys(spec.data.tables)).toEqual([]);
    expect(Object.keys(p.tickets)).toEqual([]);
    expect(Object.keys(p.envs)).toEqual([]);
  });
  test("Studio's setup is a scratch workspace on studio/setup, saved and pushed; main is the repository as it was", () => {
    const p = buildStarter({ name: 'Portfolio site', source: 'folder' }, NOW);
    const main = specAt(p, p.branches.main!.head);
    // main: the app with none of Studio's files, at the repository's own head, read-only like every base.
    expect(chain(p, p.branches.main!.head).map((c) => c.message)).toEqual([FIRST_COMMIT]);
    expect(Object.keys(main.routes)).toEqual(['/']);
    expect(main.nodes['home.title']!.text).toBe('Welcome to Portfolio site');
    expect([main.studio.states, main.studio.pages, main.tests]).toEqual([{}, {}, {}]);
    expect(editable(p, p.workspaces.main!, 'u-urban')).toMatchObject({ ok: false, offer: 'start-branch' });
    // studio/setup: one commit with Studio's files, on GitHub, in a workspace of its own you can edit.
    expect(Object.keys(p.workspaces)).toEqual(['main', SETUP_WORKSPACE]);
    expect(p.workspaces[SETUP_WORKSPACE]).toMatchObject({ kind: 'scratch', title: SETUP_COMMIT, branch: SETUP_BRANCH, status: 'active', checkedOutBy: ['u-urban'], devPort: 5174, worktree: '../portfolio-site.worktrees/setup', working: [] });
    expect(branchCommits(p, SETUP_BRANCH).map((c) => c.message)).toEqual([SETUP_COMMIT]);
    expect(p.branches[SETUP_BRANCH]).toMatchObject({ forkPoint: p.branches.main!.head, remoteHead: p.branches[SETUP_BRANCH]!.head });
    expect(editable(p, p.workspaces[SETUP_WORKSPACE]!, 'u-urban')).toEqual({ ok: true });
    expect(p.activity.map((a) => a.text)).toEqual([SETUP_COMMIT, `Started ${SETUP_COMMIT} on ${SETUP_BRANCH}`]);
    expect(Object.values(p.prs)).toEqual([]);
  });
  test('Share opens pull request #1 for the setup, and Sign off puts it on main for the whole team', () => {
    const p = starterSignedOff({ name: 'Portfolio site', source: 'folder' }, NOW);
    const main = specAt(p, p.branches.main!.head);
    expect(chain(p, p.branches.main!.head).map((c) => c.message)).toEqual([FIRST_COMMIT, `${SETUP_COMMIT} (#1)`]);
    expect(p.branches.main!.remoteHead).toBe(p.branches.main!.head);
    expect(p.prs[1]).toMatchObject({ number: 1, branch: SETUP_BRANCH, title: SETUP_COMMIT, state: 'merged' });
    expect(p.workspaces[SETUP_WORKSPACE]!.status).toBe('merged');
    expect(Object.keys(main.studio.states)).toEqual(['default']);
    expect(Object.keys(main.studio.pages)).toEqual(['home']);
    expect(Object.keys(main.tests)).toEqual(['home-loads']);
    // CI ran main's tests after the merge: the one test passes.
    const runs = Object.values(p.runs).filter((r) => r.workspace === 'main');
    expect(runs.map((r) => [r.status, r.commit, r.results.map((x) => x.status)])).toEqual([['pass', p.branches.main!.head, ['pass']]]);
    expect(p.activity.map((a) => a.text).slice(0, 3)).toEqual(['1 test passed on main', `Signed off #1 ${SETUP_COMMIT}: merged into main`, `Opened pull request #1: ${SETUP_COMMIT}`]);
    expect(p.next.pr).toBe(2);
  });
  test('the commit ids WORLD.md quotes for a new project', () => {
    const p = buildStarter({ name: 'Harbor booking', source: 'github', repo: 'povio/harbor-booking' }, NOW);
    expect(p.branches.main!.head).toBe('9dc2c2e');
    expect(p.branches[SETUP_BRANCH]!.head).toBe('852f790');
    expect(starterSignedOff({ name: 'Harbor booking', source: 'github', repo: 'povio/harbor-booking' }, NOW + 5).branches.main!.head).toBe('8b9976c');
  });
  test('with Robodev: a users table, staging and production, and a local database for main', () => {
    const p = buildStarter({ name: 'Acme dashboard', source: 'robodev' }, NOW);
    expect(p.backend.linked).toBe(true);
    expect(Object.keys(specAt(p, p.branches.main!.head).data.tables)).toEqual(['users']);
    expect(Object.keys(p.envs).sort()).toEqual(['local:main', 'local:setup', 'production', 'staging']);
    expect(p.envs['local:main']).toMatchObject({ kind: 'local', workspace: 'main', branch: 'main', writable: true, url: 'http://localhost:5173' });
    expect(p.envs['local:setup']).toMatchObject({ kind: 'local', workspace: SETUP_WORKSPACE, branch: SETUP_BRANCH, writable: true, url: 'http://localhost:5174' });
    // Signed off, the setup's local database goes with its workspace, and staging runs main with the setup.
    const done = starterSignedOff({ name: 'Acme dashboard', source: 'robodev' }, NOW);
    expect(Object.keys(done.envs).sort()).toEqual(['local:main', 'production', 'staging']);
    expect(done.envs.staging!.commit).toBe(done.branches.main!.head);
    expect(p.envs.staging!.rows.users!.length).toBeGreaterThan(0);
    const { board, tickets } = starterBoard(p, NOW);
    expect(board.key).toBe('ACME');
    expect(Object.keys(tickets)).toEqual(['ACME-1', 'ACME-2', 'ACME-3', 'ACME-4']);
  });
  test('the setup steps the projects home plays say what buildStarter leaves behind', () => {
    expect(SETUP_STEPS.map((s) => s.title)).toEqual(['Clone or open the project', 'Detect the stack', 'Install dependencies', 'Add .pyro-studio and the Vite plugin', 'Start the app', 'Attach Pyro']);
    expect(SETUP_STEPS.every((s) => s.detail.length > 20 && s.detail.endsWith('.'))).toBe(true);
    const p = buildStarter({ name: 'Field notes', source: 'github', repo: 'povio/field-notes' }, NOW);
    const spec = specAt(p, p.branches[SETUP_BRANCH]!.head);
    // One commit on the setup branch (main is not changed), named in the step, with exactly the files the step lists.
    const commits = branchCommits(p, SETUP_BRANCH);
    expect(commits.map((c) => c.message)).toEqual([SETUP_COMMIT]);
    expect(chain(p, p.branches.main!.head).map((c) => c.message)).toEqual([FIRST_COMMIT]);
    expect(SETUP_STEPS[3]!.detail).toContain(`"${SETUP_COMMIT}"`);
    expect(SETUP_STEPS[3]!.detail).toContain(SETUP_BRANCH);
    expect(SETUP_STEPS[3]!.detail).toContain('main is not changed');
    expect([...new Set(commits[0]!.changes.flatMap((c) => c.files.map((f) => f.file)))].sort()).toEqual([...SETUP_FILES].sort());
    for (const file of SETUP_FILES) expect(repoFiles(spec)).toContain(file);
    expect(SETUP_STEPS[3]!.detail).toContain('tests/e2e/home-loads.spec.ts');
    expect(SETUP_STEPS[3]!.detail).toContain('Default state');
    expect(SETUP_STEPS[3]!.detail).toContain('Home canvas page');
    expect(Object.keys(spec.studio.states)).toEqual(['default']);
    expect(Object.keys(spec.studio.pages)).toEqual(['home']);
    expect(fileText(spec, 'apps/fe/vite.config.ts').join('\n')).toContain('pyroStudio()');
    // The stack it records is the one the step names, and the app runs on main and on the setup branch at the ports the step gives.
    for (const part of p.stack) expect(SETUP_STEPS[1]!.detail).toContain(part);
    expect(SETUP_STEPS[4]!.detail).toContain(`on main at http://localhost:${p.workspaces.main!.devPort}`);
    expect(SETUP_STEPS[4]!.detail).toContain(`on ${SETUP_BRANCH} at http://localhost:${p.workspaces[SETUP_WORKSPACE]!.devPort}`);
    expect(buildStarter({ name: 'Acme dashboard', source: 'robodev' }, NOW).stack).toContain('Robodev');
    expect(SETUP_STEPS[1]!.detail).toContain('Robodev');
  });
  test('a board picked in Boards gives its key and title to the starter tickets', () => {
    const p = buildStarter({ name: 'Field notes', source: 'folder' }, NOW);
    const { board, tickets } = starterBoard(p, NOW, { key: ' web-2 ', title: ' Website ' });
    expect(board).toMatchObject({ key: 'WEB2', title: 'Website', url: 'https://boards.povio.dev/b/web2' });
    expect(Object.keys(tickets)).toEqual(['WEB2-1', 'WEB2-2', 'WEB2-3', 'WEB2-4']);
    expect(Object.values(tickets).map((t) => t.title)).toEqual(Object.values(starterBoard(p, NOW).tickets).map((t) => t.title));
    expect(starterBoard(p, NOW).board).toMatchObject({ key: 'FIEL', title: 'Field notes' });
    // A key with nothing usable in it falls back to the one made from the project's name.
    expect(starterBoard(p, NOW, { key: '--', title: '' }).board).toMatchObject({ key: 'FIEL', title: 'Field notes' });
    expect([boardKey('acme'), boardKey('9 lives'), boardKey('a-very-long-board-key')]).toEqual(['ACME', 'LIVES', 'AVERYLONGB']);
  });
});
