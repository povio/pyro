/**
 * The remaining buttons of model.md as pure functions over Project: making a change, Share,
 * Sign off, Send back, plan approval, variants, tickets, tests.
 * Every function returns a new Project (or a result holding one) and never mutates.
 *
 * `project.activity` is newest first.
 *
 * This file is the one place in `model` that calls the simulator (file descriptions, the test
 * runner, environments): the buttons need them, and the store only stamps time and "me".
 */
import { initialMoment, statesFor } from '@/sim/app/core';
import { walk } from '@/sim/app/el';
import { nodeMeta } from '@/sim/app/nodes';
import { render } from '@/sim/app/screens';
import { answerApi, applyMigrations, createPreviewEnv, deployEnv, envFor, fixtureRows, hasSampleData, linkLogToTicket, loadSampleData, logCall, removeEnv, sameTrouble } from '@/sim/backend';
import type { ApiAnswer, ApiRequest } from '@/sim/backend';
import { conflictWords, describeChange } from '@/sim/files';
import { plansTouching, runPlan } from '@/sim/run';
import { FEATURES, TEST_FILE, step } from '@/sim/world/base';
import { addWorking, baseOf, behindCommits, branchCommits, branchOf, commitIdFor, commitOn, conflictsWithBase, incomingCommits, isBase, newId, push, saveWorking, specAt, squashMerge, workspaceChanges, workspaceSpec } from './git';
import { drift, planOf } from './plan';
import { applyChange, applyChanges, deepEqual, getAt, pathKey, pathUnder } from './spec';
import { baseWorkspace, closeWorkspace, isLive, mainThread, ranAt, runStale, runsFor, variantsOf, workspaceOfTicket } from './workspace';
import { AGENTS } from './types';
import type { Activity, ApiId, AppSpec, Author, BranchName, Brief, Change, ChangeInput, ChangePlan, Check, Commit, CommitId, EnvId, Environment, Json, Message, NodeId, PersonId, Priority, Project, PullRequest, RoutePath, RunId, ScriptTurn, TestPlan, TestPlanId, TestRun, Thread, ThreadId, Ticket, TicketKey, TicketType, Time, Viewport, Workspace, WorkspaceId } from './types';

// ───────────────────────────── small helpers ─────────────────────────────

export const person = (id: PersonId): Author => ({ kind: 'person', id });
export const CI: Author = { kind: 'ci' };
export const authorName = (p: Project, a: Author): string => (a.kind === 'person' ? (p.people.find((x) => x.id === a.id)?.name ?? a.id) : a.kind === 'agent' ? AGENTS[a.agent].label : 'CI');
const firstName = (p: Project, id: PersonId): string => (p.people.find((x) => x.id === id)?.name ?? id).split(' ')[0]!;
const plural = (n: number, one: string, many = `${one}s`): string => `${n} ${n === 1 ? one : many}`;

export const patchWs = (p: Project, id: WorkspaceId, patch: Partial<Workspace>): Project => (p.workspaces[id] ? { ...p, workspaces: { ...p.workspaces, [id]: { ...p.workspaces[id]!, ...patch } } } : p);
export const patchTicket = (p: Project, key: TicketKey, patch: Partial<Ticket>): Project => (p.tickets[key] ? { ...p, tickets: { ...p.tickets, [key]: { ...p.tickets[key]!, ...patch } } } : p);
export const patchPr = (p: Project, n: number, patch: Partial<PullRequest>): Project => (p.prs[n] ? { ...p, prs: { ...p.prs, [n]: { ...p.prs[n]!, ...patch } } } : p);
export const patchThread = (p: Project, id: ThreadId, patch: Partial<Thread>): Project => (p.threads[id] ? { ...p, threads: { ...p.threads, [id]: { ...p.threads[id]!, ...patch } } } : p);

/** Adds an entry to the project's activity feed (newest first). */
export function addActivity(p: Project, entry: Omit<Activity, 'id'>): Project {
  return { ...p, activity: [{ id: newId('act'), ...entry }, ...p.activity].slice(0, 400) };
}

/** A board column by what it is for. Review is the column named so, else the last In Progress one. */
export function columnOf(p: Project, which: 'todo' | 'progress' | 'review' | 'done'): string | undefined {
  const cols = p.board?.columns ?? [];
  if (which === 'review') return (cols.find((c) => /review/i.test(c.title)) ?? cols.filter((c) => c.statusGroup === 'in_progress').at(-1))?.id;
  const group = which === 'todo' ? 'todo' : which === 'progress' ? 'in_progress' : 'done';
  return cols.find((c) => c.statusGroup === group)?.id;
}
const toColumn = (p: Project, key: TicketKey | undefined, which: 'todo' | 'progress' | 'review' | 'done'): Project => {
  const col = columnOf(p, which);
  return key && col && p.tickets[key] && p.tickets[key]!.column !== col ? patchTicket(p, key, { column: col }) : p;
};
const latestRunOf = (p: Project, wsId: WorkspaceId): TestRun | undefined => Object.values(p.runs).filter((r) => r.workspace === wsId && r.status !== 'running').sort((a, b) => b.startedAt - a.startedAt)[0];
/** The person whose machine an author works on in this workspace, if any. null = it sees the branch as GitHub has it. */
function viewerOf(ws: Workspace, by: Author): PersonId | null {
  if (by.kind === 'person') return by.id;
  if (by.kind === 'agent' && AGENTS[by.agent].runs === 'local') return ws.checkedOutBy[0] ?? null;
  return null;
}
/** The app a workspace shows to a viewer: the local worktree when they have one, else what GitHub has. */
function shownTo(p: Project, ws: Workspace, viewer: PersonId | null): { spec: AppSpec; commit: CommitId; dirty: boolean; working: Change[] } {
  const b = branchOf(p, ws);
  if (viewer && runsFor(ws, viewer) === 'local') return { spec: workspaceSpec(p, ws), commit: b.head, dirty: ws.working.length > 0, working: ws.working };
  const commit = b.remoteHead ?? b.head;
  return { spec: specAt(p, commit), commit, dirty: false, working: [] };
}

// ───────────────────────────── changes ─────────────────────────────

/** One Change from what a caller passes: `before` from the given spec, title, layer and files from the repo description. */
export function buildChange(spec: AppSpec, input: ChangeInput, by: Author, at: Time): Change {
  const before = getAt(spec, input.path);
  const d = describeChange(spec, input.path, before, input.value);
  return { id: newId('ch'), path: input.path, before, after: input.value, title: input.title ?? d.title, layer: d.layer, files: input.files ?? d.files, by, at };
}
/** The title of the change that takes an approved plan back to draft. */
export const PLAN_REOPENED = 'Plan changed, needs approval again';
/** A plan's items without their ticks: ticking an item done changes nothing about what is planned. */
const sansDone = (items: unknown): unknown => (Array.isArray(items) ? items.map((i) => {
  if (!i || typeof i !== 'object') return i;
  const { done: _done, ...rest } = i as Record<string, unknown>;
  return rest;
}) : items);
const isReopen = (c: Pick<Change, 'path' | 'after'>): boolean => c.path.length === 4 && c.path[0] === 'studio' && c.path[1] === 'plans' && c.path[3] === 'status' && c.after === 'draft';
/**
 * Editing the items of an approved plan puts the plan back to draft: what was approved is no longer
 * what is planned. Returns that second change for an edit under ['studio', 'plans', KEY, 'items'], or
 * undefined when the plan is not approved or the edit only ticks (or unticks) an item done.
 * `spec` is the app before the edit.
 */
export function planReopen(spec: AppSpec, input: Pick<ChangeInput, 'path' | 'value'>): ChangeInput | undefined {
  const [root, kind, key, part] = input.path;
  if (root !== 'studio' || kind !== 'plans' || typeof key !== 'string' || part !== 'items') return undefined;
  const plan = spec.studio.plans[key];
  if (!plan || plan.status !== 'approved') return undefined;
  const after = planOf(applyChange(spec, { path: input.path, after: input.value }), key);
  if (!after || deepEqual(sansDone(plan.items), sansDone(after.items))) return undefined;
  return { path: ['studio', 'plans', key, 'status'], value: 'draft', title: PLAN_REOPENED };
}

/** Several changes in order, each seeing the ones before it. Edits that change nothing are dropped. An edit to an approved plan brings its "back to draft" along. */
export function buildChanges(spec: AppSpec, inputs: readonly ChangeInput[], by: Author, at: Time): Change[] {
  const out: Change[] = [];
  let cur = spec;
  for (const input of inputs) {
    const reopen = planReopen(cur, input);
    const c = buildChange(cur, input, by, at);
    if (deepEqual(c.before, c.after)) continue;
    out.push(c);
    cur = applyChange(cur, c);
    if (reopen) {
      const again = buildChange(cur, reopen, by, at);
      out.push(again);
      cur = applyChange(cur, again);
    }
  }
  return out;
}

