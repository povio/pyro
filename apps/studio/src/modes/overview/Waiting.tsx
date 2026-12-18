/**
 * "Waiting for you": the items of the store's waiting list, in its order. Each card says what it
 * needs, on which ticket, one line of context, and has one button that goes to the exact place.
 */
import { useCallback, useRef, useState } from 'react';
import { BadgeCheck, CircleAlert, ClipboardList, Eye, GitMerge, MessageCircleQuestion } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import type { Project, WaitingKind } from '@/model/types';
import type { WaitingItem } from '@/model/workspace';
import { Button, cn } from '@/ui';
import type { Tone } from '@/ui';
import { Key, TONE_TEXT } from './bits';
import type { Facts } from './facts';
import { checksWords } from './state';
import { conflictWords, firstName, plural, waitingWords } from './words';

export const WAITING: Record<WaitingKind, { icon: LucideIcon; tone: Tone; button: string }> = {
  answer: { icon: MessageCircleQuestion, tone: 'warn', button: 'Answer' },
  'approve-plan': { icon: ClipboardList, tone: 'violet', button: 'Review plan' },
  'sign-off': { icon: BadgeCheck, tone: 'ok', button: 'Sign off' },
  review: { icon: Eye, tone: 'blue', button: 'Review' },
  conflict: { icon: GitMerge, tone: 'bad', button: 'Update from main' },
  triage: { icon: CircleAlert, tone: 'bad', button: 'Triage' },
};

/** What it needs, as the thing to do, in the shell's words. For a question the waiting text is the question itself. */
export const waitingTitle = (item: WaitingItem): string => waitingWords(item.waiting.kind, item.waiting.text);

/** One line of context: the question, the size of the plan, the pull request and its checks, the conflict, the error. */
export function waitingContext(item: WaitingItem, facts: Facts, project: Project): string {
  const space = item.workspace ? facts.bySpace[item.workspace] : undefined;
  const ticket = item.ticket ? project.tickets[item.ticket] : undefined;
  const pr = space?.sum.pr;
  switch (item.waiting.kind) {
    case 'answer':
      return item.waiting.text;
    case 'approve-plan': {
      const by = space && space.agent?.status === 'plan-review' ? space.agent.label : space?.owner ? firstName(space.owner.name) : '';
      return space?.plan ? `${plural(space.plan.total, 'item')} in the plan${by ? `, from ${by}` : ''}` : by ? `${by} proposed a plan` : 'A plan is ready to read';
    }
    case 'sign-off':
    case 'review':
      return pr && space ? `Pull request #${pr.number}, ${checksWords(space)}` : 'The work is shared';
    case 'conflict':
      return space?.conflicts[0] ? conflictWords(space.conflicts[0], project.baseBranch) : `${project.baseBranch} changed something this branch changed too`;
    case 'triage':
      return ticket?.summary ?? 'Nobody is assigned';
  }
}

/** A card is never narrower than this; a row of them never wider per card than MAX_CARD. */
const MIN_CARD = 216;
const MAX_CARD = 400;
const GAP = 8;
/**
 * How many cards a row holds: as many as fit at their narrowest, then evened out over the rows they need, so
 * seven cards are four and three, never six and one, and no card is cut at the window's edge.
 */
export function cardColumns(count: number, room: number): number {
  if (count <= 0) return 1;
  const fit = room > 0 ? Math.max(1, Math.floor((room + GAP) / (MIN_CARD + GAP))) : 4;
  const rows = Math.ceil(count / Math.min(count, fit));
  return Math.ceil(count / rows);
}

/** The width an element has, kept up to date. A callback ref, so it also measures an element that appears later. */
function useRoom(): [(el: HTMLElement | null) => void, number] {
  const [room, setRoom] = useState(0);
  const stop = useRef<(() => void) | undefined>(undefined);
  const ref = useCallback((el: HTMLElement | null) => {
    stop.current?.();
    stop.current = undefined;
    if (!el) return;
    const measure = () => setRoom(el.clientWidth);
    measure();
    if (typeof ResizeObserver !== 'undefined') {
      const ro = new ResizeObserver(measure);
      ro.observe(el);
      stop.current = () => ro.disconnect();
    } else {
      window.addEventListener('resize', measure);
      stop.current = () => window.removeEventListener('resize', measure);
    }
  }, []);
  return [ref, room];
}

export function WaitingStrip({ items, facts, project, onAct, onOpen }: { items: WaitingItem[]; facts: Facts; project: Project; onAct: (item: WaitingItem) => void; onOpen: (item: WaitingItem) => void }) {
  const [ref, room] = useRoom();
  if (!items.length) return null;
  const columns = cardColumns(items.length, room);
  return (
    <div className="px-4 pb-3">
      {/* Cards wrap into rows instead of scrolling: the words that tell them apart wrap too, never cut. */}
      <ul ref={ref} aria-label="Waiting for you" className="grid gap-2" style={{ gridTemplateColumns: `repeat(${columns}, minmax(0, ${MAX_CARD}px))` }}>
        {items.map((item, index) => {
          const { icon: Icon, tone, button } = WAITING[item.waiting.kind];
          const ticket = item.ticket ? project.tickets[item.ticket] : undefined;
          const ws = item.workspace ? project.workspaces[item.workspace] : undefined;
          const name = ticket?.key ?? ws?.title ?? '';
          const title = waitingTitle(item);
          const context = waitingContext(item, facts, project);
          const label = item.waiting.kind === 'conflict' ? `Update from ${project.baseBranch}` : button;
          return (
            <li key={`${item.waiting.kind}:${item.workspace ?? item.ticket}`} className="flex min-w-0 flex-col gap-1 rounded-md border border-line bg-panel px-2.5 py-2">
              <div className="flex items-start gap-2">
                <div className="flex min-w-0 flex-1 items-start gap-1.5 pt-0.5">
                  <Icon className={cn('mt-0.5 size-3.5 shrink-0', TONE_TEXT[tone])} aria-hidden />
                  <span className="min-w-0 font-medium leading-[18px]">{title}</span>
                </div>
                <Button size="sm" variant={index === 0 ? 'primary' : 'default'} aria-label={`${label} ${name}`.trim()} onClick={() => onAct(item)} className="shrink-0">{label}</Button>
              </div>
              <button type="button" onClick={() => onOpen(item)} disabled={!ticket} aria-label={ticket ? `Open ${ticket.key} ${ticket.title}` : undefined} className="min-w-0 self-start rounded-xs text-left text-xs leading-4 enabled:hover:underline" title={ticket ? `${ticket.key} ${ticket.title}` : ws?.title}>
                <span className="line-clamp-2">
                  {ticket ? <><Key>{ticket.key}</Key>{' '}</> : null}
                  {ticket?.title ?? ws?.title}
                </span>
              </button>
              <p className="line-clamp-3 text-xs leading-4 text-muted" title={context}>{context}</p>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
