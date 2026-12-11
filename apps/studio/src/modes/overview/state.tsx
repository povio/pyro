/**
 * A ticket's Studio state as marks: one per fact, each an icon with a tooltip and, for the few
 * facts that need it, two or three characters of text. The card, the table and the milestone
 * rows all draw from these, so a fact reads the same in every view.
 *
 * Only what exists is listed: a ticket nobody started has one mark, "Not started".
 */
import { ArrowDownToLine, Bot, CircleDashed, CirclePause, ClipboardCheck, ClipboardList, Cloud, FlaskConical, GitBranch, GitMerge, GitPullRequest, Laptop, Layers2, MessageCircleQuestion, Palette, PencilLine } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import type { Project, Ticket } from '@/model/types';
import { cn } from '@/ui';
import type { Tone } from '@/ui';
import { TONE_FILL, TONE_TEXT, Tip } from './bits';
import type { SpaceFacts, TicketFacts } from './facts';
import { agentWords, cap, firstName, list, placeWords, plural } from './words';

export interface MarkInfo {
  id: 'place' | 'plan' | 'agent' | 'pr' | 'tests' | 'design' | 'unsaved' | 'behind' | 'overlap';
  icon: LucideIcon;
  tone: Tone;
  /** Shown next to the icon on a card. Left out where the icon says it. */
  text?: string;
  /** A few words, for a table cell. */
  long: string;
  /** The whole fact, for the tooltip. */
  tip: string;
  pulse?: boolean;
  /** A small dot after the text: the checks of a pull request. */
  dot?: Tone;
}

function spacePlaceMark(s: SpaceFacts, p: Project): MarkInfo {
  const branch = s.ws.branch;
  // Where it runs is said in the shell's words (the switcher says the same): "Local", "Maya's branch", "Cloud agent", "Parked", "Merged".
  const where = cap(placeWords(p, s.ws, s.sum.runs));
  if (s.place === 'merged') return { id: 'place', icon: GitMerge, tone: 'violet', text: where, long: where, tip: `${where} into ${p.baseBranch} · ${branch}` };
  if (s.parked) return { id: 'place', icon: CirclePause, tone: 'neutral', text: where, long: where, tip: `${where}: the branch is kept, nothing runs · ${branch}` };
  if (s.place === 'cloud') return { id: 'place', icon: Cloud, tone: 'neutral', long: where, tip: `${where} · ${branch}` };
  if (s.place === 'preview') return { id: 'place', icon: GitBranch, tone: 'neutral', long: where, tip: `${where}, as GitHub has it · ${branch}` };
  return { id: 'place', icon: Laptop, tone: 'neutral', long: where, tip: `${where}: on this machine · ${branch}` };
}
/** Where a ticket's work runs: on this machine, a teammate's branch, a cloud agent, not started, merged. */
export function placeMark(f: TicketFacts, p: Project): MarkInfo {
  if (f.space) return spacePlaceMark(f.space, p);
  if (f.hiddenBranch) return { id: 'place', icon: GitBranch, tone: 'neutral', text: 'Started', long: "A teammate's branch", tip: `A teammate started this on ${f.hiddenBranch}. Nothing is on GitHub yet.` };
  return { id: 'place', icon: CircleDashed, tone: 'neutral', text: 'Not started', long: 'Not started', tip: 'Work has not started: there is no branch yet' };
}

function planMark(s: SpaceFacts): MarkInfo | undefined {
  const plan = s.plan;
  if (!plan) return undefined;
  if (plan.status === 'draft') return { id: 'plan', icon: ClipboardList, tone: 'violet', text: 'Draft', long: `Draft, ${plan.total}`, tip: `The plan is a draft with ${plural(plan.total, 'item')}, waiting for approval` };
  if (plan.status === 'changes-requested') return { id: 'plan', icon: ClipboardList, tone: 'warn', text: 'Changes', long: 'Changes requested', tip: 'Changes were requested on the plan' };
  if (!plan.total) return { id: 'plan', icon: ClipboardCheck, tone: 'neutral', long: 'Approved', tip: 'The plan is approved' };
  if (plan.done === plan.total) return { id: 'plan', icon: ClipboardCheck, tone: 'ok', text: `${plan.done}/${plan.total}`, long: `All ${plan.total} built`, tip: `Plan approved, all ${plural(plan.total, 'item')} built` };
  return { id: 'plan', icon: ClipboardList, tone: 'neutral', text: `${plan.done}/${plan.total}`, long: `${plan.done} of ${plan.total} built`, tip: `Plan approved, ${plan.done} of ${plural(plan.total, 'item')} built` };
}

