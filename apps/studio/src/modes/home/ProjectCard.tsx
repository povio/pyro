/** One project on the projects home: what it is, and the live facts of its workspaces. */
import { Ellipsis, FolderInput, GitBranch, LayoutDashboard, Pencil, Trash } from 'lucide-react';
import type { Project } from '@/model/types';
import { BranchName } from '@/shell/BranchPill';
import { useLastPlace } from '@/shell/place';
import { A, MODE_LABEL, go } from '@/shell/router';
import { projectEntry } from '@/shell/spotlight/items';
import { useSummaries, useWaiting } from '@/store';
import { IconButton, Menu, StatusDot, Tag, cn } from '@/ui';
import type { MenuItem } from '@/ui';

/** "just now", "12 min ago", "yesterday", "9 days ago". Something that happened, never an estimate. */
export function ago(at: number, now: number): string {
  const min = Math.max(0, Math.round((now - at) / 60_000));
  if (min < 2) return 'just now';
  if (min < 60) return `${min} min ago`;
  const hours = Math.round(min / 60);
  if (hours < 24) return `${hours} ${hours === 1 ? 'hour' : 'hours'} ago`;
  const days = Math.round(hours / 24);
  return days === 1 ? 'yesterday' : `${days} days ago`;
}

function Fact({ value, label, tone }: { value: number; label: string; tone?: 'accent' | 'warn' }) {
  return (
    <div className="flex min-w-0 flex-1 flex-col gap-0.5">
      <span className={cn('text-lg font-semibold tnum', value === 0 ? 'text-faint' : tone === 'accent' ? 'text-accent-ink' : tone === 'warn' ? 'text-warn-ink' : 'text-ink')}>{value}</span>
      <span className="truncate text-2xs text-muted">{label}</span>
    </div>
  );
}

export interface ProjectCardProps {
  project: Project;
  groups: string[];
  now: number;
  onRename: (p: Project) => void;
  onMove: (p: Project, group: string | undefined) => void;
  onNewGroup: (p: Project) => void;
  onRemove: (p: Project) => void;
}

export function ProjectCard({ project: p, groups, now, onRename, onMove, onNewGroup, onRemove }: ProjectCardProps) {
  const summaries = useSummaries(p.id);
  const waiting = useWaiting(p.id);
  const active = summaries.filter((s) => s.kind !== 'base' && s.status === 'active').length;
  const unsaved = summaries.reduce((n, s) => n + s.unsaved, 0);
  // The card opens the project where you left it: the workspace you were last on, in the mode you had it in.
  const last = useLastPlace(p);
  const first = projectEntry(p);
  const entry = last.to ?? first;
  const lastName = last.workspace ? (last.workspace.ticket ?? last.workspace.title) : undefined;
  const initials = p.name.split(/\s+/).filter(Boolean).slice(0, 2).map((w) => w[0]!.toUpperCase()).join('');

  const menu: MenuItem[] = [
    { label: 'Rename', icon: Pencil, onSelect: () => onRename(p) },
    { type: 'separator' },
    { type: 'section', label: 'Move to group' },
    ...groups.map((g): MenuItem => ({ id: `group:${g}`, label: g, checked: p.group === g, onSelect: () => onMove(p, g) })),
    { id: 'group:none', label: 'No group', checked: !p.group || !groups.includes(p.group), onSelect: () => onMove(p, undefined) },
    { id: 'group:new', label: 'New group', icon: FolderInput, onSelect: () => onNewGroup(p) },
    { type: 'separator' },
    { label: 'Remove from Studio', icon: Trash, danger: true, onSelect: () => onRemove(p) },
  ];

  return (
    <article
      aria-label={p.name}
      onClick={() => go(entry)}
      className="group flex flex-col rounded-md border border-line bg-panel shadow-raise transition-colors duration-150 hover:border-line-strong"
    >
      <div className="flex items-start gap-3 px-3.5 pt-3.5">
        <span className="flex size-9 shrink-0 items-center justify-center rounded-md text-sm font-semibold text-on-solid" style={{ backgroundColor: p.color }} aria-hidden>
          {initials}
        </span>
        <div className="min-w-0 flex-1">
          <A to={entry} onClick={(event) => event.stopPropagation()} className="block truncate rounded-xs text-base font-semibold text-ink hover:underline" aria-label={`Open ${p.name}`}>
            {p.name}
          </A>
          <div className="truncate font-mono text-xs text-muted">{p.repo}</div>
        </div>
        <span onClick={(event) => event.stopPropagation()} className="-mr-1.5 -mt-1 shrink-0">
          <Menu placement="bottom-end" aria-label={`${p.name} menu`} trigger={<IconButton label={`More for ${p.name}`} icon={Ellipsis} size="sm" tooltip={false} />} items={menu} />
        </span>
      </div>
      <div className="flex flex-wrap gap-1 px-3.5 pt-2.5">
        {p.stack.map((s) => <Tag key={s}>{s}</Tag>)}
      </div>
      <div className="flex gap-3 px-3.5 pb-3 pt-3.5">
        <Fact value={active} label={active === 1 ? 'active workspace' : 'active workspaces'} />
        <Fact value={waiting.length} label="waiting for you" tone="accent" />
        <Fact value={unsaved} label={unsaved === 1 ? 'unsaved change' : 'unsaved changes'} tone="warn" />
      </div>
      <div className="flex flex-col gap-1.5 border-t border-line px-3.5 py-2.5 text-xs">
        <div className="flex h-[18px] items-center gap-1.5 text-muted">
          {last.workspace && last.to ? (
            <>
              <GitBranch className="size-3 shrink-0" aria-hidden />
              <A
                to={last.to}
                onClick={(event) => event.stopPropagation()}
                className="flex min-w-0 items-center gap-1 whitespace-nowrap rounded-xs hover:text-ink hover:underline"
                aria-label={`Go to ${lastName} in ${p.name}`}
                title={last.workspace.kind === 'base' ? undefined : `${lastName} · ${last.workspace.branch}, in ${MODE_LABEL[last.to.mode ?? 'build']}`}
              >
                <span className="shrink-0">Last on {lastName}</span>
                {last.workspace.kind !== 'base' && (
                  <>
                    <span className="shrink-0" aria-hidden>·</span>
                    <BranchName name={last.workspace.branch} className="font-mono text-2xs" />
                  </>
                )}
              </A>
            </>
          ) : (
            <>
              {p.board ? <LayoutDashboard className="size-3 shrink-0" aria-hidden /> : <GitBranch className="size-3 shrink-0" aria-hidden />}
              {/* Nothing to go back to yet, so the line says where the card leads. */}
              <span className="truncate">{p.board ? 'Opens on Overview' : `Opens on ${p.baseBranch}`}</span>
            </>
          )}
        </div>
        <div className="flex h-[18px] items-center gap-3 text-muted">
          <StatusDot tone="ok" hollow={!p.backend.linked}>{p.backend.linked ? 'Robodev' : 'No Robodev'}</StatusDot>
          <StatusDot tone="ok" hollow={!p.board}>{p.board ? 'Boards' : 'No board'}</StatusDot>
          <span className="flex-1" />
          <span className="shrink-0 text-faint">Opened {ago(p.openedAt, now)}</span>
        </div>
      </div>
    </article>
  );
}