/** One unsaved edit, as it is: no second change. */
function makeOne(p: Project, ws: Workspace, input: ChangeInput, by: Author, at: Time): Project {
  const last = ws.working[ws.working.length - 1];
  let change = buildChange(workspaceSpec(p, ws), input, by, at);
  // A repeated edit of the same value is one change from where it started, and reads so.
  if (last && pathKey(last.path) === pathKey(input.path) && deepEqual(last.by, by)) {
    const before = applyChanges(specAt(p, branchOf(p, ws).head), ws.working.slice(0, -1));
    const d = describeChange(before, input.path, last.before, input.value);
    change = { ...change, title: input.title ?? d.title, files: input.files ?? d.files };
  }
  return addWorking(p, ws.id, change);
}

/**
 * An unsaved edit in a workspace. Refuses nothing itself: the store checks `editable` first.
 * An edit to the items of an approved plan is two changes: the edit, then the plan back to draft
 * ("Plan changed, needs approval again"). Ticking a free-text item done is one.
 */
export function makeChange(p: Project, wsId: WorkspaceId, input: ChangeInput, by: Author, at: Time): Project {
  const ws = p.workspaces[wsId];
  if (!ws) return p;
  const reopen = planReopen(workspaceSpec(p, ws), input);
  if (reopen) {
    const edited = makeOne(p, ws, input, by, at);
    return edited === p ? p : makeOne(edited, edited.workspaces[wsId]!, reopen, by, at);
  }
  // Typing on in the field that reopened the plan continues that edit: it sits just under the "back to draft".
  const last = ws.working[ws.working.length - 1];
  const prev = ws.working[ws.working.length - 2];
  if (last && prev && isReopen(last) && pathKey(prev.path) === pathKey(input.path) && deepEqual(prev.by, by)) {
    const rest = ws.working.slice(0, -1);
    const edited = makeOne(patchWs(p, wsId, { working: rest }), { ...ws, working: rest }, input, by, at);
    const now = edited.workspaces[wsId]!;
    // Taken all the way back, the plan is as it was approved again, and stays approved.
    const key = String(last.path[2]);
    const head = specAt(p, branchOf(p, ws).head);
    const still = !deepEqual(sansDone(planOf(head, key)?.items), sansDone(planOf(applyChanges(head, now.working), key)?.items));
    return patchWs(edited, wsId, { working: still ? [...now.working, last] : now.working, redo: [] });
  }
  return makeOne(p, ws, input, by, at);
}

/** Commits changes straight onto a branch's local head: what an agent turn or a teammate's push is made of. */
export function commitChanges(p: Project, branch: BranchName, inputs: readonly ChangeInput[], input: { message: string; author: Author; at: Time; id?: CommitId }): { project: Project; commit: Commit | null } {
  const b = p.branches[branch];
  if (!b) return { project: p, commit: null };
  const changes = buildChanges(specAt(p, b.head), inputs, input.author, input.at);
  if (!changes.length) return { project: p, commit: null };
  return commitOn(p, branch, { message: input.message, author: input.author, at: input.at, changes, id: input.id });
}
/**
 * Commits on the branch as GitHub has it: a cloud agent's commit, or a plan approval made on a branch
 * you have not checked out. With `keepLocal` the local head stays, and the commit shows as incoming.
 */
export function commitRemote(p: Project, branch: BranchName, inputs: readonly ChangeInput[], input: { message: string; author: Author; at: Time; id?: CommitId }, keepLocal = false): { project: Project; commit: Commit | null } {
  const b = p.branches[branch];
  if (!b) return { project: p, commit: null };
  const parent = b.remoteHead ?? b.head;
  const changes = buildChanges(specAt(p, parent), inputs, input.author, input.at);
  if (!changes.length) return { project: p, commit: null };
  const draft = { parent, message: input.message, author: input.author, at: input.at, changes };
  const commit: Commit = { id: input.id ?? commitIdFor(p, draft), ...draft };
  const moved = keepLocal ? { remoteHead: commit.id } : { head: commit.id, remoteHead: commit.id };
  return { project: { ...p, commits: { ...p.commits, [commit.id]: commit }, branches: { ...p.branches, [branch]: { ...b, ...moved } } }, commit };
}
/**
 * A teammate pushes a commit to a workspace's branch. It lands on GitHub: where `me` has the branch checked
 * out, the worktree stays where it is and the commit shows as incoming until Pull. With an open pull
 * request the checks run again and the preview follows.
 */
export function pushedByTeammate(p: Project, wsId: WorkspaceId, me: PersonId, inputs: readonly ChangeInput[], input: { message: string; author: Author; at: Time; id?: CommitId }): Project {
  const ws = p.workspaces[wsId];
  if (!ws) return p;
  const res = commitRemote(p, ws.branch, inputs, input, ws.checkedOutBy.includes(me));
  if (!res.commit) return p;
  const project = addActivity(res.project, { at: input.at, by: input.author, kind: 'commit', text: `Pushed "${input.message.split('\n')[0]}" to ${ws.branch}`, ticket: ws.ticket, workspace: wsId });
  return afterPush(project, ws, 1, input.author, input.at);
}
/** After a commit landed under a workspace's unsaved changes: each keeps its `after`, and the ones that now change nothing go. */
export function rebaseWorking(p: Project, wsId: WorkspaceId): Project {
  const ws = p.workspaces[wsId];
  if (!ws?.working.length) return p;
  let spec = specAt(p, branchOf(p, ws).head);
  const out: Change[] = [];
  for (const c of ws.working) {
    const before = getAt(spec, c.path);
    if (deepEqual(before, c.after)) continue;
    out.push(deepEqual(before, c.before) ? c : { ...c, before });
    spec = applyChange(spec, c);
  }
  return out.length === ws.working.length && out.every((c, i) => c === ws.working[i]) ? p : patchWs(p, wsId, { working: out });
}

/**
 * After a Save of every unsaved change: a run that described the workspace just before it (its commit and exactly
 * those unsaved changes, none edited since) ran what the new commit holds, so it describes that commit too and stays
 * current (`savedAs`). `before` is the project before the Save, `after` the one with the new commit.
 */
export function carryRuns(before: Project, after: Project, wsId: WorkspaceId, commit: CommitId): Project {
  const ws = before.workspaces[wsId];
  const head = ws ? before.branches[ws.branch]?.head : undefined;
  if (!ws || !head) return after;
  const ran = Object.values(before.runs).filter((r) => r.workspace === wsId && r.dirty && !runStale(r, head, ws.working));
  if (!ran.length) return after;
  return { ...after, runs: { ...after.runs, ...Object.fromEntries(ran.map((r) => [r.id, { ...(after.runs[r.id] ?? r), savedAs: commit }])) } };
}

/** The commit message written for the user: the change's title, or a summary line plus one bullet per change. */
export function draftMessage(changes: readonly Pick<Change, 'title'>[]): string {
  if (!changes.length) return 'No changes';
  if (changes.length === 1) return changes[0]!.title;
  return `${changes[0]!.title} and ${plural(changes.length - 1, 'more change')}\n\n${changes.map((c) => `- ${c.title}`).join('\n')}`;
}

/**
 * One edit in a few words, for the undo and redo toasts: its first change, and how many more values it set.
 * "Pro card padding 24 → 12 and 2 more". `changes` are the changes of one edit, in the order they were made.
 */
export function editWords(changes: readonly Pick<Change, 'title'>[]): string {
  if (!changes.length) return '';
  return changes.length === 1 ? changes[0]!.title : `${changes[0]!.title} and ${changes.length - 1} more`;
}

// ───────────────────────────── share ─────────────────────────────

const CHECK_NAMES = ['Build', 'Unit tests', 'E2E', 'Preview deploy'];
const pendingChecks = (): Check[] => CHECK_NAMES.map((name) => ({ name, status: 'pending' as const }));

/** The preview follows the pull request: CI deploys the pushed head (its migrations run), and the activity says so, as for staging. */
function syncPreview(p: Project, pr: PullRequest, ws: Workspace, at: Time): Project {
  const env = pr.preview ? p.envs[pr.preview] : undefined;
  const head = p.branches[pr.branch]?.remoteHead;
  if (!env || !head || env.commit === head) return p;
  return addActivity(deployEnv(p, env.id, head, CI, at), { at, by: CI, kind: 'deploy', text: `Deployed ${head} to ${env.name}`, ticket: ws.ticket, workspace: ws.id });
}

/**
 * What a push sets off on GitHub: with an open pull request the checks run again and the preview follows.
 * `what` names what was pushed in the activity ("1 commit", "the update from main").
 */
function afterPush(p: Project, ws: Workspace, count: number, by: Author, at: Time, what = plural(count, 'commit')): Project {
  const pr = ws.pr !== undefined ? p.prs[ws.pr] : undefined;
  if (!count || !pr || pr.state !== 'open') return p;
  const pushed = addActivity(patchPr(p, pr.number, { checks: pendingChecks() }), { at, by, kind: 'pr', text: `Pushed ${what} to #${pr.number}`, ticket: ws.ticket, workspace: ws.id });
  return syncPreview(pushed, pr, ws, at);
}
/**
 * After Update from main on a branch that is on GitHub: the updated branch is pushed (see updateFromBase), so it
 * sets off what the push of a Save does. With an open pull request the checks run again and the preview deploys the
 * new head, so it runs what main brought in too.
 */
