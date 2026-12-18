/**
 * Workspaces: starting work, how a workspace runs for you, what it needs from you,
 * and the Context every mode reads.
 */
import { base, baseOf, behindCommits, branchCommits, branchOf, conflictsWithBase, incomingCommits, isBase, nowSpec, specAt, unpushedCommits, workspaceChanges, workspaceSpec } from './git';
import { planOf } from './plan';
import type { AgentKind, BranchName, Change, CommitId, Context, Editable, PersonId, Project, PullRequest, TestRun, Thread, Ticket, TicketKey, Time, VariantTarget, Waiting, Workspace, WorkspaceId, WorkspaceKind, WorkspaceRuns, WorkspaceSummary } from './types';

export const slug = (s: string): string => s.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '');
const shortSlug = (s: string, words = 3): string => slug(s).split('-').filter((w) => !['a', 'an', 'the', 'on', 'of', 'to', 'for', 'in', 'at', 'and', 'with', 'when', 'while', 'is', 'are'].includes(w)).slice(0, words).join('-');

/** studio/acme-151-bulk-invites · studio/pricing-polish · robodev/acme-163 · variant/dense-cards */
export function branchNameFor(input: { kind: WorkspaceKind; title: string; ticket?: TicketKey; cloud?: boolean }): BranchName {
  if (input.cloud && input.ticket) return `robodev/${input.ticket.toLowerCase()}`;
  if (input.kind === 'variant') return `variant/${shortSlug(input.title, 6) || 'variant'}`;
  if (input.ticket) return `studio/${input.ticket.toLowerCase()}-${shortSlug(input.title)}`;
  return `studio/${shortSlug(input.title, 4) || 'scratch'}`;
}

export const baseWorkspace = (p: Project): Workspace => Object.values(p.workspaces).find((w) => w.kind === 'base')!;
export const isLive = (w: Workspace): boolean => w.status === 'active' || w.status === 'parked';
/** The workspace of a ticket, if work on it has started and is not finished. */
export const workspaceOfTicket = (p: Project, key: TicketKey): Workspace | undefined => Object.values(p.workspaces).find((w) => w.ticket === key && w.kind === 'ticket' && isLive(w));
export const variantsOf = (p: Project, id: WorkspaceId): Workspace[] => Object.values(p.workspaces).filter((w) => w.parent === id && w.kind === 'variant' && w.status !== 'discarded');

/** How a workspace runs for the person looking at it. */
export function runsFor(ws: Workspace, me: PersonId): WorkspaceRuns {
  if (ws.kind === 'base' || ws.checkedOutBy.includes(me)) return 'local';
  return ws.cloud ? 'cloud' : 'preview';
}

/** Threads you can see: your own local ones, and every cloud one. */
export function visibleThreads(p: Project, ws: Workspace, me: PersonId): Thread[] {
  return ws.threads.map((id) => p.threads[id]!).filter((t) => t && (t.agent === 'robodev' || t.startedBy === me));
}
export const mainThread = (p: Project, ws: Workspace, me: PersonId): Thread | undefined => visibleThreads(p, ws, me).at(-1);

// ───────────────────────────── starting, parking ─────────────────────────────

export interface StartInput {
  kind: Exclude<WorkspaceKind, 'base'>;
  title: string;
  owner: PersonId;
  at: Time;
  ticket?: TicketKey;
  /** For a variant: the workspace it tries an alternative of. */
  parent?: WorkspaceId;
  /** For a variant: what it varies on the parent's canvas. */
  varies?: VariantTarget;
  /** A Robodev agent does the work in the cloud; nobody checks it out. */
  cloud?: boolean;
  id?: WorkspaceId;
}
/**
 * Start work: a new branch from base (or from the parent for a variant), a worktree and a dev server.
 * For a ticket: records the branch on the card and moves it to the first In Progress column.
 * The caller creates the local environment and the first thread.
 */
