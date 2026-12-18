/**
 * The shared flows as plain functions: each does one button of model.md through the store,
 * says what happened in a toast, and opens a dialog when a decision is needed. The top bar,
 * the sync strip, the switcher and the handlers in Overlays all call these, so a flow reads
 * the same wherever it starts.
 */
import { editWords } from '@/model/actions';
import { behindCommits, incomingCommits, lastEdit } from '@/model/git';
import type { ChangeInput, Commit, Editable, Project, Workspace } from '@/model/types';
import { baseWorkspace, isLive, runsFor, workspaceOfTicket } from '@/model/workspace';
import { getState } from '@/store';
import * as actions from '@/store/actions';
import { confirm as ask, toast } from '@/ui';
import type { EditOptions, Where } from './api';
import * as compat from './compat';
import { closeDialog, openDialog } from './dialogs/state';
import { resolveWorkspace } from './here';
import { currentRoute, go } from './router';
import { authorWords, plural } from './words';

/** A question in a dialog. Like the shell's own dialogs, it clears the toasts it would open under. */
const confirm: typeof ask = (options) => {
  toast.dismiss();
  return ask(options);
};
const at = (w: Where): { p: Project; ws: Workspace } | undefined => {
  const p = getState().projects[w.projectId];
  const ws = p?.workspaces[w.wsId];
  return p && ws ? { p, ws } : undefined;
};
const names = (commits: Commit[]): string => {
  const first = commits.slice(0, 2).map((c) => c.message.split('\n')[0]!);
  return commits.length > 2 ? `${first.join('; ')} and ${commits.length - 2} more` : first.join('; ');
};

// ───────────────────────────── save, share, sign off ─────────────────────────────

export function save(where: Where): void {
  const cur = at(where);
  if (!cur) return;
  if (!cur.ws.working.length) return void toast('There is nothing to save.', { description: cur.ws.kind === 'base' ? `${cur.p.baseBranch} is read-only.` : `Everything on ${cur.ws.branch} is saved.` });
  openDialog({ kind: 'save', where });
}

export function share(where: Where): void {
  const cur = at(where);
  if (!cur) return;
  const { p, ws } = cur;
  const pr = ws.pr !== undefined ? p.prs[ws.pr] : undefined;
  if (ws.kind === 'base') return void toast(`${p.baseBranch} is what everyone already has.`, { description: 'Start a branch to share a change.' });
  if (!isLive(ws)) return void toast('This work is finished.', { tone: 'warn' });
  if (ws.kind === 'variant') return void toast('A variant is kept into its parent, not shared on its own.', { tone: 'warn' });
  if (runsFor(ws, getState().me) !== 'local') return void toast('This branch is not checked out here.', { tone: 'warn', description: 'Open it locally to save and share changes.' });
  if (pr?.state === 'open') {
    // Shared already: Save pushes, and Share only brings the pull request up to date.
    if (ws.working.length) return void openDialog({ kind: 'save', where });
    const res = actions.share(where.projectId, where.wsId);
    if (!res.ok) return void refusedShare(where, res.text, res.reason);
    return void toast(res.pushed ? `Pushed ${plural(res.pushed, 'change')} to #${res.pr}` : `#${res.pr} is up to date`, { tone: 'ok', description: res.pushed ? 'Its checks run again.' : undefined });
  }
  openDialog({ kind: 'share', where });
}
export function refusedShare(where: Where, text: string, reason: string): void {
  toast(text, { tone: 'warn', ...(reason === 'incoming' ? { action: { label: 'Pull', onClick: () => pull(where) } } : {}) });
}

export function signOff(where: Where): void {
  const cur = at(where);
  if (!cur) return;
  const pr = cur.ws.pr !== undefined ? cur.p.prs[cur.ws.pr] : undefined;
  if (pr?.state !== 'open') return void toast('Share this work first.', { tone: 'warn', description: 'Signing off merges its pull request.', ...(cur.ws.kind !== 'base' && isLive(cur.ws) ? { action: { label: 'Share', onClick: () => share(where) } } : {}) });
  openDialog({ kind: 'sign-off', where });
}

/**
 * Undo and redo of the unsaved changes: the same words from the bar's buttons, the keyboard and Cmd K.
 * An edit that set several values at once goes and comes back together, and is named once.
 */