export function afterUpdate(p: Project, wsId: WorkspaceId, brought: number, by: Author, at: Time): Project {
  const ws = p.workspaces[wsId];
  if (!ws || !brought || !p.branches[ws.branch]?.remoteHead) return p;
  return afterPush(p, ws, brought, by, at, `the update from ${p.baseBranch}`);
}
/** Who pushed the commits that are not pulled yet, in plain words: "Maya pushed 1 commit to this branch. Pull first." */
export function incomingText(p: Project, branch: BranchName): string {
  const incoming = incomingCommits(p, branch);
  const who = [...new Set(incoming.map((c) => (c.author.kind === 'person' ? firstName(p, c.author.id) : authorName(p, c.author))))];
  return `${who.length ? who.join(' and ') : 'A teammate'} pushed ${plural(incoming.length || 1, 'commit')} to this branch. Pull first.`;
}

export type PushWorkResult = { ok: true; project: Project; pushed: number } | { ok: false; reason: 'incoming'; text: string };
/**
 * Push: GitHub gets the workspace's local commits. Save and every local agent turn end with it, so a
 * branch is on GitHub from its first commit. With an open pull request the checks run again.
 * Refused while a teammate's commits are not pulled: the commits then stay on this machine until Pull.
 */
export function pushWorkspace(p: Project, wsId: WorkspaceId, by: Author, at: Time): PushWorkResult {
  const ws = p.workspaces[wsId];
  if (!ws || !p.branches[ws.branch]) return { ok: true, project: p, pushed: 0 };
  const res = push(p, ws.branch);
  if (!res.ok) return { ok: false, reason: 'incoming', text: incomingText(p, ws.branch) };
  return { ok: true, project: afterPush(res.project, ws, res.pushed, by, at), pushed: res.pushed };
}

/** The description a pull request gets when nobody writes one: the ticket's line, then one bullet per change. Share dialogs start from it. */
export function sharedBody(p: Project, wsId: WorkspaceId): string {
  const ws = p.workspaces[wsId];
  if (!ws) return '';
  const ticket = ws.ticket ? p.tickets[ws.ticket] : undefined;
  const changes = workspaceChanges(p, ws).filter((c) => c.layer !== 'plan');
  return [ticket ? `${ticket.key}: ${ticket.summary}` : '', changes.length ? `Changes\n${changes.map((c) => `- ${c.title}`).join('\n')}` : ''].filter(Boolean).join('\n\n');
}

export type ShareResult =
  | { ok: true; project: Project; pr: number; opened: boolean; pushed: number }
  | { ok: false; reason: 'unsaved' | 'incoming' | 'nothing' | 'not-shareable'; text: string };
/**
 * Share: opens the pull request (with its preview; the card goes to Review). The branch is on GitHub
 * already, because Save pushes; anything that is still only local goes along.
 * With an open pull request there is nothing to open: it answers with that pull request.
 * Refused while there are unsaved changes (the store offers Save first), while a teammate's commits
 * are not pulled, and when nothing is saved on the branch.
 * `title` and `body` are what the pull request is opened with; left out (or empty), the title is the
 * ticket's and the description is written from the ticket and the changes.
 */
export function share(p: Project, wsId: WorkspaceId, me: PersonId, at: Time, opts: { by?: Author; reviewers?: PersonId[]; title?: string; body?: string; ignoreUnsaved?: boolean } = {}): ShareResult {
  const ws = p.workspaces[wsId];
  if (!ws || ws.kind === 'base' || !isLive(ws)) return { ok: false, reason: 'not-shareable', text: 'There is nothing to share here.' };
  if (ws.kind === 'variant') return { ok: false, reason: 'not-shareable', text: 'A variant is kept into its parent, not shared on its own.' };
  if (ws.working.length && !opts.ignoreUnsaved) return { ok: false, reason: 'unsaved', text: `Save your ${plural(ws.working.length, 'unsaved change')} first.` };
  if (incomingCommits(p, ws.branch).length) return { ok: false, reason: 'incoming', text: 'A teammate pushed to this branch. Pull their commits first.' };
  const existing = ws.pr !== undefined ? p.prs[ws.pr] : undefined;
  if (!existing && !branchCommits(p, ws.branch).length) return { ok: false, reason: 'nothing', text: 'Nothing is saved on this branch yet.' };
  const pushed = push(p, ws.branch);
  if (!pushed.ok) return { ok: false, reason: 'incoming', text: 'A teammate pushed to this branch. Pull their commits first.' };
  let project = pushed.project;
  const by = opts.by ?? person(me);
  if (existing && existing.state === 'open') return { ok: true, project: afterPush(project, ws, pushed.pushed, by, at), pr: existing.number, opened: false, pushed: pushed.pushed };
  // A number set aside for this work is used while it is free; otherwise the next one that nobody has and nobody reserved.
  const reserved = ws.reservedPr !== undefined && !project.prs[ws.reservedPr] ? ws.reservedPr : undefined;
  const taken = (n: number) => !!project.prs[n] || Object.values(project.workspaces).some((w) => w.reservedPr === n && w.id !== ws.id && isLive(w));
  let number = reserved ?? project.next.pr;
  if (reserved === undefined) while (taken(number)) number++;
  const ticket = ws.ticket ? project.tickets[ws.ticket] : undefined;
  const title = opts.title?.trim() || (ticket?.title ?? ws.title);
  // The description someone wrote is kept as written. Without one it is drafted from the ticket and the changes.
  const body = opts.body?.trim() ? opts.body.trim() : sharedBody(project, wsId);
  const pr: PullRequest = { number, branch: ws.branch, title, body, author: me, openedBy: by, state: 'open', checks: pendingChecks(), reviews: (opts.reviewers ?? []).map((r) => ({ by: r, state: 'requested' as const })), createdAt: at };
  project = { ...project, prs: { ...project.prs, [number]: pr }, next: reserved !== undefined ? project.next : { ...project.next, pr: number + 1 } };
  project = patchWs(project, wsId, { pr: number });
  project = createPreviewEnv(project, number, at);
  project = toColumn(project, ws.ticket, 'review');
  project = addActivity(project, { at, by, kind: 'pr', text: `Opened pull request #${number}: ${title}`, ticket: ws.ticket, workspace: wsId });
  return { ok: true, project, pr: number, opened: true, pushed: pushed.pushed };
}

const workspaceOfPr = (p: Project, n: number): Workspace | undefined => Object.values(p.workspaces).find((w) => w.pr === n) ?? Object.values(p.workspaces).find((w) => w.branch === p.prs[n]?.branch);

/** The E2E check, from the latest finished test run on the workspace. Names what fails, and says when main fails it too. */
function e2eCheck(p: Project, ws: Workspace | undefined): Check {
  const run = ws ? latestRunOf(p, ws.id) : undefined;
  if (!run) return { name: 'E2E', status: 'pass', detail: 'No tests ran' };
  const plans = [...new Set(run.results.map((r) => r.plan))];
  const failing = [...new Set(run.results.filter((r) => r.status === 'fail').map((r) => r.plan))];
  const spec = specAt(p, ranAt(run));
  const all = Object.values(spec.tests).filter((t) => !t.draft).length;
  const what = plans.length < all ? 'related tests' : 'tests';
  if (!failing.length) return { name: 'E2E', status: 'pass', detail: `${plans.length} ${plans.length === 1 ? what.slice(0, -1) : what} pass` };
  return { name: 'E2E', status: 'fail', detail: `${failing.length} of ${plans.length} ${what} ${failing.length === 1 ? 'fails' : 'fail'}: ${failingNames(p, spec, failing)}` };
}
/** Failing tests by name, each saying when base's latest run fails it too: "Upgrade to Pro from pricing, also failing on main". */
function failingNames(p: Project, spec: AppSpec, failing: readonly TestPlanId[]): string {
  const mainRun = latestRunOf(p, baseWorkspace(p).id);
  const onMain = (id: TestPlanId) => !!mainRun?.results.some((r) => r.plan === id && r.status === 'fail');
  const name = (id: TestPlanId) => spec.tests[id]?.title ?? id;
  return failing.length === 1 ? `${name(failing[0]!)}${onMain(failing[0]!) ? `, also failing on ${p.baseBranch}` : ''}` : failing.map((id) => `${name(id)}${onMain(id) ? ` (also failing on ${p.baseBranch})` : ''}`).join(', ');
}