export function startWorkspace(p: Project, input: StartInput): { project: Project; workspace: Workspace } {
  const parent = input.parent ? p.workspaces[input.parent] : undefined;
  const from = parent ? branchOf(p, parent) : base(p);
  let branch = branchNameFor(input);
  for (let n = 2; p.branches[branch]; n++) branch = `${branchNameFor(input)}-${n}`;
  const id = input.id ?? (input.ticket && input.kind === 'ticket' ? input.ticket.toLowerCase() : slug(branch.split('/').pop()!));
  const cloud = !!input.cloud;
  const repo = p.repo.split('/').pop()!;
  const workspace: Workspace = {
    id,
    kind: input.kind,
    title: input.title,
    ticket: input.ticket,
    parent: input.parent,
    ...(input.varies ? { varies: input.varies } : {}),
    branch,
    owner: input.owner,
    cloud,
    checkedOutBy: cloud ? [] : [input.owner],
    status: 'active',
    worktree: cloud ? undefined : `../${repo}.worktrees/${slug(branch.split('/').pop()!)}`,
    devPort: cloud ? undefined : p.next.port,
    working: [],
    redo: [],
    threads: [],
    comments: [],
    createdAt: input.at,
  };
  let project: Project = {
    ...p,
    // A cloud branch lives on GitHub from the start.
    branches: { ...p.branches, [branch]: { name: branch, base: parent ? parent.branch : undefined, head: from.head, forkPoint: from.head, remoteHead: cloud ? from.head : null } },
    workspaces: { ...p.workspaces, [id]: workspace },
    next: cloud ? p.next : { ...p.next, port: p.next.port + 1 },
  };
  const ticket = input.ticket ? p.tickets[input.ticket] : undefined;
  if (ticket && input.kind === 'ticket') {
    const col = p.board?.columns.find((c) => c.id === ticket.column);
    const progress = p.board?.columns.find((c) => c.statusGroup === 'in_progress');
    project = { ...project, tickets: { ...project.tickets, [ticket.key]: { ...ticket, branch, column: col?.statusGroup === 'todo' && progress ? progress.id : ticket.column } } };
  }
  return { project, workspace };
}

const patchWs = (p: Project, id: WorkspaceId, patch: Partial<Workspace>): Project => ({ ...p, workspaces: { ...p.workspaces, [id]: { ...p.workspaces[id]!, ...patch } } });

/** Open locally: a worktree of a teammate's or a cloud agent's branch on your machine. */
export function openLocally(p: Project, id: WorkspaceId, me: PersonId): Project {
  const ws = p.workspaces[id]!;
  if (ws.checkedOutBy.includes(me)) return p;
  const repo = p.repo.split('/').pop()!;
  return { ...patchWs(p, id, { checkedOutBy: [...ws.checkedOutBy, me], worktree: `../${repo}.worktrees/${slug(ws.branch.split('/').pop()!)}`, devPort: p.next.port }), next: { ...p.next, port: p.next.port + 1 } };
}
/** Park: keep the branch, free the worktree and the dev server. */
export const park = (p: Project, id: WorkspaceId): Project => patchWs(p, id, { status: 'parked', devPort: undefined });
export function resume(p: Project, id: WorkspaceId): Project {
  return { ...patchWs(p, id, { status: 'active', devPort: p.next.port }), next: { ...p.next, port: p.next.port + 1 } };
}
/** After a merge or a discard: the worktree, dev server and unsaved changes are gone. The branch record stays for history. */
export const closeWorkspace = (p: Project, id: WorkspaceId, status: 'merged' | 'discarded'): Project => patchWs(p, id, { status, devPort: undefined, worktree: undefined, working: [], redo: [] });

// ───────────────────────────── context ─────────────────────────────

