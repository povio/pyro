/**
 * The store's actions: the buttons. Each takes ids (never objects), stamps the time and "me",
 * calls the pure functions of model/actions.ts and friends, and returns a small result the UI
 * can act on. This is the only place that writes to the store.
 */
import * as A from '@/model/actions';
import type { AttachResult, RunInput, SignOffWarning, TicketInput } from '@/model/actions';
import { base, branchOf, chain, discardWorking, lastChangeOf, pull as gitPull, redoWorking, saveWorking, specAt, undoWorking, unpushedCommits, updateFromBase, workspaceChanges } from '@/model/git';
import { planOf } from '@/model/plan';
import { deepEqual, pathKey, pathsOverlap } from '@/model/spec';
import { AGENTS } from '@/model/types';
import type { Accounts, AgentKind, ApiId, Author, CanvasComment, ChangeInput, ChangePlan, Commit, CommitId, Conflict, Editable, EnvId, Json, Path, PersonId, Priority, Project, ProjectId, Row, RunId, TestPlanId, ThreadId, Ticket, TicketKey, Time, VariantTarget, WorkspaceId } from '@/model/types';
import { editable, isLive, mainThread, openLocally as wsOpenLocally, park as wsPark, resume as wsResume, runsFor, slug, startWorkspace, workspaceOfTicket } from '@/model/workspace';
import * as B from '@/sim/backend';
import type { ApiAnswer, ApiRequest } from '@/sim/backend';
import { reservedPrFor, scriptFor } from '@/sim/world/acme';
import { answerQuestion as answerThread, continueThread, newThread, playToEnd, queueTurn, releaseHeld, settleChat, stopThread } from '@/sim/world/play';
import { buildStarter, starterBoard } from '@/sim/world/starter';
import type { StarterInput } from '@/sim/world/starter';
import { chatTurn, understand, whyNotEditable } from './assistant';
import type { AskResult } from './assistant';
import { resetDemo as resetStore, setTheme as setStoreTheme, store } from './index';
import type { Theme } from './index';

export type Ok<T = object> = { ok: true } & T;
export type No<R extends string = string> = { ok: false; reason: R; text: string };
const no = <R extends string>(reason: R, text: string): No<R> => ({ ok: false, reason, text });
const GONE = no('missing', 'This is no longer here.');

const now = (): Time => Date.now();
const me = (): PersonId => store.getState().me;
const project = (id: ProjectId): Project | undefined => store.getState().projects[id];
function put(id: ProjectId, next: Project): void {
  const s = store.getState();
  if (s.projects[id] && s.projects[id] !== next) store.setState({ projects: { ...s.projects, [id]: next } });
}
/** Runs a pure Project → Project function on one project. False when the project does not exist. */
function update(id: ProjectId, fn: (p: Project, me: PersonId, at: Time) => Project): boolean {
  const p = project(id);
  if (!p) return false;
  put(id, fn(p, me(), now()));
  return true;
}
const mine = () => A.person(me());

// ───────────────────────────── projects ─────────────────────────────

export function addProject(input: StarterInput): ProjectId {
  const s = store.getState();
  let p = buildStarter(input, now());
  for (let n = 2; s.projects[p.id]; n++) p = { ...p, id: `${slug(input.name) || 'project'}-${n}` };
  store.setState({ projects: { ...s.projects, [p.id]: p }, projectOrder: [p.id, ...s.projectOrder], groups: input.group && !s.groups.includes(input.group) ? [...s.groups, input.group] : s.groups });
  return p.id;
}
export const renameProject = (id: ProjectId, name: string): boolean => !!name.trim() && update(id, (p) => ({ ...p, name: name.trim() }));
export function removeProject(id: ProjectId): boolean {
  const s = store.getState();
  if (!s.projects[id]) return false;
  const { [id]: _gone, ...projects } = s.projects;
  const { [id]: _last, ...lastWorkspace } = s.lastWorkspace;
  store.setState({ projects, projectOrder: s.projectOrder.filter((x) => x !== id), lastWorkspace });
  return true;
}
export function setProjectGroup(id: ProjectId, group: string | undefined): boolean {
  const s = store.getState();
  if (group && !s.groups.includes(group)) store.setState({ groups: [...s.groups, group] });
  return update(id, (p) => {
    const { group: _old, ...rest } = p;
    return group ? { ...rest, group } : rest;
  });
}
export function addGroup(name: string): boolean {
  const s = store.getState();
  const n = name.trim();
  if (!n || s.groups.includes(n)) return false;
  store.setState({ groups: [...s.groups, n] });
  return true;
}
export function renameGroup(from: string, to: string): boolean {
  const s = store.getState();
  const n = to.trim();
  if (!n || !s.groups.includes(from) || s.groups.includes(n)) return false;
  const projects = Object.fromEntries(Object.entries(s.projects).map(([id, p]) => [id, p.group === from ? { ...p, group: n } : p]));
  store.setState({ groups: s.groups.map((g) => (g === from ? n : g)), projects });
  return true;
}
/** Removes a folder of the projects home. Its projects stay, without a folder. */
export function removeGroup(name: string): boolean {
  const s = store.getState();
  if (!s.groups.includes(name)) return false;
  const projects = Object.fromEntries(Object.entries(s.projects).map(([id, p]) => {
    if (p.group !== name) return [id, p];
    const { group: _old, ...rest } = p;
    return [id, rest as Project];
  }));
  store.setState({ groups: s.groups.filter((g) => g !== name), projects });
  return true;
}
/**
 * Marks a project as opened now (the projects home sorts by it). The first time, its held agents start: the
 * demo's agents that are at work when it opens play their turn from this moment (see `holdThread`).
 */
export const touchProject = (id: ProjectId): boolean => update(id, (p, _me, at) => releaseHeld({ ...p, openedAt: at }, at));
/** Remembers the workspace a project was last on. */
export function setLastWorkspace(projectId: ProjectId, wsId: WorkspaceId): void {
  const s = store.getState();
  if (s.lastWorkspace[projectId] !== wsId) store.setState({ lastWorkspace: { ...s.lastWorkspace, [projectId]: wsId } });
}
/**
 * Signs an account in or out (GitHub, Claude, Codex, Robodev, Boards). Only GitHub has a user name: it
 * is `user` when given, else the one it had, else your demo login; signed out, it has none.
 */
export function setAccount(name: keyof Accounts, signedIn: boolean, user?: string): void {
  const s = store.getState();
  const cur = s.accounts[name];
  if (!cur) return;
  const next = name === 'github' ? { signedIn, ...(signedIn ? { user: user?.trim() || s.accounts.github.user || 'urban-l' } : {}) } : { signedIn };
  if (deepEqual(cur, next)) return;
  store.setState({ accounts: { ...s.accounts, [name]: next } });
}

/**
 * Connects Povio Boards: a project without a board gets a small one with four starter tickets.
 * With `board` (the board picked in Boards) it has that key and title, and the tickets are keyed with
 * that key ("WEB-1"). The key is tidied the way Boards has them: letters and digits, upper case.
 */
export function connectBoard(projectId: ProjectId, board?: { key: string; title: string }): Ok | No {
  const p = project(projectId);
  if (!p) return GONE;
  if (p.board) return no('connected', 'Boards is already connected.');
  const at = now();
  const made = starterBoard(p, at, board);
  put(projectId, A.addActivity({ ...p, board: made.board, tickets: { ...p.tickets, ...made.tickets }, next: { ...p.next, ticket: Object.keys(made.tickets).length + 1 } }, { at, by: mine(), kind: 'board', text: `Connected Povio Boards: ${made.board.title} (${made.board.key})` }));
  return { ok: true };
}

