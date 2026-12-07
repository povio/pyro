/**
 * Git, as far as Studio needs it: commits, branches, save, push, pull, update from base, squash merge.
 * Pure functions over Project. Every function returns a new Project and never mutates.
 *
 * History is linear per branch. "Update from main" replays the branch's commits on top of base
 * (a rebase underneath); the UI never says so.
 */
import { applyChanges, deepEqual, getAt, netChanges, pathKey, pathsOverlap } from './spec';
import type { AppSpec, Author, Branch, BranchName, Change, Commit, CommitId, Conflict, Json, Path, Project, Time, Workspace, WorkspaceId } from './types';

export const newId = (prefix = 'id'): string => `${prefix}-${Math.random().toString(36).slice(2, 10)}`;

/** A short hash of a string, as 7 hex characters (cyrb53, low bits). */
function hash7(s: string): string {
  let h1 = 0xdeadbeef;
  let h2 = 0x41c6ce57;
  for (let i = 0; i < s.length; i++) {
    const ch = s.charCodeAt(i);
    h1 = Math.imul(h1 ^ ch, 2654435761);
    h2 = Math.imul(h2 ^ ch, 1597334677);
  }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507) ^ Math.imul(h2 ^ (h2 >>> 13), 3266489909);
  h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507) ^ Math.imul(h1 ^ (h1 >>> 13), 3266489909);
  return (4294967296 * (2097151 & h2) + (h1 >>> 0)).toString(16).padStart(14, '0').slice(-7);
}
/** Times are not part of what a commit is: an approval's `approvedAt` does not make the same work another commit. */
const timeless = (key: string, value: unknown): unknown => (/At$/.test(key) && typeof value === 'number' ? undefined : value);
const authorKey = (a: Author): string => (a.kind === 'person' ? a.id : a.kind === 'agent' ? a.agent : 'ci');
/**
 * A commit's id, from what the commit is: its parent, message, author and changes, never when it was made
 * and never chance. The same work in the same order gets the same id on every fresh demo, like main's
 * commits. Ids are unique in the project: a taken id is salted, so the order things happened in counts too.
 */
export function commitIdFor(p: Pick<Project, 'commits'>, c: Pick<Commit, 'parent' | 'message' | 'author' | 'changes'>): CommitId {
  const what = [c.parent ?? '', c.message, authorKey(c.author), ...c.changes.map((ch) => `${pathKey(ch.path)}=${JSON.stringify(ch.after, timeless) ?? ''}`)].join('\n');
  for (let salt = 0; ; salt++) {
    const id = hash7(salt ? `${what}\n#${salt}` : what);
    if (!p.commits[id]) return id;
  }
}
/** Makes the id of a commit about to be added to `p`. */
export type MakeCommitId = (p: Project, draft: Omit<Commit, 'id'>) => CommitId;

// ───────────────────────────── reading ─────────────────────────────

/** Commits after `until` up to and including `head`, oldest first. `until` null = from the first commit. */
export function chain(p: Project, head: CommitId | null, until: CommitId | null = null): Commit[] {
  const out: Commit[] = [];
  let cur = head;
  while (cur && cur !== until) {
    const c = p.commits[cur];
    if (!c) break;
    out.push(c);
    cur = c.parent;
  }
  return out.reverse();
}
export function isAncestor(p: Project, ancestor: CommitId | null, of: CommitId | null): boolean {
  if (ancestor === null) return true;
  let cur = of;
  while (cur) {
    if (cur === ancestor) return true;
    cur = p.commits[cur]?.parent ?? null;
  }
  return false;
}

/**
 * "Who changed this?": the newest commit reachable from `head` with a change that touches `path`
 * (the value itself, something inside it, or something it is inside).
 */
export function lastChangeOf(p: Project, head: CommitId | null, path: Path): Commit | undefined {
  let cur = head;
  while (cur) {
    const c: Commit | undefined = p.commits[cur];
    if (!c) return undefined;
    if (c.changes.some((ch) => pathsOverlap(ch.path, path))) return c;
    cur = c.parent;
  }
  return undefined;
}