/** Can edits be made here, and if not, why and what to offer instead. */
export function editable(p: Project, ws: Workspace, me: PersonId, focus?: Ticket): Editable {
  if (ws.status === 'merged' || ws.status === 'discarded') return { ok: false, reason: ws.status, offer: 'none' };
  if (ws.kind === 'base') return focus && !workspaceOfTicket(p, focus.key) ? { ok: false, reason: 'not-started', offer: 'start-work' } : { ok: false, reason: 'base', offer: 'start-branch' };
  const runs = runsFor(ws, me);
  if (runs !== 'local') return { ok: false, reason: runs, offer: 'open-locally' };
  if (ws.status === 'parked') return { ok: false, reason: 'parked', offer: 'resume' };
  return { ok: true };
}

/**
 * Where you are. `wsId` comes from the address. `ticketKey` puts a ticket in focus whose work
 * has not started (the workspace is then base).
 */
export function resolveContext(p: Project, wsId: WorkspaceId | undefined, me: PersonId, ticketKey?: TicketKey): Context {
  const workspace = (wsId && p.workspaces[wsId]) || baseWorkspace(p);
  const ticket = workspace.ticket ? p.tickets[workspace.ticket] : ticketKey ? p.tickets[ticketKey] : undefined;
  const preview = runsFor(workspace, me) !== 'local';
  // Someone else's branch is shown as GitHub has it.
  const b = branchOf(p, workspace);
  const spec = preview && b?.remoteHead ? specAt(p, b.remoteHead) : workspaceSpec(p, workspace);
  return { project: p, workspace, ticket, spec, now: nowSpec(p, workspace), editable: editable(p, workspace, me, ticket) };
}

// ───────────────────────────── summaries ─────────────────────────────

const rollChecks = (pr: PullRequest): 'pass' | 'pending' | 'fail' => (pr.checks.some((c) => c.status === 'fail') ? 'fail' : pr.checks.some((c) => c.status === 'pending') ? 'pending' : 'pass');
const rollReview = (pr: PullRequest): 'none' | 'requested' | 'approved' | 'changes-requested' =>
  pr.reviews.some((r) => r.state === 'changes-requested') ? 'changes-requested' : pr.reviews.some((r) => r.state === 'requested') ? 'requested' : pr.reviews.some((r) => r.state === 'approved') ? 'approved' : 'none';

/**
 * Why a finished run no longer describes a workspace, or undefined while it still does. A run remembers what
 * it ran: the commit, and the ids of the unsaved changes on top of it (`dirtyIds`).
 * - moved:   the branch head is another commit than the one that ran
 * - unsaved: there are unsaved changes the run did not include (or one it included was edited again since)
 * - undone:  the run included unsaved changes that are not there any more (undone or discarded)
 * `head` and `working` are what the workspace shows to whoever is looking: the local head and the unsaved
 * changes for a checkout, the pushed head and none for a branch seen as GitHub has it.
 * A run whose unsaved changes were then saved, all of them and as they ran, describes that commit (`savedAs`).
 */
export function runStale(run: Pick<TestRun, 'commit' | 'dirtyIds' | 'startedAt' | 'savedAs'>, head: CommitId | undefined, working: readonly Pick<Change, 'id' | 'at'>[]): 'moved' | 'unsaved' | 'undone' | undefined {
  const saved = run.savedAs !== undefined && run.savedAs === head;
  if (run.commit !== head && !saved) return 'moved';
  const ran = new Set(saved ? [] : (run.dirtyIds ?? []));
  if (working.some((c) => !ran.has(c.id))) return 'unsaved';
  if (ran.size !== working.length) return 'undone';
  // An edit of the same value again keeps the change's id and moves its time.
  return working.some((c) => c.at > run.startedAt) ? 'unsaved' : undefined;
}

/** The commit whose app a run ran: the one it was made of when its unsaved changes were saved since, else its own. */
export const ranAt = (run: Pick<TestRun, 'commit' | 'savedAs'>): CommitId => run.savedAs ?? run.commit;

