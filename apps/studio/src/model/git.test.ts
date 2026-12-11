import { describe, expect, test } from 'bun:test';
import { addWorking, behindCommits, branchCommits, commitOn, conflictsWithBase, incomingCommits, nowSpec, pull, push, redoWorking, saveWorking, specAt, squashMerge, undoWorking, unpushedCommits, updateFromBase, workspaceChanges, workspaceSpec } from './git';
import { getAt, pathKey } from './spec';
import type { AppSpec, Author, Change, Json, Path, Project, Workspace } from './types';

const me: Author = { kind: 'person', id: 'u-me' };
const maya: Author = { kind: 'person', id: 'u-maya' };
let n = 0;
const ch = (path: Path, before: Json | undefined, after: Json | undefined, by: Author = me): Change => ({ id: `c${++n}`, path, before, after, title: `${path.join('.')} ${before} → ${after}`, layer: 'screen', files: [{ file: 'a.tsx', hunks: [] }], by, at: n });
const root = { tokens: {}, features: {}, nodes: { card: { padding: 24, text: 'Upgrade' }, title: { text: 'Pricing' } }, routes: {}, data: { tables: {} }, api: {}, tests: {}, studio: { states: {}, pages: {}, demos: {}, plans: {}, whiteboards: {} } } as unknown as AppSpec;
const ws = (id: string, branch: string): Workspace => ({ id, kind: id === 'main' ? 'base' : 'ticket', title: id, branch, owner: 'u-me', cloud: false, checkedOutBy: ['u-me'], status: 'active', working: [], redo: [], threads: [], comments: [], createdAt: 0 });

function project(): Project {
  let p = { id: 'p', baseBranch: 'main', rootSpec: root, commits: {}, branches: { main: { name: 'main', head: null as any, forkPoint: null as any, remoteHead: null } }, workspaces: { main: ws('main', 'main') } } as unknown as Project;
  p = commitOn(p, 'main', { id: 'm000001', message: 'Clearer CTA', author: maya, at: 1, changes: [ch(['nodes', 'card', 'text'], 'Upgrade', 'Upgrade to Pro', maya)] }).project;
  p = { ...p, branches: { ...p.branches, main: { ...p.branches.main!, remoteHead: 'm000001', forkPoint: 'm000001' } } };
  return p;
}
function fork(p: Project, id: string): Project {
  const head = p.branches.main!.head;
  return { ...p, branches: { ...p.branches, [`studio/${id}`]: { name: `studio/${id}`, head, forkPoint: head, remoteHead: null } }, workspaces: { ...p.workspaces, [id]: ws(id, `studio/${id}`) } };
}
const pad = (p: Project, id: string) => getAt(workspaceSpec(p, p.workspaces[id]!), ['nodes', 'card', 'padding']);

describe('the app at a commit', () => {
  test('is the root plus the commits', () => {
    const p = project();
    expect(getAt(specAt(p, null), ['nodes', 'card', 'text'])).toBe('Upgrade');
    expect(getAt(specAt(p, 'm000001'), ['nodes', 'card', 'text'])).toBe('Upgrade to Pro');
  });
});

describe('unsaved changes', () => {
  test('belong to one workspace and never leak into another', () => {
    let p = fork(fork(project(), 'a'), 'b');
    p = addWorking(p, 'a', ch(['nodes', 'card', 'padding'], 24, 16));
    expect(pad(p, 'a')).toBe(16);
    expect(pad(p, 'b')).toBe(24);
    expect(pad(p, 'main')).toBe(24);
  });
  test('repeated edits of one value collapse, and editing back to the start leaves nothing', () => {
    let p = fork(project(), 'a');
    p = addWorking(p, 'a', ch(['nodes', 'card', 'padding'], 24, 20));
    p = addWorking(p, 'a', ch(['nodes', 'card', 'padding'], 20, 16));
    expect(p.workspaces.a!.working).toHaveLength(1);
    expect(p.workspaces.a!.working[0]!.before).toBe(24);
    p = addWorking(p, 'a', ch(['nodes', 'card', 'padding'], 16, 24));
    expect(p.workspaces.a!.working).toHaveLength(0);
  });
  test('undo and redo', () => {
    let p = fork(project(), 'a');
    p = addWorking(p, 'a', ch(['nodes', 'card', 'padding'], 24, 16));
    p = addWorking(p, 'a', ch(['nodes', 'title', 'text'], 'Pricing', 'Plans'));
    p = undoWorking(p, 'a');
    expect(p.workspaces.a!.working).toHaveLength(1);
    p = redoWorking(p, 'a');
    expect(getAt(workspaceSpec(p, p.workspaces.a!), ['nodes', 'title', 'text'])).toBe('Plans');
  });
});

