/** Start work on a ticket: the branch it gets, and who does it. */
import { useState } from 'react';
import { Bot, Cloud, GitBranch, Laptop, User } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { AGENTS } from '@/model/types';
import type { AgentKind, ChangeInput, ProjectId, TicketKey } from '@/model/types';
import { branchNameFor } from '@/model/workspace';
import { useProject, useStudio } from '@/store';
import { Button, Dialog, Pill, Switch, cn, toast } from '@/ui';
import * as compat from '../compat';
import { carryOver } from '../flows';
import { go } from '../router';
import { plural } from '../words';
import { closeDialog } from './state';

type Who = 'me' | AgentKind;

export function StartWorkDialog({ projectId, ticketKey, agent, carry, stay }: { projectId: ProjectId; ticketKey: TicketKey; agent?: AgentKind | null; carry?: ChangeInput[]; /** Opened by an edit: stay in the mode you are editing in. */ stay?: boolean }) {
  const project = useProject(projectId);
  const accounts = useStudio((s) => s.accounts);
  const ticket = project?.tickets[ticketKey];
  const [who, setWho] = useState<Who>(agent ?? 'me');
  const [planFirst, setPlanFirst] = useState(false);
  if (!project || !ticket) return null;
  const carrying = carry?.length ?? 0;
  const cloud = who === 'robodev';
  const branch = branchNameFor({ kind: 'ticket', title: ticket.title, ticket: ticketKey, cloud });
  const column = (group: 'in_progress' | 'todo', name: RegExp) => project.board?.columns.find((c) => name.test(c.title))?.title ?? project.board?.columns.find((c) => c.statusGroup === group)?.title;
  const lands = planFirst ? (column('todo', /planning/i) ?? 'Planning') : (column('in_progress', /progress/i) ?? 'In Progress');

  const options: { id: Who; label: string; where: string; icon: LucideIcon; off?: string }[] = [
    { id: 'me', label: "I'll do it", where: 'On this machine', icon: User },
    { id: 'claude-code', label: AGENTS['claude-code'].label, where: 'Local agent, in your worktree', icon: Bot, off: accounts.claude.signedIn ? undefined : 'Not signed in' },
    { id: 'codex', label: AGENTS.codex.label, where: 'Local agent, in your worktree', icon: Bot, off: accounts.codex.signedIn ? undefined : 'Not signed in' },
    { id: 'robodev', label: AGENTS.robodev.label, where: 'In the cloud. You never check it out', icon: Cloud, off: !accounts.robodev.signedIn ? 'Not signed in' : carrying ? 'Your change needs a workspace on this machine' : undefined },
  ];

  const start = () => {
    const res = compat.startWork(projectId, ticketKey, { agent: who === 'me' ? null : who, planOnly: planFirst });
    if (!res.ok) return void toast(res.text, { tone: 'warn' });
    carryOver(projectId, res.workspace, carry);
    closeDialog(true);
    // Started from an edit, you stay in the mode you were editing in; started as a button, you go to Build.
    go(stay ? { project: projectId, w: res.workspace } : { project: projectId, w: res.workspace, mode: 'build' });
    const doer = who === 'me' ? '' : ` ${AGENTS[who].label} has started.`;
    toast(`Started work on ${ticketKey}`, { tone: 'ok', description: `${branch} was created from ${project.baseBranch}.${doer}${carrying ? ` Your ${plural(carrying, 'change')} came along, unsaved.` : ''}` });
  };

  return (
    <Dialog
      open
      onClose={() => closeDialog()}
      title={`Start work on ${ticketKey}`}
      description={
        <>
          {ticket.title}
          {carrying > 0 && <span className="mt-0.5 block text-ink">Your {plural(carrying, 'change')} {carrying === 1 ? 'is' : 'are'} carried over, unsaved.</span>}
        </>
      }
      footerStart={`The card moves to ${lands}.`}
      footer={
        <>
          <Button variant="ghost" onClick={() => closeDialog()}>Cancel</Button>
          <Button variant="primary" onClick={start}>Start work</Button>
        </>
      }
    >
      <div className="flex flex-col gap-3.5">
        <div className="flex flex-col gap-1.5">
          <span className="text-xs font-medium text-muted">Branch</span>
          <div className="flex flex-wrap items-center gap-2 text-sm text-muted">
            <Pill icon={GitBranch} mono>{branch}</Pill>
            <span>from {project.baseBranch}</span>
            <span className="inline-flex items-center gap-1">
              {cloud ? <Cloud className="size-3.5" aria-hidden /> : <Laptop className="size-3.5" aria-hidden />}
              {cloud ? 'no worktree on your machine' : 'its own worktree and running app'}
            </span>
          </div>
        </div>
        <div className="flex flex-col gap-1.5">
          <span id="start-work-who" className="text-xs font-medium text-muted">Who does it</span>
          <div role="radiogroup" aria-labelledby="start-work-who" className="grid grid-cols-2 gap-2">
            {options.map((o) => {
              const on = who === o.id;
              return (
                <button
                  key={o.id}
                  type="button"
                  role="radio"
                  aria-checked={on}
                  aria-label={o.label}
                  disabled={!!o.off}
                  onClick={() => setWho(o.id)}
                  className={cn('flex items-start gap-2.5 rounded-md border px-3 py-2.5 text-left transition-colors duration-150 disabled:opacity-55', on ? 'border-blue bg-blue-soft shadow-[0_0_0_1px_var(--color-blue)]' : 'border-line bg-panel hover:border-line-strong')}
                >
                  <o.icon className={cn('mt-0.5 size-4 shrink-0', on ? 'text-blue-ink' : 'text-muted')} aria-hidden />
                  <span className="flex min-w-0 flex-col">
                    <span className="text-sm font-medium text-ink">{o.label}</span>
                    <span className="text-xs text-muted">{o.off ?? o.where}</span>
                  </span>
                </button>
              );
            })}
          </div>
        </div>
        <div className="flex flex-col gap-0.5 rounded-md border border-line bg-panel-2 px-3 py-2">
          <Switch checked={planFirst} onChange={setPlanFirst} label="Plan first" labelFirst />
          <span className="text-xs text-muted">Write the change plan and wait for approval before anything is built.</span>
        </div>
      </div>
    </Dialog>
  );
}
