/**
 * What modes ask the shell to do. Modes never open their own Save, Share, Sign off or
 * "Start a branch" dialogs and never call the store's `change` directly: they call these,
 * so those flows look and behave the same from every mode.
 *
 * The functions below are the stable contract. The shell replaces the default behaviour
 * (plain confirm + toast) with its real dialogs through `setShellHandlers`.
 */
import { useCallback, useEffect, useSyncExternalStore } from 'react';
import type { DependencyList, ReactNode } from 'react';
import type { AgentKind, ChangeInput, Editable, NodeId, ProjectId, RoutePath, TicketKey, WorkspaceId } from '@/model/types';
import { getState } from '@/store';
import * as actions from '@/store/actions';
import { confirm, toast } from '@/ui';
import { resolveWorkspace, useHere } from './here';
import { currentRoute, go } from './router';

export interface Where {
  projectId: ProjectId;
  wsId: WorkspaceId;
  ticketKey?: TicketKey;
}

// ───────────────────────────── guarded edits ─────────────────────────────

export interface EditOptions {
  /** A few words naming the edit, used to name a new branch: "Brand refresh". */
  label?: string;
}
/**
 * Makes a change in the workspace, or, when it is not editable, offers the way to make it
 * editable (start a branch, start work, open locally, resume), carries the edit over and
 * moves you there. Resolves true when the edit was made.
 */
export async function edit(where: Where, input: ChangeInput | ChangeInput[], opts: EditOptions = {}): Promise<boolean> {
  const res = actions.change(where.projectId, where.wsId, input);
  if (res.ok) return true;
  return handlers.unlock(where, res.editable, Array.isArray(input) ? input : [input], opts);
}
/** `edit` bound to where you are. */
export function useEdit(): (input: ChangeInput | ChangeInput[], opts?: EditOptions) => Promise<boolean> {
  const { projectId, wsId, ticketKey } = useHere();
  return useCallback((input, opts) => edit({ projectId, wsId, ticketKey }, input, opts), [projectId, wsId, ticketKey]);
}
/**
 * Makes the workspace editable without an edit in hand (for example before opening an editor).
 * Resolves true when it is editable now, false when the user declined.
 * With `carry`, those edits are made in the workspace that becomes editable (for an offer the store's
 * `change` cannot know about: a ticket in focus on main asks to start work, not to start a branch).
 */
export const unlock = (where: Where, editable: Editable, carry: ChangeInput[] = [], opts: EditOptions = {}): Promise<boolean> => handlers.unlock(where, editable, carry, opts);

async function defaultUnlock(where: Where, editable: Editable, carry: ChangeInput[], opts: EditOptions): Promise<boolean> {
  if (editable.ok) return true;
  const { projectId, wsId, ticketKey } = where;
  const p = getState().projects[projectId];
  if (!p) return false;
  switch (editable.offer) {
    case 'start-branch': {
      if (!(await confirm({ title: 'Start a branch for this change?', body: `${p.baseBranch} is read-only. Your change is carried over to a new workspace.`, confirmLabel: 'Start a branch' }))) return false;
      const res = actions.startScratch(projectId, opts.label ?? 'Untitled change', carry);
      if (!res.ok) return void toast(res.text, { tone: 'bad' }), false;
      go({ w: res.workspace });
      toast('Started a new branch. Your change is there, unsaved.', { tone: 'ok' });
      return true;
    }
    case 'start-work': {
      if (!ticketKey) return false;
      if (!(await confirm({ title: `Start work on ${ticketKey}?`, body: 'This creates its branch and workspace and moves the card to In Progress.', confirmLabel: 'Start work' }))) return false;
      const res = actions.startWork(projectId, ticketKey, { agent: null });
      if (!res.ok) return void toast(res.text, { tone: 'bad' }), false;
      if (carry.length) actions.change(projectId, res.workspace, carry);
      go({ w: res.workspace });
      return true;
    }
    case 'open-locally': {
      if (!(await confirm({ title: 'Open this branch locally?', body: 'You are looking at this branch as GitHub has it. Opening it locally gives you your own copy to edit.', confirmLabel: 'Open locally' }))) return false;
      const res = actions.openLocally(projectId, wsId);
      if (!res.ok) return void toast(res.text, { tone: 'bad' }), false;
      if (carry.length) actions.change(projectId, wsId, carry);
      return true;
    }
    case 'resume': {
      if (!(await confirm({ title: 'Resume this workspace?', body: 'It is parked. Resuming brings back its worktree and running app.', confirmLabel: 'Resume' }))) return false;
      actions.resume(projectId, wsId);
      if (carry.length) actions.change(projectId, wsId, carry);
      return true;
    }
    default:
      toast('This work is finished. Start a new branch to change it.', { tone: 'warn' });
      return false;
  }
}

// ───────────────────────────── shared flows ─────────────────────────────

export interface ShellHandlers {
  unlock(where: Where, editable: Editable, carry: ChangeInput[], opts: EditOptions): Promise<boolean>;
  /** Save dialog: the changes with a written message. */
  save(where: Where): void;
  /** Share dialog: saves first when needed, then opens the pull request. */
  share(where: Where): void;
  /** Sign-off dialog with the warnings. */
  signOff(where: Where): void;
  /** Update from main, with the conflict dialog when there are conflicts. */
  updateFromMain(where: Where): void;
  /** Pull a teammate's commits, with the conflict dialog when there are conflicts. */
  pull(where: Where): void;
  /** "Start work" on a ticket: who does it (you, Claude Code, Codex, the Robodev agent). */
  startWork(projectId: ProjectId, ticketKey: TicketKey, preset?: { agent?: AgentKind | null }): void;
  /** Park: frees the worktree, the running app and the local database. Asks first what to do with unsaved changes. */
  park(where: Where): void;
  /** The list of this workspace's changes: unsaved, saved, files, diff. */
  openChanges(where: Where): void;
  /** Cmd K, optionally with text already typed. */
  openSpotlight(text?: string): void;
}