/** The latest finished test run on a workspace, as pass/fail counts per test plan. */
export function latestTests(p: Project, ws: Workspace): WorkspaceSummary['tests'] {
  const run = Object.values(p.runs).filter((r) => r.workspace === ws.id && r.status !== 'running').sort((a, b) => b.startedAt - a.startedAt)[0];
  if (!run) return undefined;
  const failed = new Set(run.results.filter((r) => r.status === 'fail').map((r) => r.plan));
  const all = new Set(run.results.map((r) => r.plan));
  return { pass: all.size - failed.size, fail: failed.size, stale: !!runStale(run, branchOf(p, ws)?.head, ws.working), run: run.id };
}

function waitingOn(p: Project, ws: Workspace, me: PersonId): Waiting | undefined {
  if (!isLive(ws) || ws.kind === 'base') return undefined;
  const thread = mainThread(p, ws, me);
  const ticket = ws.ticket ? p.tickets[ws.ticket] : undefined;
  const mine = ws.owner === me || !!ticket?.assignees.includes(me);
  if (thread?.status === 'question' && (mine || thread.agent === 'robodev')) {
    const q = [...thread.messages].reverse().find((m) => m.kind === 'question' && !m.answer);
    return { kind: 'answer', text: q && q.kind === 'question' ? q.text : 'The agent has a question' };
  }
  const b = branchOf(p, ws);
  const plan = planOf(specAt(p, runsFor(ws, me) === 'local' ? b.head : (b.remoteHead ?? b.head)), ws.ticket);
  if (thread?.status === 'plan-review' && (mine || thread.agent === 'robodev')) return { kind: 'approve-plan', text: 'Approve the change plan' };
  if (plan?.status === 'draft' && plan.items.length && plan.reviewers?.includes(me)) return { kind: 'approve-plan', text: 'Approve the change plan' };
  const pr = ws.pr ? p.prs[ws.pr] : undefined;
  if (pr?.state === 'open' && pr.reviews.some((r) => r.by === me && r.state === 'requested')) {
    const who = p.people.find((x) => x.id === pr.author)?.name.split(' ')[0] ?? 'a teammate';
    return { kind: 'review', text: `Review requested by ${who}` };
  }
  // Every branch of yours on this machine that conflicts with main: shared or not, with a ticket or without (a variant meets its parent, not main).
  if (mine && ws.kind !== 'variant' && runsFor(ws, me) === 'local' && conflictsWithBase(p, ws.id).length) return { kind: 'conflict', text: `Conflicts with ${p.baseBranch}` };
  if (pr?.state === 'open') {
    const busy = thread && ['working', 'question', 'plan-review'].includes(thread.status);
    if (mine && !busy && rollReview(pr) !== 'changes-requested') return { kind: 'sign-off', text: 'Sign off the work' };
  }
  return undefined;
}

/** What the switcher and Overview show for one workspace. */
export function summarize(p: Project, ws: Workspace, me: PersonId): WorkspaceSummary {
  const runs = runsFor(ws, me);
  const local = runs === 'local';
  const thread = mainThread(p, ws, me);
  const pr = ws.pr ? p.prs[ws.pr] : undefined;
  const b = branchOf(p, ws);
  const spec = b ? specAt(p, local ? b.head : (b.remoteHead ?? b.head)) : p.rootSpec;
  return {
    id: ws.id,
    kind: ws.kind,
    title: ws.title,
    ticket: ws.ticket,
    branch: ws.branch,
    runs,
    status: ws.status,
    owner: ws.owner,
    unsaved: local ? ws.working.length : 0,
    unpushed: local ? unpushedCommits(p, ws.branch).length : 0,
    ahead: branchCommits(p, ws.branch).length,
    // A finished workspace is not behind: its work is on base (or thrown away), and there is nothing left to update.
    behind: isLive(ws) ? behindCommits(p, ws.branch).length : 0,
    incoming: local ? incomingCommits(p, ws.branch).length : 0,
    agent: thread ? { kind: thread.agent, status: thread.status } : undefined,
    pr: pr ? { number: pr.number, state: pr.state, checks: rollChecks(pr), review: rollReview(pr) } : undefined,
    plan: planOf(spec, ws.ticket)?.status,
    tests: latestTests(p, ws),
    waiting: waitingOn(p, ws, me),
  };
}