/** Sets a pull request's checks to their real outcome. */
export function settleChecks(p: Project, prNumber: number, at: Time): Project {
  const pr = p.prs[prNumber];
  if (!pr || pr.state !== 'open') return p;
  const ws = workspaceOfPr(p, prNumber);
  const e2e = e2eCheck(p, ws);
  const preview = pr.preview ? p.envs[pr.preview] : undefined;
  const checks: Check[] = [{ name: 'Build', status: 'pass' }, { name: 'Unit tests', status: 'pass' }, e2e, { name: 'Preview deploy', status: 'pass', ...(preview ? { detail: preview.url } : {}) }];
  if (deepEqual(checks, pr.checks)) return p;
  const was = pr.checks.find((c) => c.name === 'E2E')?.status;
  let project = patchPr(p, prNumber, { checks });
  if (was !== e2e.status) project = addActivity(project, { at, by: CI, kind: 'pr', text: e2e.status === 'fail' ? `Checks failed on #${prNumber}: ${e2e.detail}` : `Checks passed on #${prNumber}`, ticket: ws?.ticket, workspace: ws?.id });
  return project;
}

/**
 * CI finishes on a pull request: it tests what GitHub has (a finished run on that commit is reused,
 * otherwise CI runs the related tests), then every check gets its outcome.
 */
export function finishChecks(p: Project, prNumber: number, at: Time): Project {
  const pr = p.prs[prNumber];
  if (!pr || pr.state !== 'open') return p;
  const ws = Object.values(p.workspaces).find((w) => w.pr === pr.number);
  const b = p.branches[pr.branch];
  let project = p;
  if (ws && b) {
    const head = b.remoteHead ?? b.head;
    // A run of exactly this app counts: on this commit with nothing unsaved, or saved as this commit since.
    const fresh = Object.values(p.runs).some((r) => r.workspace === ws.id && r.status !== 'running' && ((r.commit === head && !r.dirty) || r.savedAs === head));
    if (!fresh) project = runTestsNow(project, ws.id, { plans: 'related', by: CI, at }).project;
  }
  return settleChecks(project, pr.number, at);
}

// ───────────────────────────── sign off, send back, review ─────────────────────────────

export type WarningKind = 'unsaved' | 'checks-pending' | 'checks-failing' | 'tests-failing' | 'tests-stale' | 'plan-missing' | 'plan-extra' | 'conflict' | 'behind' | 'review';
export interface SignOffWarning {
  kind: WarningKind;
  text: string;
  blocking: boolean;
}
/**
 * What to know before signing off, in plain words. Only unsaved changes and conflicts block.
 * Each thing is said once: when the E2E check fails for the tests the latest run reports, the check's line
 * names them and there is no second "tests fail" line.
 */
export function signOffWarnings(p: Project, wsId: WorkspaceId, me: PersonId): SignOffWarning[] {
  const ws = p.workspaces[wsId];
  if (!ws || ws.kind === 'base') return [];
  const out: SignOffWarning[] = [];
  const local = runsFor(ws, me) === 'local';
  const shown = shownTo(p, ws, me);
  if (local && ws.working.length) out.push({ kind: 'unsaved', blocking: true, text: `${plural(ws.working.length, 'unsaved change')} would be left behind. Save or discard ${ws.working.length === 1 ? 'it' : 'them'} first.` });
  const conflicts = conflictsWithBase(p, wsId);
  const behind = behindCommits(p, ws.branch).length;
  const target = baseOf(p, ws.branch).name;
  if (conflicts.length) out.push({ kind: 'conflict', blocking: true, text: `Conflicts with ${target}. ${conflictWords(conflicts[0]!, target)}${conflicts.length > 1 ? ` And ${plural(conflicts.length - 1, 'more value')}.` : ''} Update from ${target} first.` });
  else if (behind) out.push({ kind: 'behind', blocking: false, text: `${target} has ${plural(behind, 'new commit')} this branch does not have yet.` });
  const pr = ws.pr !== undefined ? p.prs[ws.pr] : undefined;
  if (pr) {
    const pending = pr.checks.filter((c) => c.status === 'pending');
    const failing = pr.checks.filter((c) => c.status === 'fail');
    if (pending.length) out.push({ kind: 'checks-pending', blocking: false, text: `${pending.length === 1 ? 'A check is' : 'Checks are'} still running: ${pending.map((c) => c.name).join(', ')}.` });
    for (const c of failing) out.push({ kind: 'checks-failing', blocking: false, text: `${c.name} is failing${c.detail ? `: ${c.detail}` : ''}.` });
    for (const r of pr.reviews) {
      if (r.state === 'requested') out.push({ kind: 'review', blocking: false, text: `${firstName(p, r.by)} has not reviewed it yet.` });
      if (r.state === 'changes-requested') out.push({ kind: 'review', blocking: false, text: `${firstName(p, r.by)} asked for changes${r.note ? `: ${r.note}` : ''}.` });
    }
  }
  const run = latestRunOf(p, wsId);
  if (!run) out.push({ kind: 'tests-stale', blocking: false, text: 'No tests have run on this branch.' });
  else {
    const failing = [...new Set(run.results.filter((r) => r.status === 'fail').map((r) => r.plan))];
    // The E2E check is written from a run. When that is this run, its line has already named these tests.
    const said = pr?.checks.some((c) => c.name === 'E2E' && c.status === 'fail' && c.detail === e2eCheck(p, ws).detail);
    if (failing.length && !said) out.push({ kind: 'tests-failing', blocking: false, text: `${plural(failing.length, 'test')} ${failing.length === 1 ? 'fails' : 'fail'}: ${failingNames(p, shown.spec, failing)}.` });
    if (runStale(run, shown.commit, shown.working)) out.push({ kind: 'tests-stale', blocking: false, text: 'The tests have not run since the last change.' });
  }
  const plan = planOf(shown.spec, ws.ticket);
  if (plan) {
    const d = drift(plan, shown.spec, workspaceChanges(p, ws));
    if (d.missing.length) out.push({ kind: 'plan-missing', blocking: false, text: `${plural(d.missing.length, 'planned item')} ${d.missing.length === 1 ? 'is' : 'are'} not built: ${d.missing.map((i) => i.title).join('; ')}.` });
    if (d.extra.length) out.push({ kind: 'plan-extra', blocking: false, text: `${plural(d.extra.length, 'change')} ${d.extra.length === 1 ? 'is' : 'are'} not in the plan: ${d.extra.map((c) => c.title).join('; ')}.` });
  }
  return out;
}

/** Removes the worktree-side leftovers of a finished workspace: its local database, its preview, its agents. */
function retire(p: Project, ws: Workspace, threadStatus: 'done' | 'stopped'): Project {
  let project = removeEnv(p, `local:${ws.id}`);
  const pr = ws.pr !== undefined ? project.prs[ws.pr] : undefined;
  if (pr) project = removeEnv(project, pr.preview ?? `preview:${pr.number}`);
  for (const id of ws.threads) if (project.threads[id]) project = patchThread(project, id, { status: threadStatus, script: [], cursor: undefined });
  return project;
}

/** Whose work a pull request is: its author, the owner of its workspace, and the assignees of its ticket sign it off. Anyone else reviews. */
export function canSignOff(p: Project, wsId: WorkspaceId, me: PersonId): boolean {
  const ws = p.workspaces[wsId];
  const pr = ws?.pr !== undefined ? p.prs[ws.pr] : undefined;
  if (!ws || !pr) return false;
  return pr.author === me || ws.owner === me || !!(ws.ticket && p.tickets[ws.ticket]?.assignees.includes(me));
}

export type SignOffResult = { ok: true; project: Project; commit: CommitId; pr: number; ci?: RunId } | { ok: false; reason: 'not-shared' | 'blocked' | 'incoming' | 'not-yours'; text: string; warnings: SignOffWarning[] };
/**
 * Sign off: approve and squash-merge the pull request into base; the card goes to Done and the workspace is removed.
 * Refused with `not-yours` on a teammate's pull request you only review: the owner signs off, you Approve or Request changes (reviewPr).
 * CI follows a merge into base: it deploys base to staging (migrations included) and starts a run of all of base's
 * tests there at the merge commit (`ci`, running: the clock finishes it).
 */
