/** Small pieces every Overview view shares: type and priority icons, people, the ticket key. */
import type { ReactElement, ReactNode } from 'react';
import { Bot, Bug, ChevronDown, ChevronUp, ChevronsDown, ChevronsUp, Compass, Equal, Sparkles, TriangleAlert, UserRound, Workflow } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import type { AgentKind, Author, BoardColumn, Priority, Project, TicketType } from '@/model/types';
import { AGENTS } from '@/model/types';
import { Avatar, Tooltip, cn } from '@/ui';
import type { AvatarSize, Tone } from '@/ui';
import { PRIORITY_LABEL, TYPE_LABEL } from './facts';
import type { TicketFacts } from './facts';

export const TONE_TEXT: Record<Tone, string> = {
  neutral: 'text-muted',
  blue: 'text-blue-ink',
  ok: 'text-ok-ink',
  warn: 'text-warn-ink',
  bad: 'text-bad-ink',
  accent: 'text-accent-ink',
  violet: 'text-violet-ink',
};
export const TONE_FILL: Record<Tone, string> = {
  neutral: 'bg-faint',
  blue: 'bg-blue',
  ok: 'bg-ok',
  warn: 'bg-warn',
  bad: 'bg-bad',
  accent: 'bg-accent',
  violet: 'bg-violet',
};

/** A tooltip that shows a little sooner than the kit's default: cards are read by hovering. */
export function Tip({ content, children }: { content: ReactNode; children: ReactElement<any> }) {
  return <Tooltip content={content} delay={250}>{children}</Tooltip>;
}

const TYPE_ICON: Record<TicketType, { icon: LucideIcon; tone: Tone }> = {
  feature: { icon: Sparkles, tone: 'blue' },
  bug: { icon: Bug, tone: 'bad' },
  error: { icon: TriangleAlert, tone: 'bad' },
  plan: { icon: Compass, tone: 'violet' },
};
export function TypeIcon({ type, className }: { type: TicketType; className?: string }) {
  const { icon: Icon, tone } = TYPE_ICON[type];
  return (
    <Tip content={TYPE_LABEL[type]}>
      <span role="img" aria-label={TYPE_LABEL[type]} className={cn('inline-flex shrink-0', TONE_TEXT[tone], className)}>
        <Icon className="size-3.5" aria-hidden />
      </span>
    </Tip>
  );
}

const PRIORITY_ICON: Record<Priority, { icon: LucideIcon; tone: Tone }> = {
  highest: { icon: ChevronsUp, tone: 'bad' },
  high: { icon: ChevronUp, tone: 'bad' },
  medium: { icon: Equal, tone: 'warn' },
  low: { icon: ChevronDown, tone: 'blue' },
  lowest: { icon: ChevronsDown, tone: 'blue' },
};
export function PriorityIcon({ priority, className }: { priority: Priority; className?: string }) {
  const { icon: Icon, tone } = PRIORITY_ICON[priority];
  const label = `${PRIORITY_LABEL[priority]} priority`;
  return (
    <Tip content={label}>
      <span role="img" aria-label={label} className={cn('inline-flex shrink-0', TONE_TEXT[tone], className)}>
        <Icon className="size-3.5" strokeWidth={2.4} aria-hidden />
      </span>
    </Tip>
  );
}
/** For menus and selects, where the kit sizes the icon. */
export const typeIconOf = (type: TicketType): LucideIcon => TYPE_ICON[type].icon;
export const priorityIconOf = (priority: Priority): LucideIcon => PRIORITY_ICON[priority].icon;

export function Key({ children, className }: { children: ReactNode; className?: string }) {
  return <span className={cn('shrink-0 whitespace-nowrap font-mono text-2xs font-medium text-muted', className)}>{children}</span>;
}

export function ColumnDot({ column, className }: { column: BoardColumn | undefined; className?: string }) {
  // The colour is the column's own, as set on Povio Boards.
  return <span aria-hidden className={cn('size-2 shrink-0 rounded-full', !column && 'bg-faint', className)} style={column ? { backgroundColor: column.color } : undefined} />;
}

const DISC: Record<AvatarSize, string> = { xs: 'size-4', sm: 'size-5', md: 'size-6', lg: 'size-8' };
const GLYPH: Record<AvatarSize, string> = { xs: 'size-2.5', sm: 'size-3', md: 'size-3.5', lg: 'size-4' };

/** An agent where a person's avatar would be. The cloud agent is violet, local agents blue. */
export function AgentAvatar({ agent, size = 'sm', ring, className }: { agent: AgentKind; size?: AvatarSize; ring?: boolean; className?: string }) {
  const label = AGENTS[agent].label;
  return (
    <span
      role="img" aria-label={label} title={label}
      className={cn('inline-flex shrink-0 items-center justify-center rounded-full', agent === 'robodev' ? 'bg-violet-soft text-violet-ink' : 'bg-blue-soft text-blue-ink', DISC[size], ring && 'shadow-[0_0_0_1.5px_var(--color-panel)]', className)}
    >
      <Bot className={GLYPH[size]} aria-hidden />
    </span>
  );
}

/** Who did something: a person, an agent, or CI. */
export function AuthorAvatar({ project, by, size = 'sm' }: { project: Project; by: Author; size?: AvatarSize }) {
  if (by.kind === 'agent') return <AgentAvatar agent={by.agent} size={size} />;
  if (by.kind === 'ci') {
    return (
      <span role="img" aria-label="CI" title="CI" className={cn('inline-flex shrink-0 items-center justify-center rounded-full bg-panel-3 text-muted', DISC[size])}>
        <Workflow className={GLYPH[size]} aria-hidden />
      </span>
    );
  }
  const person = project.people.find((x) => x.id === by.id);
  return <Avatar name={person?.name ?? by.id} color={person?.color} size={size} />;
}
export const authorName = (project: Project, by: Author, me?: string): string =>
  by.kind === 'agent' ? AGENTS[by.agent].label : by.kind === 'ci' ? 'CI' : by.id === me ? 'You' : (project.people.find((x) => x.id === by.id)?.name ?? by.id);

/** A ticket's assignees, the Robodev agent among them where it does the work. */
export function People({ f, size = 'sm' }: { f: TicketFacts; size?: AvatarSize }) {
  if (!f.people.length && !f.robodev) {
    return (
      <Tip content="No assignee">
        <span role="img" aria-label="No assignee" className={cn('inline-flex shrink-0 items-center justify-center rounded-full border border-dashed border-line-strong text-faint', DISC[size])}>
          <UserRound className={GLYPH[size]} aria-hidden />
        </span>
      </Tip>
    );
  }
  return (
    <span role="group" aria-label={[...f.people.map((p) => p.name), ...(f.robodev ? [AGENTS.robodev.label] : [])].join(', ')} className="inline-flex shrink-0 items-center">
      {f.people.map((p, i) => <Avatar key={p.id} name={p.name} color={p.color} size={size} ring className={i > 0 ? '-ml-1' : undefined} />)}
      {f.robodev && <AgentAvatar agent="robodev" size={size} ring className={f.people.length ? '-ml-1' : undefined} />}
    </span>
  );
}
export const peopleNames = (f: TicketFacts): string => [...f.people.map((p) => p.name), ...(f.robodev ? [AGENTS.robodev.label] : [])].join(', ');
