/** The assistant's answers inside Cmd K: what it said, what it did, and the ways on from there. */
import type { ReactNode } from 'react';
import { ArrowRight, Check, CircleCheck, Sparkles, Undo2 } from 'lucide-react';
import type { Project, ProjectId, TicketKey } from '@/model/types';
import { Button, Link, StatusDot } from '@/ui';
import { changesOf } from './ask';
import type { Turn } from './ask';

const OFFER_LABEL: Record<string, string> = { 'start-branch': 'Start a branch', 'start-work': 'Start work', 'open-locally': 'Open locally', resume: 'Resume' };
const TICKET = /^([A-Z][A-Z0-9]*-\d+)\b/;

export function gotoLabel(turn: Turn, project: Project | undefined): string | null {
  const g = turn.result.goto;
  if (!g) return null;
  if (g.run) return 'See the run in Test';
  if (turn.created.length && g.mode === 'design') return 'See it on the canvas';
  if (g.mode === 'backend') return 'See the migration in Backend';
  if (g.mode === 'test') return 'Open Test';
  if (g.mode === 'design') return 'Open Design';
  if (g.mode === 'demo') return 'Open Demo';
  if (g.mode === 'build') return 'See the changes in Build';
  const ws = g.workspace ? project?.workspaces[g.workspace] : undefined;
  const name = g.ticket ?? ws?.ticket ?? ws?.title;
  return name ? `Go to ${name}` : null;
}

/** Plain text with "- " lists. A line that starts with a ticket key links to that ticket. */
function AnswerText({ text, project, onTicket }: { text: string; project: Project | undefined; onTicket: (key: TicketKey) => void }) {
  const blocks: ReactNode[] = [];
  let list: string[] = [];
  const flush = () => {
    if (!list.length) return;
    const items = list;
    list = [];
    blocks.push(
      <ul key={blocks.length} className="flex flex-col gap-1">
        {items.map((line, i) => {
          const key = TICKET.exec(line)?.[1];
          const known = key && project?.tickets[key] ? key : undefined;
          return (
            <li key={i} className="flex gap-2">
              <span className="mt-[7px] size-1 shrink-0 rounded-full bg-faint" aria-hidden />
              <span className="min-w-0">
                {known ? (
                  <>
                    <Link className="font-mono text-xs" onClick={() => onTicket(known)}>{known}</Link>
                    {line.slice(known.length)}
                  </>
                ) : line}
              </span>
            </li>
          );
        })}
      </ul>,
    );
  };
  for (const line of text.split('\n')) {
    if (line.startsWith('- ')) list.push(line.slice(2));
    else {
      flush();
      if (line.trim()) blocks.push(<p key={blocks.length}>{line}</p>);
    }
  }
  flush();
  return <div className="flex flex-col gap-1.5 text-sm text-ink">{blocks}</div>;
}

export interface AnswerProps {
  turns: Turn[];
  /** The question being worked on. */
  pending: string | null;
  project: Project | undefined;
  /** The turn whose offer dialog is open. */
  busy: number | null;
  /** False when the goto of a turn is where you already are. */
  gotoUseful: (turn: Turn) => boolean;
  onUndo: (turn: Turn) => void;
  onOffer: (turn: Turn) => void;
  onGoto: (turn: Turn) => void;
  onReview: (turn: Turn) => void;
  onTicket: (key: TicketKey) => void;
  onProject: (id: ProjectId) => void;
}

function Bubble({ children }: { children: ReactNode }) {
  return <div className="max-w-[85%] self-end rounded-md border border-line bg-panel-2 px-2.5 py-1.5 text-sm text-ink">{children}</div>;
}
function Avatar() {
  return (
    <span className="mt-px flex size-6 shrink-0 items-center justify-center rounded-full bg-accent-soft text-accent-ink">
      <Sparkles className="size-3.5" aria-hidden />
    </span>
  );
}

