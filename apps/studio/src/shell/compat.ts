/**
 * The store actions the shell uses that are being added while the shell is built (teammates,
 * theme, park with a reason, plan-first start). Each is called when it exists and has a plain
 * fallback when it does not, so the shell works against either version of the store.
 */
import { useEffect } from 'react';
import { incomingCommits } from '@/model/git';
import type { AgentKind, PersonId, Project, ProjectId, TicketKey, WorkspaceId } from '@/model/types';
import { behindBase } from '@/model/workspace';
import { getState, setUi, useStudio } from '@/store';
import * as actions from '@/store/actions';
import { authorWords, firstName } from './words';

const extra = actions as unknown as Record<string, unknown>;
const fn = (name: string): ((...args: any[]) => any) | undefined => (typeof extra[name] === 'function' ? (extra[name] as (...args: any[]) => any) : undefined);

export interface Outcome {
  ok: boolean;
  reason?: string;
  text?: string;
}
const outcome = (res: unknown, fallback?: string): Outcome => {
  if (typeof res === 'boolean') return res ? { ok: true } : { ok: false, text: fallback };
  if (res && typeof res === 'object' && 'ok' in res) {
    const r = res as { ok: unknown; reason?: unknown; text?: unknown };
    return { ok: !!r.ok, reason: typeof r.reason === 'string' ? r.reason : undefined, text: typeof r.text === 'string' ? r.text : r.ok ? undefined : fallback };
  }
  return { ok: res !== false && res !== null, text: fallback };
};

// ───────────────────────────── teammates ─────────────────────────────

export interface TeammateAction {
  id: string;
  label: string;
  /** Who does it, when the store says so. */
  who?: string;
  disabled: boolean;
  /** Why it cannot be done now. */
  reason?: string;
}
/** What the demo's teammates can do right now, for the demo menu. Empty when the store has none. */
export function teammateActions(projectId: ProjectId): TeammateAction[] {
  const forProject = fn('teammateActionsFor');
  const raw: unknown = forProject ? forProject(projectId) : extra.TEAMMATE_ACTIONS;
  const list: any[] = Array.isArray(raw) ? raw : raw && typeof raw === 'object' ? Object.entries(raw as object).map(([id, v]) => ({ id, ...(v as object) })) : [];
  return list
    .filter((e) => e && typeof e === 'object')
    .map((e) => {
      const available = e.available ?? e.enabled ?? e.can ?? (e.ok !== undefined ? e.ok : e.disabled !== undefined ? !e.disabled : true);
      const reason = e.reason ?? e.why ?? e.disabledReason ?? (available ? undefined : (e.text ?? e.hint));
      return { id: String(e.id ?? e.key ?? e.label), label: String(e.label ?? e.title ?? e.id), who: typeof e.who === 'string' ? e.who : typeof e.by === 'string' ? e.by : undefined, disabled: !available, reason: !available && typeof reason === 'string' ? reason : undefined };
    });
}
/** Has a teammate do one of those things. */
export function runTeammate(projectId: ProjectId, id: string): Outcome {
  const run = fn('teammate');
  return run ? outcome(run(projectId, id), 'That is not possible right now.') : { ok: false, text: 'Teammate actions are not available in this build.' };
}

const andList = (words: string[]): string => (words.length < 2 ? (words[0] ?? '') : `${words.slice(0, -1).join(', ')} and ${words.at(-1)}`);
const lowerFirst = (text: string): string => text.charAt(0).toLowerCase() + text.slice(1);

/**
 * What a teammate's action did, as news ("Maya signed off ACME-149: #131 is merged into main"), read
 * from the project before and after it, so the toast says what happened and not the button's words.
 */
