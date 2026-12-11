/**
 * An edit hit a workspace that cannot be edited. One dialog, one language, three ways in:
 * start a branch (main), open locally (a teammate's or a cloud agent's branch), resume (parked).
 * The pending edit is carried over, and the address moves to where it landed.
 */
import { useMemo, useState } from 'react';
import { GitBranch, Ticket as TicketIcon } from 'lucide-react';
import type { ChangeInput, Editable, Project, Ticket, Workspace } from '@/model/types';
import { branchNameFor, runsFor, workspaceOfTicket } from '@/model/workspace';
import { useMe, useProject } from '@/store';
import * as actions from '@/store/actions';
import { Button, Dialog, Input, Pill, cn, toast } from '@/ui';
import type { EditOptions, Where } from '../api';
import { carryOver, openLocally, resume } from '../flows';
import { go } from '../router';
import { firstName, plural, possessive } from '../words';
import { closeDialog, openDialog } from './state';

/** Tickets whose work has not started: yours first. */
export function notStarted(p: Project, me: string): Ticket[] {
  const done = new Set(p.board?.columns.filter((c) => c.statusGroup === 'done').map((c) => c.id));
  return Object.values(p.tickets)
    .filter((t) => !done.has(t.column) && !workspaceOfTicket(p, t.key))
    .sort((a, b) => Number(b.assignees.includes(me)) - Number(a.assignees.includes(me)) || a.key.localeCompare(b.key, undefined, { numeric: true }));
}

export function UnlockDialog({ where, editable, carry, opts, done }: { where: Where; editable: Editable; carry: ChangeInput[]; opts: EditOptions; done: (ok: boolean) => void }) {
  const project = useProject(where.projectId);
  const ws = project?.workspaces[where.wsId];
  if (!project || !ws || editable.ok) return null;
  if (editable.offer === 'start-branch') return <StartBranch where={where} project={project} carry={carry} opts={opts} done={done} />;
  if (editable.offer === 'open-locally' || editable.offer === 'resume') return <Reopen where={where} project={project} ws={ws} offer={editable.offer} carry={carry} />;
  return null;
}

const carried = (n: number): string => (n ? ` Your ${plural(n, 'change')} ${n === 1 ? 'is' : 'are'} carried over, unsaved.` : '');

