/**
 * Test mode's reading of the model. Pure functions over Project and Context:
 * which run a plan's result comes from, when a result is stale, what is new on this branch,
 * and why a step failed.
 *
 * The rule: a run is "these tests, on this branch at this commit, against this target".
 * Results are only ever read from the runs of the workspace being shown.
 */
import { authorName } from '@/model/actions';
import { branchOf, chain, specAt } from '@/model/git';
import { applyChanges, deepEqual, pathsOverlap } from '@/model/spec';
import { VIEWPORTS } from '@/model/types';
import type {
  AppSpec, AriaRole, Change, Commit, CommitId, Context, EnvId, Environment, NodeId, Path, PersonId, PlanResult, Project, Row, StepAction, StepResult,
  TestPlan, TestPlanId, TestRun, TestStep, Ticket, Time, Viewport, Workspace, WorkspaceId,
} from '@/model/types';
import { baseWorkspace, runStale, runsFor, workspaceOfTicket } from '@/model/workspace';
import { byRole, findAll, nameOf, regionOf, render } from '@/sim/app';
import { envFor } from '@/sim/backend';
import { migrateRows } from '@/sim/backend/migrations';
import { explainFailure } from '@/sim/run';
import type { Explanation } from '@/sim/run';
import { TEST_FILE, codeFor } from '@/sim/world/base';

export const short = (c: CommitId | null | undefined): string => (c ? c.slice(0, 7) : '');
export const plural = (n: number, one: string, many = `${one}s`): string => `${n} ${n === 1 ? one : many}`;
export const ms = (n: number): string => (n < 1000 ? `${Math.round(n)} ms` : `${(n / 1000).toFixed(1)} s`);