// Commits are immutable objects, so the app at one can be cached for good. Keyed by the commit itself, not its id:
// ids come from content, and a fresh demo makes the same ids again (an approval made at another time is another object).
const specCache = new WeakMap<Commit, AppSpec>();
/** The app as it is at a commit. */
export function specAt(p: Project, commit: CommitId | null): AppSpec {
  if (!commit) return p.rootSpec;
  const c = p.commits[commit];
  if (!c) return p.rootSpec;
  const hit = specCache.get(c);
  if (hit) return hit;
  const spec = applyChanges(specAt(p, c.parent), c.changes);
  specCache.set(c, spec);
  return spec;
}

/** The project's base branch (main). */
export const base = (p: Project): Branch => p.branches[p.baseBranch]!;
/** The branch a branch was started from and merges back into: the project's base, or the parent for a variant. */
export const baseOf = (p: Project, branch: BranchName): Branch => p.branches[p.branches[branch]?.base ?? p.baseBranch] ?? base(p);
export const branchOf = (p: Project, ws: Workspace): Branch => p.branches[ws.branch]!;
export const isBase = (p: Project, branch: BranchName): boolean => branch === p.baseBranch;

/** Commits on the branch that base does not have, oldest first. Empty for base itself. */
export function branchCommits(p: Project, branch: BranchName): Commit[] {
  const b = p.branches[branch];
  if (!b || isBase(p, branch)) return [];
  return chain(p, b.head, b.forkPoint);
}
/** Commits base has gained since the branch last met it. */
export function behindCommits(p: Project, branch: BranchName): Commit[] {
  const b = p.branches[branch];
  if (!b || isBase(p, branch)) return [];
  return chain(p, baseOf(p, branch).head, b.forkPoint);
}
/** Commits a teammate pushed to this branch that are not here yet. */
export function incomingCommits(p: Project, branch: BranchName): Commit[] {
  const b = p.branches[branch];
  if (!b || !b.remoteHead || b.remoteHead === b.head || isAncestor(p, b.remoteHead, b.head)) return [];
  // Only what is on the remote and not local: walk back from the remote head to the common ancestor.
  const out: Commit[] = [];
  let cur: CommitId | null = b.remoteHead;
  while (cur && !isAncestor(p, cur, b.head)) {
    const c: Commit | undefined = p.commits[cur];
    if (!c) break;
    out.push(c);
    cur = c.parent;
  }
  return out.reverse();
}
/** Local commits GitHub does not have yet. */
export function unpushedCommits(p: Project, branch: BranchName): Commit[] {
  const b = p.branches[branch];
  if (!b) return [];
  if (!b.remoteHead) return isBase(p, branch) ? [] : chain(p, b.head, b.forkPoint);
  if (isAncestor(p, b.remoteHead, b.head)) return chain(p, b.head, b.remoteHead);
  // Diverged: everything local since the common ancestor.
  let common: CommitId | null = b.remoteHead;
  while (common && !isAncestor(p, common, b.head)) common = p.commits[common]?.parent ?? null;
  return chain(p, b.head, common);
}

/** The app as this workspace has it: its branch plus its unsaved changes. "Built". */
export function workspaceSpec(p: Project, ws: Workspace): AppSpec {
  const b = branchOf(p, ws);
  const committed = specAt(p, b?.head ?? base(p).head);
  return ws.working.length ? applyChanges(committed, ws.working) : committed;
}
/** The app on base at the point this branch last met it: "Now". */
export function nowSpec(p: Project, ws: Workspace): AppSpec {
  const b = branchOf(p, ws);
  if (!b || isBase(p, ws.branch)) return specAt(p, base(p).head);
  return specAt(p, b.forkPoint);
}
/** Every change this workspace makes against Now: commits and unsaved, net per path. */
export function workspaceChanges(p: Project, ws: Workspace): Change[] {
  const committed = branchCommits(p, ws.branch).flatMap((c) => c.changes);
  return netChanges([...committed, ...ws.working]);
}

// ───────────────────────────── writing ─────────────────────────────

const withWs = (p: Project, id: WorkspaceId, patch: Partial<Workspace>): Project => ({
  ...p,
  workspaces: { ...p.workspaces, [id]: { ...p.workspaces[id]!, ...patch } },
});
const withBranch = (p: Project, name: BranchName, patch: Partial<Branch>): Project => ({
  ...p,
  branches: { ...p.branches, [name]: { ...p.branches[name]!, ...patch } },
});

