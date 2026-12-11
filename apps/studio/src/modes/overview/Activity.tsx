/**
 * The project's activity, newest first, grouped by day: who, what, on which ticket, when.
 * It is the store's `project.activity`, so it grows while agents work.
 */
import { useMemo } from 'react';
import { PanelRightClose } from 'lucide-react';
import type { Activity, ActivityKind, Project, TicketKey } from '@/model/types';
import { IconButton, Select, cn } from '@/ui';
import type { SelectOption } from '@/ui';
import { AuthorAvatar, Key, authorName } from './bits';
import { ago, clock, dayLabel, dayStart, useNow } from './words';

export type KindFilter = ActivityKind | 'all';
const KINDS: SelectOption<KindFilter>[] = [
  { value: 'all', label: 'Everything' },
  { value: 'commit', label: 'Saved changes' },
  { value: 'pr', label: 'Pull requests' },
  { value: 'agent', label: 'Agents' },
  { value: 'plan', label: 'Plans' },
  { value: 'test', label: 'Tests' },
  { value: 'board', label: 'Board' },
  { value: 'comment', label: 'Comments' },
  { value: 'workspace', label: 'Workspaces' },
  { value: 'deploy', label: 'Deploys' },
];
const SHOWN = 80;

export function ActivityPanel({ project, me, kind, onKind, onOpen, onHide, className }: { project: Project; me: string; kind: KindFilter; onKind: (kind: KindFilter) => void; onOpen: (key: TicketKey) => void; onHide: () => void; className?: string }) {
  const now = useNow();
  const days = useMemo(() => {
    const list = (kind === 'all' ? project.activity : project.activity.filter((a) => a.kind === kind)).slice(0, SHOWN);
    const out: { day: number; items: Activity[] }[] = [];
    for (const a of list) {
      const day = dayStart(a.at);
      if (out[out.length - 1]?.day !== day) out.push({ day, items: [] });
      out[out.length - 1]!.items.push(a);
    }
    return out;
  }, [project.activity, kind]);
  const today = dayStart(now);

  return (
    <aside aria-label="Activity" className={cn('flex min-h-0 shrink-0 flex-col border-l border-line bg-panel', className)}>
      <header className="flex h-10 shrink-0 items-center gap-1 border-b border-line pl-3 pr-1.5">
        <h2 className="text-sm font-semibold">Activity</h2>
        <span className="flex-1" />
        <Select size="sm" variant="ghost" aria-label="Show activity of kind" value={kind} onChange={onKind} options={KINDS} placement="bottom-end" className="text-muted" />
        <IconButton label="Hide activity" icon={PanelRightClose} size="sm" onClick={onHide} />
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto scroll-thin">
        {!days.length && <p className="px-3 py-4 text-xs text-muted">{kind === 'all' ? 'Nothing has happened in this project yet.' : 'Nothing of this kind yet.'}</p>}
        {days.map((group) => (
          <section key={group.day} aria-label={dayLabel(group.day, now)}>
            <h3 className="sticky top-0 z-[1] bg-panel px-3 pb-1 pt-2.5 text-2xs font-medium text-faint">{dayLabel(group.day, now)}</h3>
            <ul className="px-1.5 pb-1">
              {group.items.map((a) => {
                const who = authorName(project, a.by, me);
                const when = group.day === today ? ago(a.at, now) : clock(a.at);
                // The ticket is named when the sentence does not already name it.
                const showKey = a.ticket && !a.text.includes(a.ticket);
                const body = (
                  <>
                    <span className="mt-0.5 flex shrink-0"><AuthorAvatar project={project} by={a.by} /></span>
                    <span className="flex min-w-0 flex-1 flex-col">
                      <span className="line-clamp-2 break-words text-xs leading-4 text-ink">{a.text}</span>
                      <span className="flex items-center gap-1.5 text-2xs text-muted">
                        <span className="truncate">{who}</span>
                        {showKey && <Key>{a.ticket}</Key>}
                        <span className="flex-1" />
                        <span className="shrink-0 whitespace-nowrap text-faint tnum">{when}</span>
                      </span>
                    </span>
                  </>
                );
                return (
                  <li key={a.id}>
                    {a.ticket && project.tickets[a.ticket] ? (
                      <button type="button" onClick={() => onOpen(a.ticket!)} aria-label={`${who}: ${a.text}. Open ${a.ticket}`} className="flex w-full gap-2 rounded-sm px-1.5 py-1.5 text-left hover:bg-hover focus-ring-inset">
                        {body}
                      </button>
                    ) : (
                      <div className="flex gap-2 px-1.5 py-1.5">{body}</div>
                    )}
                  </li>
                );
              })}
            </ul>
          </section>
        ))}
      </div>
    </aside>
  );
}