// ───────────────────────────── workspaces ─────────────────────────────

/** Starts an agent thread in a workspace, with the ticket's script. */
export function startAgent(projectId: ProjectId, wsId: WorkspaceId, agent: AgentKind): Ok<{ thread: ThreadId }> | No {
  const p = project(projectId);
  const ws = p?.workspaces[wsId];
  if (!p || !ws || !isLive(ws) || ws.kind === 'base') return no('no-workspace', 'Start work first: an agent works in a workspace.');
  const at = now();
  const existing = mainThread(p, ws, me());
  if (existing && ['working', 'question', 'plan-review'].includes(existing.status)) return { ok: true, thread: existing.id };
  const script = ws.ticket ? scriptFor(p, ws.ticket, agent) : [];
  const res = newThread(p, wsId, { agent, startedBy: me(), at, script, messages: [{ id: `m-start-${at}`, at, kind: 'note', text: `${AGENTS[agent].label} started on ${ws.branch}`, tone: 'info' }] });
  put(projectId, A.addActivity(res.project, { at, by: { kind: 'agent', agent }, kind: 'agent', text: `${AGENTS[agent].label} started${ws.ticket ? ` on ${ws.ticket}` : ` in ${ws.title}`}`, ticket: ws.ticket, workspace: wsId }));
  return { ok: true, thread: res.thread.id };
}

export interface StartWorkOptions {
  /** Who does it: an agent, or you (null or left out). `robodev` works in the cloud, so nothing is created on your machine. */
  agent?: AgentKind | null;
  /**
   * "Plan first": the branch and the workspace are yours and local, no agent starts, the card goes to the
   * column titled "Planning" when the board has one (otherwise it stays where it is), and the plan file is
   * committed as an empty draft so there is a plan to fill in. `agent` is ignored.
   */
  planOnly?: boolean;
}
/**
 * Start work on a ticket: a branch and a workspace (in the cloud when the agent is Robodev), the card
 * to In Progress, a local database, and the agent when one is named. A ticket that has a workspace
 * just gives it back.
 */
export function startWork(projectId: ProjectId, ticketKey: TicketKey, opts: StartWorkOptions = {}): Ok<{ workspace: WorkspaceId; created: boolean; thread?: ThreadId }> | No {
  const p = project(projectId);
  const ticket = p?.tickets[ticketKey];
  if (!p || !ticket) return no('no-ticket', `There is no ticket ${ticketKey}.`);
  const agent = opts.planOnly ? null : (opts.agent ?? null);
  const existing = workspaceOfTicket(p, ticketKey);
  if (existing) {
    const started = agent && !mainThread(p, existing, me()) ? startAgent(projectId, existing.id, agent) : undefined;
    return { ok: true, workspace: existing.id, created: false, ...(started?.ok ? { thread: started.thread } : {}) };
  }
  const at = now();
  const cloud = agent === 'robodev';
  const res = startWorkspace(p, { kind: 'ticket', title: ticket.title, owner: me(), at, ticket: ticketKey, cloud });
  let next = cloud ? res.project : B.createLocalEnv(res.project, res.workspace.id, at);
  // The pull request number the stories name for this ticket stays its own, whoever shares first.
  const reserved = reservedPrFor(next, ticketKey);
  if (reserved !== undefined) next = A.patchWs(next, res.workspace.id, { reservedPr: reserved });
  next = A.addActivity(next, { at, by: mine(), kind: 'workspace', text: `Started work on ${ticketKey} ${ticket.title}`, ticket: ticketKey, workspace: res.workspace.id });
  if (opts.planOnly) {
    // Planning is already work on the branch: the plan file is its first commit, and like every save it is pushed.
    const planning = p.board?.columns.find((c) => /^planning$/i.test(c.title.trim()));
    next = A.patchTicket(next, ticketKey, { column: planning?.id ?? ticket.column });
    if (!planOf(specAt(next, next.branches[res.workspace.branch]!.head), ticketKey)) {
      const plan: ChangePlan = { ticket: ticketKey, status: 'draft', items: [] };
      const message = `Plan: ${ticket.title.charAt(0).toLowerCase()}${ticket.title.slice(1)}`;
      next = A.commitChanges(next, res.workspace.branch, [{ path: ['studio', 'plans', ticketKey], value: plan as unknown as Json, title: `Plan for ${ticketKey}` }], { message, author: mine(), at }).project;
      const pushed = A.pushWorkspace(next, res.workspace.id, mine(), at);
      if (pushed.ok) next = pushed.project;
      next = A.addActivity(next, { at, by: mine(), kind: 'plan', text: `Started a change plan for ${ticketKey}`, ticket: ticketKey, workspace: res.workspace.id });
    }
  }
  put(projectId, next);
  const started = agent ? startAgent(projectId, res.workspace.id, agent) : undefined;
  return { ok: true, workspace: res.workspace.id, created: true, ...(started?.ok ? { thread: started.thread } : {}) };
}

/** Work without a ticket: a scratch workspace from base. `carry` are edits made on base that come along, unsaved. */
export function startScratch(projectId: ProjectId, title: string, carry: ChangeInput[] = []): Ok<{ workspace: WorkspaceId }> | No {
  const p = project(projectId);
  if (!p) return GONE;
  const at = now();
  const res = startWorkspace(p, { kind: 'scratch', title: title.trim() || 'Untitled work', owner: me(), at });
  let next = B.createLocalEnv(res.project, res.workspace.id, at);
  for (const input of carry) next = A.makeChange(next, res.workspace.id, input, mine(), at);
  put(projectId, A.addActivity(next, { at, by: mine(), kind: 'workspace', text: `Started ${res.workspace.title} on ${res.workspace.branch}`, workspace: res.workspace.id }));
  return { ok: true, workspace: res.workspace.id };
}

/**
 * A variant: a child workspace off the parent's branch for trying an alternative. `changes` start in it,
 * unsaved, made by `by`: you, or the agent when the assistant made the variant (it then reads "made by Claude Code").
 * `varies` is the selection it was made from on the parent's canvas, where its screens are drawn beside the originals.
 */
export function startVariant(projectId: ProjectId, parentWs: WorkspaceId, title: string, changes: ChangeInput[] = [], by: Author = mine(), varies?: VariantTarget): Ok<{ workspace: WorkspaceId }> | No<'missing' | 'not-editable'> | { ok: false; reason: 'not-editable'; text: string; editable: Editable } {
  const p = project(projectId);
  const parent = p?.workspaces[parentWs];
  if (!p || !parent) return GONE as No<'missing'>;
  const can = editable(p, parent, me());
  if (!can.ok) return { ok: false, reason: 'not-editable', text: 'A variant needs a workspace you can edit.', editable: can };
  const at = now();
  const res = startWorkspace(p, { kind: 'variant', title: title.trim() || 'Variant', owner: me(), at, parent: parentWs, ticket: parent.ticket, ...(varies ? { varies } : {}) });
  // The variant's database starts as a copy of the parent's: the branch's migrations are applied.
  let next = B.applyMigrations(B.createLocalEnv(res.project, res.workspace.id, at), `local:${res.workspace.id}`, me(), at);
  for (const input of changes) next = A.makeChange(next, res.workspace.id, input, by, at);
  put(projectId, A.addActivity(next, { at, by, kind: 'workspace', text: `Started variant "${res.workspace.title}" of ${parent.title}`, ticket: parent.ticket, workspace: res.workspace.id }));
  return { ok: true, workspace: res.workspace.id };
}

