/**
 * The header of the middle column: which ticket (or branch) this is, where it is on the board,
 * who is on it and where it runs, and the tabs.
 */
import { ChevronDown, Cloud, GitBranch, Laptop, PanelLeftOpen, PanelRightOpen, Tag, Ticket as TicketIcon, Users } from 'lucide-react';
import { planOf } from '@/model/plan';
import type { Priority } from '@/model/types';
import { runsFor } from '@/model/workspace';
import { openDialog } from '@/shell/dialogs/state';
import { useHere } from '@/shell/here';
import { useThread } from '@/store';
import * as actions from '@/store/actions';
import { AvatarStack, Badge, Button, IconButton, Menu, Pill, Tabs, toast } from '@/ui';
import type { TabItem, Tone } from '@/ui';
import { agentLabel, firstName, openTab, personOf } from './lib';
import type { BuildTab } from './lib';

const PRIORITY: Record<Priority, { label: string; tone: Tone }> = {
  highest: { label: 'Highest', tone: 'bad' }, high: { label: 'High', tone: 'accent' }, medium: { label: 'Medium', tone: 'neutral' }, low: { label: 'Low', tone: 'neutral' }, lowest: { label: 'Lowest', tone: 'neutral' },
};

export function Header({ tab, listHidden, previewHidden, onShowList, onShowPreview }: { tab: BuildTab; listHidden: boolean; previewHidden: boolean; onShowList: () => void; onShowPreview: () => void }) {
  const { projectId, project, wsId, ctx, me } = useHere();
  const ws = ctx.workspace;
  const ticket = ctx.ticket;
  const thread = useThread(projectId, wsId);
  const runs = runsFor(ws, me);
  const column = ticket ? project.board?.columns.find((c) => c.id === ticket.column) : undefined;
  const plan = planOf(ctx.spec, ticket?.key);
  const people = (ticket?.assignees ?? []).map((id) => personOf(project, id)).filter((x) => !!x);

  let where: { icon: typeof Cloud; text: string } | undefined;
  if (ws.kind !== 'base' && ws.status !== 'merged') {
    if (runs === 'cloud') where = { icon: Cloud, text: `Cloud · ${agentLabel(thread?.agent ?? 'robodev')}` };
    else if (runs === 'preview') where = { icon: Users, text: `${firstName(project, ws.owner)}'s branch` };
    else where = { icon: Laptop, text: thread ? `Local · ${agentLabel(thread.agent)}` : 'Local' };
  }
  const tabs: TabItem<BuildTab>[] = [
    { value: 'chat', label: 'Chat' },
    { value: 'brief', label: 'Brief' },
    { value: 'plan', label: 'Plan', trailing: plan ? <Badge tone={plan.status === 'approved' ? 'ok' : plan.status === 'draft' ? 'violet' : 'warn'}>{plan.status === 'approved' ? 'Approved' : plan.status === 'draft' ? 'Draft' : 'Changes asked'}</Badge> : undefined },
    { value: 'compare', label: 'Compare' },
    { value: 'map', label: 'Map' },
  ];
  const createTicket = () => {
    const r = actions.createTicketFromWorkspace(projectId, wsId);
    toast(r.ok ? `Created ${r.key} from this work.` : r.text, r.ok ? { tone: 'ok', description: `The branch ${ws.branch} is recorded on the card, and the card is In Progress.` } : { tone: 'warn' });
  };

  return (
    <header className="shrink-0 border-b border-line bg-panel">
      <div className="flex min-h-10 items-center gap-2 px-3 pt-2">
        {listHidden && <IconButton label="Show the work list" icon={PanelLeftOpen} variant="ghost" size="sm" onClick={onShowList} />}
        {ticket ? <span className="shrink-0 font-mono text-xs text-muted">{ticket.key}</span> : <GitBranch className="size-4 shrink-0 text-muted" aria-hidden />}
        <h1 className="min-w-0 flex-1 truncate text-lg font-semibold leading-[24px]" title={ticket?.title ?? ws.title}>{ticket?.title ?? (ws.kind === 'base' ? project.baseBranch : ws.title)}</h1>
        {previewHidden && <Button size="sm" variant="ghost" icon={PanelRightOpen} onClick={onShowPreview}>Preview</Button>}
      </div>
      <div className="flex min-h-8 flex-wrap items-center gap-x-2 gap-y-1 px-3 pb-1.5 pt-0.5">
        {ticket && column && project.board && (
          <Menu
            aria-label="Move to column"
            items={project.board.columns.map((c) => ({ id: c.id, label: c.title, checked: c.id === ticket.column, onSelect: () => void actions.moveTicket(projectId, ticket.key, c.id) }))}
            trigger={
              <button type="button" aria-label={`Column: ${column.title}`} className="flex h-6 items-center gap-1.5 rounded-sm border border-line bg-panel px-2 text-xs font-medium text-ink hover:bg-hover focus-ring">
                <span className="size-2 rounded-full" style={{ backgroundColor: column.color }} aria-hidden />
                {column.title}
                <ChevronDown className="size-3 text-muted" aria-hidden />
              </button>
            }
          />
        )}
        {ticket && <Badge tone={PRIORITY[ticket.priority].tone}>{PRIORITY[ticket.priority].label}</Badge>}
        {ticket && <Badge>{ticket.type}</Badge>}
        {people.length > 0 && (
          <span className="flex items-center gap-1.5 text-xs text-muted">
            <AvatarStack people={people.map((p) => ({ name: p.name, color: p.color }))} size="xs" />
            {people.map((p) => (p.id === me ? 'You' : p.name.split(' ')[0])).join(', ')}
          </span>
        )}
        {ticket && !people.length && runs !== 'cloud' && <span className="text-xs text-warn-ink">No assignee</span>}
        {ws.kind !== 'base' && !ticket && <Pill mono icon={GitBranch} maxWidth={260} title={ws.branch}>{ws.branch}</Pill>}
        {where && <span className="flex items-center gap-1 text-xs text-muted"><where.icon className="size-3.5" aria-hidden />{where.text}</span>}
        {ws.kind === 'base' && !ticket && <span className="text-xs text-muted">Read-only. It changes when work is signed off.</span>}
        {ws.kind === 'base' && ticket && <span className="text-xs text-muted">Not started: shown on {project.baseBranch}</span>}
        {ws.kind === 'scratch' && ws.status === 'active' && (
          <span className="flex items-center gap-1.5">
            <Button size="sm" icon={TicketIcon} disabled={!project.board} onClick={createTicket}>Create a ticket</Button>
            <Button size="sm" icon={Tag} disabled={!project.board} onClick={() => openDialog({ kind: 'attach', where: { projectId, wsId } })}>Attach to a ticket</Button>
          </span>
        )}
      </div>
      <Tabs aria-label="Build" value={tab} onChange={openTab} items={tabs} className="border-b-0 px-3" />
    </header>
  );
}