describe('an edit of several values', () => {
  test('undoes and redoes as one step', () => {
    let p = fork(project(), 'a');
    p = addWorking(p, 'a', ch(['nodes', 'title', 'text'], 'Pricing', 'Plans'));
    const together = [ch(['nodes', 'card', 'padding'], 24, 16), ch(['nodes', 'card', 'radius'], undefined, 8), ch(['nodes', 'card', 'gap'], undefined, 4)].map((c) => ({ ...c, at: 500 }));
    for (const c of together) p = addWorking(p, 'a', c);
    expect(p.workspaces.a!.working).toHaveLength(4);
    p = undoWorking(p, 'a');
    expect(p.workspaces.a!.working.map((c) => pathKey(c.path))).toEqual(['nodes/title/text']);
    p = redoWorking(p, 'a');
    expect(p.workspaces.a!.working.map((c) => pathKey(c.path))).toEqual(['nodes/title/text', 'nodes/card/padding', 'nodes/card/radius', 'nodes/card/gap']);
    expect(p.workspaces.a!.redo).toHaveLength(0);
    p = undoWorking(undoWorking(p, 'a'), 'a');
    expect(p.workspaces.a!.working).toHaveLength(0);
  });
});

describe('save and share', () => {
  test('save commits on the workspace branch only', () => {
    let p = fork(project(), 'a');
    p = addWorking(p, 'a', ch(['nodes', 'card', 'padding'], 24, 16));
    const res = saveWorking(p, 'a', { message: 'Tighten the Pro card', author: me, at: 5 });
    p = res.project;
    expect(res.commit!.changes).toHaveLength(1);
    expect(p.workspaces.a!.working).toHaveLength(0);
    expect(branchCommits(p, 'studio/a')).toHaveLength(1);
    expect(p.branches.main!.head).toBe('m000001');
    expect(unpushedCommits(p, 'studio/a')).toHaveLength(1);
    const pushed = push(p, 'studio/a');
    expect(pushed.ok && unpushedCommits(pushed.project, 'studio/a')).toHaveLength(0);
  });
});