function StartBranch({ where, project, carry, opts, done }: { where: Where; project: Project; carry: ChangeInput[]; opts: EditOptions; done: (ok: boolean) => void }) {
  const me = useMe();
  const tickets = useMemo(() => notStarted(project, me), [project, me]);
  const [mode, setMode] = useState<'scratch' | 'ticket'>('scratch');
  const [name, setName] = useState(opts.label ?? '');
  const [key, setKey] = useState<string | undefined>(tickets[0]?.key);
  const title = name.trim() || opts.label || 'Untitled change';
  const branch = branchNameFor({ kind: 'scratch', title });

  const confirm = () => {
    if (mode === 'ticket') {
      // That is Start work: the same dialog as from the ticket, with the edit in hand.
      if (key) openDialog({ kind: 'start-work', projectId: where.projectId, ticketKey: key, carry, done });
      return;
    }
    const res = actions.startScratch(where.projectId, title, carry);
    if (!res.ok) return void toast(res.text, { tone: 'warn' });
    closeDialog(true);
    go({ w: res.workspace });
    const made = project.workspaces[res.workspace]?.branch ?? branch;
    toast(`Started ${made}`, { tone: 'ok', description: carry.length ? `Your ${plural(carry.length, 'change')} ${carry.length === 1 ? 'is' : 'are'} there, unsaved. ${project.baseBranch} is untouched.` : `A new branch from ${project.baseBranch}, in its own worktree.` });
  };

  const card = (id: 'scratch' | 'ticket', label: string, sub: string, Icon: typeof GitBranch, off = false) => (
    <button
      type="button"
      role="radio"
      aria-checked={mode === id}
      aria-label={label}
      disabled={off}
      onClick={() => setMode(id)}
      className={cn('flex flex-1 items-start gap-2.5 rounded-md border px-3 py-2.5 text-left transition-colors duration-150 disabled:opacity-55', mode === id ? 'border-blue bg-blue-soft shadow-[0_0_0_1px_var(--color-blue)]' : 'border-line bg-panel hover:border-line-strong')}
    >
      <Icon className={cn('mt-0.5 size-4 shrink-0', mode === id ? 'text-blue-ink' : 'text-muted')} aria-hidden />
      <span className="flex min-w-0 flex-col">
        <span className="text-sm font-medium text-ink">{label}</span>
        <span className="text-xs text-muted">{sub}</span>
      </span>
    </button>
  );

  return (
    <Dialog
      open
      onClose={() => closeDialog()}
      title="Start a branch for this change?"
      description={`${project.baseBranch} is read-only.${carried(carry.length) || ' Work happens on a branch.'}`}
      footer={
        <>
          <Button variant="ghost" onClick={() => closeDialog()}>Cancel</Button>
          <Button variant="primary" disabled={mode === 'ticket' && !key} onClick={confirm}>{mode === 'ticket' ? 'Continue' : 'Start a branch'}</Button>
        </>
      }
    >
      <div className="flex flex-col gap-3">
        <div role="radiogroup" aria-label="What is this change for" className="flex gap-2">
          {card('scratch', 'Without a ticket', 'Name it now, attach a ticket later', GitBranch)}
          {card('ticket', 'For a ticket', tickets.length ? 'Start work on a ticket that has no branch yet' : 'Every ticket already has a branch', TicketIcon, !tickets.length)}
        </div>
        {mode === 'scratch' ? (
          <div className="flex flex-col gap-1.5">
            <label htmlFor="start-branch-name" className="text-xs font-medium text-muted">Name</label>
            <Input
              id="start-branch-name"
              value={name}
              onValueChange={setName}
              placeholder={opts.label ?? 'What are you trying?'}
              data-autofocus=""
              // The name is a suggestion: selected on open, so typing replaces it instead of adding to it.
              onFocus={(e) => e.currentTarget.select()}
              onKeyDown={(e) => { if (e.key === 'Enter') confirm(); }}
            />
            <div className="flex items-center gap-2 text-xs text-muted">
              <Pill icon={GitBranch} mono>{branch}</Pill>
              from {project.baseBranch}
            </div>
          </div>
        ) : (
          <div role="radiogroup" aria-label="Ticket" className="flex max-h-56 flex-col gap-0.5 overflow-auto rounded-md border border-line p-1 scroll-thin">
            {tickets.map((t) => (
              <button
                key={t.key}
                type="button"
                role="radio"
                aria-checked={key === t.key}
                onClick={() => setKey(t.key)}
                className={cn('flex min-h-8 shrink-0 items-center gap-2 rounded-sm px-2 py-1 text-left text-sm focus-ring-inset', key === t.key ? 'bg-blue-soft' : 'hover:bg-hover')}
              >
                <span className="shrink-0 font-mono text-xs text-muted">{t.key}</span>
                <span className="min-w-0 flex-1">{t.title}</span>
                {t.assignees.includes(me) && <span className="shrink-0 text-xs text-muted">yours</span>}
              </button>
            ))}
          </div>
        )}
      </div>
    </Dialog>
  );
}

function Reopen({ where, project, ws, offer, carry }: { where: Where; project: Project; ws: Workspace; offer: 'open-locally' | 'resume'; carry: ChangeInput[] }) {
  const me = useMe();
  const cloud = runsFor(ws, me) === 'cloud';
  const whose = cloud ? "a Robodev agent's branch" : `${possessive(firstName(project, ws.owner))} branch`;
  const go_ = () => {
    const ok = offer === 'resume' ? resume(where) : openLocally(where);
    if (ok) carryOver(where.projectId, where.wsId, carry);
    closeDialog(ok);
  };
  return (
    <Dialog
      open
      size="sm"
      onClose={() => closeDialog()}
      title={offer === 'resume' ? 'Resume this workspace?' : 'Open this branch locally?'}
      description={offer === 'resume' ? `It is parked, so it cannot be edited.${carried(carry.length)}` : `This is ${whose}, shown as GitHub has it.${carried(carry.length)}`}
      footer={
        <>
          <Button variant="ghost" onClick={() => closeDialog()}>Cancel</Button>
          <Button variant="primary" onClick={go_}>{offer === 'resume' ? 'Resume' : 'Open locally'}</Button>
        </>
      }
    >
      <div className="flex flex-col gap-2 text-sm text-muted">
        <Pill icon={GitBranch} mono className="self-start">{ws.branch}</Pill>
        {offer === 'resume' ? (
          <p>Resuming brings back its worktree and running app, on the same branch at the same commit.</p>
        ) : (
          <p>You get a worktree of this branch with your own running app and local database. The branch is shared, so your saves there push to it.</p>
        )}
      </div>
    </Dialog>
  );
}