export function signOff(p: Project, wsId: WorkspaceId, me: PersonId, at: Time): SignOffResult {
  const ws = p.workspaces[wsId];
  const pr = ws?.pr !== undefined ? p.prs[ws.pr] : undefined;
  const warnings = ws ? signOffWarnings(p, wsId, me) : [];
  if (!ws || !pr || pr.state !== 'open') return { ok: false, reason: 'not-shared', text: 'Share this work first: signing off merges its pull request.', warnings };
  if (!canSignOff(p, wsId, me)) {
    const owner = firstName(p, pr.author);
    return { ok: false, reason: 'not-yours', text: `This is ${owner}'s pull request, so ${owner} signs it off. Approve it or request changes instead.`, warnings };
  }
  const blocking = warnings.filter((w) => w.blocking);
  if (blocking.length) return { ok: false, reason: 'blocked', text: blocking[0]!.text, warnings };
  // Commits saved since the last push go along.
  const pushed = push(p, ws.branch);
  if (!pushed.ok) return { ok: false, reason: 'incoming', text: 'A teammate pushed to this branch. Pull their commits first.', warnings };
  const target = baseOf(p, ws.branch).name;
  const merged = squashMerge(pushed.project, ws.branch, { message: `${pr.title} (#${pr.number})`, author: person(me), at, pr: pr.number, ticket: ws.ticket });
  let project = merged.project;
  // Base is checked out on your machine and follows the merge: its local database gets the merged work's migrations.
  if (isBase(project, target)) project = applyMigrations(project, `local:${baseWorkspace(project).id}`, me, at);
  const reviews = [...pr.reviews.filter((r) => r.by !== me), { by: me, state: 'approved' as const, at }];
  project = patchPr(project, pr.number, { state: 'merged', mergedAt: at, mergeCommit: merged.commit.id, reviews, checks: pr.checks.map((c) => (c.status === 'pending' ? { ...c, status: 'pass' as const } : c)) });
  project = toColumn(project, ws.ticket, 'done');
  project = retire(project, ws, 'done');
  project = closeWorkspace(project, wsId, 'merged');
  project = addActivity(project, { at, by: person(me), kind: 'pr', text: `Signed off #${pr.number} ${pr.title}: merged into ${target}`, ticket: ws.ticket, workspace: wsId });
  if (!isBase(project, target)) return { ok: true, project, commit: merged.commit.id, pr: pr.number };
  // CI follows the merge: base goes to staging, and base's tests run there at the merge commit.
  if (project.envs.staging && project.envs.staging.commit !== merged.commit.id) {
    project = deployEnv(project, 'staging', merged.commit.id, CI, at);
    project = addActivity(project, { at, by: CI, kind: 'deploy', text: `Deployed ${merged.commit.id} to ${project.envs.staging!.name}` });
  }
  if (!Object.values(specAt(project, merged.commit.id).tests).some((t) => !t.draft)) return { ok: true, project, commit: merged.commit.id, pr: pr.number };
  const ci = startRun(project, baseWorkspace(project).id, { plans: 'all', by: CI, at, target: project.envs.staging ? 'staging' : undefined });
  return { ok: true, project: ci.project, commit: merged.commit.id, pr: pr.number, ...(ci.run ? { ci: ci.run.id } : {}) };
}

const say = (p: Project, threadId: ThreadId, message: Message): Project => (p.threads[threadId] ? patchThread(p, threadId, { messages: [...p.threads[threadId]!.messages, message] }) : p);
/** Appends a message to a thread. */
export const postMessage = say;

function setReview(p: Project, pr: PullRequest, me: PersonId, state: 'approved' | 'changes-requested', note: string | undefined, at: Time): Project {
  return patchPr(p, pr.number, { reviews: [...pr.reviews.filter((r) => r.by !== me), { by: me, state, at, ...(note ? { note } : {}) }] });
}

