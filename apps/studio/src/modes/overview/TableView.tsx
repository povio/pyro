/** The same facts as the board, as sortable columns. A row opens the ticket. */
import { useMemo } from 'react';
import type { ReactNode } from 'react';
import { ArrowDown, ArrowUp } from 'lucide-react';
import type { Project, TicketKey } from '@/model/types';
import { Table, cn } from '@/ui';
import type { TableColumn } from '@/ui';
import { ColumnDot, Key, People, PriorityIcon, TypeIcon, peopleNames } from './bits';
import { COLUMNS } from './columns';
import type { ColumnId, Shown } from './columns';
import { PRIORITIES, PRIORITY_LABEL, TYPE_LABEL, keyNumber } from './facts';
import type { TicketFacts } from './facts';
import type { Sort } from './params';
import { Mark, placeMark, stateMarks } from './state';
import type { MarkInfo } from './state';

interface Row {
  f: TicketFacts;
  marks: Partial<Record<MarkInfo['id'], MarkInfo>>;
}

const AGENT_ORDER = ['question', 'plan-review', 'working', 'stopped', 'done', 'idle'];
const PLAN_ORDER = ['draft', 'changes-requested', 'approved'];
const text = (a: string, b: string): number => a.localeCompare(b);
const LAST = Number.MAX_SAFE_INTEGER;

/** What each column sorts by. Tickets without the fact go last. */
const SORTS: Record<string, (a: TicketFacts, b: TicketFacts) => number> = {
  key: (a, b) => keyNumber(a.ticket.key) - keyNumber(b.ticket.key),
  title: (a, b) => text(a.ticket.title, b.ticket.title),
  status: (a, b) => a.columnIndex - b.columnIndex,
  priority: (a, b) => PRIORITIES.indexOf(a.ticket.priority) - PRIORITIES.indexOf(b.ticket.priority),
  type: (a, b) => text(a.ticket.type, b.ticket.type),
  assignees: (a, b) => text(peopleNames(a) || '~', peopleNames(b) || '~'),
  milestone: (a, b) => text(a.milestone?.name ?? '~', b.milestone?.name ?? '~'),
  branch: (a, b) => text(a.space?.ws.branch ?? '~', b.space?.ws.branch ?? '~'),
  plan: (a, b) => {
    const rank = (f: TicketFacts) => (f.space?.plan ? PLAN_ORDER.indexOf(f.space.plan.status) * 1000 + (f.space.plan.total ? Math.round((f.space.plan.done / f.space.plan.total) * 100) : 0) : LAST);
    return rank(a) - rank(b);
  },
  agent: (a, b) => {
    const rank = (f: TicketFacts) => (f.space?.live && f.space.agent ? AGENT_ORDER.indexOf(f.space.agent.status) : LAST);
    return rank(a) - rank(b);
  },
  pr: (a, b) => (a.space?.sum.pr?.number ?? LAST) - (b.space?.sum.pr?.number ?? LAST),
  tests: (a, b) => {
    const rank = (f: TicketFacts) => (f.space?.live && f.space.sum.tests ? -f.space.sum.tests.fail : LAST);
    return rank(a) - rank(b);
  },
};

function SortHeader({ id, label, sort, onSort }: { id: string; label: string; sort: Sort; onSort: (key: string, desc: boolean) => void }) {
  const on = sort.key === id;
  const Arrow = on && sort.desc ? ArrowDown : ArrowUp;
  return (
    <button
      type="button"
      aria-label={`Sort by ${label}${on ? (sort.desc ? ', now descending' : ', now ascending') : ''}`}
      onClick={() => onSort(id, on ? !sort.desc : false)}
      className={cn('group -mx-1 inline-flex h-6 items-center gap-1 rounded-xs px-1 hover:text-ink', on && 'text-ink')}
    >
      {label}
      <Arrow className={cn('size-3 shrink-0', on ? 'opacity-100' : 'opacity-0 group-hover:opacity-40')} aria-hidden />
    </button>
  );
}

