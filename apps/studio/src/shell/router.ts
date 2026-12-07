/**
 * Addresses. Every screen's address names the project and the workspace, so a link always opens
 * the same thing and switching mode can never lose the branch.
 *
 *   #/                                             projects
 *   #/p/<project>/overview[/<sub>...]              whole project
 *   #/p/<project>/w/<workspace>/<mode>[/<sub>...]  one workspace; <workspace> is a workspace id
 *                                                  ('main', 'acme-151', 'brand-refresh') or a ticket
 *                                                  key whose work has not started ('acme-166')
 * `sub` and `params` (after ?) belong to the mode.
 *
 * Addresses that moved still open what they named: `w/<workspace>/design/tours[/<id>]` (demos were
 * Design's Tours) is `w/<workspace>/demo[/<id>]`.
 */
import { createElement, useSyncExternalStore } from 'react';
import type { AnchorHTMLAttributes, MouseEvent } from 'react';
import { getState } from '@/store';
import type { ProjectId } from '@/model/types';

export type Mode = 'overview' | 'build' | 'design' | 'test' | 'demo' | 'backend';
export const MODES: Mode[] = ['overview', 'build', 'design', 'test', 'demo', 'backend'];
export const MODE_LABEL: Record<Mode, string> = { overview: 'Overview', build: 'Build', design: 'Design', test: 'Test', demo: 'Demo', backend: 'Backend' };

export interface Route {
  /** Undefined on the projects home. */
  project?: ProjectId;
  /** The workspace part of the address. Undefined on the home and on Overview. */
  w?: string;
  /** Undefined on the projects home. */
  mode?: Mode;
  sub: string[];
  params: Record<string, string>;
}
/** Where to go, relative to where you are. Anything left out stays as it is. */
export interface To {
  home?: boolean;
  project?: ProjectId;
  w?: string;
  mode?: Mode;
  sub?: string[];
  /** Replaces the params. Left out: kept when mode and workspace stay the same, else cleared. */
  params?: Record<string, string | undefined>;
}

const enc = encodeURIComponent;
const dec = (s: string) => {
  try { return decodeURIComponent(s); } catch { return s; }
};

const MOVED = /^(#?\/p\/[^/?]+\/w\/[^/?]+)\/design\/tours(?=[/?]|$)/;
/** Where an address from before a move is now, or undefined when it did not move. */
export const movedAddress = (hash: string): string | undefined => (MOVED.test(hash) ? hash.replace(MOVED, '$1/demo') : undefined);

export function parse(hash: string): Route {
  const raw = (movedAddress(hash) ?? hash).replace(/^#/, '');
  const [path = '', query = ''] = raw.split('?');
  const seg = path.split('/').filter(Boolean).map(dec);
  const params: Record<string, string> = {};
  for (const pair of query.split('&')) {
    if (!pair) continue;
    const i = pair.indexOf('=');
    params[dec(i < 0 ? pair : pair.slice(0, i))] = i < 0 ? '' : dec(pair.slice(i + 1));
  }
  if (seg[0] !== 'p' || !seg[1]) return { sub: [], params };
  const project = seg[1];
  if (seg[2] === 'w' && seg[3]) {
    const mode = (MODES as string[]).includes(seg[4] ?? '') && seg[4] !== 'overview' ? (seg[4] as Mode) : 'build';
    return { project, w: seg[3].toLowerCase(), mode, sub: seg.slice(5), params };
  }
  return { project, mode: 'overview', sub: seg[2] === 'overview' ? seg.slice(3) : [], params };
}

export function format(r: Route): string {
  if (!r.project || !r.mode) return '#/';
  const q = Object.entries(r.params).filter(([, v]) => v !== undefined && v !== '').map(([k, v]) => `${enc(k)}=${enc(v)}`).join('&');
  const head = r.mode === 'overview' || !r.w ? `#/p/${enc(r.project)}/overview` : `#/p/${enc(r.project)}/w/${enc(r.w)}/${r.mode}`;
  return head + r.sub.map((s) => '/' + enc(s)).join('') + (q ? '?' + q : '');
}

/** The workspace a project was last on, or its base. */
export function lastWorkspaceOf(project: ProjectId): string {
  const s = getState();
  const last = s.lastWorkspace[project];
  const p = s.projects[project];
  if (last && p?.workspaces[last] && p.workspaces[last]!.status !== 'discarded') return last;
  return Object.values(p?.workspaces ?? {}).find((w) => w.kind === 'base')?.id ?? 'main';
}

export function resolve(cur: Route, to: To): Route {
  if (to.home) return { sub: [], params: {} };
  const project = to.project ?? cur.project;
  if (!project) return { sub: [], params: {} };
  const sameProject = project === cur.project;
  const mode: Mode = to.mode ?? (to.w && (!cur.mode || cur.mode === 'overview') ? 'build' : (sameProject ? cur.mode : undefined)) ?? 'overview';
  const w = mode === 'overview' ? undefined : (to.w ?? (sameProject ? cur.w : undefined) ?? lastWorkspaceOf(project)).toLowerCase();
  const same = sameProject && mode === cur.mode && w === cur.w;
  // Demo keeps the open demo (and its step) when only the workspace changes, to compare it on two branches.
  const across = sameProject && mode === cur.mode && mode === 'demo' && w !== cur.w && to.sub === undefined && to.params === undefined;
  const sub = to.sub ?? (same || across ? cur.sub : []);
  const keep = same && to.sub === undefined;
  const params: Record<string, string> = {};
  const from = to.params ?? (keep ? cur.params : across && cur.params.step ? { step: cur.params.step } : {});
  for (const [k, v] of Object.entries(from)) if (v !== undefined && v !== '') params[k] = v;
  return { project, w, mode, sub, params };
}

let cache: { hash: string; route: Route } | undefined;
export function currentRoute(): Route {
  const hash = typeof location === 'undefined' ? '' : location.hash;
  if (!cache || cache.hash !== hash) cache = { hash, route: parse(hash) };
  return cache.route;
}
const subscribe = (fn: () => void) => {
  window.addEventListener('hashchange', fn);
  return () => window.removeEventListener('hashchange', fn);
};
/** The current address, parsed. Stable identity until the address changes. */
export const useRoute = (): Route => useSyncExternalStore(subscribe, currentRoute, currentRoute);

export const href = (to: To): string => format(resolve(currentRoute(), to));
export function go(to: To, opts: { replace?: boolean } = {}): void {
  const next = href(to);
  if (next === location.hash) return;
  if (opts.replace) {
    history.replaceState(null, '', next);
    window.dispatchEvent(new HashChangeEvent('hashchange'));
  } else location.hash = next;
}
/** Sets one or more params of the current address without adding a history entry. */
export const setParams = (patch: Record<string, string | undefined>): void => go({ params: { ...currentRoute().params, ...patch } }, { replace: true });

/** A real link: works with a click, a middle click and "copy link". */
export function A({ to, onClick, ...rest }: { to: To } & Omit<AnchorHTMLAttributes<HTMLAnchorElement>, 'href'>) {
  return createElement('a', {
    ...rest,
    href: href(to),
    onClick: (e: MouseEvent<HTMLAnchorElement>) => {
      onClick?.(e);
      if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey) return;
      e.preventDefault();
      go(to);
    },
  });
}