/** Send back: nothing is merged. The agent (or the owner, on the card) gets the note; the card goes back to In Progress. */
export function sendBack(p: Project, wsId: WorkspaceId, me: PersonId, note: string, at: Time): Project {
  const ws = p.workspaces[wsId];
  if (!ws) return p;
  let project = p;
  const pr = ws.pr !== undefined ? project.prs[ws.pr] : undefined;
  if (pr && pr.state === 'open') project = setReview(project, pr, me, 'changes-requested', note, at);
  const thread = mainThread(project, ws, me);
  if (thread) project = say(project, thread.id, { id: newId('m'), at, kind: 'user', by: me, text: note });
  else if (ws.ticket) project = addTicketComment(project, ws.ticket, person(me), note, at, true);
  project = toColumn(project, ws.ticket, 'progress');
  return addActivity(project, { at, by: person(me), kind: 'pr', text: `Sent ${pr ? `#${pr.number}` : ws.title} back: ${note}`, ticket: ws.ticket, workspace: wsId });
}

/** Your review on a teammate's pull request. Asking for changes moves the card back to In Progress. */
export function reviewPr(p: Project, wsId: WorkspaceId, me: PersonId, decision: 'approved' | 'changes-requested', note: string | undefined, at: Time): Project {
  const ws = p.workspaces[wsId];
  const pr = ws?.pr !== undefined ? p.prs[ws.pr] : undefined;
  if (!ws || !pr || pr.state !== 'open') return p;
  let project = setReview(p, pr, me, decision, note, at);
  if (decision === 'changes-requested') project = toColumn(project, ws.ticket, 'progress');
  return addActivity(project, { at, by: person(me), kind: 'pr', text: `${decision === 'approved' ? 'Approved' : 'Asked for changes on'} #${pr.number} ${pr.title}${note ? `: ${note}` : ''}`, ticket: ws.ticket, workspace: wsId });
}

// ───────────────────────────── the plan ─────────────────────────────

/** Makes the scripted turn that waits for `when` the next one to play. Turns before it were alternatives that did not happen. */
export function triggerTurn(t: Thread, when: ScriptTurn['when']): Thread {
  const i = t.script.findIndex((s) => s.when === when);
  if (i < 0) return t;
  let script: ScriptTurn[];
  if (when.startsWith('answer:')) {
    // An answer group: one branch per option, each an `answer:*` turn and the auto turns after it.
    let end = i;
    while (end > 0 && (t.script[end - 1]!.when.startsWith('answer:') || t.script[end - 1]!.when === 'auto')) end--;
    const branches: ScriptTurn[][] = [];
    while (end < t.script.length && t.script[end]!.when.startsWith('answer:')) {
      const turns = [t.script[end++]!];
      while (end < t.script.length && t.script[end]!.when === 'auto') turns.push(t.script[end++]!);
      branches.push(turns);
    }
    const chosen = branches.find((b) => b[0]!.when === when) ?? [t.script[i]!];
    script = [{ ...chosen[0]!, when: 'auto' }, ...chosen.slice(1), ...t.script.slice(end)];
  } else script = [{ ...t.script[i]!, when: 'auto' }, ...t.script.slice(i + 1)];
  return { ...t, script, status: 'working', cursor: undefined };
}

/** The comment an approval of a change plan leaves on the card. */
export const APPROVED_COMMENT = 'Approved the change plan.';

/** Writes the plan file on the branch: on your local head when you have it checked out, else on the branch as GitHub has it. */
function commitPlan(p: Project, ws: Workspace, me: PersonId, plan: ChangePlan, title: string, at: Time): Project {
  const input: ChangeInput = { path: ['studio', 'plans', plan.ticket], value: plan as unknown as Json, title };
  const meta = { message: title, author: person(me), at };
  if (runsFor(ws, me) === 'local') {
    // The plan was read from the worktree, unsaved edits to it included: this commit saves them.
    const inPlan = (c: Change) => pathUnder(c.path, ['studio', 'plans', plan.ticket]);
    let committed = commitChanges(p, ws.branch, [input], meta).project;
    if (ws.working.some(inPlan)) committed = patchWs(committed, ws.id, { working: ws.working.filter((c) => !inPlan(c)), redo: [] });
    const project = rebaseWorking(committed, ws.id);
    // Like every save, it is pushed (unless a teammate's commits have to be pulled first).
    const pushed = push(project, ws.branch);
    return pushed.ok ? pushed.project : project;
  }
  // Not checked out here (a teammate's or a cloud agent's branch): this is a GitHub-side approval, committed on the remote branch.
  return commitRemote(p, ws.branch, [input], meta).project;
}
function decidePlan(p: Project, wsId: WorkspaceId, me: PersonId, decision: 'approved' | 'changes-requested', note: string | undefined, at: Time): Project {
  const ws = p.workspaces[wsId];
  if (!ws?.ticket || !isLive(ws)) return p;
  const plan = planOf(shownTo(p, ws, me).spec, ws.ticket);
  let project = p;
  if (plan) {
    const { note: _old, ...rest } = plan;
    const next: ChangePlan = decision === 'approved' ? { ...rest, status: 'approved', approvedBy: me, approvedAt: at } : { ...rest, status: 'changes-requested', ...(note ? { note } : {}) };
    project = commitPlan(project, ws, me, next, decision === 'approved' ? 'Approve the change plan' : 'Ask for changes to the plan', at);
  }
  const thread = mainThread(project, ws, me);
  if (thread) {
    const index = thread.messages.findLastIndex((m) => m.kind === 'plan' && !m.decision);
    if (index >= 0) {
      const messages = thread.messages.map((m, i) => (i === index && m.kind === 'plan' ? { ...m, decision, ...(note ? { note } : {}) } : m));
      let next: Thread = { ...thread, messages };
      if (decision === 'approved') next = next.script.some((s) => s.when === 'plan-approved') ? triggerTurn(next, 'plan-approved') : { ...next, status: next.status === 'plan-review' ? 'idle' : next.status };
      project = { ...project, threads: { ...project.threads, [thread.id]: next } };
    }
  } else if (decision === 'changes-requested' && note) project = addTicketComment(project, ws.ticket, person(me), `Plan: ${note}`, at, true);
  // No plan file and no proposal waiting: there is nothing to decide.
  if (project === p) return p;
  // The card says so too, so whoever reads the ticket on Boards sees the approval.
  if (decision === 'approved') project = addTicketComment(project, ws.ticket, person(me), APPROVED_COMMENT, at, true);
  return addActivity(project, { at, by: person(me), kind: 'plan', text: decision === 'approved' ? `Approved the change plan for ${ws.ticket}` : `Asked for changes to the plan for ${ws.ticket}${note ? `: ${note}` : ''}`, ticket: ws.ticket, workspace: wsId });
}
/** Approves the change plan: a commit on the ticket's branch by the person, a comment on the card, and the waiting agent goes on. */
export const approvePlan = (p: Project, wsId: WorkspaceId, me: PersonId, at: Time): Project => decidePlan(p, wsId, me, 'approved', undefined, at);
export const requestPlanChanges = (p: Project, wsId: WorkspaceId, me: PersonId, note: string, at: Time): Project => decidePlan(p, wsId, me, 'changes-requested', note, at);

// ───────────────────────────── variants, discard, tickets ─────────────────────────────

/** Keep this variant: its work is squashed into the parent's branch and the variant is closed. Unsaved edits in it are saved first. */
export function keepVariant(p: Project, variantWsId: WorkspaceId, me: PersonId, at: Time): Project {
  const ws = p.workspaces[variantWsId];
  if (!ws || ws.kind !== 'variant' || !isLive(ws)) return p;
  let project = ws.working.length ? saveWorking(p, variantWsId, { message: draftMessage(ws.working), author: person(me), at }).project : p;
  if (!branchCommits(project, ws.branch).length) return closeWorkspace(retire(project, ws, 'done'), variantWsId, 'discarded');
  const target = baseOf(project, ws.branch);
  project = squashMerge(project, ws.branch, { message: `Keep variant: ${ws.title}`, author: person(me), at }).project;
  if (ws.parent) project = rebaseWorking(project, ws.parent);
  // The kept work is a commit on the parent's branch, and like every save it is pushed.
  if (!isBase(project, target.name)) {
    const pushed = ws.parent ? pushWorkspace(project, ws.parent, person(me), at) : push(project, target.name);
    if (pushed.ok) project = pushed.project;
  }
  project = closeWorkspace(retire(project, ws, 'done'), variantWsId, 'merged');
  return addActivity(project, { at, by: person(me), kind: 'workspace', text: `Kept variant "${ws.title}"`, ticket: ws.parent ? project.workspaces[ws.parent]?.ticket : undefined, workspace: ws.parent ?? variantWsId });
}

/** Discard: the branch and everything on it is thrown away. A card goes back to To Do; an open pull request is closed. */
export function discardWorkspace(p: Project, wsId: WorkspaceId, at: Time): Project {
  const ws = p.workspaces[wsId];
  if (!ws || ws.kind === 'base' || !isLive(ws)) return p;
  let project = p;
  for (const v of variantsOf(project, wsId)) if (isLive(v)) project = discardWorkspace(project, v.id, at);
  const pr = ws.pr !== undefined ? project.prs[ws.pr] : undefined;
  project = retire(project, ws, 'stopped');
  if (pr && pr.state === 'open') project = patchPr(project, pr.number, { state: 'closed' });
  project = closeWorkspace(project, wsId, 'discarded');
  if (ws.kind === 'ticket' && ws.ticket && project.tickets[ws.ticket]) project = toColumn(patchTicket(project, ws.ticket, { branch: undefined }), ws.ticket, 'todo');
  return addActivity(project, { at, by: person(ws.owner), kind: 'workspace', text: `Discarded ${ws.title}`, ticket: ws.ticket, workspace: wsId });
}

export type AttachResult = { ok: true; project: Project } | { ok: false; reason: 'no-ticket' | 'ticket-taken' | 'not-scratch'; text: string };
/** A scratch workspace becomes that ticket's workspace. Its id and branch stay. */
export function attachTicket(p: Project, wsId: WorkspaceId, key: TicketKey): AttachResult {
  const ws = p.workspaces[wsId];
  const ticket = p.tickets[key];
  if (!ws || ws.kind !== 'scratch') return { ok: false, reason: 'not-scratch', text: 'Only work without a ticket can be attached to one.' };
  if (!ticket) return { ok: false, reason: 'no-ticket', text: `There is no ticket ${key}.` };
  if (workspaceOfTicket(p, key)) return { ok: false, reason: 'ticket-taken', text: `${key} already has a workspace.` };
  let project = patchWs(p, wsId, { kind: 'ticket', ticket: key });
  const col = p.board?.columns.find((c) => c.id === ticket.column);
  project = patchTicket(project, key, { branch: ws.branch });
  if (col?.statusGroup === 'todo') project = toColumn(project, key, ws.pr !== undefined ? 'review' : 'progress');
  return { ok: true, project: addActivity(project, { at: Math.max(ws.createdAt, p.activity[0]?.at ?? 0), by: person(ws.owner), kind: 'board', text: `Attached ${ws.title} to ${key}`, ticket: key, workspace: wsId }) };
}

export interface TicketInput {
  title: string;
  summary?: string;
  brief?: Partial<Brief>;
  type?: TicketType;
  priority?: Priority;
  column?: string;
  assignees?: PersonId[];
  reporter: PersonId;
  milestone?: string;
  at: Time;
}
/** A new card on the board. null when Boards is not connected. */
export function createTicket(p: Project, input: TicketInput): { project: Project; ticket: Ticket | null } {
  if (!p.board) return { project: p, ticket: null };
  const key = `${p.board.key}-${p.next.ticket}`;
  const ticket: Ticket = {
    key, title: input.title, summary: input.summary ?? input.title,
    brief: { problem: input.brief?.problem ?? input.summary ?? input.title, stories: input.brief?.stories ?? [], criteria: input.brief?.criteria ?? [], ...(input.brief?.outOfScope ? { outOfScope: input.brief.outOfScope } : {}) },
    column: input.column ?? columnOf(p, 'todo') ?? p.board.columns[0]!.id, priority: input.priority ?? 'medium', type: input.type ?? 'feature', assignees: input.assignees ?? [], reporter: input.reporter,
    ...(input.milestone ? { milestone: input.milestone } : {}), comments: [], design: 'none', createdAt: input.at,
  };
  let project: Project = { ...p, tickets: { ...p.tickets, [key]: ticket }, next: { ...p.next, ticket: p.next.ticket + 1 } };
  project = addActivity(project, { at: input.at, by: person(input.reporter), kind: 'board', text: `Created ${key} ${ticket.title}`, ticket: key });
  return { project, ticket };
}

// ───────────────────────────── Boards ─────────────────────────────

export function moveTicket(p: Project, key: TicketKey, column: string, by: Author, at: Time): Project {
  const t = p.tickets[key];
  const col = p.board?.columns.find((c) => c.id === column);
  if (!t || !col || t.column === column) return p;
  return addActivity(patchTicket(p, key, { column }), { at, by, kind: 'board', text: `Moved ${key} to ${col.title}`, ticket: key });
}
export function addTicketComment(p: Project, key: TicketKey, by: Author, text: string, at: Time, quiet = false): Project {
  const t = p.tickets[key];
  if (!t || !text.trim()) return p;
  const project = patchTicket(p, key, { comments: [...t.comments, { id: newId('tc'), by, at, text }] });
  return quiet ? project : addActivity(project, { at, by, kind: 'comment', text: `Commented on ${key}: ${text}`, ticket: key });
}
export function setAssignees(p: Project, key: TicketKey, assignees: PersonId[], by: Author, at: Time): Project {
  const t = p.tickets[key];
  if (!t || deepEqual(t.assignees, assignees)) return p;
  const names = assignees.map((id) => firstName(p, id)).join(', ');
  return addActivity(patchTicket(p, key, { assignees }), { at, by, kind: 'board', text: assignees.length ? `Assigned ${key} to ${names}` : `Removed the assignees of ${key}`, ticket: key });
}
export function setPriority(p: Project, key: TicketKey, priority: Priority, by: Author, at: Time): Project {
  const t = p.tickets[key];
  if (!t || t.priority === priority) return p;
  return addActivity(patchTicket(p, key, { priority }), { at, by, kind: 'board', text: `Set ${key} to ${priority} priority`, ticket: key });
}

// ───────────────────────────── tests ─────────────────────────────

// Which screens draw which element, found by rendering every screen in every state it is offered for. An app is immutable: cached for good.
const drawnOn = new WeakMap<AppSpec, Map<NodeId, Set<RoutePath>>>();
function screensDrawing(spec: AppSpec): Map<NodeId, Set<RoutePath>> {
  const hit = drawnOn.get(spec);
  if (hit) return hit;
  const map = new Map<NodeId, Set<RoutePath>>();
  const app = { spec, rows: fixtureRows(spec.data), viewport: 'desktop' as const };
  for (const route of Object.keys(spec.routes)) {
    for (const state of [undefined, ...statesFor(spec, route).filter((s) => s !== 'default')]) {
      try {
        walk(render(app, initialMoment(app, route, state)), (el) => {
          if (!el.node) return;
          if (!map.has(el.node)) map.set(el.node, new Set());
          map.get(el.node)!.add(route);
        });
      } catch {
        // A half-written app (an edit in progress) may not render: that screen then draws nothing we know of.
      }
    }
  }
  drawnOn.set(spec, map);
  return map;
}
/**
 * The screens an element is on. An element of one screen is on that screen and no other, whatever
 * folder its file is in. A shared one (the header, the error view) is on every screen that draws it.
 */
function routesOfNode(spec: AppSpec, node: NodeId): RoutePath[] {
  const at = nodeMeta(node).route;
  return at === '*' ? [...(screensDrawing(spec).get(node) ?? [])] : [at];
}
/** The screens a block of UI shows on once it is on: the world says so. For a feature it does not know, the screens whose own file the change edits. */
function routesOfFeature(spec: AppSpec, feature: string, files: string[]): RoutePath[] {
  const known = (FEATURES as Record<string, { screens: readonly RoutePath[] }>)[feature];
  return known ? [...known.screens] : Object.entries(spec.routes).filter(([, r]) => files.includes(r.file)).map(([path]) => path);
}
/**
 * The screens a workspace's work touches: the ones its plan names and the ones its changes reach.
 * A change reaches the screens that draw the element it edits or show the feature it turns on; a
 * token reaches every screen; data and API changes reach the screens that call the API (`usedBy`).
 * Never by folder: InviteForm.tsx lives next to billing.tsx, and an edit to it touches the team screen only.
 */
export function routesTouched(spec: AppSpec, changes: readonly Change[], plan?: ChangePlan): RoutePath[] {
  const out = new Set<RoutePath>();
  for (const item of plan?.items ?? []) if ((item.layer === 'screen' || item.layer === 'route') && item.target.startsWith('/')) out.add(item.target);
  for (const c of changes) {
    const [head, id] = c.path as [string, string];
    if (head === 'routes') out.add(id);
    else if (head === 'tokens') for (const r of Object.keys(spec.routes)) out.add(r);
    else if (head === 'nodes') for (const r of id ? routesOfNode(spec, id) : []) out.add(r);
    else if (head === 'features') for (const r of id ? routesOfFeature(spec, id, (c.files ?? []).map((f) => f.file)) : []) out.add(r);
    else if (head === 'api') for (const r of [...(spec.api[id]?.usedBy ?? []), ...(((c.before as { usedBy?: string[] } | undefined)?.usedBy) ?? [])]) out.add(r);
    else if (head === 'data') {
      const table = String(c.path[2]);
      for (const a of Object.values(spec.api)) if (a.reads.includes(table) || a.writes.includes(table)) for (const r of a.usedBy) out.add(r);
    }
  }
  return [...out].filter((r) => spec.routes[r]);
}
/**
 * "Related tests" of a workspace: the plans that visit a screen its work touches, plus the plans it changed.
 * A plan that only opens those screens in a mocked state (no plans, card declined) checks the mock,
 * not the branch's work, so it is left to "Run all".
 */
export function relatedPlans(p: Project, wsId: WorkspaceId, viewer: PersonId | null = null): TestPlanId[] {
  const ws = p.workspaces[wsId];
  if (!ws) return [];
  const { spec } = shownTo(p, ws, viewer ?? ws.checkedOutBy[0] ?? null);
  const all = Object.values(spec.tests).filter((t) => !t.draft).map((t) => t.id);
  if (ws.kind === 'base') return all;
  const changes = workspaceChanges(p, ws);
  const routes = routesTouched(spec, changes, planOf(spec, ws.ticket));
  const plain = (t: TestPlan) => t.steps.some((s) => s.do.kind === 'goto' && (!s.do.state || s.do.state === 'default'));
  const changed = changes.filter((c) => c.path[0] === 'tests').map((c) => String(c.path[1]));
  const touching = plansTouching(spec, routes).filter((id) => plain(spec.tests[id]!));
  return all.filter((id) => touching.includes(id) || changed.includes(id));
}

export interface RunInput {
  /** Default: every plan that is not a draft. */
  plans?: TestPlanId[] | 'related' | 'all';
  viewports?: Viewport[];
  /** Default: see `runTarget`. */
  target?: EnvId;
  by: Author;
  at: Time;
  id?: RunId;
}
export function recordRun(p: Project, run: TestRun): Project {
  return { ...p, runs: { ...p.runs, [run.id]: run } };
}
/**
 * Where a run goes when nobody says. A person's run (and their local agent's) goes against what the workspace
 * shows them: their local database (main's too), else the preview, else staging. CI and a cloud agent are not
 * on your machine: they test the branch's preview while it has an open pull request, and staging otherwise.
 */
export function runTarget(p: Project, ws: Workspace, by: Author): EnvId {
  const viewer = viewerOf(ws, by);
  if (viewer) return envFor(p, ws, viewer)?.id ?? 'staging';
  const pr = ws.kind !== 'base' && ws.pr !== undefined ? p.prs[ws.pr] : undefined;
  const preview = pr?.state === 'open' && pr.preview ? p.envs[pr.preview] : undefined;
  return preview?.id ?? 'staging';
}
/** A run that has started: status `running`, the plans to run in `queue`. */
export function startRun(p: Project, wsId: WorkspaceId, input: RunInput): { project: Project; run: TestRun | null } {
  const ws = p.workspaces[wsId];
  if (!ws) return { project: p, run: null };
  const viewer = viewerOf(ws, input.by);
  const shown = shownTo(p, ws, viewer);
  const all = Object.values(shown.spec.tests).filter((t) => !t.draft).map((t) => t.id);
  const queue = input.plans === 'related' ? relatedPlans(p, wsId, viewer) : Array.isArray(input.plans) ? input.plans.filter((id) => shown.spec.tests[id]) : all;
  const target = input.target ?? runTarget(p, ws, input.by);
  let project = p;
  // A preview starts without app rows. CI loads the sample data before it tests there, as a cloud agent does when it opens one.
  const env = project.envs[target];
  if (!viewer && env?.kind === 'preview' && !hasSampleData(env)) {
    const loaded = loadSampleData(project, target, input.at);
    if (loaded.ok && loaded.project !== project) project = addActivity(loaded.project, { at: input.at, by: input.by, kind: 'deploy', text: `Loaded sample data into ${env.name} to test it`, ticket: ws.ticket, workspace: ws.id });
  }
  const run: TestRun = { id: input.id ?? newId('run'), workspace: wsId, branch: ws.branch, commit: shown.commit, dirty: shown.dirty, ...(shown.dirty ? { dirtyIds: shown.working.map((c) => c.id) } : {}), target, viewports: input.viewports?.length ? input.viewports : ['desktop'], by: input.by, startedAt: input.at, status: 'running', results: [], queue };
  return { project: recordRun(project, run), run };
}
/** Runs the next `count` queued plans of a running run (each on every viewport) and finishes it when none are left. */
export function advanceRun(p: Project, runId: RunId, at: Time, count = 1): Project {
  const run = p.runs[runId];
  const ws = run ? p.workspaces[run.workspace] : undefined;
  if (!run || run.status !== 'running') return p;
  const queue = [...(run.queue ?? [])];
  const results = [...run.results];
  if (ws) {
    const { spec } = shownTo(p, ws, viewerOf(ws, run.by));
    const rows = p.envs[run.target]?.rows ?? {};
    for (let n = 0; n < count && queue.length; n++) {
      const plan = spec.tests[queue.shift()!];
      if (plan) for (const viewport of run.viewports) results.push(runPlan(spec, plan, { viewport, rows }));
    }
  } else queue.length = 0;
  const done = !queue.length;
  const { queue: _q, ...rest } = run;
  const next: TestRun = done ? { ...rest, results, status: results.some((r) => r.status === 'fail') ? 'fail' : 'pass', endedAt: at } : { ...run, results, queue };
  let project = recordRun(p, next);
  if (done && ws) {
    const failed = new Set(results.filter((r) => r.status === 'fail').map((r) => r.plan)).size;
    const total = new Set(results.map((r) => r.plan)).size;
    project = addActivity(project, { at, by: run.by, kind: 'test', text: failed ? `${failed} of ${plural(total, 'test')} failed on ${ws.branch}` : `${plural(total, 'test')} passed on ${ws.branch}`, ticket: ws.ticket, workspace: ws.id });
  }
  return project;
}
/** A finished run: these plans, on what the workspace shows, against the rows of the target environment. */
export function runTestsNow(p: Project, wsId: WorkspaceId, input: RunInput): { project: Project; run: TestRun | null } {
  const started = startRun(p, wsId, input);
  if (!started.run) return started;
  const project = advanceRun(started.project, started.run.id, input.at + 1000 * Math.max(1, started.run.queue?.length ?? 1), Number.POSITIVE_INFINITY);
  return { project, run: project.runs[started.run.id]! };
}

const QUOTED = /["“]([^"”]{2,60})["”]/;
/**
 * Draft tests from the ticket's acceptance criteria: one draft plan per criterion that has no test yet.
 * Each opens the screens the plan's screen items name and checks for the words the criterion puts in quotes.
 */
export function draftTestsFromCriteria(p: Project, wsId: WorkspaceId): ChangeInput[] {
  const ws = p.workspaces[wsId];
  const ticket = ws?.ticket ? p.tickets[ws.ticket] : undefined;
  if (!ws || !ticket) return [];
  const spec = workspaceSpec(p, ws);
  const plan = planOf(spec, ticket.key);
  const out: ChangeInput[] = [];
  ticket.brief.criteria.forEach((criterion, index) => {
    if (Object.values(spec.tests).some((t) => t.origin?.ticket === ticket.key && t.origin.criterion === index)) return;
    const serving = (plan?.items ?? []).filter((i) => (i.layer === 'screen' || i.layer === 'route') && i.target.startsWith('/') && (!i.criteria || i.criteria.includes(index)));
    const named = [...new Set((serving.length ? serving : (plan?.items ?? []).filter((i) => (i.layer === 'screen' || i.layer === 'route') && i.target.startsWith('/'))).map((i) => i.target))];
    const words = criterion.toLowerCase();
    const guessed = Object.entries(spec.routes).filter(([path, r]) => words.includes(r.title.toLowerCase()) || words.includes(path.split('/').pop()!.toLowerCase() || '\u0000')).map(([path]) => path);
    const routes = (named.length ? named : guessed.length ? guessed : [Object.keys(spec.routes)[0] ?? '/']).slice(0, 2);
    const id = `${ticket.key.toLowerCase()}-criterion-${index + 1}`;
    const steps = routes.flatMap((route, i) => [
      step(`Open ${spec.routes[route]?.title ?? route}`, { kind: 'goto', route }, `open-${i + 1}`),
      step(`${spec.routes[route]?.title ?? route} is shown`, { kind: 'expectUrl', route }, `shown-${i + 1}`),
    ]);
    const quoted = QUOTED.exec(criterion)?.[1];
    steps.push(step(`Check: ${criterion}`, { kind: 'expectText', text: quoted ?? criterion.replace(/\.$/, '') }, 'check'));
    const test: TestPlan = { id, title: criterion.replace(/\.$/, ''), file: TEST_FILE(id), steps: steps.slice(0, 4).length < steps.length ? [...steps.slice(0, 3), steps[steps.length - 1]!] : steps, draft: true, origin: { ticket: ticket.key, criterion: index } };
    out.push({ path: ['tests', id], value: test as unknown as Json, title: `Draft test: ${test.title}` });
  });
  return out;
}

// ───────────────────────────── backend ─────────────────────────────

/** Where an environment is, as the end of a sentence: "in pr-128", "on staging", "in the local database of acme-151". */
export function envWhere(env: Pick<Environment, 'kind' | 'name' | 'workspace'>): string {
  if (env.kind === 'preview') return `in ${env.name}`;
  if (env.kind === 'staging') return 'on staging';
  if (env.kind === 'production') return 'in production';
  return `in the local database${env.workspace ? ` of ${env.workspace}` : ''}`;
}

export type LogTicketResult = { ok: true; project: Project; ticket: Ticket; linked: number } | { ok: false; reason: 'missing' | 'no-board' | 'filed'; text: string };
/**
 * Files a ticket from a log entry: type `error`, high priority, reported by `me`, nobody assigned (so it
 * waits for triage). The title says what failed and where ("Server error on GET /api/plans in pr-128");
 * the brief is written from the entry: the call, the environment, the error message, the screen that
 * made the call, where it was thrown, and what that database lacks. The entry, and the others of the
 * same endpoint and status, are then linked to the ticket.
 */
export function ticketFromLog(p: Project, envId: EnvId, logId: string, me: PersonId, at: Time): LogTicketResult {
  const env = p.envs[envId];
  const entry = env?.logs.find((l) => l.id === logId);
  if (!env || !entry) return { ok: false, reason: 'missing', text: 'This log entry is no longer here.' };
  if (!p.board) return { ok: false, reason: 'no-board', text: 'Connect Povio Boards first.' };
  if (entry.ticket && p.tickets[entry.ticket]) return { ok: false, reason: 'filed', text: `This is already filed as ${entry.ticket}.` };
  // One ticket per trouble: the same endpoint failing the same way here is linked to the ticket that exists, not filed again.
  const twin = env.logs.find((l) => sameTrouble(entry, l) && !!l.ticket && !!p.tickets[l.ticket])?.ticket;
  if (twin) return { ok: false, reason: 'filed', text: `The same error is already filed as ${twin}. Link this entry to it instead.` };
  const call = entry.method && entry.path ? `${entry.method} ${entry.path}` : undefined;
  const where = envWhere(env);
  const status = entry.status ?? 0;
  const what = status >= 500 || (!call && entry.level === 'error') ? 'Server error' : status >= 400 ? `Error ${status}` : entry.level === 'warn' ? 'Warning' : 'Problem';
  const said = entry.message.replace(/\.$/, '');
  const title = call ? `${what} on ${call} ${where}` : `${what} ${where}: ${said.length > 60 ? `${said.slice(0, 57)}...` : said}`;
  const spec = specAt(p, env.commit);
  const api = call ? spec.api[call] : undefined;
  const screen = entry.route ? (spec.routes[entry.route]?.title ?? entry.route) : undefined;
  const times = env.logs.filter((l) => !!call && l.method === entry.method && l.path === entry.path && l.status === entry.status).length;
  // Why, as far as this database can tell: the tables the endpoint needs that are missing or empty here.
  const tables = api ? [...new Set([...api.reads, ...api.writes])] : [];
  const missing = tables.filter((t) => !env.rows[t]);
  const empty = tables.filter((t) => env.rows[t] && env.rows[t]!.length === 0);
  const why = missing.length ? `${env.name} does not have the table ${missing.join(', ')}.` : empty.length ? `${env.name} has no rows in ${empty.join(', ')}.` : '';
  const problem = [
    call ? `${call} answered ${status || 'with an error'} ${where} (${env.url})${times > 1 ? `, ${times} times` : ''}.` : `${env.name} (${env.url}) logged ${entry.level === 'error' ? 'an error' : 'a warning'}.`,
    `The error: "${said}".`,
    entry.route ? `The call came from the ${screen} screen (${entry.route}).` : '',
    entry.stack?.length ? `It was thrown ${entry.stack[0]}.` : '',
    why,
  ].filter(Boolean).join(' ');
  const ws = env.workspace ? p.workspaces[env.workspace] : undefined;
  const created = createTicket(p, {
    title, type: 'error', priority: 'high', reporter: me, assignees: [], at,
    summary: call ? `${call} returns ${status} ${where}: ${said}.` : `${said}.`,
    brief: {
      problem,
      stories: [call ? `As someone using ${screen ? `the ${screen} screen` : 'the app'} I want ${call} to answer so that ${screen ? 'the screen loads' : 'my request goes through'}.` : `As a developer I want this ${entry.level === 'error' ? 'error' : 'warning'} looked at so that it does not come back.`],
      criteria: [call ? `${call} answers without ${status >= 500 ? 'a server error' : `a ${status}`} ${where}.` : `"${said}" is no longer logged ${where}.`, ...(entry.route ? [`${screen} (${entry.route}) loads ${where}.`] : [])],
    },
  });
  if (!created.ticket) return { ok: false, reason: 'no-board', text: 'Connect Povio Boards first.' };
  const key = created.ticket.key;
  // The work the environment runs is what the error was found on.
  let project = ws?.ticket && ws.ticket !== key ? patchTicket(created.project, key, { related: [ws.ticket] }) : created.project;
  project = { ...project, activity: [{ ...project.activity[0]!, text: `Filed ${key} ${title} from the ${env.name} logs` }, ...project.activity.slice(1)] };
  project = linkLogToTicket(project, envId, logId, key);
  return { ok: true, project, ticket: project.tickets[key]!, linked: project.envs[envId]!.logs.filter((l) => l.ticket === key).length };
}

/** Asks an environment's backend, as "Try it" does, and writes the call to that environment's log. */
export function callApi(p: Project, envId: EnvId, apiId: ApiId, req: ApiRequest, at: Time, me: PersonId, route?: RoutePath): { project: Project; answer: ApiAnswer } {
  const env = p.envs[envId];
  if (!env) return { project: p, answer: { status: 503, body: { error: 'This environment is not running' }, ms: 0 } };
  const ws = env.workspace ? p.workspaces[env.workspace] : undefined;
  // A local environment runs the workspace's current code; the others run the commit that is deployed.
  const spec = env.kind === 'local' && ws && runsFor(ws, me) === 'local' ? workspaceSpec(p, ws) : specAt(p, env.commit);
  const answer = answerApi(spec, env.rows, apiId, req);
  return { project: logCall(p, envId, apiId, answer, route, at), answer };
}