export function teammateNews(id: string, before: Project, after: Project, me: PersonId): { text: string; description?: string } | undefined {
  const fresh = after.activity.filter((a) => !before.activity.some((b) => b.id === a.id));
  const ws = (key: string) => Object.values(after.workspaces).find((w) => w.ticket === key);
  switch (id) {
    case 'maya-pushes-151': {
      const w = ws('ACME-151');
      const pushed = fresh.find((a) => a.kind === 'commit');
      const message = pushed && /"(.*)"/.exec(pushed.text)?.[1];
      const n = w ? incomingCommits(after, w.branch).length : 0;
      return { text: `${firstName(after, 'u-maya')} pushed ${message ? `"${message}"` : 'a commit'} to ACME-151`, description: n ? `It is ${n === 1 ? 'one commit' : `${n} commits`} to pull on ${w!.branch}.` : undefined };
    }
    case 'maya-signs-off-149': {
      const pr = before.workspaces['acme-149']?.pr ?? ws('ACME-149')?.pr;
      // Every branch you can see that is behind now, teammates' and cloud agents' too: the list the switcher and Overview show.
      const behind = [...new Set(behindBase(after, me).map((w) => w.ticket ?? w.title))];
      return { text: `${firstName(after, 'u-maya')} signed off ACME-149: ${pr !== undefined ? `#${pr} is` : 'it is'} merged into ${after.baseBranch}`, description: behind.length ? `${andList(behind)} ${behind.length === 1 ? 'is' : 'are'} behind ${after.baseBranch} now.` : undefined };
    }
    case 'ana-reviews-142': {
      const pr = ws('ACME-142')?.pr;
      const note = pr !== undefined ? after.prs[pr]?.reviews.find((r) => r.by === 'u-ana' && r.state === 'changes-requested')?.note : undefined;
      return { text: `${firstName(after, 'u-ana')} asked for a change on ${pr !== undefined ? `#${pr}` : 'ACME-142'}`, description: note ? `"${note}"` : undefined };
    }
    case 'ci-finishes': {
      const done = Object.values(before.prs).filter((pr) => pr.state === 'open' && pr.checks.some((c) => c.status === 'pending')).map((pr) => after.prs[pr.number] ?? pr);
      if (!done.length) return undefined;
      const words = done.map((pr) => {
        const failing = pr.checks.filter((c) => c.status === 'fail').length;
        return `#${pr.number}: ${failing ? `${failing} of ${pr.checks.length} ${failing === 1 ? 'fails' : 'fail'}` : `all ${pr.checks.length} pass`}`;
      });
      return { text: `CI finished the checks on ${andList(done.map((pr) => `#${pr.number}`))}`, description: `${words.join('. ')}.` };
    }
    default: {
      const news = fresh[0];
      return news ? { text: `${authorWords(after, news.by, me)}: ${lowerFirst(news.text)}` } : undefined;
    }
  }
}

// ───────────────────────────── park, start work ─────────────────────────────

/** Park. The newer store refuses with a reason (unsaved changes); the older one just parks. */
export function park(projectId: ProjectId, wsId: WorkspaceId): Outcome {
  const ws = getState().projects[projectId]?.workspaces[wsId];
  if (!ws) return { ok: false, text: 'This is no longer here.' };
  const res = outcome((actions.park as (p: ProjectId, w: WorkspaceId) => unknown)(projectId, wsId), 'This workspace cannot be parked.');
  if (res.ok && getState().projects[projectId]?.workspaces[wsId]?.status !== 'parked') return { ok: false, text: 'This workspace cannot be parked.' };
  return res;
}

export type StartWorkResult = ReturnType<typeof actions.startWork>;
/** Start work, with "Plan first" when the store knows it. */
export function startWork(projectId: ProjectId, key: TicketKey, opts: { agent: AgentKind | null; planOnly?: boolean }): StartWorkResult {
  return (actions.startWork as (p: ProjectId, k: TicketKey, o: object) => StartWorkResult)(projectId, key, opts);
}

// ───────────────────────────── theme ─────────────────────────────

export type Theme = 'system' | 'light' | 'dark';
const asTheme = (v: unknown): Theme => (v === 'light' || v === 'dark' ? v : 'system');
/** The theme you picked. Kept in the store, so it survives a reload. */
const themeOf = (s: ReturnType<typeof getState>): Theme => asTheme((s as any).theme ?? (s.demo as any)?.theme ?? s.ui.theme);
export const useTheme = (): Theme => useStudio(themeOf);
/** The theme right now, read outside React. */
export const currentTheme = (): Theme => themeOf(getState());
export function setTheme(theme: Theme): void {
  const set = fn('setTheme');
  if (set) set(theme);
  else setUi('theme', theme === 'system' ? undefined : theme);
}
/** Puts the theme on <html data-theme>, where the stylesheet looks for it. */
export function useThemeAttribute(): void {
  const theme = useTheme();
  useEffect(() => {
    const root = document.documentElement;
    if (theme === 'system') root.removeAttribute('data-theme');
    else root.setAttribute('data-theme', theme);
  }, [theme]);
}