/** Adds an unsaved change to a workspace. A change that repeats the last one's path replaces its `after`. */
export function addWorking(p: Project, wsId: WorkspaceId, change: Change): Project {
  const ws = p.workspaces[wsId]!;
  const last = ws.working[ws.working.length - 1];
  if (last && pathKey(last.path) === pathKey(change.path) && deepEqual(last.by, change.by)) {
    const merged: Change = { ...change, id: last.id, before: last.before };
    const rest = ws.working.slice(0, -1);
    return withWs(p, wsId, { working: deepEqual(merged.before, merged.after) ? rest : [...rest, merged], redo: [] });
  }
  if (deepEqual(change.before, change.after)) return p;
  return withWs(p, wsId, { working: [...ws.working, change], redo: [] });
}
/** Changes made by one edit (for example "All 3 plan cards"): same author, same instant. They undo and redo together. */
const sameEdit = (a: Change, b: Change): boolean => a.at === b.at && deepEqual(a.by, b.by);
/** The changes of the newest edit in a list (the unsaved changes, or the undone ones): the last change and every one made together with it, in order. */
export function lastEdit(changes: readonly Change[]): Change[] {
  const last = changes[changes.length - 1];
  if (!last) return [];
  let from = changes.length - 1;
  while (from > 0 && sameEdit(changes[from - 1]!, last)) from--;
  return changes.slice(from);
}
/** Undo the last edit: one change, or every change that was made together with it. */
export function undoWorking(p: Project, wsId: WorkspaceId): Project {
  const ws = p.workspaces[wsId]!;
  const last = ws.working[ws.working.length - 1];
  if (!last) return p;
  let from = ws.working.length - 1;
  while (from > 0 && sameEdit(ws.working[from - 1]!, last)) from--;
  return withWs(p, wsId, { working: ws.working.slice(0, from), redo: [...ws.redo, ...ws.working.slice(from).reverse()] });
}
export function redoWorking(p: Project, wsId: WorkspaceId): Project {
  const ws = p.workspaces[wsId]!;
  const last = ws.redo[ws.redo.length - 1];
  if (!last) return p;
  let from = ws.redo.length - 1;
  while (from > 0 && sameEdit(ws.redo[from - 1]!, last)) from--;
  return withWs(p, wsId, { working: [...ws.working, ...ws.redo.slice(from).reverse()], redo: ws.redo.slice(0, from) });
}
/** Throws away unsaved changes: all of them, or the given ones. */
export function discardWorking(p: Project, wsId: WorkspaceId, ids?: string[]): Project {
  const ws = p.workspaces[wsId]!;
  return withWs(p, wsId, { working: ids ? ws.working.filter((c) => !ids.includes(c.id)) : [], redo: [] });
}

/** Appends a commit to a branch. */
export function commitOn(p: Project, branch: BranchName, input: { message: string; author: Author; at: Time; changes: Change[]; id?: CommitId }): { project: Project; commit: Commit } {
  const b = p.branches[branch]!;
  const draft = { parent: b.head, message: input.message, author: input.author, at: input.at, changes: input.changes };
  const commit: Commit = { id: input.id ?? commitIdFor(p, draft), ...draft };
  const project = withBranch({ ...p, commits: { ...p.commits, [commit.id]: commit } }, branch, { head: commit.id });
  return { project, commit };
}

/** Save: commits a workspace's unsaved changes (all, or the given ones) on its branch. */
export function saveWorking(p: Project, wsId: WorkspaceId, input: { message: string; author: Author; at: Time; ids?: string[] }): { project: Project; commit: Commit | null } {
  const ws = p.workspaces[wsId]!;
  const picked = input.ids ? ws.working.filter((c) => input.ids!.includes(c.id)) : ws.working;
  if (!picked.length) return { project: p, commit: null };
  const rest = input.ids ? ws.working.filter((c) => !input.ids!.includes(c.id)) : [];
  const { project, commit } = commitOn(p, ws.branch, { message: input.message, author: input.author, at: input.at, changes: netChanges(picked) });
  return { project: withWs(project, wsId, { working: rest, redo: [] }), commit };
}

export type PushResult = { ok: true; project: Project; pushed: number } | { ok: false; reason: 'pull-first' };
/** Push: GitHub gets the branch's local commits. Refused while a teammate's commits are not pulled. */
export function push(p: Project, branch: BranchName): PushResult {
  if (incomingCommits(p, branch).length) return { ok: false, reason: 'pull-first' };
  const pushed = unpushedCommits(p, branch).length;
  return { ok: true, project: withBranch(p, branch, { remoteHead: p.branches[branch]!.head }), pushed };
}

