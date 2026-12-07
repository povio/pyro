/**
 * Asking the assistant from Cmd K: one turn is a question, the store's answer, and exactly what
 * that answer changed, so "Undo" takes back those changes and nothing else.
 */
import type { Change, Editable, Json, Path, Project, ProjectId, WorkspaceId } from '@/model/types';
import { baseWorkspace } from '@/model/workspace';
import { getState } from '@/store';
import * as actions from '@/store/actions';
import { ask } from '@/store/assistant';
import type { AskResult } from '@/store/assistant';
import { edit, unlock } from '../api';
import type { Selection, Where } from '../api';
import { resolveWorkspace } from '../here';
import type { Here } from '../here';
import { currentRoute } from '../router';

interface Made {
  id: string;
  /** Set when the change was folded into an earlier unsaved change of the same value: undo puts that value back. */
  restore?: { path: Path; value: Json | undefined };
}
export interface Turn {
  id: number;
  question: string;
  result: AskResult;
  /** Where it was asked. Null on the projects home. */
  where: Where | null;
  /** What to call that workspace: "ACME-151", "main". */
  place: string;
  made: Made[];
  /** Workspaces the answer started (a variant). */
  created: WorkspaceId[];
  /** What to offer when the workspace could not be edited. */
  offer?: Editable;
  undone?: boolean;
  /** Set once the offer was taken and the edit carried over. */
  carried?: { wsId: WorkspaceId; place: string; branch: string; made: Made[] };
  /** On the projects home: the projects to open. */
  projects?: { id: ProjectId; name: string }[];
}

const workingOf = (projectId: ProjectId, wsId: WorkspaceId): Change[] => getState().projects[projectId]?.workspaces[wsId]?.working ?? [];
const placeOf = (p: Project | undefined, wsId: WorkspaceId): string => {
  const ws = p?.workspaces[wsId];
  return ws ? (ws.ticket && ws.kind === 'ticket' ? ws.ticket : ws.title) : wsId;
};
function madeBetween(before: Change[], after: Change[]): Made[] {
  return after
    .filter((c) => !before.includes(c))
    .map((c) => {
      const earlier = before.find((b) => b.id === c.id);
      return earlier ? { id: c.id, restore: { path: c.path, value: earlier.after } } : { id: c.id };
    });
}

let nextId = 1;

export function runAsk(here: Here, text: string, opts: { workspace: boolean; selection: Selection | null }): Turn {
  const { projectId } = here;
  const wsId = opts.workspace ? here.wsId : baseWorkspace(here.project).id;
  const where: Where = { projectId, wsId, ...(opts.workspace && here.ticketKey ? { ticketKey: here.ticketKey } : {}) };
  const before = workingOf(projectId, wsId);
  const spaces = new Set(Object.keys(here.project.workspaces));
  const sel = opts.workspace && opts.selection ? { ...(opts.selection.node ? { node: opts.selection.node } : {}), ...(opts.selection.route ? { route: opts.selection.route } : {}) } : {};
  const result = ask(projectId, wsId, text, sel);
  const p = getState().projects[projectId];
  const focusOffer = opts.workspace && !here.ctx.editable.ok && here.ctx.editable.offer === 'start-work' ? here.ctx.editable : undefined;
  return {
    id: nextId++, question: text, result, where, place: placeOf(p, wsId),
    made: madeBetween(before, workingOf(projectId, wsId)),
    created: Object.keys(p?.workspaces ?? {}).filter((id) => !spaces.has(id)),
    ...(result.editable && !result.editable.ok ? { offer: focusOffer ?? result.editable } : {}),
  };
}

