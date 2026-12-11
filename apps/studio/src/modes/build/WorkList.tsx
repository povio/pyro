/**
 * The work list: everything you can work on, grouped by what it needs. A row is a ticket (or a
 * branch without a ticket); clicking it switches workspace and keeps the tab you are on.
 * It shows the same things as the top bar's switcher, as a list you can leave open.
 */
import { useMemo, useState } from 'react';
import { Bot, PanelLeftClose, UserRound } from 'lucide-react';
import { AGENTS } from '@/model/types';
import type { Project, TicketKey, WorkspaceSummary } from '@/model/types';
import { useHere } from '@/shell/here';
import { go } from '@/shell/router';
import { useSummaries, useWaiting } from '@/store';
import { AvatarStack, IconButton, SearchInput, StatusDot, cn } from '@/ui';
import type { Tone } from '@/ui';
import { personOf, stateLine, tabOf } from './lib';

type Group = 'Waiting for you' | 'In progress' | 'Not started' | 'Done recently';
const GROUPS: Group[] = ['Waiting for you', 'In progress', 'Not started', 'Done recently'];

interface Item {
  /** The workspace part of the address. */
  w: string;
  key?: TicketKey;
  title: string;
  branch?: string;
  line: string;
  tone: Tone;
  pulse?: boolean;
  group: Group;
  people: { name: string; color?: string }[];
  /** The Robodev agent works on it: the board shows it next to the assignees. */
  robodev?: boolean;
}

function itemsOf(p: Project, summaries: WorkspaceSummary[], triage: Set<TicketKey>): Item[] {
  const out: Item[] = [];
  const people = (ids: string[]) => ids.map((id) => personOf(p, id)).filter((x) => !!x).map((x) => ({ name: x.name, color: x.color }));
  const taken = new Set<TicketKey>();
  for (const s of summaries) {
    if (s.kind === 'base' || s.status === 'discarded' || s.kind === 'variant') continue;
    if (s.ticket) taken.add(s.ticket);
    const t = s.ticket ? p.tickets[s.ticket] : undefined;
    const line = stateLine(p, s);
    const group: Group = s.status === 'merged' ? 'Done recently' : s.waiting ? 'Waiting for you' : 'In progress';
    // Who the board shows: a ticket's assignees (nobody is nobody, whoever started the work), and the Robodev agent on a
    // cloud agent's live branch. A branch without a ticket shows its owner.
    const live = s.status === 'active' || s.status === 'parked';
    const robodev = !!t && live && (!!p.workspaces[s.id]?.cloud || s.agent?.kind === 'robodev');
    out.push({ w: s.id, key: s.ticket, title: t?.title ?? s.title, branch: s.branch, line: line.text, tone: line.tone, pulse: line.pulse, group, people: people(t ? t.assignees : [s.owner]), robodev });
  }
  for (const t of Object.values(p.tickets)) {
    if (taken.has(t.key)) continue;
    const done = p.board?.columns.find((c) => c.id === t.column)?.statusGroup === 'done';
    const waits = triage.has(t.key);
    out.push({
      w: t.key.toLowerCase(), key: t.key, title: t.title,
      line: done ? 'Done' : waits ? 'Triage: no assignee' : 'Not started', tone: done ? 'ok' : waits ? 'warn' : 'neutral',
      group: done ? 'Done recently' : waits ? 'Waiting for you' : 'Not started', people: people(t.assignees),
    });
  }
  return out;
}