/** What the app calls the thing a value belongs to: a test's or a screen's title, a state's, a canvas page's or a demo's name. */
function nameAt(spec: AppSpec, path: Path): string | undefined {
  const [root, kind] = path.map(String);
  const at = root === 'tests' || root === 'routes' ? path.slice(0, 2) : root === 'studio' && kind !== 'plans' ? path.slice(0, 3) : undefined;
  const owner = at && at.length === (root === 'studio' ? 3 : 2) ? getAt(spec, at) : undefined;
  if (!owner || typeof owner !== 'object' || Array.isArray(owner)) return undefined;
  const o = owner as { [key: string]: Json };
  const name = typeof o.title === 'string' ? o.title : typeof o.name === 'string' ? o.name : '';
  return name || undefined;
}

/**
 * Replays `mine` (oldest first) and then the unsaved `working` changes on top of `onto`.
 * A conflict is a value both sides changed since `common` and left different. When their side already has what
 * mine set (the same value, at the same path or around it), there is nothing to choose: mine counts as applied.
 */
function replay(
  p: Project,
  args: { mine: Commit[]; working: Change[]; onto: CommitId; theirs: Change[]; common: AppSpec; resolve?: Record<string, 'mine' | 'theirs'>; mkId: MakeCommitId },
): { conflicts: Conflict[]; project: Project; head: CommitId; working: Change[] } {
  const { mine, working, onto, resolve, mkId } = args;
  const theirNet = netChanges(args.theirs);
  const myNet = netChanges([...mine.flatMap((c) => c.changes), ...working]);
  const theirSpec = applyChanges(args.common, theirNet);
  const found = new Map<string, Conflict>();
  for (const m of myNet) {
    for (const t of theirNet) {
      if (!pathsOverlap(m.path, t.path)) continue;
      // Mine on top of theirs changes nothing where the two meet: both set the same value.
      const meet = m.path.length <= t.path.length ? m.path : t.path;
      if (deepEqual(getAt(theirSpec, meet), getAt(applyChanges(theirSpec, [m]), meet))) continue;
      // Their side replaced something around my value without changing it: mine goes on top of theirs.
      if (m.path.length > t.path.length && deepEqual(getAt(args.common, m.path), getAt(theirSpec, m.path))) continue;
      const name = nameAt(args.common, m.path) ?? nameAt(theirSpec, m.path);
      found.set(pathKey(m.path), { path: m.path, title: m.title, file: m.files[0]?.file ?? t.files[0]?.file ?? '', ...(name ? { name } : {}), base: getAt(args.common, m.path), mine: m.after, theirs: getAt(theirSpec, m.path) });
    }
  }
  const conflicts = [...found.values()];
  const unresolved = conflicts.filter((c) => !resolve?.[pathKey(c.path)]);
  if (unresolved.length) return { conflicts: unresolved, project: p, head: onto, working };

  const dropMine = new Set(conflicts.filter((c) => resolve![pathKey(c.path)] === 'theirs').map((c) => pathKey(c.path)));
  let project = p;
  let head = onto;
  let spec = specAt(p, onto);
  const rebase = (changes: Change[]): Change[] => {
    const out: Change[] = [];
    for (const ch of changes) {
      if (dropMine.has(pathKey(ch.path))) continue;
      const before = getAt(spec, ch.path);
      if (deepEqual(before, ch.after)) continue;
      out.push({ ...ch, before });
      spec = applyChanges(spec, [ch]);
    }
    return out;
  };
  for (const c of mine) {
    const changes = rebase(c.changes);
    if (!changes.length) continue;
    const { id: _old, ...draft } = { ...c, parent: head, changes };
    const next: Commit = { id: mkId(project, draft), ...draft };
    project = { ...project, commits: { ...project.commits, [next.id]: next } };
    head = next.id;
  }
  return { conflicts: [], project, head, working: rebase(working) };
}

export type UpdateResult = { ok: true; project: Project; brought: number } | { ok: false; conflicts: Conflict[] };
/**
 * Update from main: brings base's new commits into the workspace's branch.
 * With conflicts and no `resolve`, nothing changes and the conflicts are returned.
 * `resolve` maps pathKey(conflict.path) → which side wins.
 */