export function ago(at: Time, now: Time = Date.now()): string {
  const s = Math.max(0, Math.round((now - at) / 1000));
  if (s < 45) return 'just now';
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min ago`;
  const h = Math.round(m / 60);
  if (h < 24) return `${h} ${h === 1 ? 'hour' : 'hours'} ago`;
  const d = Math.round(h / 24);
  return d === 1 ? 'yesterday' : `${d} days ago`;
}

// ───────────────────────────── where the branch is ─────────────────────────────

/** What the workspace shows to you: the commit, and the unsaved changes on top of it. */
export interface Head {
  commit: CommitId;
  /** You have it checked out. Otherwise you see the branch as GitHub has it. */
  local: boolean;
  working: Change[];
  dirty: boolean;
}
export function headOf(p: Project, ws: Workspace, me: PersonId): Head {
  const b = branchOf(p, ws);
  const local = runsFor(ws, me) === 'local';
  const working = local ? ws.working : [];
  return { commit: local ? b.head : (b.remoteHead ?? b.head), local, working, dirty: working.length > 0 };
}

/** Why a finished run no longer describes the workspace. */
export interface Stale {
  /**
   * moved:   the branch is at another commit than the one that ran (a save, an agent's commit, a pull, an update from main)
   * unsaved: there are unsaved changes the run did not include, or one it included was edited again
   * undone:  the run included unsaved changes that are not there any more (undone or discarded)
   */
  why: 'moved' | 'unsaved' | 'undone';
  /** The whole sentence, for the banner over a result. */
  text: string;
  /** The reason in a few words, for a badge next to the run. */
  badge: string;
}
/**
 * Why a finished run no longer describes the workspace, or undefined when it still does.
 * A run remembers what it ran: its commit and the ids of the unsaved changes on top (`runStale` in
 * model/workspace.ts is the rule; Overview, the switcher and Sign off read the same one). So taking one
 * of those changes back (an undo, a discard) makes the result stale even though nothing newer was changed.
 */
export function staleOf(run: TestRun, head: Head): Stale | undefined {
  if (run.status === 'running') return undefined;
  const at = short(run.commit);
  const why = runStale(run, head.commit, head.working);
  if (!why) return undefined;
  if (why === 'moved') return { why, text: `Ran on ${at}. The branch has moved since: it is at ${short(head.commit)} now.`, badge: 'the branch has moved since this ran' };
  if (why === 'unsaved') return { why, text: run.dirty ? `Ran on ${at}, before your latest unsaved changes.` : `Ran on ${at}, without your unsaved changes.`, badge: 'you have unsaved changes since this ran' };
  if (!head.working.length) return { why, text: `Ran on ${at} with unsaved changes that are gone now.`, badge: 'the unsaved changes it ran with are gone' };
  return { why, text: `Ran on ${at} with an unsaved change that has been undone since.`, badge: 'an unsaved change it ran with was undone' };
}
/** The sentence of `staleOf`. */
export const staleReason = (run: TestRun, head: Head): string | undefined => staleOf(run, head)?.text;

// ───────────────────────────── runs and results ─────────────────────────────

/** This workspace's runs, newest first. */
export function runsOf(p: Project, wsId: WorkspaceId): TestRun[] {
  return Object.values(p.runs).filter((r) => r.workspace === wsId).sort((a, b) => b.startedAt - a.startedAt);
}

export type PlanStatus = 'pass' | 'fail' | 'running' | 'queued' | 'none';
export interface Outcome {
  status: PlanStatus;
  /** The run the result comes from. */
  run?: TestRun;
  /** One result per size the run covered. */
  results: PlanResult[];
  /** The failing one when there is one, else the first. */
  result?: PlanResult;
  /** Set when the workspace is no longer what that run ran on, with the reason. */
  stale?: Stale;
}
const NONE: Outcome = { status: 'none', results: [] };
/** Looks a run's staleness up. `staleFor(head)` makes one. */
export type StaleFn = (run: TestRun) => Stale | undefined;
export const staleFor = (head: Head): StaleFn => (run) => staleOf(run, head);

function outcomeIn(run: TestRun, planId: TestPlanId, stale: StaleFn): Outcome | undefined {
  const results = run.results.filter((r) => r.plan === planId);
  if (results.length) {
    const failed = results.find((r) => r.status === 'fail');
    return { status: failed ? 'fail' : 'pass', run, results, result: failed ?? results[0], stale: stale(run) };
  }
  if (run.status === 'running' && run.queue?.includes(planId)) return { status: run.queue[0] === planId ? 'running' : 'queued', run, results: [] };
  return undefined;
}
/** A plan's result: from the named run when one is open, else from the newest run of this workspace that ran it. */
export function outcomeOf(runs: TestRun[], planId: TestPlanId, stale: StaleFn, only?: TestRun): Outcome {
  if (only) return outcomeIn(only, planId, stale) ?? NONE;
  for (const run of runs) {
    const o = outcomeIn(run, planId, stale);
    if (o) return o;
  }
  return NONE;
}

export function countsOf(run: TestRun): { pass: number; fail: number; done: number; total: number } {
  const failed = new Set(run.results.filter((r) => r.status === 'fail').map((r) => r.plan));
  const all = new Set(run.results.map((r) => r.plan));
  return { pass: all.size - failed.size, fail: failed.size, done: all.size, total: all.size + (run.queue?.length ?? 0) };
}

/**
 * The app that ran. For a run on saved work that is its commit. A run that included unsaved changes
 * records their ids, not their values: while it is not stale that is the workspace as it is, and after
 * that the commit with those of its unsaved changes that are still there, unedited (the nearest there is).
 */
export function specOfRun(p: Project, run: TestRun, ctx: Context, head: Head, stale?: Stale): AppSpec {
  // Its unsaved changes were then saved, all of them as they ran: that commit is the app that ran (TestRun.savedAs).
  if (run.savedAs) return specAt(p, run.savedAs);
  if (!run.dirty || run.commit !== head.commit) return specAt(p, run.commit);
  if (!stale) return ctx.spec;
  const ran = new Set(run.dirtyIds ?? []);
  const then = head.working.filter((c) => ran.has(c.id) && c.at <= run.startedAt);
  return then.length ? applyChanges(specAt(p, run.commit), then) : specAt(p, run.commit);
}

/**
 * Plans failing on the base branch right now: from base's newest finished run of each plan,
 * and only while that run is on base's head. For "also failing on main".
 */
export function failingOnBase(p: Project, me: PersonId): Set<TestPlanId> {
  const ws = baseWorkspace(p);
  const head = headOf(p, ws, me);
  const seen = new Set<TestPlanId>();
  const out = new Set<TestPlanId>();
  for (const run of runsOf(p, ws.id)) {
    if (run.status === 'running') continue;
    const here = new Set(run.results.map((r) => r.plan));
    for (const id of here) {
      if (seen.has(id)) continue;
      seen.add(id);
      if (run.commit === head.commit && run.results.some((r) => r.plan === id && r.status === 'fail')) out.add(id);
    }
  }
  return out;
}

export type Mark = 'new' | 'changed' | undefined;
/** How a plan differs from base at the point this branch last met it. */
export function markOf(ctx: Context, plan: TestPlan): Mark {
  if (ctx.workspace.kind === 'base') return undefined;
  const before = ctx.now.tests[plan.id];
  if (!before) return 'new';
  return deepEqual(before, plan) ? undefined : 'changed';
}

// ───────────────────────────── targets ─────────────────────────────

export interface Target {
  id: EnvId;
  label: string;
  hint?: string;
}
export function targetName(p: Project, id: EnvId): string {
  const env = p.envs[id];
  if (!env) return id.startsWith('local:') ? 'Local' : id.startsWith('preview:') ? `Preview pr-${id.slice(8)}` : id;
  return env.kind === 'preview' ? `Preview ${env.name}` : env.name;
}
/** Where this workspace's tests can run: its local app, its pull request's preview, staging. */
export function targetsOf(p: Project, ws: Workspace, me: PersonId): { options: Target[]; preferred: EnvId } {
  const options: Target[] = [];
  const local = runsFor(ws, me) === 'local' ? p.envs[`local:${ws.id}`] : undefined;
  if (local) options.push({ id: local.id, label: 'Local', hint: 'this workspace' });
  const pr = ws.pr !== undefined ? p.prs[ws.pr] : undefined;
  const preview = pr ? p.envs[pr.preview ?? `preview:${pr.number}`] : undefined;
  if (preview) options.push({ id: preview.id, label: `Preview ${preview.name}`, hint: 'this branch' });
  if (p.envs.staging) options.push({ id: 'staging', label: 'Staging', hint: p.baseBranch });
  return { options, preferred: envFor(p, ws, me)?.id ?? options[0]?.id ?? 'staging' };
}
export const rowsOf = (p: Project, id: EnvId): Record<string, Row[] | undefined> => p.envs[id]?.rows ?? NO_ROWS;
const NO_ROWS: Record<string, Row[] | undefined> = {};
// Sample data fitted to an app, kept per (environment it came from, app): the pictures get the same rows every time.
const sampled = new WeakMap<Environment, WeakMap<AppSpec, Record<string, Row[] | undefined>>>();
/**
 * The rows a run's pictures are drawn with: those of its target. A run outlives its target when the
 * workspace is parked or merged (the local database and the preview are freed): its pictures are then
 * drawn with sample data migrated in memory to the app that ran, instead of every step failing to load.
 */
export function rowsOfRun(p: Project, run: TestRun, spec: AppSpec): Record<string, Row[] | undefined> {
  const env = p.envs[run.target];
  if (env) return env.rows;
  const sample = p.envs.staging ?? p.envs[`local:${baseWorkspace(p).id}`];
  if (!sample) return NO_ROWS;
  let bySpec = sampled.get(sample);
  if (!bySpec) sampled.set(sample, (bySpec = new WeakMap()));
  let rows = bySpec.get(spec);
  if (!rows) bySpec.set(spec, (rows = migrateRows(sample.rows, sample.schema, spec.data, sample.createdAt)));
  return rows;
}

export const sizeLabel = (v: Viewport): string => `${VIEWPORTS[v].label} ${VIEWPORTS[v].width}`;
/** "on main at 9a37cff against Staging": the stamp every result carries. */
export function stampOf(p: Project, run: TestRun): string {
  return `on ${run.branch} at ${short(run.commit)}${run.dirty ? ' with unsaved changes' : ''} against ${targetName(p, run.target)}`;
}
export const byOf = (p: Project, run: TestRun): string => authorName(p, run.by);

// ───────────────────────────── steps in plain words ─────────────────────────────

const ROLE_WORD: Record<string, string> = { textbox: 'field', radio: 'option' };
export const roleWord = (role: string): string => ROLE_WORD[role] ?? role;

export const KINDS: { value: StepAction['kind']; label: string }[] = [
  { value: 'goto', label: 'Go to a screen' },
  { value: 'click', label: 'Click something' },
  { value: 'fill', label: 'Fill in a field' },
  { value: 'expectText', label: 'Expect text' },
  { value: 'expectNoText', label: 'Expect no text' },
  { value: 'expectVisible', label: 'Expect something visible' },
  { value: 'expectUrl', label: 'Expect the address' },
];
export const CLICK_ROLES: AriaRole[] = ['button', 'link', 'switch', 'tab', 'checkbox', 'radio'];
export const SEE_ROLES: AriaRole[] = ['heading', 'button', 'link', 'alert', 'switch', 'tab', 'checkbox', 'radio', 'textbox'];

/** Plain words for what a step does, used until the person writes their own. */
export function wordsFor(spec: AppSpec, a: StepAction): string {
  const screen = (r: string) => spec.routes[r]?.title ?? r;
  const where = (w?: string) => (w ? ` in ${w}` : '');
  switch (a.kind) {
    case 'goto': {
      const state = a.state && a.state !== 'default' ? (spec.studio.states[a.state]?.name ?? a.state) : undefined;
      return `Open ${screen(a.route)}${state ? ` in the state "${state}"` : ''}`;
    }
    case 'click': return `Click ${a.name || `a ${roleWord(a.role)}`}${where(a.within)}`;
    case 'fill': return `Fill in ${a.label || 'a field'}`;
    case 'expectText': return `See "${a.text}"${where(a.within)}`;
    case 'expectNoText': return `"${a.text}" is not shown${where(a.within)}`;
    case 'expectVisible': return `See the ${roleWord(a.role)} ${a.name}${where(a.within)}`;
    case 'expectUrl': return `Land on ${screen(a.route)}`;
  }
}
/** The same step as another kind, keeping what carries over. */
export function convert(spec: AppSpec, a: StepAction, kind: StepAction['kind']): StepAction {
  const route = 'route' in a ? a.route : (Object.keys(spec.routes)[0] ?? '/');
  const name = 'name' in a ? a.name : 'label' in a ? a.label : 'text' in a ? a.text : '';
  const within = 'within' in a && a.within ? { within: a.within } : {};
  switch (kind) {
    case 'goto': return { kind, route };
    case 'click': return { kind, role: 'role' in a && CLICK_ROLES.includes(a.role) ? a.role : 'button', name, ...within };
    case 'fill': return { kind, label: name, value: 'value' in a ? a.value : '' };
    case 'expectText': return { kind, text: name, ...within };
    case 'expectNoText': return { kind, text: name, ...within };
    case 'expectVisible': return { kind, role: 'role' in a ? a.role : 'heading', name, ...within };
    case 'expectUrl': return { kind, route };
  }
}
export function validAction(a: StepAction): boolean {
  switch (a.kind) {
    case 'goto': case 'expectUrl': return !!a.route;
    case 'click': case 'expectVisible': return !!a.name.trim();
    case 'fill': return !!a.label.trim();
    case 'expectText': case 'expectNoText': return !!a.text.trim();
  }
}
const stepId = (): string => `s-${Math.random().toString(36).slice(2, 8)}`;
/** A step with its Playwright line written from what it does. */
export function makeStep(text: string, action: StepAction, id: string = stepId()): TestStep {
  return { id, text, code: codeFor(action), do: action };
}
export const freshStep = (s: TestStep): TestStep => ({ ...s, id: stepId() });

const slug = (s: string): string => s.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 48);
/** A new plan: its title, and "Open <screen>" as the first step. */
export function newPlan(spec: AppSpec, title: string, route: string): TestPlan {
  let id = slug(title) || 'new-test';
  for (let n = 2; spec.tests[id]; n++) id = `${slug(title) || 'new-test'}-${n}`;
  const action: StepAction = { kind: 'goto', route };
  return { id, title: title.trim(), file: TEST_FILE(id), steps: [makeStep(wordsFor(spec, action), action, 'open')] };
}

/** The lines of a test file that belong to step `i` (1-based), as sim/files writes them: a comment, then the code. */
export function linesOfStep(lines: string[], plan: TestPlan, i: number): number[] {
  const head = lines.length - 1 - plan.steps.length * 2;
  return head < 0 || i < 0 || i >= plan.steps.length ? [] : [head + i * 2 + 1, head + i * 2 + 2];
}

// ───────────────────────────── why a step failed ─────────────────────────────

export interface Explained {
  /** What the step looked for and what was there instead. */
  summary: string;
  suggestion?: Explanation['suggestion'];
  /** The commit that changed the element the step targets. */
  why?: { commit: CommitId; message: string; by: string; verb: 'Renamed' | 'Last changed'; unsaved?: boolean };
  /** A ticket that already covers this failure. */
  ticket?: { ticket: Ticket; workspace?: WorkspaceId; column?: string };
  /** What to ask the assistant, to change the app instead of the test. */
  ask: string;
}

/** The element that was on the screen instead of the one the step named. */
function foundNode(spec: AppSpec, rows: Record<string, Row[] | undefined>, viewport: Viewport, a: StepAction, r: StepResult): NodeId | undefined {
  if (r.found === undefined || a.kind === 'goto' || a.kind === 'expectUrl' || a.kind === 'expectNoText') return undefined;
  const tree = render({ spec, rows, viewport }, r.moment);
  const scope = ('within' in a && a.within ? regionOf(tree, a.within) : undefined) ?? tree;
  const hit =
    a.kind === 'fill' ? findAll(tree, (x) => x.field !== undefined && nameOf(x) === r.found)[0]
    : a.kind === 'expectText' ? findAll(scope, (x) => !!x.node && x.text === r.found)[0]
    : byRole(scope, a.role, r.found)[0];
  return hit?.node ?? (hit ? findAll(hit, (x) => !!x.node)[0]?.node : undefined);
}

/** The newest commit, at or before `from`, that changed the value at `path`. */
export function lastChangeOf(p: Project, from: CommitId, path: Path): { commit: Commit; change: Change } | undefined {
  const commits = chain(p, from);
  for (let i = commits.length - 1; i >= 0; i--) {
    const change = commits[i]!.changes.find((c) => pathsOverlap(c.path, path));
    if (change) return { commit: commits[i]!, change };
  }
  return undefined;
}

/** A ticket that is about this test: it names the test, or it is a bug that quotes the name the step looks for. */
function ticketAbout(p: Project, plan: TestPlan, wanted: string | undefined): Explained['ticket'] {
  const cols = p.board?.columns ?? [];
  let best: Ticket | undefined;
  let bestScore = 0;
  for (const t of Object.values(p.tickets)) {
    // A test drafted from a ticket's criterion repeats that ticket's words: that is not a ticket about a failure.
    if (cols.find((c) => c.id === t.column)?.statusGroup === 'done' || plan.origin?.ticket === t.key) continue;
    const text = [t.title, t.summary, t.brief.problem, ...t.brief.criteria].join('\n').toLowerCase();
    let score = text.includes(plan.title.toLowerCase()) || text.includes(plan.id) ? 2 : 0;
    if (wanted && (t.type === 'bug' || t.type === 'error') && text.includes(`"${wanted.toLowerCase()}"`)) score += 1;
    if (score > bestScore) {
      best = t;
      bestScore = score;
    }
  }
  if (!best || bestScore < 2) return undefined;
  return { ticket: best, workspace: workspaceOfTicket(p, best.key)?.id, column: cols.find((c) => c.id === best!.column)?.title };
}

export type WhoChanged = (path: Path) => { commit: Commit; change?: Change; unsaved?: boolean } | undefined;

/**
 * Everything the explanation card says about a failed run of a plan: what happened, the commit
 * behind it, a ticket that covers it, and the two ways to fix it.
 * `spec` and `plan` are the app and the plan as they ran. `who` looks a path up in the store's history first.
 */
export function explain(p: Project, spec: AppSpec, plan: TestPlan, result: PlanResult, run: TestRun, who?: WhoChanged): Explained | undefined {
  const i = result.failedAt;
  const step = i === undefined ? undefined : plan.steps[i];
  const failed = i === undefined ? undefined : result.steps[i];
  if (i === undefined || !step || !failed) return undefined;
  const base = explainFailure(spec, plan, result);
  const a = step.do;
  const wanted = a.kind === 'fill' ? a.label : 'name' in a ? a.name : 'text' in a ? a.text : undefined;
  const out: Explained = { summary: base.summary, suggestion: base.suggestion, ask: `the test "${plan.title}" fails at step ${i + 1}: ${failed.message ?? 'the step failed'}` };

  const node = foundNode(spec, rowsOfRun(p, run, spec), result.viewport, a, failed);
  if (node) {
    const path: Path = ['nodes', node, 'text'];
    const hit: ReturnType<WhoChanged> = who?.(path) ?? lastChangeOf(p, run.commit, path);
    if (hit) {
      const before = hit.change ? (hit.change.path.length > 2 ? hit.change.before : (hit.change.before as { text?: unknown } | undefined)?.text) : undefined;
      out.why = { commit: hit.commit.id, message: hit.commit.message.split('\n')[0]!, by: authorName(p, hit.commit.author), verb: wanted !== undefined && before === wanted ? 'Renamed' : 'Last changed', ...(hit.unsaved ? { unsaved: true } : {}) };
    }
  }
  if (base.suggestion && wanted !== undefined) {
    if (a.kind === 'fill') out.ask = `rename the ${failed.found} field to ${wanted}`;
    else if (a.kind === 'click' || a.kind === 'expectVisible') out.ask = `rename the ${a.within ? `${a.within} ` : ''}${roleWord(a.role)} to ${wanted}`;
  }
  out.ticket = ticketAbout(p, plan, wanted);
  return out;
}