export function undo(where: Where): void {
  const cur = at(where);
  const edit = cur ? lastEdit(cur.ws.working) : [];
  if (edit.length && actions.undo(where.projectId, where.wsId)) toast(`Undid: ${editWords(edit)}`, { duration: 2500 });
}
export function redo(where: Where): void {
  const cur = at(where);
  // The redo list holds the newest undone change last, so the edit that comes back reads in reverse.
  const edit = cur ? lastEdit(cur.ws.redo).reverse() : [];
  if (edit.length && actions.redo(where.projectId, where.wsId)) toast(`Redid: ${editWords(edit)}`, { duration: 2500 });
}

// ───────────────────────────── update from main, pull ─────────────────────────────

export function updateFromMain(where: Where, resolve?: Record<string, 'mine' | 'theirs'>): boolean {
  const cur = at(where);
  if (!cur) return false;
  const { p, ws } = cur;
  const coming = behindCommits(p, ws.branch);
  const res = actions.updateFromMain(where.projectId, where.wsId, resolve);
  if (!res.ok) {
    openDialog({ kind: 'conflicts', where, source: 'main', conflicts: res.conflicts });
    return false;
  }
  if (!res.count) toast(`Already up to date with ${p.baseBranch}.`);
  else toast(`Brought in ${plural(res.count, 'commit')} from ${p.baseBranch}`, { tone: 'ok', description: names(coming) + (ws.pr !== undefined ? `. #${ws.pr} follows.` : '') });
  return true;
}

export function pull(where: Where, resolve?: Record<string, 'mine' | 'theirs'>): boolean {
  const cur = at(where);
  if (!cur) return false;
  const { p, ws } = cur;
  const coming = incomingCommits(p, ws.branch);
  const res = actions.pull(where.projectId, where.wsId, resolve);
  if (!res.ok) {
    openDialog({ kind: 'conflicts', where, source: 'pull', conflicts: res.conflicts });
    return false;
  }
  const me = getState().me;
  const who = [...new Set(coming.map((c) => authorWords(p, c.author, me)))].join(' and ');
  if (!res.count) toast('Nothing new to pull.');
  else {
    // What is unsaved now: a conflict settled for their side takes your unsaved value with it.
    const left = at(where)?.ws.working.length ?? 0;
    toast(`Pulled ${plural(res.count, 'commit')}${who ? ` from ${who}` : ''}`, { tone: 'ok', description: names(coming) + (left ? `. Your ${plural(left, 'unsaved change')} ${left === 1 ? 'is' : 'are'} still on top.` : '') });
  }
  return true;
}

// ───────────────────────────── workspaces ─────────────────────────────

export function startWork(projectId: string, ticketKey: string, preset?: { agent?: import('@/model/types').AgentKind | null }): void {
  const p = getState().projects[projectId];
  if (!p?.tickets[ticketKey]) return void toast(`There is no ticket ${ticketKey}.`, { tone: 'warn' });
  const existing = workspaceOfTicket(p, ticketKey);
  if (existing) {
    // Work has started: go there, and start the agent that was asked for when none is running.
    if (preset?.agent) actions.startWork(projectId, ticketKey, { agent: preset.agent });
    return void go({ project: projectId, w: existing.id, mode: 'build' });
  }
  openDialog({ kind: 'start-work', projectId, ticketKey, ...(preset && 'agent' in preset ? { agent: preset.agent } : {}) });
}

export function openLocally(where: Where): boolean {
  const res = actions.openLocally(where.projectId, where.wsId);
  const cur = at(where);
  if (!res.ok) return void toast(res.text, { tone: 'warn' }), false;
  toast('Opened locally', { tone: 'ok', description: cur ? `${cur.ws.branch} now has a worktree, a running app and a local database on this machine.` : undefined });
  return true;
}
export function resume(where: Where): boolean {
  const ok = actions.resume(where.projectId, where.wsId);
  const cur = at(where);
  if (cur?.ws.status !== 'active') return void toast('This workspace cannot be resumed.', { tone: 'warn' }), false;
  if (ok) toast('Resumed', { tone: 'ok', description: `${cur.ws.branch} is back, at the same commit.` });
  return true;
}
/**
 * Park, from the switcher, Build's action bar and Cmd K. Parking frees the worktree, so nothing unsaved can
 * stay in it: with unsaved changes it asks first (Save and park, Discard and park, Cancel).
 */