function agentMark(s: SpaceFacts): MarkInfo | undefined {
  const a = s.agent;
  if (!a) return undefined;
  // What an agent is doing is said in the shell's words; only "done" is Overview's own (the shell says nothing for it).
  const w = agentWords(a);
  if (w) return { id: 'agent', icon: a.status === 'question' ? MessageCircleQuestion : Bot, tone: w.tone, text: cap(w.short), long: cap(w.short), tip: `${w.text}${a.status === 'working' && a.doing ? `: ${a.doing}` : a.status === 'question' ? ' for you' : ''}`, pulse: w.pulse };
  if (a.status === 'done') return { id: 'agent', icon: Bot, tone: 'ok', long: 'Done', tip: `${a.label} finished its work` };
  return undefined;
}

/** A pull request's checks in a few words: "E2E failing", "checks running", "checks pass". */
export function checksWords(s: SpaceFacts): string {
  const checks = s.pr?.checks ?? [];
  const failing = checks.filter((c) => c.status === 'fail').map((c) => c.name);
  if (failing.length) return `${list(failing)} failing`;
  const pending = checks.filter((c) => c.status === 'pending').map((c) => c.name);
  if (pending.length) return `${list(pending)} running`;
  return 'checks pass';
}
function reviewWords(s: SpaceFacts, p: Project, me: string): string {
  const reviews = s.pr?.reviews ?? [];
  const name = (id: string): string => (id === me ? 'you' : firstName(p.people.find((x) => x.id === id)?.name ?? id));
  const asked = reviews.filter((r) => r.state === 'changes-requested');
  if (asked.length) return `${list(asked.map((r) => name(r.by)))} asked for changes`;
  const waiting = reviews.filter((r) => r.state === 'requested');
  if (waiting.length) return waiting.some((r) => r.by === me) ? 'your review is requested' : `waiting for ${list(waiting.map((r) => name(r.by)))}`;
  const ok = reviews.filter((r) => r.state === 'approved');
  return ok.length ? `approved by ${list(ok.map((r) => name(r.by)))}` : '';
}

function prMark(s: SpaceFacts, p: Project, me: string): MarkInfo | undefined {
  const pr = s.sum.pr;
  if (!pr || pr.state === 'closed') return undefined;
  if (pr.state === 'merged') return { id: 'pr', icon: GitPullRequest, tone: 'neutral', text: `#${pr.number}`, long: `#${pr.number}`, tip: `Pull request #${pr.number}, merged` };
  const review = reviewWords(s, p, me);
  return {
    id: 'pr', icon: GitPullRequest, tone: 'neutral', text: `#${pr.number}`, long: `#${pr.number}`,
    dot: pr.checks === 'fail' ? 'bad' : pr.checks === 'pending' ? 'warn' : 'ok',
    tip: `Pull request #${pr.number}: ${checksWords(s)}${review ? `, ${review}` : ''}`,
  };
}

function testsMark(s: SpaceFacts): MarkInfo | undefined {
  const t = s.sum.tests;
  if (!t) return undefined;
  const total = t.pass + t.fail;
  // A run made before the branch changed is not shown as failing or passing: it says why it may be out of date.
  const stale = s.staleWhy ? ` Not re-run: ${s.staleWhy}.` : '';
  if (t.fail) return { id: 'tests', icon: FlaskConical, tone: t.stale ? 'neutral' : 'bad', text: `${t.pass}/${total}`, long: t.stale ? `${t.pass} of ${total}, not re-run` : `${t.pass} of ${total} pass`, tip: `${t.pass} of ${plural(total, 'test')} ${t.stale ? 'passed' : 'pass'}. ${t.stale ? 'Failed' : 'Failing'}: ${list(s.failing.map((x) => x.title))}.${stale}` };
  return { id: 'tests', icon: FlaskConical, tone: t.stale ? 'neutral' : 'ok', text: `${t.pass}/${total}`, long: t.stale ? `${total} passed, not re-run` : `All ${total} pass`, tip: `All ${plural(total, 'test')} ${t.stale ? 'passed' : 'pass'}.${stale}` };
}

