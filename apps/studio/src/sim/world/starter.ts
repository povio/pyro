/**
 * A minimal starter project: what "Add project" gives you. One Home screen, the same
 * theme tokens as Acme, one test, no tickets (Boards not connected), and a `users` table only
 * when Robodev is linked.
 *
 * Studio's own files are a change like any other, so they do not go onto main: they are saved and
 * pushed on a scratch workspace, `studio/setup`, whose Share opens the pull request and whose Sign off
 * puts the setup on main for the whole team.
 */
import { addActivity, advanceRun, commitChanges, patchWs, person, share, signOff } from '@/model/actions';
import { commitOn, push } from '@/model/git';
import { slug, startWorkspace } from '@/model/workspace';
import type { AppSpec, Board, CommitId, Json, NodeProps, Project, TestPlan, Ticket, TicketKey, Time, Workspace, WorkspaceId } from '@/model/types';
import { HOME_NODES } from '@/sim/app/nodes';
import { baseEnvs, createLocalEnv } from '@/sim/backend';
import { DATA, FE, ME, PAGE_FILE, PEOPLE, STATES, STATE_FILE, TEST_FILE, TOKENS, step } from './base';

export interface StarterInput {
  name: string;
  source: 'folder' | 'github' | 'robodev';
  repo?: string;
  group?: string;
  robodev?: boolean;
}
const COLORS = ['#2f6bff', '#7c3aed', '#e8590c', '#14803d', '#b7791f', '#d8432f'];

/** The one commit Studio makes when it sets a project up, on `SETUP_BRANCH`. Also the setup workspace's title, so its pull request and merge carry it. */
export const SETUP_COMMIT = 'Add Pyro Studio';
/** The branch Studio's setup is saved on: work without a ticket, like any other. */
export const SETUP_BRANCH = 'studio/setup';
/** The scratch workspace of that branch. A new project opens on it. */
export const SETUP_WORKSPACE: WorkspaceId = 'setup';
/** The commit the repository's default branch is at when the project is added. Studio changes nothing on it. */
export const FIRST_COMMIT = 'Initial commit';
/** The files that commit adds: what `buildStarter` commits (a test keeps the two equal). */
export const SETUP_FILES = [STATE_FILE('default'), PAGE_FILE('home'), TEST_FILE('home-loads')];
/**
 * What "Add project" does, in the order it does it. The projects home plays these while a project
 * is set up, so the words must be what `buildStarter` really leaves behind: the stack it records,
 * the one commit with Studio's files on its own branch, the app running on main and on that branch.
 */
export const SETUP_STEPS: { title: string; detail: string }[] = [
  { title: 'Clone or open the project', detail: 'Clones the repository from GitHub, or opens the folder you picked. Nothing in it is changed yet.' },
  { title: 'Detect the stack', detail: 'Reads package.json and the Vite config: React, Vite, Tailwind and Povio UI, and Robodev when the project is linked to it.' },
  { title: 'Install dependencies', detail: 'Runs bun install in the project folder.' },
  { title: 'Add .pyro-studio and the Vite plugin', detail: `Adds the Default state and the Home canvas page in .pyro-studio, a first test (${TEST_FILE('home-loads')}) and the Pyro plugin in the Vite config on a new branch, ${SETUP_BRANCH}, saved as one commit, "${SETUP_COMMIT}", and pushed. main is not changed.` },
  { title: 'Start the app', detail: `Starts the app on main at http://localhost:5173 and on ${SETUP_BRANCH} at http://localhost:5174, each with its own local database when the project is linked to Robodev.` },
  { title: 'Attach Pyro', detail: 'Opens the running app in Pyro, so Studio can draw every screen, state and size, and run the tests.' },
];