/** Open locally: a worktree and a local database for a teammate's or a cloud agent's branch. */
export function openLocally(projectId: ProjectId, wsId: WorkspaceId): Ok | No {
  const p = project(projectId);
  const ws = p?.workspaces[wsId];
  if (!p || !ws || !isLive(ws)) return GONE;
  const at = now();
  let next = wsOpenLocally(p, wsId, me());
  const b = branchOf(next, ws);
  // The worktree starts at what GitHub has.
  if (b.remoteHead && b.head !== b.remoteHead && !ws.checkedOutBy.includes(me())) next = { ...next, branches: { ...next.branches, [b.name]: { ...b, head: b.remoteHead } } };
  next = B.createLocalEnv(next, wsId, at);
  put(projectId, A.addActivity(next, { at, by: mine(), kind: 'workspace', text: `Opened ${ws.title} locally`, ticket: ws.ticket, workspace: wsId }));
  return { ok: true };
}
/**
 * Park: the branch is kept; the worktree, the dev server and the local database are freed, and a local
 * agent that is working is stopped. Refused with `unsaved` while there are unsaved changes (Save or
 * discard them first), and on anything that is not an active workspace on your machine.
 */
export function park(projectId: ProjectId, wsId: WorkspaceId): Ok<{ stopped: boolean }> | No<'missing' | 'base' | 'not-active' | 'not-local' | 'unsaved'> {
  const p = project(projectId);
  const ws = p?.workspaces[wsId];
  if (!p || !ws) return GONE as No<'missing'>;
  if (ws.kind === 'base') return no('base', `${p.baseBranch} is always there: it cannot be parked.`);
  if (ws.status !== 'active') return no('not-active', ws.status === 'parked' ? 'This workspace is already parked.' : 'This work is finished: there is nothing to park.');
  if (runsFor(ws, me()) !== 'local') return no('not-local', 'This branch is not checked out on your machine, so there is nothing to free.');
  if (ws.working.length) return no('unsaved', `Save or discard your ${ws.working.length} unsaved ${ws.working.length === 1 ? 'change' : 'changes'} first.`);
  const at = now();
  let next = p;
  let stopped = false;
  for (const id of ws.threads) {
    const t = next.threads[id];
    if (!t || t.status !== 'working' || AGENTS[t.agent].runs !== 'local') continue;
    next = stopThread(next, id, at);
    stopped = true;
  }
  next = B.removeEnv(wsPark(next, wsId), `local:${wsId}`);
  const thread = mainThread(next, next.workspaces[wsId]!, me());
  if (thread) next = A.postMessage(next, thread.id, { id: `m-${at}-park`, at, kind: 'note', text: `Parked${stopped ? ': the agent was stopped' : ''}. The branch is kept; the worktree, the dev server and the local database are freed.`, tone: 'info' });
  put(projectId, A.addActivity(next, { at, by: mine(), kind: 'workspace', text: `Parked ${ws.title}`, ticket: ws.ticket, workspace: wsId }));
  return { ok: true, stopped };
}
/** Resume: the worktree and the dev server are back, and the local database is created again with the branch's migrations applied. */
export function resume(projectId: ProjectId, wsId: WorkspaceId): boolean {
  const p = project(projectId);
  const ws = p?.workspaces[wsId];
  if (!p || !ws || ws.status !== 'parked') return false;
  const at = now();
  let next = wsResume(p, wsId);
  if (runsFor(ws, me()) === 'local') next = B.applyMigrations(B.createLocalEnv(next, wsId, at), `local:${wsId}`, me(), at);
  const thread = mainThread(next, next.workspaces[wsId]!, me());
  if (thread) next = A.postMessage(next, thread.id, { id: `m-${at}-resume`, at, kind: 'note', text: `Resumed on ${ws.branch}${thread.status === 'stopped' && thread.script.length ? '. The agent is stopped: say "continue" to let it go on.' : ''}`, tone: 'info' });
  put(projectId, A.addActivity(next, { at, by: mine(), kind: 'workspace', text: `Resumed ${ws.title}`, ticket: ws.ticket, workspace: wsId }));
  return true;
}
export const discardWorkspace = (projectId: ProjectId, wsId: WorkspaceId): boolean => update(projectId, (p, _me, at) => A.discardWorkspace(p, wsId, at));
export function attachTicket(projectId: ProjectId, wsId: WorkspaceId, key: TicketKey): Ok | Extract<AttachResult, { ok: false }> | No {
  const p = project(projectId);
  if (!p) return GONE;
  const res = A.attachTicket(p, wsId, key);
  if (!res.ok) return res;
  put(projectId, res.project);
  return { ok: true };
}
/** Creates a ticket for work that has none and attaches the workspace to it. */
export function createTicketFromWorkspace(projectId: ProjectId, wsId: WorkspaceId, input: Partial<Omit<TicketInput, 'reporter' | 'at'>> = {}): Ok<{ key: TicketKey }> | No {
  const p = project(projectId);
  const ws = p?.workspaces[wsId];
  if (!p || !ws) return GONE;
  if (!p.board) return no('no-board', 'Connect Povio Boards first.');
  if (ws.kind !== 'scratch') return no('not-scratch', 'This work already has a ticket.');
  const changes = workspaceChanges(p, ws);
  const created = A.createTicket(p, { title: ws.title, summary: changes.length ? changes.map((c) => c.title).join('. ') : ws.title, assignees: [me()], ...input, reporter: me(), at: now() });
  if (!created.ticket) return no('no-board', 'Connect Povio Boards first.');
  const attached = A.attachTicket(created.project, wsId, created.ticket.key);
  if (!attached.ok) return attached;
  put(projectId, attached.project);
  return { ok: true, key: created.ticket.key };
}

// ───────────────────────────── changes ─────────────────────────────

export type ChangeResult = { ok: true } | { ok: false; editable: Editable };
/** Every edit to the app goes through here. Refused where the workspace cannot be edited, with what to offer instead. */
export function change(projectId: ProjectId, wsId: WorkspaceId, input: ChangeInput | ChangeInput[], by = mine()): ChangeResult {
  const p = project(projectId);
  const ws = p?.workspaces[wsId];
  if (!p || !ws) return { ok: false, editable: { ok: false, reason: 'discarded', offer: 'none' } };
  const can = editable(p, ws, me());
  if (!can.ok) return { ok: false, editable: can };
  const at = now();
  let next = p;
  for (const one of Array.isArray(input) ? input : [input]) next = A.makeChange(next, wsId, one, by, at);
  put(projectId, next);
  return { ok: true };
}
export const undo = (projectId: ProjectId, wsId: WorkspaceId): boolean => update(projectId, (p) => (p.workspaces[wsId] ? undoWorking(p, wsId) : p));
export const redo = (projectId: ProjectId, wsId: WorkspaceId): boolean => update(projectId, (p) => (p.workspaces[wsId] ? redoWorking(p, wsId) : p));
export const discardChanges = (projectId: ProjectId, wsId: WorkspaceId, ids?: string[]): boolean => update(projectId, (p) => (p.workspaces[wsId] ? discardWorking(p, wsId, ids) : p));

/**
 * Save: commits the unsaved changes with a message written for you (or yours) and pushes, so the branch
 * is on GitHub from the first Save. While a teammate's commits are not pulled the commit is still made,
 * here only: `pushed` is false and `text` says to Pull first (Pull then pushes it).
 */