export function overlapWords(s: SpaceFacts): string {
  return s.overlaps.map((o) => `${o.file}: ${o.with.map((w) => w.label).join(', ')}`).join(' · ');
}

/** Every mark of a workspace, in reading order: where it runs, plan, agent, pull request, tests, design, unsaved, behind, overlap. */
export function spaceMarks(s: SpaceFacts, p: Project, me: string, design: Ticket['design'] = 'none'): MarkInfo[] {
  const out: MarkInfo[] = [spacePlaceMark(s, p)];
  const push = (m: MarkInfo | undefined) => {
    if (m) out.push(m);
  };
  if (!s.live) {
    push(prMark(s, p, me));
    return out;
  }
  push(planMark(s));
  push(agentMark(s));
  push(prMark(s, p, me));
  push(testsMark(s));
  if (design === 'requested') out.push({ id: 'design', icon: Palette, tone: 'warn', long: 'Review requested', tip: 'Design review requested' });
  if (design === 'approved') out.push({ id: 'design', icon: Palette, tone: 'ok', long: 'Approved', tip: 'Design approved' });
  if (s.sum.unsaved) out.push({ id: 'unsaved', icon: PencilLine, tone: 'warn', text: String(s.sum.unsaved), long: `${s.sum.unsaved} unsaved`, tip: `${plural(s.sum.unsaved, 'unsaved change')} on this machine` });
  if (s.waiting?.waiting.kind === 'conflict') out.push({ id: 'behind', icon: ArrowDownToLine, tone: 'bad', text: String(s.sum.behind), long: `Conflicts with ${p.baseBranch}`, tip: `${s.sum.behind} behind ${p.baseBranch}, and updating will ask about a conflict` });
  else if (s.sum.behind) out.push({ id: 'behind', icon: ArrowDownToLine, tone: 'warn', text: String(s.sum.behind), long: `${s.sum.behind} behind`, tip: `${p.baseBranch} has ${plural(s.sum.behind, 'new commit')} this branch does not have` });
  if (s.overlaps.length) out.push({ id: 'overlap', icon: Layers2, tone: 'warn', long: 'Overlap', tip: `Also changes ${overlapWords(s)}` });
  return out;
}
/** A ticket's Studio state: the marks of its workspace, or just "Not started". */
export const stateMarks = (f: TicketFacts, p: Project, me: string): MarkInfo[] => (f.space ? spaceMarks(f.space, p, me, f.ticket.design) : [placeMark(f, p)]);

/** One mark: icon, optional short text, tooltip. `full` shows the longer words instead (table cells). */
export function Mark({ mark, full, className }: { mark: MarkInfo; full?: boolean; className?: string }) {
  const Icon = mark.icon;
  const text = full ? mark.long : mark.text;
  return (
    <Tip content={mark.tip}>
      <span role="img" aria-label={mark.tip} className={cn('inline-flex h-4 shrink-0 items-center gap-1 whitespace-nowrap text-2xs font-medium tnum', TONE_TEXT[mark.tone], full && 'text-xs font-normal', className)}>
        <Icon className={cn('size-3.5 shrink-0', mark.pulse && 'animate-pulse')} aria-hidden />
        {text}
        {mark.dot && <span aria-hidden className={cn('size-1.5 shrink-0 rounded-full', TONE_FILL[mark.dot])} />}
      </span>
    </Tip>
  );
}

/** The Studio state line of a card. */
export function StateLine({ marks, className }: { marks: MarkInfo[]; className?: string }) {
  return (
    <span className={cn('flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1', className)}>
      {marks.map((m) => <Mark key={m.id} mark={m} />)}
    </span>
  );
}