export function buildStarter(input: StarterInput, now: Time): Project {
  const id = slug(input.name) || 'project';
  const robodev = input.robodev ?? input.source === 'robodev';
  const home = HOME_NODES as Record<string, NodeProps>;
  const nodes: Record<string, NodeProps> = {
    ...home,
    'home.title': { ...home['home.title'], text: `Welcome to ${input.name}` },
    'home.subtitle': { ...home['home.subtitle'], text: 'Edit this page to get started.' },
    'home.cta': { ...home['home.cta'], text: 'Get started', variant: 'primary' },
  };
  const rootSpec: AppSpec = {
    tokens: TOKENS, features: {}, nodes,
    routes: { '/': { title: 'Home', file: FE + 'routes/index.tsx', auth: 'public' } },
    data: { tables: robodev ? { users: DATA.tables.users! } : {} }, api: {}, tests: {},
    studio: { states: {}, pages: {}, demos: {}, plans: {}, whiteboards: {} },
  };
  const test: TestPlan = {
    id: 'home-loads', title: 'Home loads', file: TEST_FILE('home-loads'),
    steps: [
      step('Open the home page', { kind: 'goto', route: '/' }),
      step('See the welcome', { kind: 'expectText', text: `Welcome to ${input.name}` }),
      step('See the Get started button', { kind: 'expectVisible', role: 'button', name: 'Get started' }),
    ],
  };
  const baseWs: Workspace = { id: 'main', kind: 'base', title: 'main', branch: 'main', owner: ME, cloud: false, checkedOutBy: [ME], status: 'active', worktree: '.', devPort: 5173, working: [], redo: [], threads: [], comments: [], createdAt: now };
  let p: Project = {
    id, name: input.name, repo: input.repo ?? `povio/${id}`, folder: `~/Povio/${id}`, stack: ['React', 'Vite', 'Tailwind', 'Povio UI', ...(robodev ? ['Robodev'] : [])],
    color: COLORS[[...id].reduce((n, c) => n + c.charCodeAt(0), 0) % COLORS.length]!, ...(input.group ? { group: input.group } : {}),
    baseBranch: 'main', people: PEOPLE, board: null, tickets: {}, rootSpec, commits: {},
    branches: { main: { name: 'main', head: null as unknown as CommitId, forkPoint: null as unknown as CommitId, remoteHead: null } },
    workspaces: { main: baseWs }, prs: {}, threads: {}, runs: {}, envs: {},
    backend: { linked: robodev, name: id, secrets: robodev ? [{ name: 'SESSION_SECRET', envs: ['local', 'preview', 'staging', 'production'], updatedAt: now }] : [], signIn: [{ method: 'Email and password', enabled: true }], backups: [] },
    activity: [], next: { pr: 1, ticket: 1, port: 5174 }, createdAt: now, openedAt: now,
  };
  // The repository as it is: main at its own head, on GitHub. The app above is already there; Studio's files are not.
  p = commitOn(p, 'main', { message: FIRST_COMMIT, author: person(ME), at: now, changes: [] }).project;
  const head = p.branches.main!.head;
  p = { ...p, branches: { main: { name: 'main', head, forkPoint: head, remoteHead: head } } };
  // With Robodev: staging and production, and main's local database (main is checked out on your machine).
  p = createLocalEnv(baseEnvs(p, now), 'main', now);
  // Studio's own files are a change like any other: a scratch workspace on studio/setup, with its own worktree,
  // dev server and local database, saved as one commit and pushed (Save always pushes).
  const started = startWorkspace(p, { kind: 'scratch', title: 'setup', owner: ME, at: now, id: SETUP_WORKSPACE });
  p = createLocalEnv(patchWs(started.project, SETUP_WORKSPACE, { title: SETUP_COMMIT }), SETUP_WORKSPACE, now);
  p = addActivity(p, { at: now, by: person(ME), kind: 'workspace', text: `Started ${SETUP_COMMIT} on ${SETUP_BRANCH}`, workspace: SETUP_WORKSPACE });
  p = commitChanges(p, SETUP_BRANCH, [
    { path: ['studio', 'states', 'default'], value: STATES.default as unknown as Json, title: 'Add the Default state' },
    { path: ['studio', 'pages', 'home'], value: { id: 'home', name: 'Home', frames: [{ id: 'f-home', route: '/', x: 0, y: 0, viewports: ['phone', 'desktop'], states: ['default'] }], links: [], notes: [] }, title: 'Add the Home canvas page' },
    { path: ['tests', 'home-loads'], value: test as unknown as Json, title: 'Add test: Home loads' },
  ], { message: SETUP_COMMIT, author: person(ME), at: now }).project;
  const pushed = push(p, SETUP_BRANCH);
  if (pushed.ok) p = pushed.project;
  return addActivity(p, { at: now, by: person(ME), kind: 'commit', text: SETUP_COMMIT, workspace: SETUP_WORKSPACE });
}

