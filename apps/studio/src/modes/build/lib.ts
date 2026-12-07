/**
 * Small pure helpers for Build: names, times, the one state line of a work item, and file diffs
 * of commits (cached, because commits never change).
 */
import { specAt } from '@/model/git';
import { AGENTS } from '@/model/types';
import type { AgentKind, Author, Commit, FileDiff, Person, PersonId, Project, Time, WorkspaceSummary } from '@/model/types';
import { currentRoute, go } from '@/shell/router';
import { fileDiffs } from '@/sim/files';
import type { Tone } from '@/ui';

export const TABS = ['chat', 'brief', 'plan', 'compare', 'map'] as const;
export type BuildTab = (typeof TABS)[number];
export const tabOf = (sub: string[]): BuildTab => ((TABS as readonly string[]).includes(sub[0] ?? '') ? (sub[0] as BuildTab) : 'chat');

/** Opens a tab of Build and keeps the rest of the address (the preview's screen, the open details). */
export const openTab = (tab: BuildTab): void => go({ sub: [tab], params: currentRoute().params });

export const DETAILS = ['changes', 'terminal', 'files'] as const;
export type DetailsTab = (typeof DETAILS)[number];
export const detailsOf = (params: Record<string, string>): DetailsTab | undefined => ((DETAILS as readonly string[]).includes(params.details ?? '') ? (params.details as DetailsTab) : undefined);

export const personOf = (p: Project, id: PersonId | undefined): Person | undefined => p.people.find((x) => x.id === id);
export const firstName = (p: Project, id: PersonId | undefined): string => (personOf(p, id)?.name ?? 'A teammate').split(' ')[0]!;
export const agentLabel = (agent: AgentKind): string => AGENTS[agent].label;
/** "You", a teammate's name, an agent's name, or CI. */
export function authorLabel(p: Project, a: Author, me: PersonId): string {
  if (a.kind === 'person') return a.id === me ? 'You' : (personOf(p, a.id)?.name ?? 'A teammate');
  return a.kind === 'agent' ? agentLabel(a.agent) : 'CI';
}
export const plural = (n: number, one: string, many = `${one}s`): string => `${n} ${n === 1 ? one : many}`;

// ───────────────────────────── time ─────────────────────────────

const two = (n: number): string => String(n).padStart(2, '0');
const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const dayStart = (t: Time): number => {
  const d = new Date(t);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
};
export const clock = (t: Time): string => `${two(new Date(t).getHours())}:${two(new Date(t).getMinutes())}`;
export function dayLabel(t: Time, now: Time = Date.now()): string {
  const days = Math.round((dayStart(now) - dayStart(t)) / 86_400_000);
  if (days <= 0) return 'Today';
  if (days === 1) return 'Yesterday';
  const d = new Date(t);
  return days < 7 ? DAYS[d.getDay()]! : `${d.getDate()} ${MONTHS[d.getMonth()]}`;
}
/** "Today 14:05", "Yesterday 09:30", "Mon 16:12". */
export const stamp = (t: Time, now: Time = Date.now()): string => `${dayLabel(t, now)} ${clock(t)}`;
export const sameDay = (a: Time, b: Time): boolean => dayStart(a) === dayStart(b);

// ───────────────────────────── diffs ─────────────────────────────

const commitDiffs = new WeakMap<Commit, FileDiff[]>();
/** The files one commit changes, against its parent. */
export function diffsOfCommit(p: Project, commit: Commit): FileDiff[] {
  let hit = commitDiffs.get(commit);
  if (!hit) commitDiffs.set(commit, (hit = fileDiffs(commit.changes, specAt(p, commit.parent))));
  return hit;
}
/** "4 files, +86 −12" */
export function diffSummary(files: readonly Pick<FileDiff, 'added' | 'removed'>[]): string {
  const added = files.reduce((n, f) => n + f.added, 0);
  const removed = files.reduce((n, f) => n + f.removed, 0);
  return `${plural(files.length, 'file')}, +${added} −${removed}`;
}

// ───────────────────────────── the state line ─────────────────────────────

export interface StateLine {
  text: string;
  tone: Tone;
  pulse?: boolean;
}
/** Who was asked to review the pull request and has not answered yet, by first name. */
export function reviewersWaited(p: Project, s: WorkspaceSummary, me: PersonId): string[] {
  const pr = s.pr ? p.prs[s.pr.number] : undefined;
  return (pr?.reviews ?? []).filter((r) => r.state === 'requested' && r.by !== me).map((r) => firstName(p, r.by));
}
/**
 * Work that may be signed off but is not ready yet: its checks are still running, or a review someone
 * was asked for has not come in. Sign off stays possible (the dialog warns), it is just not the next step.
 */
export function signOffWait(p: Project, s: WorkspaceSummary): StateLine | undefined {
  if (s.waiting?.kind !== 'sign-off' || s.pr?.state !== 'open') return undefined;
  const asked = reviewersWaited(p, s, s.owner);
  if (asked.length === 1) return { text: `Waiting for ${asked[0]}'s review`, tone: 'blue' };
  if (asked.length > 1) return { text: `Waiting for reviews from ${asked.slice(0, -1).join(', ')} and ${asked.at(-1)}`, tone: 'blue' };
  if (s.pr.checks === 'pending') return { text: 'Checks running', tone: 'blue', pulse: true };
  return undefined;
}
/** What a workspace is doing, in a few words: the same words in the list, the header and the action bar. */
export function stateLine(p: Project, s: WorkspaceSummary): StateLine {
  const owner = firstName(p, s.owner);
  const pr = s.pr ? ` · pull request #${s.pr.number}` : '';
  if (s.status === 'merged') return { text: s.pr ? `Merged · pull request #${s.pr.number}` : 'Merged', tone: 'ok' };
  if (s.status === 'discarded') return { text: 'Discarded', tone: 'neutral' };
  if (s.status === 'parked') return { text: 'Parked', tone: 'neutral' };
  const w = s.waiting;
  if (w?.kind === 'answer' || s.agent?.status === 'question') return { text: 'Has a question', tone: 'warn' };
  if (w?.kind === 'approve-plan' || s.agent?.status === 'plan-review') return { text: s.runs === 'preview' ? `${owner}'s plan to approve` : 'Plan to approve', tone: 'violet' };
  if (w?.kind === 'review') return { text: `${owner}'s branch · review requested`, tone: 'accent' };
  if (w?.kind === 'conflict') return { text: w.text, tone: 'bad' };
  if (w?.kind === 'sign-off') return signOffWait(p, s) ?? { text: 'Ready to sign off', tone: 'ok' };
  if (s.agent?.status === 'working') return { text: s.runs === 'cloud' ? 'Cloud agent working' : 'Agent working', tone: 'blue', pulse: true };
  if (s.runs === 'preview') return { text: `${owner}'s branch${pr}`, tone: 'neutral' };
  if (s.agent?.status === 'stopped') return { text: 'Agent stopped', tone: 'warn' };
  if (s.incoming) return { text: `${plural(s.incoming, 'incoming commit')}`, tone: 'blue' };
  if (s.unsaved) return { text: `${s.unsaved} unsaved`, tone: 'warn' };
  if (s.pr?.state === 'open') return { text: `Shared${pr}`, tone: 'blue' };
  if (s.agent?.status === 'done') return { text: s.runs === 'cloud' ? 'Cloud agent finished' : 'Agent finished', tone: 'ok' };
  return s.ahead ? { text: 'In progress', tone: 'blue' } : { text: 'No changes yet', tone: 'neutral' };
}