/** Every workspace you can see: yours, cloud ones, and teammates' branches that are on GitHub. */
export function visibleWorkspaces(p: Project, me: PersonId): Workspace[] {
  return Object.values(p.workspaces).filter((w) => w.kind === 'base' || w.checkedOutBy.includes(me) || w.cloud || p.branches[w.branch]?.remoteHead != null);
}

/**
 * Every workspace you can see that is behind base: yours, teammates' and cloud agents', as the switcher marks them
 * and Overview's "Behind main" counts them (a summary's `behind`). Ordered by ticket key, then title.
 */
export function behindBase(p: Project, me: PersonId): Workspace[] {
  const label = (w: Workspace) => w.ticket ?? w.title;
  return visibleWorkspaces(p, me)
    .filter((w) => w.kind !== 'base' && isLive(w) && behindCommits(p, w.branch).length > 0)
    .sort((a, b) => label(a).localeCompare(label(b), 'en', { numeric: true }));
}

export interface WaitingItem {
  waiting: Waiting;
  ticket?: TicketKey;
  workspace?: WorkspaceId;
}
/** "Waiting for you", most urgent first. */
export function waitingList(p: Project, me: PersonId): WaitingItem[] {
  const order: Waiting['kind'][] = ['answer', 'approve-plan', 'sign-off', 'review', 'conflict', 'triage'];
  const out: WaitingItem[] = [];
  for (const ws of visibleWorkspaces(p, me)) {
    // A variant is decided on its parent's canvas (Keep, Park, Discard), not from this list.
    if (ws.kind === 'variant') continue;
    const waiting = waitingOn(p, ws, me);
    if (waiting) out.push({ waiting, ticket: ws.ticket, workspace: ws.id });
  }
  for (const t of Object.values(p.tickets)) {
    const col = p.board?.columns.find((c) => c.id === t.column);
    if (t.type === 'error' && !t.assignees.length && col?.statusGroup !== 'done' && !workspaceOfTicket(p, t.key)) out.push({ waiting: { kind: 'triage', text: 'Triage: no assignee' }, ticket: t.key });
  }
  return out.sort((a, b) => order.indexOf(a.waiting.kind) - order.indexOf(b.waiting.kind));
}

/** Other live workspaces that change the same files as this one. Shown before merges and in the switcher. */
export function overlaps(p: Project, id: WorkspaceId): { workspace: WorkspaceId; files: string[] }[] {
  const filesOf = (w: Workspace) => new Set(workspaceChanges(p, w).flatMap((c) => c.files.map((f) => f.file)));
  // A variant is its parent's concern: it lands there on Keep, so it neither warns nor is warned about.
  if (p.workspaces[id]!.kind === 'variant') return [];
  const mine = filesOf(p.workspaces[id]!);
  const out: { workspace: WorkspaceId; files: string[] }[] = [];
  for (const w of Object.values(p.workspaces)) {
    if (w.id === id || w.kind === 'base' || w.kind === 'variant' || !isLive(w) || isBase(p, w.branch)) continue;
    // Only siblings: workspaces that merge into the same branch.
    if (baseOf(p, w.branch).name !== baseOf(p, p.workspaces[id]!.branch).name) continue;
    const shared = [...filesOf(w)].filter((f) => mine.has(f) && !f.startsWith('.pyro-studio/'));
    if (shared.length) out.push({ workspace: w.id, files: shared });
  }
  return out;
}