describe('sign off and update from main', () => {
  function twoTickets() {
    let p = fork(fork(project(), 'a'), 'b');
    p = addWorking(p, 'a', ch(['nodes', 'title', 'text'], 'Pricing', 'Plans'));
    p = saveWorking(p, 'a', { message: 'Rename title', author: me, at: 5 }).project;
    return p;
  }
  test('a merge puts the work on main and leaves other workspaces behind by one', () => {
    let p = twoTickets();
    p = squashMerge(p, 'studio/a', { message: 'Rename title (#1)', author: me, at: 6, pr: 1, id: 'm000002' }).project;
    expect(getAt(specAt(p, p.branches.main!.head), ['nodes', 'title', 'text'])).toBe('Plans');
    expect(behindCommits(p, 'studio/b')).toHaveLength(1);
    // b still sees the old title until it updates: Now is the fork point, not main's head.
    expect(getAt(workspaceSpec(p, p.workspaces.b!), ['nodes', 'title', 'text'])).toBe('Pricing');
    expect(getAt(nowSpec(p, p.workspaces.b!), ['nodes', 'title', 'text'])).toBe('Pricing');
  });
  test('a clean update keeps my commits and my unsaved changes', () => {
    let p = twoTickets();
    p = addWorking(p, 'b', ch(['nodes', 'card', 'padding'], 24, 16));
    p = saveWorking(p, 'b', { message: 'Tighten', author: me, at: 6 }).project;
    p = addWorking(p, 'b', ch(['nodes', 'card', 'radius'], undefined, 12));
    p = squashMerge(p, 'studio/a', { message: 'Rename title (#1)', author: me, at: 7, pr: 1, id: 'm000002' }).project;
    expect(conflictsWithBase(p, 'b')).toHaveLength(0);
    const res = updateFromBase(p, 'b');
    expect(res.ok).toBe(true);
    if (!res.ok) return;
    p = res.project;
    const spec = workspaceSpec(p, p.workspaces.b!);
    expect(getAt(spec, ['nodes', 'title', 'text'])).toBe('Plans');
    expect(getAt(spec, ['nodes', 'card', 'padding'])).toBe(16);
    expect(getAt(spec, ['nodes', 'card', 'radius'])).toBe(12);
    expect(behindCommits(p, 'studio/b')).toHaveLength(0);
    expect(branchCommits(p, 'studio/b')).toHaveLength(1);
    expect(p.workspaces.b!.working).toHaveLength(1);
    expect(workspaceChanges(p, p.workspaces.b!).map((c) => pathKey(c.path)).sort()).toEqual(['nodes/card/padding', 'nodes/card/radius']);
  });
  test('two tickets changing the same value conflict, and either side can win', () => {
    let p = twoTickets();
    p = addWorking(p, 'b', ch(['nodes', 'title', 'text'], 'Pricing', 'Our plans'));
    p = saveWorking(p, 'b', { message: 'Title', author: me, at: 6 }).project;
    p = squashMerge(p, 'studio/a', { message: 'Rename title (#1)', author: me, at: 7, pr: 1, id: 'm000002' }).project;
    const blocked = updateFromBase(p, 'b');
    expect(blocked.ok).toBe(false);
    if (blocked.ok) return;
    expect(blocked.conflicts).toHaveLength(1);
    expect(blocked.conflicts[0]).toMatchObject({ base: 'Pricing', mine: 'Our plans', theirs: 'Plans' });
    const key = pathKey(blocked.conflicts[0]!.path);
    const mine = updateFromBase(p, 'b', { [key]: 'mine' });
    expect(mine.ok && getAt(workspaceSpec(mine.project, mine.project.workspaces.b!), ['nodes', 'title', 'text'])).toBe('Our plans');
    const theirs = updateFromBase(p, 'b', { [key]: 'theirs' });
    expect(theirs.ok && getAt(workspaceSpec(theirs.project, theirs.project.workspaces.b!), ['nodes', 'title', 'text'])).toBe('Plans');
    expect(theirs.ok && branchCommits(theirs.project, 'studio/b')).toHaveLength(0);
  });
  test('the same change on both sides is not a conflict', () => {
    let p = twoTickets();
    p = addWorking(p, 'b', ch(['nodes', 'title', 'text'], 'Pricing', 'Plans'));
    p = squashMerge(p, 'studio/a', { message: 'Rename title (#1)', author: me, at: 7, pr: 1, id: 'm000002' }).project;
    const res = updateFromBase(p, 'b');
    expect(res.ok).toBe(true);
    expect(res.ok && res.project.workspaces.b!.working).toHaveLength(0);
  });
  test('the same value set at another depth is not a conflict either: mine counts as applied', () => {
    // Main replaced the whole card; my unsaved edit set one of its values to what main has now.
    let p = fork(project(), 'b');
    p = addWorking(p, 'b', ch(['nodes', 'card', 'text'], 'Upgrade to Pro', 'Go Pro'));
    p = commitOn(p, 'main', { message: 'New card', author: maya, at: 7, changes: [ch(['nodes', 'card'], { padding: 24, text: 'Upgrade to Pro' }, { padding: 16, text: 'Go Pro' }, maya)] }).project;
    expect(conflictsWithBase(p, 'b')).toHaveLength(0);
    const res = updateFromBase(p, 'b');
    expect(res.ok && res.project.workspaces.b!.working).toHaveLength(0);
    expect(res.ok && getAt(workspaceSpec(res.project, res.project.workspaces.b!), ['nodes', 'card'])).toEqual({ padding: 16, text: 'Go Pro' });
    // The other way round: mine replaced the whole card with what main's one edit made of it.
    let q = fork(project(), 'c');
    q = addWorking(q, 'c', ch(['nodes', 'card'], { padding: 24, text: 'Upgrade to Pro' }, { padding: 24, text: 'Go Pro' }));
    q = commitOn(q, 'main', { message: 'Shorter CTA', author: maya, at: 7, changes: [ch(['nodes', 'card', 'text'], 'Upgrade to Pro', 'Go Pro', maya)] }).project;
    expect(conflictsWithBase(q, 'c')).toHaveLength(0);
    // Main replaced the card but kept its text; my new text goes on top of main's card.
    let s = fork(project(), 'e');
    s = addWorking(s, 'e', ch(['nodes', 'card', 'text'], 'Upgrade to Pro', 'Buy Pro'));
    s = commitOn(s, 'main', { message: 'Tighter card', author: maya, at: 7, changes: [ch(['nodes', 'card'], { padding: 24, text: 'Upgrade to Pro' }, { padding: 16, text: 'Upgrade to Pro' }, maya)] }).project;
    expect(conflictsWithBase(s, 'e')).toHaveLength(0);
    const merged = updateFromBase(s, 'e');
    expect(merged.ok && getAt(workspaceSpec(merged.project, merged.project.workspaces.e!), ['nodes', 'card'])).toEqual({ padding: 16, text: 'Buy Pro' });
    // A different value at another depth still is one, and says which value both sides changed.
    let r = fork(project(), 'd');
    r = addWorking(r, 'd', ch(['nodes', 'card', 'text'], 'Upgrade to Pro', 'Buy Pro'));
    r = commitOn(r, 'main', { message: 'New card', author: maya, at: 7, changes: [ch(['nodes', 'card'], { padding: 24, text: 'Upgrade to Pro' }, { padding: 16, text: 'Go Pro' }, maya)] }).project;
    expect(conflictsWithBase(r, 'd')).toMatchObject([{ path: ['nodes', 'card', 'text'], base: 'Upgrade to Pro', mine: 'Buy Pro', theirs: 'Go Pro' }]);
  });
});