export function TableView({ project, me, tickets, sort, selected, shown, onSort, onOpen }: { project: Project; me: string; tickets: TicketFacts[]; sort: Sort; selected?: TicketKey; /** The columns to draw (see ./columns). */ shown: Shown; onSort: (key: string, desc: boolean) => void; onOpen: (key: TicketKey) => void }) {
  const rows = useMemo<Row[]>(() => {
    const by = SORTS[sort.key] ?? SORTS.key!;
    const sorted = [...tickets].sort((a, b) => by(a, b) * (sort.desc ? -1 : 1) || SORTS.key!(a, b));
    return sorted.map((f) => ({ f, marks: Object.fromEntries(stateMarks(f, project, me).map((m) => [m.id, m])) }));
  }, [tickets, sort.key, sort.desc, project, me]);

  const width = (id: ColumnId): number | undefined => COLUMNS.find((c) => c.id === id)?.width || undefined;
  const head = (id: ColumnId): ReactNode => <SortHeader id={id} label={COLUMNS.find((c) => c.id === id)?.label ?? id} sort={sort} onSort={onSort} />;
  const mark = (m: MarkInfo | undefined): ReactNode => (m ? <span className="flex items-center"><Mark mark={m} full /></span> : null);
  const cells: Record<ColumnId, Pick<TableColumn<Row>, 'render' | 'muted'>> = {
    key: { render: ({ f }) => <Key className="text-xs">{f.ticket.key}</Key> },
    title: { render: ({ f }) => <span className="block truncate font-medium" title={f.ticket.title}>{f.ticket.title}</span> },
    status: { render: ({ f }) => <span className="flex items-center gap-1.5 whitespace-nowrap"><ColumnDot column={f.column} />{f.column?.title ?? 'No column'}</span> },
    priority: { render: ({ f }) => <span className="flex items-center gap-1.5"><PriorityIcon priority={f.ticket.priority} />{PRIORITY_LABEL[f.ticket.priority]}</span> },
    type: { render: ({ f }) => <span className="flex items-center gap-1.5"><TypeIcon type={f.ticket.type} />{TYPE_LABEL[f.ticket.type]}</span> },
    assignees: { render: ({ f }) => <People f={f} /> },
    milestone: { muted: true, render: ({ f }) => <span className="block truncate">{f.milestone?.name ?? ''}</span> },
    branch: {
      render: ({ f }) => {
        const place = placeMark(f, project);
        const branch = f.space?.ws.branch ?? f.hiddenBranch;
        if (!branch) return <span className="text-xs text-faint">{place.long}</span>;
        return (
          <span className="flex items-center gap-1.5">
            <Mark mark={{ ...place, text: undefined }} />
            <span className="min-w-0 truncate font-mono text-2xs text-muted" title={branch}>{branch}</span>
          </span>
        );
      },
    },
    plan: { render: (r) => mark(r.marks.plan) },
    agent: { render: (r) => mark(r.marks.agent) },
    pr: { render: (r) => mark(r.marks.pr) },
    tests: { render: (r) => mark(r.marks.tests) },
  };
  const columns: TableColumn<Row>[] = COLUMNS.filter((c) => shown.ids.includes(c.id)).map((c) => ({ key: c.id, header: head(c.id), width: width(c.id), ...cells[c.id] }));

  return (
    <div className="h-full overflow-auto rounded-md border border-line bg-panel scroll-thin">
      {/* The title takes what the other columns leave, and never less than its minimum: below that the table scrolls. */}
      <div style={{ minWidth: shown.needs }}>
        <Table
          aria-label="Tickets"
          className="table-fixed"
          compact
          columns={columns}
          rows={rows}
          rowKey={(r) => r.f.ticket.key}
          selectedKey={selected ?? null}
          onRowClick={(r) => onOpen(r.f.ticket.key)}
          empty="No tickets match these filters."
        />
      </div>
    </div>
  );
}
