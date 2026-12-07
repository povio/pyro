/** Tickets grouped by milestone, with how much of each is done. The cards are the board's cards. */
import { Flag } from 'lucide-react';
import type { BoardColumn, Milestone, Project, TicketKey } from '@/model/types';
import { Progress } from '@/ui';
import type { TicketFacts } from './facts';
import { TicketCard } from './TicketCard';
import type { CardActions } from './TicketCard';

export function Milestones({ project, me, columns, milestones, tickets, all, selected, actions }: {
  project: Project;
  me: string;
  columns: BoardColumn[];
  milestones: Milestone[];
  /** The tickets the filters leave. */
  tickets: TicketFacts[];
  /** Every ticket: progress counts all of a milestone, whatever the filters hide. */
  all: TicketFacts[];
  selected?: TicketKey;
  actions: CardActions;
}) {
  const groups: { id: string; name: string; phase?: string }[] = [...milestones];
  if (all.some((f) => !f.milestone)) groups.push({ id: '', name: 'No milestone' });
  return (
    <div className="flex h-full flex-col gap-3 overflow-y-auto scroll-thin">
      {groups.map((m) => {
        const inside = (f: TicketFacts) => (f.milestone?.id ?? '') === m.id;
        const whole = all.filter(inside);
        const done = whole.filter((f) => f.done).length;
        const shown = tickets.filter(inside);
        return (
          <section key={m.id || 'none'} aria-label={m.name} className="shrink-0 rounded-md bg-canvas p-2">
            <header className="flex h-7 items-center gap-2 px-1 pb-1">
              <Flag className="size-3.5 shrink-0 text-muted" aria-hidden />
              <h3 className="text-xs font-semibold">{m.name}</h3>
              {m.phase && <span className="text-xs text-faint">{m.phase}</span>}
              <span className="flex-1" />
              <span className="text-xs text-muted tnum">{done} of {whole.length} done</span>
              <Progress value={done} max={Math.max(1, whole.length)} tone="ok" size="md" label={`${m.name}: ${done} of ${whole.length} done`} className="w-32" />
            </header>
            {shown.length ? (
              <div className="grid grid-cols-[repeat(auto-fill,minmax(232px,1fr))] gap-1.5">
                {shown.map((f) => <TicketCard key={f.ticket.key} f={f} project={project} me={me} columns={columns} actions={actions} selected={selected === f.ticket.key} showColumn />)}
              </div>
            ) : (
              <p className="px-1 py-2 text-xs text-faint">{whole.length ? 'No ticket here matches the filters.' : 'No tickets yet.'}</p>
            )}
          </section>
        );
      })}
    </div>
  );
}