/**
 * A project that was added some time ago: its setup was shared as pull request #1 and signed off, so Studio's files
 * are on main for the whole team, and CI's run of main's tests after the merge has finished. The seeded demo's other
 * projects are these.
 */
export function starterSignedOff(input: StarterInput, at: Time): Project {
  const p = buildStarter(input, at);
  const shared = share(p, SETUP_WORKSPACE, ME, at);
  if (!shared.ok) return p;
  const merged = signOff(shared.project, SETUP_WORKSPACE, ME, at);
  if (!merged.ok) return shared.project;
  return merged.ci ? advanceRun(merged.project, merged.ci, at, Number.POSITIVE_INFINITY) : merged.project;
}

/** A board key as Boards has them: letters and digits, starting with a letter, upper case ("ACME"). '' when nothing is left. */
export const boardKey = (text: string): string => text.toUpperCase().replace(/[^A-Z0-9]/g, '').replace(/^[0-9]+/, '').slice(0, 10);

/**
 * The small board `connectBoard` attaches to a project that has none: four tickets about the Home screen.
 * With `given` (a board picked in Povio Boards) it has that key and title, and the tickets are keyed with it.
 */
export function starterBoard(p: Project, now: Time, given?: { key: string; title: string }): { board: Board; tickets: Record<TicketKey, Ticket> } {
  const key = (given ? boardKey(given.key) : '') || boardKey(p.name.replace(/[^A-Za-z]/g, '').slice(0, 4)) || 'PRJ';
  const board: Board = {
    key, title: given?.title.trim() || p.name, url: `https://boards.povio.dev/b/${given ? key.toLowerCase() : p.id}`,
    columns: [
      { id: 'c-todo', title: 'To Do', statusGroup: 'todo', color: '#8b93a1' },
      { id: 'c-progress', title: 'In Progress', statusGroup: 'in_progress', color: '#2f6bff' },
      { id: 'c-review', title: 'Review', statusGroup: 'in_progress', color: '#e8590c' },
      { id: 'c-done', title: 'Done', statusGroup: 'done', color: '#14803d' },
    ],
    milestones: [{ id: 'm-1', name: 'First release', phase: 'Launch' }],
  };
  const t = (n: number, title: string, summary: string, criteria: string[], x: Partial<Ticket> = {}): Ticket => ({
    key: `${key}-${n}`, title, summary, brief: { problem: summary, stories: [`As a visitor I want ${title.charAt(0).toLowerCase()}${title.slice(1)} so that the site is useful to me.`], criteria },
    column: 'c-todo', priority: 'medium', type: 'feature', assignees: [ME], reporter: ME, milestone: 'm-1', comments: [], design: 'none', createdAt: now, ...x,
  });
  const list = [
    t(1, 'A clearer headline on the home page', 'The home page says "Welcome" and nothing about what the product does.', ['The headline says what the product does.', 'The subtitle says who it is for.'], { priority: 'high' }),
    t(2, 'Sign-up form behind Get started', 'Get started does not lead anywhere yet.', ['Get started opens a sign-up form.', 'The form asks for a name and an email.']),
    t(3, 'About page', 'Visitors cannot find out who is behind the site.', ['An About page exists and is linked from the home page.'], { priority: 'low', assignees: [] }),
    t(4, 'Brand colours', 'The site still uses the template colours.', ['The primary colour is the brand colour.', 'Buttons keep enough contrast.'], { type: 'plan', priority: 'low' }),
  ];
  return { board, tickets: Object.fromEntries(list.map((x) => [x.key, x])) };
}