export function park(where: Where): void {
  const cur = at(where);
  if (!cur) return;
  const mine = cur.ws.status === 'active' && cur.ws.kind !== 'base' && runsFor(cur.ws, getState().me) === 'local';
  if (mine && cur.ws.working.length) return void openDialog({ kind: 'park', where });
  parkNow(where);
}
/** Parks, and says so. `first` is what was done with the unsaved changes just before ("Saved 2 changes first."). */
export function parkNow(where: Where, first?: string): boolean {
  const cur = at(where);
  if (!cur) return false;
  const res = actions.park(where.projectId, where.wsId);
  if (!res.ok) return void toast(res.text ?? 'This workspace cannot be parked.', { tone: 'warn' }), false;
  toast(res.stopped ? 'Parked, and the agent was stopped' : 'Parked', { tone: 'ok', description: `${first ? `${first} ` : ''}${cur.ws.branch} is kept. Its worktree, running app and local database are freed.`, action: { label: 'Resume', onClick: () => resume(where) } });
  return true;
}
export async function discardWorkspace(where: Where): Promise<void> {
  const cur = at(where);
  if (!cur || cur.ws.kind === 'base') return;
  const { p, ws } = cur;
  const pr = ws.pr !== undefined && p.prs[ws.pr]?.state === 'open' ? ` Pull request #${ws.pr} is closed.` : '';
  const ok = await confirm({ title: `Discard ${ws.ticket ?? ws.title}?`, body: `The branch ${ws.branch} and everything on it is thrown away.${pr}${ws.kind === 'ticket' ? ' The card goes back to To Do.' : ''}`, confirmLabel: 'Discard', tone: 'danger' });
  if (!ok) return;
  actions.discardWorkspace(where.projectId, where.wsId);
  go({ w: baseWorkspace(p).id });
  toast(`Discarded ${ws.ticket ?? ws.title}`, { description: `${ws.branch} is gone.` });
}
export function createTicket(where: Where): void {
  const res = actions.createTicketFromWorkspace(where.projectId, where.wsId);
  if (!res.ok) return void toast(res.text, { tone: 'warn' });
  toast(`Created ${res.key} from this work`, { tone: 'ok', description: 'The branch is recorded on the card.' });
}
export async function discardChanges(where: Where, ids?: string[]): Promise<void> {
  const cur = at(where);
  if (!cur) return;
  const n = ids ? ids.length : cur.ws.working.length;
  if (!n) return;
  if (!ids || ids.length > 1) {
    if (!(await confirm({ title: `Discard ${plural(n, 'unsaved change')}?`, body: `They are not saved on ${cur.ws.branch} and cannot be brought back.`, confirmLabel: 'Discard', tone: 'danger' }))) return;
  }
  actions.discardChanges(where.projectId, where.wsId, ids);
  toast(`Discarded ${plural(n, 'change')}`);
}

// ───────────────────────────── making a workspace editable ─────────────────────────────

/** An edit hit a workspace that cannot be edited: offer the way in, with the same dialog language everywhere. */
export function unlock(where: Where, editable: Editable, carry: ChangeInput[], opts: EditOptions): Promise<boolean> {
  if (editable.ok) return Promise.resolve(true);
  if (editable.offer === 'none') {
    toast('This work is finished.', { tone: 'warn', description: 'Start a new branch to change it.' });
    return Promise.resolve(false);
  }
  return new Promise<boolean>((done) => {
    if (editable.offer === 'start-work' && where.ticketKey) openDialog({ kind: 'start-work', projectId: where.projectId, ticketKey: where.ticketKey, carry, done });
    else openDialog({ kind: 'unlock', where, editable, carry, opts, done });
  });
}
// ───────────────────────────── the demo ─────────────────────────────

/** Reset the prototype, from the avatar menu and from Cmd K: asks first, keeps your theme, and leaves you somewhere that still exists. */
export async function resetDemo(): Promise<void> {
  const ok = await confirm({ title: 'Reset the prototype?', body: 'Every project goes back to how it was when the prototype was first opened. Unsaved changes, branches and answers you gave are lost.', confirmLabel: 'Reset prototype', tone: 'danger' });
  if (!ok) return;
  const theme = compat.currentTheme();
  actions.resetDemo();
  // The theme is yours, not the demo's.
  if (theme !== 'system') compat.setTheme(theme);
  // The address may name a project or a branch that the demo does not start with.
  const route = currentRoute();
  const p = route.project ? getState().projects[route.project] : undefined;
  if (route.project && !p) go({ home: true });
  else if (p && route.w) {
    const at = resolveWorkspace(p, route.w);
    if (at.wsId !== route.w && !at.ticketKey) go({ w: at.wsId }, { replace: true });
  }
  toast('The demo is back at the start.', { tone: 'ok' });
}

/** Carries the pending edit into a workspace that has just become editable. */
export function carryOver(projectId: string, wsId: string, carry: ChangeInput[] | undefined): void {
  if (carry?.length) actions.change(projectId, wsId, carry);
}
export { closeDialog, editWords };
