/**
 * Overview: the one mode that looks at the whole project. Every Povio Boards ticket with its
 * Studio state across all branches, and what is waiting for you.
 *
 *   #/p/<project>/overview[/table|/milestones]?q=&who=&type=&prio=&branch=1&show=&ticket=&sort=
 *   (the params are described in ./params.ts)
 *
 * Everything shown is derived from the store on every change (./facts.ts), so cards, tiles and
 * the waiting strip follow the agents as they work.
 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { CircleCheck, GitBranch, PanelRight, Plus, UserRound } from 'lucide-react';
import type { TicketKey } from '@/model/types';
import type { WaitingItem } from '@/model/workspace';
import { shell, useSpotlightSource } from '@/shell/api';
import { useHere } from '@/shell/here';
import { go } from '@/shell/router';
import { setUi, useUi, useWaiting } from '@/store';
import * as actions from '@/store/actions';
import { Badge, Button, IconButton, Link, SearchInput, Segmented, Select, cn, toast } from '@/ui';
import type { SelectOption } from '@/ui';
import { ActivityPanel } from './Activity';
import type { KindFilter } from './Activity';
import { priorityIconOf, typeIconOf } from './bits';
import { Board } from './Board';
import { ColumnsMenu, shownColumns, useWidth } from './columns';
import type { Chosen } from './columns';
import { ConnectBoards } from './Connect';
import { PRIORITIES, PRIORITY_LABEL, TYPES, TYPE_LABEL, buildFacts } from './facts';
import { Milestones } from './Milestones';
import { NewTicketDialog } from './NewTicket';
import { clearFilters, matches, openTicket, readAddress, setFilter, setView } from './params';
import type { View } from './params';
import { TableView } from './TableView';
import type { CardActions } from './TicketCard';
import { TicketDrawer } from './TicketDrawer';
import { Tiles } from './Tiles';
import { WaitingStrip } from './Waiting';

const VIEW_OPTIONS: { value: View; label: string }[] = [
  { value: 'board', label: 'Board' },
  { value: 'table', label: 'Table' },
  { value: 'milestones', label: 'Milestones' },
];
/** A ghost select that reads as its facet's name until something is picked, and is tinted once it filters. */
const facet = (on: boolean): string => (on ? 'bg-blue-soft text-blue-ink hover:bg-blue-soft' : '[&>span]:text-muted');
const toggle = (on: boolean): string => (on ? 'bg-blue-soft text-blue-ink hover:bg-blue-soft' : 'text-muted');
const NO_CHOICE: Chosen = {};

