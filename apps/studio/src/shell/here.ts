/**
 * Where you are: the project, the workspace and the ticket the address names, resolved against
 * the store. Every mode starts from `useHere()`.
 */
import { useMemo } from 'react';
import { baseWorkspace, workspaceOfTicket } from '@/model/workspace';
import type { Context, PersonId, Project, ProjectId, TicketKey, WorkspaceId } from '@/model/types';
import { useContextFor, useMe, useProject } from '@/store';
import { useRoute } from './router';
import type { Mode, Route } from './router';

export interface Here {
  projectId: ProjectId;
  project: Project;
  /** The workspace being shown. Base when the address names a ticket whose work has not started. */
  wsId: WorkspaceId;
  /** The ticket in focus, if any. */
  ticketKey?: TicketKey;
  /** project, workspace, ticket, spec (Built), now, editable. */
  ctx: Context;
  me: PersonId;
  mode: Mode;
  route: Route;
}

/** Turns the workspace part of an address into a workspace id and a ticket in focus. */
export function resolveWorkspace(p: Project, w: string | undefined): { wsId: WorkspaceId; ticketKey?: TicketKey } {
  const baseId = baseWorkspace(p).id;
  if (!w) return { wsId: baseId };
  const ws = p.workspaces[w];
  if (ws && ws.status !== 'discarded') return { wsId: ws.id, ticketKey: ws.ticket };
  const key = Object.keys(p.tickets).find((k) => k.toLowerCase() === w.toLowerCase());
  if (key) {
    const live = workspaceOfTicket(p, key);
    return live ? { wsId: live.id, ticketKey: key } : { wsId: baseId, ticketKey: key };
  }
  return { wsId: baseId };
}

/** Undefined on the projects home or when the project in the address does not exist. */
export function useHereMaybe(): Here | undefined {
  const route = useRoute();
  const project = useProject(route.project);
  const me = useMe();
  const ids = useMemo(() => (project ? resolveWorkspace(project, route.w) : undefined), [project, route.w]);
  const ctx = useContextFor(route.project ?? '', ids?.wsId, ids?.ticketKey);
  return useMemo(
    () => (project && ids && ctx && route.mode ? { projectId: project.id, project, wsId: ids.wsId, ticketKey: ids.ticketKey, ctx, me, mode: route.mode, route } : undefined),
    [project, ids, ctx, me, route],
  );
}
/** For use inside a mode: there is always a project there. */
export function useHere(): Here {
  const here = useHereMaybe();
  if (!here) throw new Error('useHere() outside a project');
  return here;
}