export function WorkList({ onCollapse }: { onCollapse: () => void }) {
  const { projectId, project, wsId, ticketKey, ctx, route } = useHere();
  const summaries = useSummaries(projectId);
  const waiting = useWaiting(projectId);
  const [query, setQuery] = useState('');
  const items = useMemo(() => itemsOf(project, summaries, new Set(waiting.filter((w) => !w.workspace && w.ticket).map((w) => w.ticket!))), [project, summaries, waiting]);
  const q = query.trim().toLowerCase();
  const shown = q ? items.filter((i) => `${i.key ?? ''} ${i.title} ${i.branch ?? ''} ${i.line}`.toLowerCase().includes(q)) : items;
  const current = ctx.workspace.kind === 'base' ? ticketKey?.toLowerCase() : wsId;
  const open = (w: string) => go({ w, sub: [tabOf(route.sub)], params: { details: route.params.details } });

  return (
    <aside aria-label="Work list" className="flex min-h-0 w-[280px] shrink-0 flex-col border-r border-line bg-panel">
      <div className="flex h-10 shrink-0 items-center gap-2 pl-3 pr-1.5">
        <h2 className="flex-1 text-sm font-semibold">Work</h2>
        <IconButton label="Hide the work list" icon={PanelLeftClose} variant="ghost" size="sm" onClick={onCollapse} />
      </div>
      <div className="shrink-0 px-2 pb-2">
        <SearchInput value={query} onValueChange={setQuery} placeholder="Search work" size="sm" />
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-3 scroll-thin">
        {GROUPS.map((group) => {
          const rows = shown.filter((i) => i.group === group);
          if (!rows.length) return null;
          return (
            <section key={group} aria-label={group} className="mb-2">
              <h3 className="flex items-center gap-1.5 px-2 pb-1 pt-2 text-2xs font-semibold uppercase tracking-wide text-faint">
                {group}
                <span className="font-normal tnum">{rows.length}</span>
              </h3>
              {rows.map((i) => {
                const selected = i.w === current;
                return (
                  <button
                    key={i.w}
                    type="button"
                    aria-current={selected ? 'true' : undefined}
                    aria-label={`${i.key ?? i.branch ?? ''} ${i.title}: ${i.line}`}
                    onClick={() => open(i.w)}
                    className={cn('flex w-full flex-col gap-0.5 rounded-sm px-2 py-1.5 text-left focus-ring-inset', selected ? 'bg-blue-soft' : 'hover:bg-hover')}
                  >
                    <span className="flex items-center gap-2">
                      <span className={cn('min-w-0 flex-1 truncate font-mono text-2xs', selected ? 'text-blue-ink' : 'text-muted')}>{i.key ?? i.branch}</span>
                      {(i.people.length > 0 || i.robodev) && (
                        <span className="inline-flex shrink-0 items-center">
                          {i.people.length > 0 && <AvatarStack people={i.people} size="xs" max={2} />}
                          {i.robodev && (
                            <span role="img" aria-label={AGENTS.robodev.label} title={AGENTS.robodev.label} className={cn('inline-flex size-4 shrink-0 items-center justify-center rounded-full bg-violet-soft text-violet-ink shadow-[0_0_0_1.5px_var(--color-panel)]', i.people.length > 0 && '-ml-1')}>
                              <Bot className="size-2.5" aria-hidden />
                            </span>
                          )}
                        </span>
                      )}
                      {i.key && !i.people.length && !i.robodev && (
                        <span role="img" aria-label="No assignee" title="No assignee" className="inline-flex size-4 shrink-0 items-center justify-center rounded-full border border-dashed border-line-strong text-faint">
                          <UserRound className="size-2.5" aria-hidden />
                        </span>
                      )}
                    </span>
                    <span className="truncate text-sm font-medium text-ink">{i.title}</span>
                    <StatusDot tone={i.tone} pulse={i.pulse} hollow={i.line === 'Not started'} className="text-xs text-muted">{i.line}</StatusDot>
                  </button>
                );
              })}
            </section>
          );
        })}
        {!shown.length && (
          <p className="px-2 py-6 text-center text-xs text-muted">
            {query.trim() ? `Nothing matches "${query.trim()}".` : 'No tickets and no branches yet. Work you start shows up here.'}
          </p>
        )}
      </div>
    </aside>
  );
}