describe('commit ids', () => {
  test('come from what the commit is and where it goes, never from time or chance', () => {
    const save = (p: Project, at: number) => saveWorking(addWorking(p, 'a', ch(['nodes', 'card', 'padding'], 24, 16)), 'a', { message: 'Tighten', author: me, at }).commit!.id;
    const a = save(fork(project(), 'a'), 10);
    expect(a).toMatch(/^[0-9a-f]{7}$/);
    // The same work on the same commit, an hour later in another session: the same id.
    expect(save(fork(project(), 'a'), 3_600_010)).toBe(a);
    // Other work, or the same work somewhere else, is another commit.
    const other = saveWorking(addWorking(fork(project(), 'a'), 'a', ch(['nodes', 'card', 'padding'], 24, 12)), 'a', { message: 'Tighten', author: me, at: 10 }).commit!.id;
    expect(other).not.toBe(a);
    // Two identical commits in one project still get two ids: the second is salted, so order counts.
    let p = fork(fork(project(), 'a'), 'b');
    p = saveWorking(addWorking(p, 'a', ch(['nodes', 'card', 'padding'], 24, 16)), 'a', { message: 'Tighten', author: me, at: 10 }).project;
    p = saveWorking(addWorking(p, 'b', ch(['nodes', 'card', 'padding'], 24, 16)), 'b', { message: 'Tighten', author: me, at: 11 }).project;
    expect(p.branches['studio/a']!.head).toBe(a);
    expect(p.branches['studio/b']!.head).not.toBe(a);
  });
});

describe('a teammate on the same branch', () => {
  test('their push shows as incoming and pull brings it in under my unpushed work', () => {
    let p = fork(project(), 'a');
    const shared = push(p, 'studio/a');
    if (!shared.ok) throw new Error('push');
    p = shared.project;
    p = { ...p, branches: { ...p.branches, 'studio/a': { ...p.branches['studio/a']!, remoteHead: p.branches['studio/a']!.head } } };
    // Maya pushes a commit that is not here yet.
    const theirs = { id: 'r000001', parent: p.branches['studio/a']!.head, message: 'Maya: radius', author: maya, at: 8, changes: [ch(['nodes', 'card', 'radius'], undefined, 12, maya)] };
    p = { ...p, commits: { ...p.commits, [theirs.id]: theirs }, branches: { ...p.branches, 'studio/a': { ...p.branches['studio/a']!, remoteHead: theirs.id } } };
    expect(incomingCommits(p, 'studio/a')).toHaveLength(1);
    p = addWorking(p, 'a', ch(['nodes', 'card', 'padding'], 24, 16));
    p = saveWorking(p, 'a', { message: 'Tighten', author: me, at: 9 }).project;
    expect(push(p, 'studio/a').ok).toBe(false);
    const res = pull(p, 'a');
    expect(res.ok).toBe(true);
    if (!res.ok) return;
    p = res.project;
    const spec = workspaceSpec(p, p.workspaces.a!);
    expect(getAt(spec, ['nodes', 'card', 'radius'])).toBe(12);
    expect(getAt(spec, ['nodes', 'card', 'padding'])).toBe(16);
    expect(incomingCommits(p, 'studio/a')).toHaveLength(0);
    expect(unpushedCommits(p, 'studio/a')).toHaveLength(1);
    expect(push(p, 'studio/a').ok).toBe(true);
  });
});