/** Asked on the projects home: the assistant works inside a project, so it offers the projects. */
export function homeTurn(text: string): Turn {
  const s = getState();
  const projects = s.projectOrder.map((id) => s.projects[id]).filter((p): p is Project => !!p).slice(0, 4).map((p) => ({ id: p.id, name: p.name }));
  return {
    id: nextId++, question: text, where: null, place: '', made: [], created: [], projects,
    result: { answer: projects.length ? 'I work inside a project: on its screens, data and tests, in the workspace you are in. Open one and ask again.' : 'I work inside a project. Add one first, then ask from there.' },
  };
}

function takeBack(projectId: ProjectId, wsId: WorkspaceId, made: Made[]): void {
  const plain = made.filter((m) => !m.restore).map((m) => m.id);
  for (const m of made) if (m.restore) actions.change(projectId, wsId, m.restore);
  if (!plain.length) return;
  // The usual case: they are the newest unsaved changes, so Undo (and Redo) is the honest way back.
  const tail = workingOf(projectId, wsId).slice(-plain.length).map((c) => c.id);
  if (tail.length === plain.length && tail.every((id, i) => id === plain[i])) for (let i = 0; i < plain.length; i++) actions.undo(projectId, wsId);
  else actions.discardChanges(projectId, wsId, plain);
}

/** Takes back what a turn did: its unsaved changes, or the variant it started. */
export function undoTurn(turn: Turn): void {
  if (!turn.where) return;
  const { projectId, wsId } = turn.where;
  if (turn.carried) takeBack(projectId, turn.carried.wsId, turn.carried.made);
  else if (turn.created.length) for (const id of turn.created) actions.discardWorkspace(projectId, id);
  else takeBack(projectId, wsId, turn.made);
}

/**
 * Takes the offer of a refused edit (start a branch, start work, open locally, resume) through the
 * shell's standard dialog, and carries the edit over. Resolves what was carried, 'ask-again' when
 * there was no edit to carry (the question is asked again where it can now be done), or null when
 * the user declined.
 */
export async function takeOffer(turn: Turn): Promise<Turn['carried'] | 'ask-again' | null> {
  if (!turn.where || !turn.offer || turn.offer.ok) return null;
  const { projectId } = turn.where;
  const carry = turn.result.carry ?? [];
  const label = turn.question.charAt(0).toUpperCase() + turn.question.slice(1);
  const landing = (): WorkspaceId | undefined => {
    const p = getState().projects[projectId];
    return p ? resolveWorkspace(p, currentRoute().w).wsId : undefined;
  };
  const snapshot = new Map(Object.keys(getState().projects[projectId]?.workspaces ?? {}).map((id) => [id, workingOf(projectId, id)] as const));
  // Start work is offered for the ticket in focus, which the store's `change` on main cannot know: the
  // offer is taken as it stands, with the edit in hand, so its dialog says the edit comes along.
  const ok = carry.length && turn.offer.offer !== 'start-work' ? await edit(turn.where, carry, { label }) : await unlock(turn.where, turn.offer, carry, { label });
  if (!ok) return null;
  if (!carry.length) return 'ask-again';
  const wsId = landing() ?? turn.where.wsId;
  const p = getState().projects[projectId];
  return { wsId, place: placeOf(p, wsId), branch: p?.workspaces[wsId]?.branch ?? '', made: madeBetween(snapshot.get(wsId) ?? [], workingOf(projectId, wsId)) };
}

/** How many unsaved changes a turn left behind, and where. */
export function changesOf(turn: Turn): { count: number; wsId: WorkspaceId; place: string } | null {
  if (!turn.where || turn.undone) return null;
  if (turn.carried) return turn.carried.made.length ? { count: turn.carried.made.length, wsId: turn.carried.wsId, place: turn.carried.place } : null;
  if (turn.created.length) {
    const p = getState().projects[turn.where.projectId];
    const wsId = turn.created[0]!;
    const count = workingOf(turn.where.projectId, wsId).length;
    return count ? { count, wsId, place: placeOf(p, wsId) } : null;
  }
  return turn.made.length ? { count: turn.made.length, wsId: turn.where.wsId, place: turn.place } : null;
}