export function updateFromBase(p: Project, wsId: WorkspaceId, resolve?: Record<string, 'mine' | 'theirs'>, mkId: MakeCommitId = commitIdFor): UpdateResult {
  const ws = p.workspaces[wsId]!;
  const b = branchOf(p, ws);
  if (!b || isBase(p, ws.branch)) return { ok: true, project: p, brought: 0 };
  const theirs = behindCommits(p, ws.branch);
  if (!theirs.length) return { ok: true, project: p, brought: 0 };
  const onto = baseOf(p, ws.branch).head;
  const res = replay(p, { mine: branchCommits(p, ws.branch), working: ws.working, onto, theirs: theirs.flatMap((c) => c.changes), common: specAt(p, b.forkPoint), resolve, mkId });
  if (res.conflicts.length) return { ok: false, conflicts: res.conflicts };
  // A branch that was already on GitHub is pushed again after the update, so the pull request follows.
  let project = withBranch(res.project, ws.branch, { head: res.head, forkPoint: onto, remoteHead: b.remoteHead !== null ? res.head : null });
  project = withWs(project, wsId, { working: res.working, redo: [] });
  return { ok: true, project, brought: theirs.length };
}

export type PullResult = { ok: true; project: Project; pulled: number } | { ok: false; conflicts: Conflict[] };
/** Pull: brings a teammate's pushed commits on this branch into the workspace. */
export function pull(p: Project, wsId: WorkspaceId, resolve?: Record<string, 'mine' | 'theirs'>, mkId: MakeCommitId = commitIdFor): PullResult {
  const ws = p.workspaces[wsId]!;
  const b = branchOf(p, ws);
  const incoming = incomingCommits(p, ws.branch);
  if (!b || !b.remoteHead || !incoming.length) return { ok: true, project: p, pulled: 0 };
  const common = incoming[0]!.parent;
  const res = replay(p, { mine: chain(p, b.head, common), working: ws.working, onto: b.remoteHead, theirs: incoming.flatMap((c) => c.changes), common: specAt(p, common), resolve, mkId });
  if (res.conflicts.length) return { ok: false, conflicts: res.conflicts };
  let project = withBranch(res.project, ws.branch, { head: res.head });
  project = withWs(project, wsId, { working: res.working, redo: [] });
  return { ok: true, project, pulled: incoming.length };
}

/**
 * Squash-merges a branch into the branch it was started from: one commit there with the branch's net changes.
 * For a ticket that is base (Sign off); for a variant it is the parent's branch (Keep this variant).
 * The caller closes the pull request, the workspace and the ticket.
 */
export function squashMerge(p: Project, branch: BranchName, input: { message: string; author: Author; at: Time; pr?: number; ticket?: string; id?: CommitId }): { project: Project; commit: Commit } {
  const target = baseOf(p, branch);
  const changes = netChanges(branchCommits(p, branch).flatMap((c) => c.changes));
  // Changes are replayed on the target's head, so `before` is what the target has now.
  const spec = specAt(p, target.head);
  const rebased = changes.map((c) => ({ ...c, before: getAt(spec, c.path) })).filter((c) => !deepEqual(c.before, c.after));
  const draft = { parent: target.head, message: input.message, author: input.author, at: input.at, changes: rebased, ...(input.pr ? { merged: { pr: input.pr, branch, ticket: input.ticket } } : {}) };
  const commit: Commit = { id: input.id ?? commitIdFor(p, draft), ...draft };
  let project: Project = { ...p, commits: { ...p.commits, [commit.id]: commit } };
  // Base lives on GitHub, so a merge into it is pushed by definition. A parent branch keeps its own push state.
  project = withBranch(project, target.name, isBase(p, target.name) ? { head: commit.id, remoteHead: commit.id } : { head: commit.id });
  return { project, commit };
}

/** Would updating from base conflict? Used to warn before a merge and in the switcher. */
export function conflictsWithBase(p: Project, wsId: WorkspaceId): Conflict[] {
  // A dry run: the commits it would make are thrown away, so they need no real ids.
  const res = updateFromBase(p, wsId, undefined, () => 'dry0000');
  return res.ok ? [] : res.conflicts;
}
