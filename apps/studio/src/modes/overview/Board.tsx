/**
 * The board: the columns of Povio Boards in order, each with its tickets. A card is dragged to
 * another column with the pointer; the card menu's "Move to" does the same without dragging.
 */
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { PointerEvent as ReactPointerEvent } from 'react';
import type { BoardColumn, Project, TicketKey } from '@/model/types';
import { Portal, cn, useLatest } from '@/ui';
import { ColumnDot } from './bits';
import type { TicketFacts } from './facts';
import { TicketCard } from './TicketCard';
import type { CardActions } from './TicketCard';

interface Press {
  key: TicketKey;
  /** Where the pointer went down, and where in the card. */
  x: number;
  y: number;
  dx: number;
  dy: number;
  width: number;
  /** The last pointer position. */
  cx: number;
  cy: number;
  started: boolean;
}

export function Board({ project, me, columns, tickets, selected, actions }: { project: Project; me: string; columns: BoardColumn[]; tickets: TicketFacts[]; selected?: TicketKey; actions: CardActions }) {
  const [drag, setDrag] = useState<{ key: TicketKey; over: string | null; width: number } | null>(null);
  const press = useRef<Press | null>(null);
  const ghost = useRef<HTMLDivElement | null>(null);
  const cols = useRef(new Map<string, HTMLElement>());
  /** A drag ends with a click on whatever is under the pointer: that click must not open a ticket. */
  const swallowClick = useRef(false);
  const latest = useLatest({ tickets, actions });

  const pointer = useMemo(() => {
    const columnAt = (x: number, y: number): string | null => {
      for (const [id, el] of cols.current) {
        const r = el.getBoundingClientRect();
        if (x >= r.left && x <= r.right && y >= r.top && y <= r.bottom) return id;
      }
      return null;
    };
    const place = () => {
      const p = press.current;
      if (p && ghost.current) ghost.current.style.transform = `translate(${Math.round(p.cx - p.dx)}px, ${Math.round(p.cy - p.dy)}px) rotate(1.5deg)`;
    };
    const move = (event: PointerEvent) => {
      const p = press.current;
      if (!p) return;
      p.cx = event.clientX;
      p.cy = event.clientY;
      if (!p.started) {
        if (Math.hypot(p.cx - p.x, p.cy - p.y) < 5) return;
        p.started = true;
        setDrag({ key: p.key, over: columnAt(p.cx, p.cy), width: p.width });
        return;
      }
      event.preventDefault();
      place();
      const over = columnAt(p.cx, p.cy);
      setDrag((d) => (d && d.over !== over ? { ...d, over } : d));
    };
    const stop = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      window.removeEventListener('pointercancel', cancel);
    };
    const finish = (event: PointerEvent, cancelled: boolean) => {
      const p = press.current;
      press.current = null;
      stop();
      if (!p?.started) return;
      swallowClick.current = true;
      window.setTimeout(() => {
        swallowClick.current = false;
      }, 80);
      setDrag(null);
      const over = cancelled ? null : columnAt(event.clientX, event.clientY);
      const from = latest.current.tickets.find((t) => t.ticket.key === p.key)?.ticket.column;
      if (over && over !== from) latest.current.actions.move(p.key, over);
    };
    const up = (event: PointerEvent) => finish(event, false);
    const cancel = (event: PointerEvent) => finish(event, true);
    const down = (key: TicketKey, event: ReactPointerEvent<HTMLDivElement>) => {
      if (event.button !== 0 || press.current) return;
      const r = event.currentTarget.getBoundingClientRect();
      press.current = { key, x: event.clientX, y: event.clientY, dx: event.clientX - r.left, dy: event.clientY - r.top, width: r.width, cx: event.clientX, cy: event.clientY, started: false };
      window.addEventListener('pointermove', move);
      window.addEventListener('pointerup', up);
      window.addEventListener('pointercancel', cancel);
    };
    return { down, place, stop };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // The copy under the pointer exists one render after the drag starts: put it where the pointer is.
  useLayoutEffect(() => {
    if (drag) pointer.place();
  }, [drag?.key, pointer]);
  useEffect(() => () => pointer.stop(), [pointer]);

  const guarded = useMemo<CardActions>(() => ({ ...actions, open: (key) => (swallowClick.current ? undefined : actions.open(key)) }), [actions]);
  const lifted = drag ? tickets.find((t) => t.ticket.key === drag.key) : undefined;

  return (
    <div className="grid h-full min-h-0 gap-2" style={{ gridTemplateColumns: `repeat(${Math.max(1, columns.length)}, minmax(0, 1fr))` }}>
      {columns.map((column) => {
        const own = tickets.filter((t) => t.ticket.column === column.id);
        const target = !!drag && drag.over === column.id && lifted?.ticket.column !== column.id;
        return (
          <section
            key={column.id}
            ref={(el) => {
              if (el) cols.current.set(column.id, el);
              else cols.current.delete(column.id);
            }}
            aria-label={`${column.title}, ${own.length} ${own.length === 1 ? 'ticket' : 'tickets'}`}
            data-column={column.id}
            className={cn('flex min-h-0 flex-col rounded-md bg-canvas', target && 'shadow-[inset_0_0_0_2px_var(--color-blue)]')}
          >
            <header className="flex h-8 shrink-0 items-center gap-2 px-2.5">
              <ColumnDot column={column} />
              <h3 className="truncate text-xs font-semibold">{column.title}</h3>
              <span className="text-xs text-faint tnum">{own.length}</span>
            </header>
            <div className="flex min-h-0 flex-1 flex-col gap-1.5 overflow-y-auto px-1.5 pb-1.5 scroll-thin">
              {own.map((f) => (
                <TicketCard
                  key={f.ticket.key}
                  f={f}
                  project={project}
                  me={me}
                  columns={columns}
                  actions={guarded}
                  selected={selected === f.ticket.key}
                  lifted={drag?.key === f.ticket.key}
                  onPointerDown={(event) => pointer.down(f.ticket.key, event)}
                  className="shrink-0"
                />
              ))}
              {!own.length && <p className="px-1 py-3 text-center text-xs text-faint">{target ? 'Drop here' : 'No tickets'}</p>}
            </div>
          </section>
        );
      })}
      {drag && lifted && (
        <Portal>
          <div ref={ghost} aria-hidden className="pointer-events-none fixed left-0 top-0 z-[60]" style={{ width: drag.width }}>
            <TicketCard f={lifted} project={project} me={me} columns={columns} actions={actions} ghost />
          </div>
        </Portal>
      )}
    </div>
  );
}
