/**
 * The compact card of one ticket: key, type and priority, title, people, and the Studio state
 * line. The same card is used on the board and under milestones.
 */
import type { PointerEvent as ReactPointerEvent } from 'react';
import { ArrowRight, Ellipsis, Hammer, PanelRight, Play } from 'lucide-react';
import type { BoardColumn, Project, TicketKey } from '@/model/types';
import { IconButton, Menu, cn } from '@/ui';
import type { MenuItem } from '@/ui';
import { ColumnDot, Key, People, PriorityIcon, TypeIcon } from './bits';
import type { TicketFacts } from './facts';
import { StateLine, stateMarks } from './state';

export interface CardActions {
  open: (key: TicketKey) => void;
  build: (key: TicketKey) => void;
  start: (key: TicketKey) => void;
  move: (key: TicketKey, column: string) => void;
}

/** The card menu: what a click or a drag does, for people who would not find either. */
export function cardMenu(f: TicketFacts, columns: BoardColumn[], actions: CardActions): MenuItem[] {
  const key = f.ticket.key;
  return [
    { label: 'Open ticket', icon: PanelRight, onSelect: () => actions.open(key) },
    f.space ? { label: 'Open in Build', icon: Hammer, onSelect: () => actions.build(key) } : { label: 'Start work', icon: Play, onSelect: () => actions.start(key) },
    { type: 'separator' },
    { type: 'section', label: 'Move to' },
    ...columns.map((c): MenuItem => ({ id: `move-${c.id}`, label: c.title, icon: c.id === f.ticket.column ? <ColumnDot column={c} /> : ArrowRight, disabled: c.id === f.ticket.column, hint: c.id === f.ticket.column ? 'Now' : undefined, onSelect: () => actions.move(key, c.id) })),
  ];
}

export interface TicketCardProps {
  f: TicketFacts;
  project: Project;
  me: string;
  columns: BoardColumn[];
  actions: CardActions;
  selected?: boolean;
  /** Under milestones the column is not given by where the card sits, so the card says it. */
  showColumn?: boolean;
  /** The card is being dragged: the original stays in place, dimmed. */
  lifted?: boolean;
  /** A copy that follows the pointer. Not interactive. */
  ghost?: boolean;
  onPointerDown?: (event: ReactPointerEvent<HTMLDivElement>) => void;
  className?: string;
}

export function TicketCard({ f, project, me, columns, actions, selected, showColumn, lifted, ghost, onPointerDown, className }: TicketCardProps) {
  const t = f.ticket;
  const marks = stateMarks(f, project, me);
  return (
    <div
      role={ghost ? undefined : 'button'}
      tabIndex={ghost ? undefined : 0}
      aria-label={ghost ? undefined : `${t.key} ${t.title}`}
      aria-current={selected ? 'true' : undefined}
      data-ticket={ghost ? undefined : t.key}
      onClick={ghost ? undefined : () => actions.open(t.key)}
      onKeyDown={
        ghost
          ? undefined
          : (event) => {
              if (event.target !== event.currentTarget) return;
              if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault();
                actions.open(t.key);
              }
            }
      }
      onPointerDown={onPointerDown}
      className={cn(
        'group flex select-none flex-col gap-1.5 rounded-md border bg-panel px-2.5 pb-2 pt-1.5 text-left text-ink',
        selected ? 'border-blue shadow-[0_0_0_1px_var(--color-blue)]' : 'border-line shadow-raise hover:border-line-strong',
        lifted && 'opacity-40',
        ghost && 'shadow-dialog',
        className,
      )}
    >
      <div className="flex h-5 items-center gap-1.5">
        <TypeIcon type={t.type} />
        <Key>{t.key}</Key>
        <PriorityIcon priority={t.priority} />
        {showColumn && (
          <span className="flex min-w-0 items-center gap-1 text-2xs text-muted">
            <ColumnDot column={f.column} className="size-1.5" />
            <span className="truncate">{f.column?.title ?? 'No column'}</span>
          </span>
        )}
        <span className="flex-1" />
        {!ghost && (
          <span data-no-drag="" onClick={(event) => event.stopPropagation()} onPointerDown={(event) => event.stopPropagation()} className="-mr-1.5 flex">
            <Menu
              aria-label={`Actions for ${t.key}`}
              placement="bottom-end"
              items={cardMenu(f, columns, actions)}
              trigger={<IconButton label={`Actions for ${t.key}`} icon={Ellipsis} size="sm" tooltip={false} className="size-5 text-faint" />}
            />
          </span>
        )}
      </div>
      <div className="line-clamp-3 text-sm font-medium leading-[17px]">{t.title}</div>
      <div className="flex items-end gap-2">
        <StateLine marks={marks} className="flex-1" />
        <People f={f} />
      </div>
    </div>
  );
}