export function Answer({ turns, pending, project, busy, gotoUseful, onUndo, onOffer, onGoto, onReview, onTicket, onProject }: AnswerProps) {
  return (
    <div className="flex flex-col gap-4 px-3.5 py-3" aria-live="polite">
      {turns.map((turn, index) => {
        const changes = changesOf(turn);
        const go = gotoUseful(turn) ? gotoLabel(turn, project) : null;
        const offer = turn.offer && !turn.offer.ok && !turn.carried ? OFFER_LABEL[turn.offer.offer] : undefined;
        const latest = index === turns.length - 1 && !pending;
        const variant = turn.created.length > 0;
        return (
          <div key={turn.id} className="flex flex-col gap-2.5">
            <Bubble>{turn.question}</Bubble>
            <div className="flex gap-2.5" role="group" aria-label="Answer">
              <Avatar />
              <div className="flex min-w-0 flex-1 flex-col gap-2">
                <div className="text-2xs font-medium text-faint">Assistant{turn.place ? ` · in ${turn.place}` : ''}</div>
                <AnswerText text={turn.result.answer} project={project} onTicket={onTicket} />
                {turn.result.did && turn.result.did.length > 0 && !turn.undone && (
                  <ul className="flex flex-col gap-1" aria-label="What it did">
                    {turn.result.did.map((line, i) => (
                      <li key={i} className="flex items-start gap-2 text-xs text-muted">
                        <Check className="mt-0.5 size-3 shrink-0 text-ok-ink" strokeWidth={3} aria-hidden />
                        <span className="min-w-0">{line}</span>
                      </li>
                    ))}
                  </ul>
                )}
                {turn.carried && !turn.undone && (
                  <div className="flex items-start gap-2 text-xs text-ok-ink">
                    <CircleCheck className="mt-px size-3.5 shrink-0" aria-hidden />
                    <span className="min-w-0">
                      Carried over to {turn.carried.place} on <span className="font-mono">{turn.carried.branch}</span>. You are there now.
                    </span>
                  </div>
                )}
                {changes && (
                  <div className="flex items-center gap-2 rounded-md border border-line bg-panel-2 py-1.5 pl-2.5 pr-1.5">
                    <StatusDot tone="warn" />
                    <span className="min-w-0 flex-1 truncate text-xs text-ink">
                      {changes.count} unsaved {changes.count === 1 ? 'change' : 'changes'} in {changes.place}
                    </span>
                    {!variant && <Link className="shrink-0 text-xs" onClick={() => onReview(turn)}>Review changes</Link>}
                    <Button size="sm" icon={Undo2} onClick={() => onUndo(turn)}>{variant ? 'Discard the variant' : 'Undo'}</Button>
                  </div>
                )}
                {turn.undone && <div className="text-xs text-muted">Undone. Nothing from this answer is left{turn.place ? ` in ${turn.carried?.place ?? turn.place}` : ''}.</div>}
                {(offer || go || turn.projects) && !turn.undone && (
                  <div className="flex flex-wrap items-center gap-2">
                    {offer && (
                      <Button size="sm" variant="primary" loading={busy === turn.id} data-autofocus={latest ? '' : undefined} onClick={() => onOffer(turn)}>
                        {offer}
                      </Button>
                    )}
                    {offer && (turn.result.carry?.length ?? 0) > 0 && (
                      <span className="text-xs text-muted">{turn.result.carry!.length === 1 ? 'The change comes along, unsaved.' : `The ${turn.result.carry!.length} changes come along, unsaved.`}</span>
                    )}
                    {go && (
                      <Button size="sm" iconRight={ArrowRight} onClick={() => onGoto(turn)}>
                        {go}
                      </Button>
                    )}
                    {turn.projects?.map((p) => (
                      <Button key={p.id} size="sm" iconRight={ArrowRight} onClick={() => onProject(p.id)}>
                        Open {p.name}
                      </Button>
                    ))}
                  </div>
                )}
              </div>
            </div>
          </div>
        );
      })}
      {pending && (
        <div className="flex flex-col gap-2.5">
          <Bubble>{pending}</Bubble>
          <div className="flex items-center gap-2.5">
            <Avatar />
            <span className="inline-flex items-center gap-1" role="status" aria-label="Working">
              {[0, 1, 2].map((i) => (
                <span key={i} className="size-1.5 animate-pulse rounded-full bg-faint" style={{ animationDelay: `${i * 160}ms` }} />
              ))}
            </span>
          </div>
        </div>
      )}
    </div>
  );
}