export function save(projectId: ProjectId, wsId: WorkspaceId, message?: string, ids?: string[]): Ok<{ commit: CommitId; message: string; pushed: boolean; text?: string }> | No {
  const p = project(projectId);
  const ws = p?.workspaces[wsId];
  if (!p || !ws) return GONE;
  const picked = ids ? ws.working.filter((c) => ids.includes(c.id)) : ws.working;
  if (!picked.length) return no('nothing', 'There is nothing to save.');
  const at = now();
  const text = message?.trim() || A.draftMessage(picked);
  const res = saveWorking(p, wsId, { message: text, author: mine(), at, ids });
  if (!res.commit) return no('nothing', 'There is nothing to save.');
  // Everything unsaved went into the commit: a test run of exactly that app describes the commit too, and stays current.
  const saved = picked.length === ws.working.length ? A.carryRuns(p, res.project, wsId, res.commit.id) : res.project;
  const next = A.addActivity(saved, { at, by: mine(), kind: 'commit', text: text.split('\n')[0]!, ticket: ws.ticket, workspace: wsId });
  // Every Save pushes. With an open pull request its checks run again and its preview follows.
  const pushed = A.pushWorkspace(next, wsId, mine(), at);
  put(projectId, pushed.ok ? pushed.project : next);
  return pushed.ok ? { ok: true, commit: res.commit.id, message: text, pushed: true } : { ok: true, commit: res.commit.id, message: text, pushed: false, text: `Saved on this machine, not pushed yet. ${pushed.text}` };
}

/**
 * Share: opens the pull request (Save has already pushed the branch). Refused with `unsaved` while there are
 * unsaved changes (offer Save first), `incoming` while a teammate's commits are not pulled, and `nothing`
 * when nothing is saved on the branch. With an open pull request it answers with it (`opened: false`).
 * `title` and `body` are the pull request's title and description as written in the Share dialog: both are
 * kept on the pull request. Left out or empty, they are written for you (`sharedBody` drafts the description).
 */
export function share(projectId: ProjectId, wsId: WorkspaceId, opts: { reviewers?: PersonId[]; title?: string; body?: string } = {}): Ok<{ pr: number; opened: boolean; pushed: number }> | Extract<A.ShareResult, { ok: false }> | No {
  const p = project(projectId);
  if (!p) return GONE;
  const res = A.share(p, wsId, me(), now(), opts);
  if (!res.ok) return res;
  put(projectId, res.project);
  return { ok: true, pr: res.pr, opened: res.opened, pushed: res.pushed };
}
export type MergeResult = Ok<{ count: number; pushed?: number }> | { ok: false; conflicts: Conflict[] };
/** Pull a teammate's commits on this branch. Commits you saved while theirs were not pulled are pushed now (`pushed`). */
export function pull(projectId: ProjectId, wsId: WorkspaceId, resolve?: Record<string, 'mine' | 'theirs'>): MergeResult {
  const p = project(projectId);
  if (!p?.workspaces[wsId]) return { ok: true, count: 0 };
  const res = gitPull(p, wsId, resolve);
  if (!res.ok) return res;
  if (!res.pulled) {
    put(projectId, res.project);
    return { ok: true, count: 0 };
  }
  const at = now();
  const ws = p.workspaces[wsId]!;
  let next = A.addActivity(res.project, { at, by: mine(), kind: 'commit', text: `Pulled ${res.pulled} ${res.pulled === 1 ? 'commit' : 'commits'} into ${ws.branch}`, ticket: ws.ticket, workspace: wsId });
  const waiting = unpushedCommits(next, ws.branch).length;
  const pushed = waiting ? A.pushWorkspace(next, wsId, mine(), at) : undefined;
  if (pushed?.ok) next = pushed.project;
  put(projectId, next);
  return { ok: true, count: res.pulled, ...(pushed?.ok && pushed.pushed ? { pushed: pushed.pushed } : {}) };
}
/** Update from main. With conflicts and no `resolve` nothing changes and the conflicts come back; `resolve` maps conflictKey → side. */
export function updateFromMain(projectId: ProjectId, wsId: WorkspaceId, resolve?: Record<string, 'mine' | 'theirs'>): MergeResult {
  const p = project(projectId);
  const ws = p?.workspaces[wsId];
  if (!p || !ws) return { ok: true, count: 0 };
  const res = updateFromBase(p, wsId, resolve);
  if (!res.ok) return res;
  let next = res.project;
  if (res.brought) {
    const at = now();
    next = A.addActivity(next, { at, by: mine(), kind: 'commit', text: `Updated ${ws.branch} from ${p.baseBranch} (${res.brought} ${res.brought === 1 ? 'commit' : 'commits'})`, ticket: ws.ticket, workspace: wsId });
    // The updated branch is pushed, as by a Save: the pull request's checks run again and its preview deploys the new head.
    next = A.afterUpdate(next, wsId, res.brought, mine(), at);
  }
  put(projectId, next);
  return { ok: true, count: res.brought };
}
/** The key `resolve` uses for a conflict. */
export const conflictKey = (c: Conflict): string => pathKey(c.path);

export const signOffWarnings = (projectId: ProjectId, wsId: WorkspaceId): SignOffWarning[] => {
  const p = project(projectId);
  return p ? A.signOffWarnings(p, wsId, me()) : [];
};
/** CI's run on main after a merge plays over time like any run; with the demo speed on `fast` it is finished at once. */
const ciDone = (p: Project, run: RunId | undefined, at: Time): Project => (run && store.getState().demo.agentSpeed === 'fast' ? A.advanceRun(p, run, at, Number.POSITIVE_INFINITY) : p);
/**
 * Sign off: merges the pull request into main (see model/actions.ts signOff). CI then deploys main to staging and
 * runs main's tests there at the merge commit: the run is `running` and finishes a few seconds later.
 */
export function signOff(projectId: ProjectId, wsId: WorkspaceId): Ok<{ commit: CommitId; pr: number }> | Extract<A.SignOffResult, { ok: false }> | No {
  const p = project(projectId);
  if (!p) return GONE;
  const at = now();
  const res = A.signOff(p, wsId, me(), at);
  if (!res.ok) return res;
  put(projectId, ciDone(res.project, res.ci, at));
  const s = store.getState();
  if (s.lastWorkspace[projectId] === wsId) setLastWorkspace(projectId, 'main');
  return { ok: true, commit: res.commit, pr: res.pr };
}
export const sendBack = (projectId: ProjectId, wsId: WorkspaceId, note: string): boolean => update(projectId, (p, who, at) => A.sendBack(p, wsId, who, note, at));
export const reviewPr = (projectId: ProjectId, wsId: WorkspaceId, decision: 'approved' | 'changes-requested', note?: string): boolean => update(projectId, (p, who, at) => A.reviewPr(p, wsId, who, decision, note, at));
export const keepVariant = (projectId: ProjectId, variantWsId: WorkspaceId): boolean => update(projectId, (p, who, at) => A.keepVariant(p, variantWsId, who, at));

// ───────────────────────────── plan ─────────────────────────────

/** A follow-up that is still in flight is played out before a decision sets off the next scripted turn. */
function settled(p: Project, wsId: WorkspaceId, who: PersonId, at: Time): Project {
  const ws = p.workspaces[wsId];
  const thread = ws ? mainThread(p, ws, who) : undefined;
  return thread ? settleChat(p, thread.id, at) : p;
}
export const approvePlan = (projectId: ProjectId, wsId: WorkspaceId): boolean => update(projectId, (p, who, at) => A.approvePlan(settled(p, wsId, who, at), wsId, who, at));
export function requestPlanChanges(projectId: ProjectId, wsId: WorkspaceId, note: string): boolean {
  return update(projectId, (p0, who, at) => {
    const p = settled(p0, wsId, who, at);
    let next = A.requestPlanChanges(p, wsId, who, note, at);
    const ws = next.workspaces[wsId];
    const thread = ws ? mainThread(next, ws, who) : undefined;
    // The demo agent cannot rewrite its plan: it says so and offers the same plan again.
    if (thread?.status === 'plan-review') {
      next = A.postMessage(next, thread.id, { id: `m-${at}-a`, at: at + 1, kind: 'agent', text: `Noted: "${note}". This demo agent cannot rewrite its plan, so the plan is as it was. Approve it to see the build play.` });
      next = A.postMessage(next, thread.id, { id: `m-${at}-p`, at: at + 2, kind: 'plan', text: [...thread.messages].reverse().find((m) => m.kind === 'plan')?.text ?? 'The plan is unchanged.' });
    }
    return next;
  });
}