const say = (r: { ok: boolean; text?: string }, done: string) => toast(r.ok ? done : (r.text ?? 'That did not work.'), { tone: r.ok ? 'ok' : 'warn' });
const defaults: ShellHandlers = {
  unlock: defaultUnlock,
  save: (w) => say(actions.save(w.projectId, w.wsId), 'Saved.'),
  share: (w) => say(actions.share(w.projectId, w.wsId), 'Shared.'),
  signOff: (w) => say(actions.signOff(w.projectId, w.wsId), 'Signed off.'),
  updateFromMain: (w) => {
    const r = actions.updateFromMain(w.projectId, w.wsId);
    toast(r.ok ? 'Up to date with main.' : `${r.conflicts.length} conflict${r.conflicts.length === 1 ? '' : 's'} with main.`, { tone: r.ok ? 'ok' : 'warn' });
  },
  pull: (w) => {
    const r = actions.pull(w.projectId, w.wsId);
    toast(r.ok ? 'Pulled.' : `${r.conflicts.length} conflict${r.conflicts.length === 1 ? '' : 's'}.`, { tone: r.ok ? 'ok' : 'warn' });
  },
  startWork: (projectId, ticketKey, preset) => {
    const r = actions.startWork(projectId, ticketKey, { agent: preset?.agent ?? null });
    if (r.ok) go({ project: projectId, w: r.workspace, mode: 'build' });
    else toast(r.text, { tone: 'warn' });
  },
  park: (w) => say(actions.park(w.projectId, w.wsId), 'Parked.'),
  openChanges: () => toast('The changes list opens here in the full app.'),
  openSpotlight: () => toast('Cmd K opens here in the full app.'),
};
let handlers: ShellHandlers = defaults;
// The shell's dialogs and the spotlight install their handlers separately: each call adds to what is there.
const installed: Partial<ShellHandlers>[] = [];
const rebuild = (): void => {
  handlers = Object.assign({}, defaults, ...installed);
};
/** The shell installs its real dialogs here. Returns a function that takes these handlers out again. */
export function setShellHandlers(next: Partial<ShellHandlers>): () => void {
  installed.push(next);
  rebuild();
  return () => {
    const i = installed.indexOf(next);
    if (i >= 0) installed.splice(i, 1);
    rebuild();
  };
}
/** The shared flows. Each opens the same dialog whichever mode calls it. */
export const shell = {
  save: (w: Where) => handlers.save(w),
  share: (w: Where) => handlers.share(w),
  signOff: (w: Where) => handlers.signOff(w),
  updateFromMain: (w: Where) => handlers.updateFromMain(w),
  pull: (w: Where) => handlers.pull(w),
  startWork: (projectId: ProjectId, ticketKey: TicketKey, preset?: { agent?: AgentKind | null }) => handlers.startWork(projectId, ticketKey, preset),
  park: (w: Where) => handlers.park(w),
  openChanges: (w: Where) => handlers.openChanges(w),
  openSpotlight: (text?: string) => handlers.openSpotlight(text),
};

// ───────────────────────────── selection (what the assistant starts from) ─────────────────────────────

export interface Selection {
  node?: NodeId;
  route?: RoutePath;
  /** What to call it in a chip: "Pro button". */
  label?: string;
}
let selection: Selection | null = null;
/** The workspace the selection was made in. */
let selectedIn = '';
const selectionListeners = new Set<() => void>();
/** The workspace the address points at, as one key. */
function placeNow(): string {
  const route = currentRoute();
  const p = route.project ? getState().projects[route.project] : undefined;
  return p ? `${p.id}|${resolveWorkspace(p, route.w).wsId}` : '';
}
/**
 * Modes report what is selected, so Cmd K and Build's composer can start from it. Pass null to clear.
 * The selection is of a workspace: it stays when you leave the mode it was made in (select the Pro
 * button in Design, ask about it in Build), and goes when the workspace changes or the element stops
 * existing there (see `useSelectionGuard`).
 */
export function setSelection(next: Selection | null): void {
  if (next) selectedIn = placeNow();
  if (selection?.node === next?.node && selection?.route === next?.route && selection?.label === next?.label) return;
  selection = next;
  selectionListeners.forEach((fn) => fn());
}
/** The workspace (as `project|workspace`) the selection belongs to. */
export const selectionPlace = (): string => selectedIn;
export const getSelection = (): Selection | null => selection;
export const useSelection = (): Selection | null =>
  useSyncExternalStore((fn) => (selectionListeners.add(fn), () => void selectionListeners.delete(fn)), getSelection, getSelection);

// ───────────────────────────── Cmd K entries from modes ─────────────────────────────

export interface SpotlightItem {
  id: string;
  /** Section it is listed under. */
  group: 'Go to' | 'Actions' | 'Tickets' | 'Workspaces' | 'Screens' | 'Tests' | 'Tables' | 'Files';
  title: string;
  hint?: string;
  icon?: ReactNode;
  keywords?: string;
  run: () => void;
}
const sources = new Map<string, () => SpotlightItem[]>();
/** A mode offers entries to Cmd K while it is on screen. */
export function useSpotlightSource(id: string, items: () => SpotlightItem[], deps: DependencyList): void {
  useEffect(() => {
    sources.set(id, items);
    return () => void sources.delete(id);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id, ...deps]);
}
export const spotlightItems = (): SpotlightItem[] => [...sources.values()].flatMap((get) => get());
