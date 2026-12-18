/**
 * Overview's part of the address:
 *
 *   #/p/<project>/overview[/table|/milestones]?q=&who=&type=&prio=&branch=1&show=&ticket=&sort=
 *
 *   q       search text
 *   who     assignee: me, a person id, agent (the Robodev agent) or none; left out = everyone
 *   type    feature | bug | error | plan
 *   prio    highest | high | medium | low | lowest
 *   branch  1 = only tickets whose work has a branch
 *   show    the tile that filters: agents | waiting | prs | tests | plans | behind
 *           ("Needs me" in the filter bar is show=waiting)
 *   ticket  the ticket whose drawer is open
 *   sort    table column, with a leading - for descending
 */
import type { Priority, TicketKey, TicketType } from '@/model/types';
import { currentRoute, go, setParams } from '@/shell/router';
import type { Route } from '@/shell/router';
import { PRIORITIES, SHOWS, TYPES, inShow } from './facts';
import type { Show, TicketFacts } from './facts';

export type View = 'board' | 'table' | 'milestones';
export const VIEWS: View[] = ['board', 'table', 'milestones'];

export interface Filters {
  q: string;
  /** '' = everyone. */
  who: string;
  type: TicketType | '';
  prio: Priority | '';
  branch: boolean;
  show: Show | '';
}
export interface Sort {
  key: string;
  desc: boolean;
}
export interface Address {
  view: View;
  filters: Filters;
  ticket?: TicketKey;
  sort: Sort;
  /** Any filter is on. */
  filtered: boolean;
}

export function readAddress(route: Route): Address {
  const p = route.params;
  const view = (VIEWS as string[]).includes(route.sub[0] ?? '') ? (route.sub[0] as View) : 'board';
  const filters: Filters = {
    q: p.q ?? '',
    who: p.who ?? '',
    type: (TYPES as string[]).includes(p.type ?? '') ? (p.type as TicketType) : '',
    prio: (PRIORITIES as string[]).includes(p.prio ?? '') ? (p.prio as Priority) : '',
    branch: p.branch === '1',
    show: (SHOWS as string[]).includes(p.show ?? '') ? (p.show as Show) : '',
  };
  const sort = p.sort ?? 'key';
  return {
    view, filters, ticket: p.ticket ? p.ticket.toUpperCase() : undefined,
    sort: sort.startsWith('-') ? { key: sort.slice(1), desc: true } : { key: sort, desc: false },
    filtered: !!(filters.q || filters.who || filters.type || filters.prio || filters.branch || filters.show),
  };
}

/** Filters, the open ticket and the sort are view state: they replace the address instead of adding to history. */
export const setFilter = (patch: Partial<Record<'q' | 'who' | 'type' | 'prio' | 'branch' | 'show' | 'ticket' | 'sort', string | undefined>>): void => setParams(patch);
export const clearFilters = (): void => setParams({ q: undefined, who: undefined, type: undefined, prio: undefined, branch: undefined, show: undefined });
export const openTicket = (key: TicketKey | undefined): void => setParams({ ticket: key });
/** Board, Table or Milestones: a place of its own, so Back returns to the view you came from. */
export const setView = (view: View): void => go({ sub: view === 'board' ? [] : [view], params: currentRoute().params });

/** `who=me` means the person looking, so a link with it reads right for every viewer. */
export function matches(f: TicketFacts, filters: Filters): boolean {
  const t = f.ticket;
  const who = filters.who;
  if (who === 'me' ? !f.mine : who === 'agent' ? !f.robodev : who === 'none' ? t.assignees.length > 0 || f.robodev : who ? !t.assignees.includes(who) : false) return false;
  if (filters.type && t.type !== filters.type) return false;
  if (filters.prio && t.priority !== filters.prio) return false;
  if (filters.branch && !f.space && !t.branch) return false;
  if (filters.show && !inShow(f, filters.show)) return false;
  const q = filters.q.trim().toLowerCase();
  if (q && !`${t.key} ${t.title} ${t.summary} ${f.space?.ws.branch ?? t.branch ?? ''} ${f.people.map((p) => p.name).join(' ')}`.toLowerCase().includes(q)) return false;
  return true;
}