// ───────────────────────────── threads ─────────────────────────────

/**
 * A message from you in a workspace's chat (Build). The chat is an agent working on the ticket, so what it
 * does ends in a commit:
 * - a scripted turn that waits for a message plays;
 * - "continue" lets a stopped agent go on;
 * - edits the assistant understands ("make the invite button primary") become an agent turn: a work
 *   summary with steps, one commit by the agent (pushed, like a Save), and closing words. It plays over
 *   time like any turn (at once when the demo speed is `fast`), after the turn in progress when the agent
 *   is busy. `turn` is its id; `reply.did` lists what the commit will hold;
 * - where the workspace cannot be edited the agent says why and what to press, and nothing changes
 *   (`reply.editable`, `reply.carry`);
 * - questions, and requests that are not edits (run the tests, open a ticket, load sample data), are
 *   answered as Cmd K answers them, in one agent message.
 */
export function sendMessage(projectId: ProjectId, wsId: WorkspaceId, text: string, context?: string[]): Ok<{ thread: ThreadId; reply?: AskResult; turn?: string }> | No {
  let p = project(projectId);
  const ws = p?.workspaces[wsId];
  if (!p || !ws || !text.trim()) return GONE;
  const at = now();
  let thread = mainThread(p, ws, me());
  if (!thread) {
    const res = newThread(p, wsId, { agent: 'claude-code', startedBy: me(), at, status: 'idle' });
    p = res.project;
    thread = res.thread;
  }
  p = A.postMessage(p, thread.id, { id: `m-${at}-u`, at, kind: 'user', by: me(), text: text.trim(), ...(context?.length ? { context } : {}) });
  thread = p.threads[thread.id]!;
  if (thread.script[0]?.when === 'message' && thread.status !== 'working') {
    put(projectId, { ...p, threads: { ...p.threads, [thread.id]: A.triggerTurn(thread, 'message') } });
    return { ok: true, thread: thread.id };
  }
  if (thread.status === 'stopped' && thread.script.length && /^(continue|go on|resume|carry on)\b/i.test(text.trim())) {
    put(projectId, continueThread(p, thread.id));
    return { ok: true, thread: thread.id };
  }
  put(projectId, p);
  const threadId = thread.id;
  const node = context?.find((c) => c.startsWith('node:'))?.slice(5);
  const route = context?.find((c) => c.startsWith('route:'))?.slice(6);
  const it = understand(projectId, wsId, text, { ...(node ? { node } : {}), ...(route ? { route } : {}) });
  let reply: AskResult;
  if (it.kind === 'edit') {
    const cur = project(projectId)!;
    const can = editable(cur, cur.workspaces[wsId]!, me());
    const by: Author = { kind: 'agent', agent: thread.agent };
    const built = can.ok && it.inputs.length ? chatTurn(cur, cur.workspaces[wsId]!, it, by, at) : undefined;
    if (!it.inputs.length) reply = { answer: it.none ?? 'There is nothing to change.' };
    else if (!can.ok) reply = { answer: whyNotEditable(cur, can), editable: can, carry: it.inputs };
    else if (!built) reply = { answer: 'It is already like that on this branch, so nothing changed.', changes: 0 };
    else {
      let next = queueTurn(cur, threadId, built.turn);
      if (store.getState().demo.agentSpeed === 'fast') next = playToEnd(next, threadId, at);
      put(projectId, next);
      return { ok: true, thread: threadId, turn: built.turn.id, reply: { answer: built.turn.done ?? '', did: built.changes.map((c) => c.title), changes: built.changes.length, ...(it.goto ? { goto: it.goto } : {}) } };
    }
  } else reply = it.kind === 'act' ? it.run() : it.result;
  update(projectId, (cur) => A.postMessage(cur, threadId, { id: `m-${at}-r`, at: now(), kind: 'agent', text: reply.answer }));
  return { ok: true, thread: threadId, reply };
}
/** Answers the agent's open question with one of its options (id or label). */
export function answerQuestion(projectId: ProjectId, wsId: WorkspaceId, messageId: string, optionIdOrText: string): Ok | No {
  const p = project(projectId);
  const ws = p?.workspaces[wsId];
  const thread = p && ws ? mainThread(p, ws, me()) : undefined;
  if (!p || !thread) return GONE;
  const res = answerThread(p, thread.id, messageId, optionIdOrText, me(), now());
  put(projectId, res.project);
  return res.ok ? { ok: true } : no('not-an-option', 'The agent can go on with one of the options it offered.');
}
export function stopAgent(projectId: ProjectId, wsId: WorkspaceId): boolean {
  return update(projectId, (p, who, at) => {
    const ws = p.workspaces[wsId];
    const thread = ws ? mainThread(p, ws, who) : undefined;
    return thread ? stopThread(p, thread.id, at) : p;
  });
}
/** Plays a thread's script until it waits for someone. For tests and "skip ahead". */
export function playAhead(projectId: ProjectId, wsId: WorkspaceId): boolean {
  return update(projectId, (p, who, at) => {
    const ws = p.workspaces[wsId];
    const thread = ws ? mainThread(p, ws, who) : undefined;
    return thread ? playToEnd(p, thread.id, at) : p;
  });
}

// ───────────────────────────── tests ─────────────────────────────

/**
 * Runs tests on what the workspace shows. The run starts as `running` and the clock fills in the
 * results plan by plan; with the demo speed on `fast` it is finished at once.
 */
export function runTests(projectId: ProjectId, wsId: WorkspaceId, opts: Partial<Pick<RunInput, 'plans' | 'viewports' | 'target'>> = {}): RunId | undefined {
  const p = project(projectId);
  if (!p?.workspaces[wsId]) return undefined;
  const at = now();
  const started = A.startRun(p, wsId, { ...opts, by: mine(), at });
  if (!started.run) return undefined;
  put(projectId, store.getState().demo.agentSpeed === 'fast' ? A.advanceRun(started.project, started.run.id, at, Number.POSITIVE_INFINITY) : started.project);
  return started.run.id;
}
/** Drafts one test per acceptance criterion that has none. They arrive as unsaved changes. */
export function draftTests(projectId: ProjectId, wsId: WorkspaceId): Ok<{ added: TestPlanId[] }> | { ok: false; editable: Editable } {
  const p = project(projectId);
  const inputs = p ? A.draftTestsFromCriteria(p, wsId) : [];
  if (!inputs.length) return { ok: true, added: [] };
  const res = change(projectId, wsId, inputs);
  return res.ok ? { ok: true, added: inputs.map((i) => String(i.path[1])) } : res;
}
/** Accepts a drafted test: it stops being a draft and runs with the others. */
export const acceptDraft = (projectId: ProjectId, wsId: WorkspaceId, planId: TestPlanId): ChangeResult => change(projectId, wsId, { path: ['tests', planId, 'draft'], value: undefined, title: `Accept the drafted test ${planId}` });

// ───────────────────────────── Boards ─────────────────────────────