export default function OverviewMode() {
  const { projectId, project, me, route } = useHere();
  const waiting = useWaiting(projectId);
  const facts = useMemo(() => buildFacts(project, me, waiting), [project, me, waiting]);
  const address = useMemo(() => readAddress(route), [route]);
  const { view, filters, sort } = address;
  const columns = project.board?.columns ?? [];

  const activityOpen = useUi<boolean>(`overview:${projectId}:activity`, true);
  const activityKind = useUi<string>(`overview:${projectId}:activity-kind`, 'all') as KindFilter;
  const [creating, setCreating] = useState(false);

  // The table shows the columns that fit the room it has (Activity open or not), unless you chose them yourself.
  const body = useRef<HTMLDivElement | null>(null);
  const room = useWidth(body);
  const chosen = useUi<Chosen>('overview:columns', NO_CHOICE);
  const shownCols = useMemo(() => shownColumns(room, chosen), [room, chosen]);
  // With Activity open on a small window the filter row has no spare room: its parts take their short form.
  const tight = room > 0 && room < 1040;

  // The drawer leaves whatever bar the shell draws above the mode in view.
  const root = useRef<HTMLDivElement | null>(null);
  const [top, setTop] = useState(0);
  useLayoutEffect(() => {
    const measure = () => setTop(Math.max(0, Math.round(root.current?.getBoundingClientRect().top ?? 0)));
    measure();
    window.addEventListener('resize', measure);
    return () => window.removeEventListener('resize', measure);
  }, []);

  const shown = useMemo(() => facts.tickets.filter((f) => matches(f, filters)), [facts, filters]);
  const open = address.ticket ? facts.byKey[address.ticket] : undefined;
  // A ticket in the address that is not on the board (a stale link) just closes.
  useEffect(() => {
    if (address.ticket && !open) openTicket(undefined);
  }, [address.ticket, open]);

  const move = useCallback((key: TicketKey, column: string) => {
    const before = project.tickets[key]?.column;
    const to = project.board?.columns.find((c) => c.id === column);
    if (!to || !before || before === column) return;
    actions.moveTicket(projectId, key, column);
    toast(`Moved ${key} to ${to.title}`, { tone: 'ok', action: { label: 'Undo', onClick: () => actions.moveTicket(projectId, key, before) } });
  }, [project, projectId]);
  const card = useMemo<CardActions>(() => ({
    open: (key) => openTicket(key),
    build: (key) => go({ w: key.toLowerCase(), mode: 'build' }),
    start: (key) => shell.startWork(projectId, key),
    move,
  }), [projectId, move]);

  /** The one button of a waiting item: the exact place where it is dealt with. */
  const act = useCallback((item: WaitingItem) => {
    const w = item.workspace ?? item.ticket?.toLowerCase();
    if (!w) return;
    const where = { projectId, wsId: item.workspace ?? w, ticketKey: item.ticket };
    switch (item.waiting.kind) {
      case 'answer': return go({ w, mode: 'build', sub: ['chat'] });
      case 'approve-plan': return go({ w, mode: 'build', sub: ['plan'] });
      case 'review': return go({ w, mode: 'build', sub: ['compare'] });
      case 'sign-off':
        go({ w, mode: 'build' });
        return shell.signOff(where);
      case 'conflict': return shell.updateFromMain(where);
      case 'triage': return openTicket(item.ticket);
    }
  }, [projectId]);

  useSpotlightSource('overview', () => [
    ...(project.board ? [{ id: 'overview:new', group: 'Actions' as const, title: 'New ticket', hint: `A card on ${project.board.title}`, keywords: 'create add card ticket', run: () => setCreating(true) }] : []),
    ...VIEW_OPTIONS.map((v) => ({ id: `overview:${v.value}`, group: 'Go to' as const, title: `Overview: ${v.label}`, keywords: `tickets ${v.value} view`, run: () => { go({ mode: 'overview' }); setView(v.value); } })),
    { id: 'overview:mine', group: 'Actions', title: 'Show only my tickets', run: () => setFilter({ who: 'me' }) },
    { id: 'overview:needs', group: 'Actions', title: 'Show what needs me', run: () => setFilter({ show: 'waiting' }) },
    { id: 'overview:activity', group: 'Actions', title: activityOpen ? 'Hide activity' : 'Show activity', run: () => setUi(`overview:${projectId}:activity`, !activityOpen) },
  ], [project.board, projectId, activityOpen]);

  const activityToggle = <IconButton label={activityOpen ? 'Hide activity' : 'Show activity'} icon={PanelRight} pressed={activityOpen} onClick={() => setUi(`overview:${projectId}:activity`, !activityOpen)} />;
  const activity = activityOpen && (
    <ActivityPanel project={project} me={me} kind={activityKind} onKind={(kind) => setUi(`overview:${projectId}:activity-kind`, kind === 'all' ? undefined : kind)} onOpen={openTicket} onHide={() => setUi(`overview:${projectId}:activity`, false)} className="w-[272px]" />
  );
  const header = (
    <header className="flex h-11 shrink-0 items-center gap-2 px-4">
      <h2 className="text-sm font-semibold">Waiting for you</h2>
      {waiting.length ? <Badge tone="accent" variant="solid">{waiting.length}</Badge> : (
        <span className="flex items-center gap-1.5 text-muted"><CircleCheck className="size-3.5 text-ok-ink" aria-hidden />Nothing is waiting for you.</span>
      )}
      <span className="flex-1" />
      {activityToggle}
      {project.board && <Button icon={Plus} onClick={() => setCreating(true)}>New ticket</Button>}
    </header>
  );
  const strip = <WaitingStrip items={waiting} facts={facts} project={project} onAct={act} onOpen={(item) => openTicket(item.ticket)} />;

  if (!project.board) {
    return (
      <div ref={root} className="flex min-h-0 flex-1 flex-col">
        <div className="shrink-0 border-b border-line bg-panel">{header}{strip}</div>
        <div className="flex min-h-0 flex-1">
          <ConnectBoards project={project} projectId={projectId} facts={facts} me={me} />
          {activity}
        </div>
      </div>
    );
  }

  const people: SelectOption[] = [
    { value: 'all', label: 'Everyone' },
    ...project.people.map((p) => ({ value: p.id === me ? 'me' : p.id, label: p.id === me ? `${p.name} (you)` : p.name, hint: p.role })),
    { value: 'agent', label: 'Robodev agent' },
    { value: 'none', label: 'No assignee' },
  ];
  // "Mine" says who=me on its own; the assignee menu shows a name only for somebody else.
  const other = filters.who === 'me' ? '' : filters.who;
  const tile = filters.show ? facts.tiles.find((x) => x.id === filters.show) : undefined;
  const empty = (
    <div className="flex h-full flex-col items-center justify-center gap-2 rounded-md bg-canvas text-center">
      <p className="font-medium">{tile && !tile.value ? tile.detail : 'No ticket matches these filters.'}</p>
      <Button onClick={clearFilters}>Show all tickets</Button>
    </div>
  );

  return (
    <div ref={root} className="flex min-h-0 flex-1 flex-col">
      <div className="shrink-0 border-b border-line bg-panel">{header}{strip}</div>
      <div className="flex min-h-0 flex-1">
        <div className="flex min-w-0 flex-1 flex-col">
          <div className="shrink-0 px-4 pt-3">
            <Tiles tiles={facts.tiles} show={filters.show} onShow={(show) => setFilter({ show })} />
          </div>
          {/* The count, Clear and Columns keep their place on the right of the first row; the filters give way (the search narrows, and only then they wrap). */}
          <div className="flex shrink-0 items-start gap-1.5 px-4 py-2.5">
            <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-0.5 gap-y-1">
              <Segmented aria-label="View" value={view} onChange={setView} options={VIEW_OPTIONS} className="mr-1.5 shrink-0" />
              <SearchInput value={filters.q} onValueChange={(q) => setFilter({ q: q || undefined })} label="Search tickets" placeholder={tight ? 'Search' : 'Search tickets'} className={cn('mr-0.5 max-w-40 flex-1', tight ? 'min-w-[84px]' : 'min-w-[112px]')} />
              <Button variant="ghost" icon={UserRound} pressed={filters.who === 'me'} onClick={() => setFilter({ who: filters.who === 'me' ? undefined : 'me' })} className={cn('px-2', toggle(filters.who === 'me'))}>Mine</Button>
              <Select variant="ghost" aria-label="Assignee" placeholder="Assignee" value={other || null} onChange={(who) => setFilter({ who: who === 'all' ? undefined : who })} options={people} className={cn('shrink-0 px-2', facet(!!other))} />
              <Select variant="ghost" aria-label="Type" placeholder="Type" value={filters.type || null} onChange={(type) => setFilter({ type: type === 'all' ? undefined : type })} options={[{ value: 'all', label: 'Any type' }, ...TYPES.map((t) => ({ value: t as string, label: TYPE_LABEL[t], icon: typeIconOf(t) }))]} className={cn('shrink-0 px-2', facet(!!filters.type))} />
              <Select variant="ghost" aria-label="Priority" placeholder="Priority" value={filters.prio || null} onChange={(prio) => setFilter({ prio: prio === 'all' ? undefined : prio })} options={[{ value: 'all', label: 'Any priority' }, ...PRIORITIES.map((p) => ({ value: p as string, label: PRIORITY_LABEL[p], icon: priorityIconOf(p) }))]} className={cn('shrink-0 px-2', facet(!!filters.prio))} />
              <Button variant="ghost" icon={GitBranch} pressed={filters.branch} onClick={() => setFilter({ branch: filters.branch ? undefined : '1' })} className={cn('px-2', toggle(filters.branch))}>Has a branch</Button>
              <Button variant="ghost" pressed={filters.show === 'waiting'} onClick={() => setFilter({ show: filters.show === 'waiting' ? undefined : 'waiting' })} className={cn('px-2', toggle(filters.show === 'waiting'))}>Needs me</Button>
            </div>
            <div className="flex h-7 shrink-0 items-center gap-1">
              {address.filtered && (
                <span className="flex items-center gap-2 whitespace-nowrap px-1 text-xs text-muted" aria-live="polite">
                  <span className="tnum">{shown.length} of {facts.tickets.length}</span>
                  <Link onClick={clearFilters}>Clear</Link>
                </span>
              )}
              {view === 'table' && <ColumnsMenu shown={shownCols} chosen={chosen} compact={tight} onChange={(next) => setUi('overview:columns', next)} />}
            </div>
          </div>
          <div className="min-h-0 flex-1 px-4 pb-3">
            {/* Measured without the padding: this is the room the table has. */}
            <div ref={body} className="h-full min-w-0">
            {!shown.length && address.filtered ? empty
              : view === 'table' ? <TableView project={project} me={me} tickets={shown} sort={sort} selected={open?.ticket.key} shown={shownCols} onSort={(key, desc) => setFilter({ sort: key === 'key' && !desc ? undefined : `${desc ? '-' : ''}${key}` })} onOpen={openTicket} />
              : view === 'milestones' ? <Milestones project={project} me={me} columns={columns} milestones={project.board.milestones} tickets={shown} all={facts.tickets} selected={open?.ticket.key} actions={card} />
              : <Board project={project} me={me} columns={columns} tickets={shown} selected={open?.ticket.key} actions={card} />}
            </div>
          </div>
        </div>
        {activity}
      </div>
      <TicketDrawer f={open} facts={facts} project={project} projectId={projectId} me={me} top={top} onClose={() => openTicket(undefined)} onOpen={openTicket} onAct={act} />
      {creating && (
        <NewTicketDialog
          project={project}
          projectId={projectId}
          me={me}
          onClose={() => setCreating(false)}
          onCreated={(key) => {
            setCreating(false);
            openTicket(key);
          }}
        />
      )}
    </div>
  );
}