export const moveTicket = (projectId: ProjectId, key: TicketKey, column: string): boolean => update(projectId, (p, _who, at) => A.moveTicket(p, key, column, mine(), at));
export const addTicketComment = (projectId: ProjectId, key: TicketKey, text: string): boolean => update(projectId, (p, _who, at) => A.addTicketComment(p, key, mine(), text, at));
export const setAssignees = (projectId: ProjectId, key: TicketKey, assignees: PersonId[]): boolean => update(projectId, (p, _who, at) => A.setAssignees(p, key, assignees, mine(), at));
export const setPriority = (projectId: ProjectId, key: TicketKey, priority: Priority): boolean => update(projectId, (p, _who, at) => A.setPriority(p, key, priority, mine(), at));
export function createTicket(projectId: ProjectId, input: Omit<TicketInput, 'reporter' | 'at'> & { reporter?: PersonId }): Ok<{ key: TicketKey }> | No {
  const p = project(projectId);
  if (!p) return GONE;
  const res = A.createTicket(p, { ...input, reporter: input.reporter ?? me(), at: now() });
  if (!res.ticket) return no('no-board', 'Connect Povio Boards first.');
  put(projectId, res.project);
  return { ok: true, key: res.ticket.key };
}

const TICKET_FIELDS = ['title', 'summary', 'brief', 'milestone', 'type', 'design'] as const;
const FIELD_WORDS: Record<(typeof TICKET_FIELDS)[number], string> = { title: 'title', summary: 'summary', brief: 'brief', milestone: 'milestone', type: 'type', design: 'design review' };
/**
 * Edits a card: its title, summary, brief, milestone (undefined removes it), type or design review.
 * False when the ticket does not exist or nothing changes. A new title also renames the ticket's workspace.
 */
export function updateTicket(projectId: ProjectId, key: TicketKey, patch: Partial<Pick<Ticket, 'title' | 'summary' | 'brief' | 'milestone' | 'type' | 'design'>>): boolean {
  const p = project(projectId);
  const t = p?.tickets[key];
  if (!p || !t) return false;
  const changed = TICKET_FIELDS.filter((f) => f in patch && !deepEqual(patch[f], t[f]) && !(f !== 'milestone' && patch[f] === undefined));
  if (!changed.length) return false;
  const next: Ticket = { ...t };
  for (const f of changed) {
    if (patch[f] === undefined) delete next[f as 'milestone'];
    else (next as unknown as Record<string, unknown>)[f] = patch[f];
  }
  const at = now();
  let out: Project = { ...p, tickets: { ...p.tickets, [key]: next } };
  const ws = workspaceOfTicket(out, key);
  if (ws && changed.includes('title')) out = A.patchWs(out, ws.id, { title: next.title });
  put(projectId, A.addActivity(out, { at, by: mine(), kind: 'board', text: `Edited ${key}: ${changed.map((f) => FIELD_WORDS[f]).join(', ')}`, ticket: key }));
  return true;
}

// ───────────────────────────── canvas comments, who changed what ─────────────────────────────

function comments(projectId: ProjectId, wsId: WorkspaceId, fn: (list: CanvasComment[], at: Time) => CanvasComment[] | undefined, say?: (p: Project) => string | undefined): boolean {
  const p = project(projectId);
  const ws = p?.workspaces[wsId];
  if (!p || !ws) return false;
  const at = now();
  const list = fn(ws.comments ?? [], at);
  if (!list) return false;
  const next = A.patchWs(p, wsId, { comments: list });
  const text = say?.(p);
  put(projectId, text ? A.addActivity(next, { at, by: mine(), kind: 'comment', text, ticket: ws.ticket, workspace: wsId }) : next);
  return true;
}
const whereOf = (p: Project, wsId: WorkspaceId): string => {
  const ws = p.workspaces[wsId]!;
  const pr = ws.pr !== undefined && p.prs[ws.pr]?.state === 'open' ? ` (#${ws.pr})` : '';
  return `${ws.kind === 'base' ? p.baseBranch : (ws.ticket ?? ws.title)}${pr}`;
};
/**
 * A comment pinned on the canvas of a workspace: to a screen (and a state, a size, an element) at a spot
 * in the frame. Allowed on any workspace you can see, a teammate's included: commenting is not editing.
 * Returns the comment's id ('' when the workspace does not exist or the text is empty).
 */
export function addComment(projectId: ProjectId, wsId: WorkspaceId, input: Omit<CanvasComment, 'id' | 'by' | 'at'>): string {
  const text = input.text.trim();
  if (!text) return '';
  let id = '';
  const done = comments(projectId, wsId, (list, at) => {
    id = `cc-${at.toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
    return [...list, { ...input, text, id, by: me(), at }];
  }, (p) => `Commented on ${whereOf(p, wsId)}: ${text}`);
  return done ? id : '';
}
export const replyComment = (projectId: ProjectId, wsId: WorkspaceId, id: string, text: string): boolean =>
  comments(projectId, wsId, (list, at) => (text.trim() && list.some((c) => c.id === id) ? list.map((c) => (c.id === id ? { ...c, replies: [...(c.replies ?? []), { by: me(), at, text: text.trim() }] } : c)) : undefined), (p) => `Replied to a comment on ${whereOf(p, wsId)}: ${text.trim()}`);
export const resolveComment = (projectId: ProjectId, wsId: WorkspaceId, id: string, resolved: boolean): boolean =>
  comments(projectId, wsId, (list) => (list.some((c) => c.id === id && !!c.resolved !== resolved) ? list.map((c) => (c.id === id ? { ...c, resolved } : c)) : undefined), (p) => `${resolved ? 'Resolved' : 'Reopened'} a comment on ${whereOf(p, wsId)}`);
export const deleteComment = (projectId: ProjectId, wsId: WorkspaceId, id: string): boolean =>
  comments(projectId, wsId, (list) => (list.some((c) => c.id === id) ? list.filter((c) => c.id !== id) : undefined));

export interface WhoChanged {
  /** The commit that last changed it. For an unsaved change: a stand-in with id `unsaved` holding the unsaved changes that touch it. */
  commit: Commit;
  /** Who made it, as a name: "Maya Kovac", "Claude Code", "CI". */
  author: string;
  /** True when the newest change is not saved yet (then `commit` is the stand-in). */
  unsaved?: boolean;
}
/**
 * Who last changed the value at `path` in a workspace: its unsaved changes first, then the newest commit
 * on its branch (as GitHub has it when you have not checked it out), back through main's history.
 * undefined when nothing has changed it since the first commit.
 */
export function whoChanged(projectId: ProjectId, wsId: WorkspaceId, path: Path): WhoChanged | undefined {
  const p = project(projectId);
  const ws = p?.workspaces[wsId];
  const b = p && ws ? branchOf(p, ws) : undefined;
  if (!p || !ws || !b) return undefined;
  const local = runsFor(ws, me()) === 'local';
  const head = local ? b.head : (b.remoteHead ?? b.head);
  const mineNow = local ? ws.working.filter((c) => pathsOverlap(c.path, path)) : [];
  if (mineNow.length) {
    const last = mineNow[mineNow.length - 1]!;
    return { commit: { id: 'unsaved', parent: head, message: A.draftMessage(mineNow), author: last.by, at: last.at, changes: mineNow }, author: A.authorName(p, last.by), unsaved: true };
  }
  const commit = lastChangeOf(p, head, path);
  return commit ? { commit, author: A.authorName(p, commit.author) } : undefined;
}

/** Studio's own colour theme: stored in the persisted view-state bag under `theme` (`useUi('theme', 'system')`). */
export const setTheme = (theme: Theme): void => setStoreTheme(theme);

// ───────────────────────────── backend ─────────────────────────────

/** Applies the pending migrations of one environment. Returns how many were applied. */
export function applyMigrations(projectId: ProjectId, envId: EnvId): Ok<{ applied: number }> | No {
  const p = project(projectId);
  const env = p?.envs[envId];
  if (!p || !env) return GONE;
  if (!env.writable) return no('read-only', `${env.name} is migrated by a deploy, not from here.`);
  const pending = B.pendingMigrations(p, envId, me());
  if (!pending.length) return { ok: true, applied: 0 };
  const at = now();
  put(projectId, A.addActivity(B.applyMigrations(p, envId, me(), at), { at, by: mine(), kind: 'deploy', text: `Applied ${pending.length} ${pending.length === 1 ? 'migration' : 'migrations'} to ${env.name}: ${pending.map((m) => m.title).join(', ')}`, workspace: env.workspace }));
  return { ok: true, applied: pending.length };
}
function rows(projectId: ProjectId, fn: (p: Project) => B.RowResult): Ok | No {
  const p = project(projectId);
  if (!p) return GONE;
  const res = fn(p);
  if (!res.ok) return no('refused', res.error);
  put(projectId, res.project);
  return { ok: true };
}
export const setRow = (projectId: ProjectId, envId: EnvId, table: string, pk: Json, patch: Row): Ok | No => rows(projectId, (p) => B.setRow(p, envId, table, pk, patch));
export const addRow = (projectId: ProjectId, envId: EnvId, table: string, row: Row): Ok | No => rows(projectId, (p) => B.addRow(p, envId, table, row, now()));
export const deleteRow = (projectId: ProjectId, envId: EnvId, table: string, pk: Json): Ok | No => rows(projectId, (p) => B.deleteRow(p, envId, table, pk));
/**
 * "Load sample data": fills an environment's database (a preview's, usually) with the fixture rows, fitted
 * to its schema. Rows that are there are kept. Refused on staging and production. `added` is how many rows came.
 */
export function loadSampleData(projectId: ProjectId, envId: EnvId): Ok<{ added: number }> | No {
  const p = project(projectId);
  const env = p?.envs[envId];
  if (!p || !env) return GONE;
  if (!env.writable) return no('read-only', `${env.name} is read-only: its data cannot be changed from Studio.`);
  const at = now();
  const res = B.loadSampleData(p, envId, at);
  if (!res.ok) return no('refused', res.error);
  const count = (x: Project) => Object.values(x.envs[envId]?.rows ?? {}).reduce((n, r) => n + (r?.length ?? 0), 0);
  const added = count(res.project) - count(p);
  if (added) put(projectId, A.addActivity(res.project, { at, by: mine(), kind: 'deploy', text: `Loaded sample data into ${env.name}`, workspace: env.workspace }));
  return { ok: true, added };
}
/** "Try it": asks the environment's backend and writes the call to its log. */
export function tryApi(projectId: ProjectId, envId: EnvId, apiId: ApiId, req: ApiRequest = {}): ApiAnswer {
  const p = project(projectId);
  if (!p) return { status: 503, body: { error: 'This project is not open' }, ms: 0 };
  const res = A.callApi(p, envId, apiId, req, now(), me());
  put(projectId, res.project);
  return res.answer;
}
/**
 * Files a log entry under a ticket: sets `ticket` on that entry and on the other entries of the same
 * endpoint and status in that environment. False when the environment, the entry or the ticket is not
 * there, or when they are all filed under it already.
 */
export function linkLogToTicket(projectId: ProjectId, envId: EnvId, logId: string, ticketKey: TicketKey): boolean {
  const p = project(projectId);
  const env = p?.envs[envId];
  if (!p || !env || !p.tickets[ticketKey]) return false;
  const next = B.linkLogToTicket(p, envId, logId, ticketKey);
  if (next === p) return false;
  const at = now();
  const count = next.envs[envId]!.logs.filter((l, i) => l.ticket === ticketKey && env.logs[i]?.ticket !== ticketKey).length;
  put(projectId, A.addActivity(next, { at, by: mine(), kind: 'board', text: `Linked ${count} log ${count === 1 ? 'entry' : 'entries'} of ${env.name} to ${ticketKey}`, ticket: ticketKey, workspace: env.workspace }));
  return true;
}
/**
 * Files a new ticket from a log entry and links the entry (and the others of the same endpoint and status)
 * to it: type `error`, high priority, reported by you, nobody assigned, so it waits for triage. Title like
 * "Server error on GET /api/plans in pr-128"; the brief says what failed, where, and the error message.
 * Refused with `filed` when the entry already has a ticket, and with `no-board` without Povio Boards.
 */
export function createTicketFromLog(projectId: ProjectId, envId: EnvId, logId: string): Ok<{ key: TicketKey }> | No {
  const p = project(projectId);
  if (!p) return GONE;
  const res = A.ticketFromLog(p, envId, logId, me(), now());
  if (!res.ok) return no(res.reason, res.text);
  put(projectId, res.project);
  return { ok: true, key: res.ticket.key };
}
/** Creates the preview of a workspace's pull request. */
export function createPreview(projectId: ProjectId, wsId: WorkspaceId): Ok<{ env: EnvId }> | No {
  const p = project(projectId);
  const pr = p?.workspaces[wsId]?.pr;
  if (!p || pr === undefined || p.prs[pr]?.state !== 'open') return no('not-shared', 'A preview belongs to a pull request. Share the work first.');
  const next = B.createPreviewEnv(p, pr, now());
  put(projectId, next);
  return next.envs[`preview:${pr}`] ? { ok: true, env: `preview:${pr}` } : no('not-linked', 'Robodev is not linked to this project.');
}
export function deletePreview(projectId: ProjectId, wsId: WorkspaceId): boolean {
  return update(projectId, (p) => {
    const pr = p.workspaces[wsId]?.pr;
    return pr === undefined ? p : B.removeEnv(p, p.prs[pr]?.preview ?? `preview:${pr}`);
  });
}
/** Deploys: staging gets main's head, production gets what staging runs, a preview its branch's pushed head. */
export function deploy(projectId: ProjectId, envId: EnvId): Ok<{ commit: CommitId }> | No {
  const p = project(projectId);
  const env = p?.envs[envId];
  if (!p || !env) return GONE;
  const b = p.branches[env.branch];
  const commit = env.kind === 'staging' ? base(p).head : env.kind === 'production' ? (p.envs.staging?.commit ?? base(p).head) : (b?.remoteHead ?? b?.head ?? env.commit);
  if (commit === env.commit) return no('up-to-date', `${env.name} already runs ${commit}.`);
  const at = now();
  put(projectId, A.addActivity(B.deployEnv(p, envId, commit, mine(), at), { at, by: mine(), kind: 'deploy', text: `Deployed ${commit} to ${env.name}`, workspace: env.workspace }));
  return { ok: true, commit };
}
export function addBackup(projectId: ProjectId, envId: EnvId): Ok<{ id: string }> | No {
  const p = project(projectId);
  const env = p?.envs[envId];
  if (!p || !env) return GONE;
  const at = now();
  const count = Object.values(env.rows).reduce((n, r) => n + (r?.length ?? 0), 0);
  const backup = { id: `bk-${at.toString(36)}`, env: envId, at, kind: 'manual' as const, sizeMb: Math.max(1, Math.round(count / 12)) };
  put(projectId, A.addActivity({ ...p, backend: { ...p.backend, backups: [backup, ...p.backend.backups] } }, { at, by: mine(), kind: 'deploy', text: `Backed up ${env.name}` }));
  return { ok: true, id: backup.id };
}
/** Restores a backup. The demo keeps no copies of rows, so this only writes the restore to the environment's log. */
export function restoreBackup(projectId: ProjectId, backupId: string): Ok | No {
  const p = project(projectId);
  const backup = p?.backend.backups.find((b) => b.id === backupId);
  const env = backup ? p?.envs[backup.env] : undefined;
  if (!p || !backup || !env) return GONE;
  const at = now();
  const entry = { id: `${env.id}#restore-${at}`, at, level: 'warn' as const, message: `Restored the backup of ${new Date(backup.at).toISOString().slice(0, 16).replace('T', ' ')}` };
  put(projectId, A.addActivity({ ...p, envs: { ...p.envs, [env.id]: { ...env, logs: [...env.logs, entry] } } }, { at, by: mine(), kind: 'deploy', text: `Restored a backup of ${env.name}` }));
  return { ok: true };
}

// ───────────────────────────── teammates (the one-seat demo) ─────────────────────────────

const MAYA = 'u-maya';
const ANA = 'u-ana';
const TIGHTEN = 'Tighten the invite form';
const ANA_NOTE = 'Show the saving in the toggle label too';
/** What teammates (and CI) can be made to do from the demo menu. `who` is a person of the project, or 'ci'. */
export const TEAMMATE_ACTIONS: { id: string; label: string; who: PersonId }[] = [
  { id: 'maya-pushes-151', label: 'Maya pushes a commit to ACME-151', who: MAYA },
  { id: 'maya-signs-off-149', label: 'Maya signs off ACME-149', who: MAYA },
  { id: 'ana-reviews-142', label: 'Ana requests a change on ACME-142', who: ANA },
  { id: 'ci-finishes', label: 'CI finishes the running checks', who: 'ci' },
];
const pendingPrs = (p: Project): number[] => Object.values(p.prs).filter((pr) => pr.state === 'open' && pr.checks.some((c) => c.status === 'pending')).map((pr) => pr.number);
const openPrOf = (p: Project, wsId: WorkspaceId) => {
  const ws = p.workspaces[wsId];
  const pr = ws && isLive(ws) && ws.pr !== undefined ? p.prs[ws.pr] : undefined;
  return pr?.state === 'open' ? pr : undefined;
};
/** Why a teammate action cannot happen right now, in plain words. undefined = it can. */
function teammateBlocked(p: Project, id: string): string | undefined {
  switch (id) {
    case 'maya-pushes-151': {
      const ws = p.workspaces['acme-151'];
      const b = ws ? p.branches[ws.branch] : undefined;
      if (!ws || !b || ws.status !== 'active') return 'ACME-151 has no active workspace.';
      const hers = (c: Commit) => c.message === TIGHTEN && c.author.kind === 'person' && c.author.id === MAYA;
      if ([...chain(p, b.head, b.forkPoint), ...chain(p, b.remoteHead, b.forkPoint)].some(hers)) return 'Maya has pushed that commit already.';
      return undefined;
    }
    case 'maya-signs-off-149': {
      const ws = p.workspaces['acme-149'];
      if (!ws || !isLive(ws)) return 'ACME-149 is not open any more.';
      if (!openPrOf(p, 'acme-149')) return 'ACME-149 has no open pull request.';
      if (ws.working.length) return 'You have unsaved changes on her branch. Save or discard them first.';
      return A.signOffWarnings(p, 'acme-149', MAYA).find((w) => w.blocking)?.text;
    }
    case 'ana-reviews-142': {
      const pr = openPrOf(p, 'acme-142');
      if (!pr) return 'ACME-142 has no open pull request.';
      if (pr.reviews.some((r) => r.by === ANA && r.state === 'changes-requested' && r.note === ANA_NOTE)) return 'Ana has asked for that change already.';
      return undefined;
    }
    case 'ci-finishes':
      return pendingPrs(p).length ? undefined : 'No checks are running.';
    default:
      return 'There is no such teammate action.';
  }
}
/** The teammate actions with whether each can happen now, and why not. */
export function teammateActionsFor(projectId: ProjectId): { id: string; label: string; who: PersonId; available: boolean; why?: string }[] {
  const p = project(projectId);
  return TEAMMATE_ACTIONS.map((a) => {
    const why = !p ? 'This project is not open.' : p.id !== 'acme-web' ? 'Teammates only act in the Acme web demo.' : teammateBlocked(p, a.id);
    return { ...a, available: !why, ...(why ? { why } : {}) };
  });
}
/**
 * Makes a teammate (or CI) do something, as it would reach you through GitHub and Boards. Each adds
 * activity by that person.
 * - `maya-pushes-151`: Maya pushes "Tighten the invite form" to ACME-151's branch; it is 1 incoming until you Pull.
 * - `maya-signs-off-149`: Maya squash-merges her pull request #131; the card goes to Done, the others are 1 behind.
 * - `ana-reviews-142`: Ana comments on the card and requests a change on pull request #128.
 * - `ci-finishes`: every pending check gets its outcome now.
 */
export function teammate(projectId: ProjectId, id: string): Ok | No {
  const p = project(projectId);
  if (!p) return GONE;
  const why = p.id !== 'acme-web' ? 'Teammates only act in the Acme web demo.' : teammateBlocked(p, id);
  if (why) return no(TEAMMATE_ACTIONS.some((a) => a.id === id) ? 'unavailable' : 'unknown', why);
  const at = now();
  switch (id) {
    case 'maya-pushes-151': {
      const ws = p.workspaces['acme-151']!;
      // The invite card's gap is the code's 16 until a branch sets it.
      put(projectId, A.pushedByTeammate(p, ws.id, me(), [{ path: ['nodes', 'team.invite', 'gap'], value: 12, title: 'Invite form gap 16 → 12' }], { message: TIGHTEN, author: A.person(MAYA), at }));
      return { ok: true };
    }
    case 'maya-signs-off-149': {
      const res = A.signOff(p, 'acme-149', MAYA, at);
      if (!res.ok) return no('unavailable', res.text);
      put(projectId, ciDone(res.project, res.ci, at));
      if (store.getState().lastWorkspace[projectId] === 'acme-149') setLastWorkspace(projectId, 'main');
      return { ok: true };
    }
    case 'ana-reviews-142': {
      let next = A.addTicketComment(p, 'ACME-142', A.person(ANA), `${ANA_NOTE}: "Yearly, save 20%". Then it is good to go.`, at);
      next = A.reviewPr(next, 'acme-142', ANA, 'changes-requested', ANA_NOTE, at);
      put(projectId, next);
      return { ok: true };
    }
    default: {
      let next = p;
      for (const n of pendingPrs(p)) {
        const before = next.activity[0];
        next = A.finishChecks(next, n, at);
        const pr = next.prs[n]!;
        const failing = pr.checks.filter((c) => c.status === 'fail').length;
        const ws = Object.values(next.workspaces).find((w) => w.pr === n);
        // settleChecks only reports when E2E changed its mind; a finished run is always worth a line.
        if (next.activity[0] === before) next = A.addActivity(next, { at, by: A.CI, kind: 'pr', text: `Checks finished on #${n}: ${failing ? `${failing} of ${pr.checks.length} ${failing === 1 ? 'fails' : 'fail'}` : `all ${pr.checks.length} pass`}`, ticket: ws?.ticket, workspace: ws?.id });
      }
      put(projectId, next);
      return { ok: true };
    }
  }
}

// ───────────────────────────── demo ─────────────────────────────

export function setAgentSpeed(agentSpeed: 'live' | 'fast' | 'paused'): void {
  store.setState({ demo: { ...store.getState().demo, agentSpeed } });
}
export const resetDemo = (): void => resetStore();
