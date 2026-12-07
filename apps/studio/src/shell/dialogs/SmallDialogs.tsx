/** The one-question dialogs: a new branch without a ticket, attach to a ticket, send back, park with unsaved changes. */
import { useEffect, useMemo, useState } from 'react';
import { GitBranch } from 'lucide-react';
import { draftMessage } from '@/model/actions';
import type { ProjectId } from '@/model/types';
import { branchNameFor } from '@/model/workspace';
import { useMe, useProject } from '@/store';
import * as actions from '@/store/actions';
import { Button, Dialog, Field, Input, Pill, Textarea, cn, toast } from '@/ui';
import type { Where } from '../api';
import { parkNow } from '../flows';
import { go } from '../router';
import { plural } from '../words';
import { closeDialog } from './state';
import { notStarted } from './UnlockDialog';

export function NewBranchDialog({ projectId }: { projectId: ProjectId }) {
  const project = useProject(projectId);
  const [name, setName] = useState('');
  if (!project) return null;
  const title = name.trim();
  const branch = branchNameFor({ kind: 'scratch', title: title || 'scratch' });
  const start = () => {
    if (!title) return;
    const res = actions.startScratch(projectId, title);
    if (!res.ok) return void toast(res.text, { tone: 'warn' });
    closeDialog(true);
    go({ project: projectId, w: res.workspace, mode: 'build' });
    toast(`Started ${title}`, { tone: 'ok', description: `A new branch from ${project.baseBranch}, in its own worktree. Attach a ticket whenever it needs one.` });
  };
  return (
    <Dialog
      open
      size="sm"
      onClose={() => closeDialog()}
      title="New branch without a ticket"
      description="For trying something before there is a ticket for it."
      footer={
        <>
          <Button variant="ghost" onClick={() => closeDialog()}>Cancel</Button>
          <Button variant="primary" disabled={!title} onClick={start}>Start a branch</Button>
        </>
      }
    >
      <div className="flex flex-col gap-2">
        <Field label="Name">
          <Input value={name} onValueChange={setName} placeholder="Dark pricing" data-autofocus="" onKeyDown={(e) => { if (e.key === 'Enter') start(); }} />
        </Field>
        <div className="flex items-center gap-2 text-xs text-muted">
          <Pill icon={GitBranch} mono>{branch}</Pill>
          from {project.baseBranch}
        </div>
      </div>
    </Dialog>
  );
}

export function AttachDialog({ where }: { where: Where }) {
  const project = useProject(where.projectId);
  const me = useMe();
  const tickets = useMemo(() => (project ? notStarted(project, me) : []), [project, me]);
  const [key, setKey] = useState<string | undefined>(undefined);
  const ws = project?.workspaces[where.wsId];
  if (!project || !ws) return null;
  const attach = () => {
    if (!key) return;
    const res = actions.attachTicket(where.projectId, where.wsId, key);
    if (!res.ok) return void toast(res.text, { tone: 'warn' });
    closeDialog(true);
    toast(`This is now ${key}'s workspace`, { tone: 'ok', description: `${ws.branch} is recorded on the card. The work so far is the ticket's first work.` });
  };
  return (
    <Dialog
      open
      onClose={() => closeDialog()}
      title="Attach to a ticket"
      description={`${ws.title} becomes that ticket's workspace. The branch keeps its name.`}
      footer={
        <>
          <Button variant="ghost" onClick={() => closeDialog()}>Cancel</Button>
          <Button variant="primary" disabled={!key} onClick={attach}>Attach</Button>
        </>
      }
    >
      {tickets.length ? (
        <div role="radiogroup" aria-label="Ticket" className="flex max-h-64 flex-col gap-0.5 overflow-auto rounded-md border border-line p-1 scroll-thin">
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
              <span className="shrink-0 text-xs text-muted">{project.board?.columns.find((c) => c.id === t.column)?.title}</span>
            </button>
          ))}
        </div>
      ) : (
        <p className="text-sm text-muted">Every ticket already has a workspace. Create a ticket from this work instead.</p>
      )}
    </Dialog>
  );
}

export function SendBackDialog({ where, review }: { where: Where; review: boolean }) {
  const project = useProject(where.projectId);
  const [note, setNote] = useState('');
  const ws = project?.workspaces[where.wsId];
  if (!project || !ws) return null;
  const what = ws.pr !== undefined ? `#${ws.pr}` : (ws.ticket ?? ws.title);
  const send = () => {
    const text = note.trim();
    if (!text) return;
    if (review) actions.reviewPr(where.projectId, where.wsId, 'changes-requested', text);
    else actions.sendBack(where.projectId, where.wsId, text);
    closeDialog(true);
    toast(`Sent ${what} back`, { description: `Nothing was merged.${ws.ticket ? ` ${ws.ticket} is back in progress.` : ''}` });
  };
  return (
    <Dialog
      open
      onClose={() => closeDialog()}
      title={`Send ${what} back`}
      description="Nothing is merged. The owner or the agent gets your note."
      footer={
        <>
          <Button variant="ghost" onClick={() => closeDialog()}>Cancel</Button>
          <Button variant="primary" disabled={!note.trim()} onClick={send}>Send back</Button>
        </>
      }
    >
      <Field label="What should change">
        <Textarea autoGrow minRows={3} maxRows={8} value={note} onValueChange={setNote} placeholder="Say what is not right yet" data-autofocus="" />
      </Field>
    </Dialog>
  );
}

/**
 * Park was asked for with unsaved changes. Parking frees the worktree, so nothing unsaved can stay in
 * it: save them on the branch first, or throw them away. One dialog, from the switcher, Build and Cmd K.
 */
export function ParkDialog({ where }: { where: Where }) {
  const project = useProject(where.projectId);
  const ws = project?.workspaces[where.wsId];
  const n = ws?.working.length ?? 0;
  // The changes were saved or discarded from somewhere else: the question is gone.
  useEffect(() => {
    if (!n) closeDialog();
  }, [n]);
  if (!project || !ws || !n) return null;
  const message = draftMessage(ws.working);
  const shown = ws.working.slice(-4).reverse();
  const saveAndPark = () => {
    const res = actions.save(where.projectId, where.wsId);
    if (!res.ok) return void toast(res.text, { tone: 'warn' });
    closeDialog(true);
    parkNow(where, res.pushed ? `Saved your ${plural(n, 'change')} first.` : `Saved your ${plural(n, 'change')} on this machine first; ${n === 1 ? 'it is' : 'they are'} not pushed yet.`);
  };
  const discardAndPark = () => {
    actions.discardChanges(where.projectId, where.wsId);
    closeDialog(true);
    parkNow(where, `Discarded your ${plural(n, 'change')} first.`);
  };
  return (
    <Dialog
      open
      size="md"
      onClose={() => closeDialog()}
      title={n === 1 ? 'Save your change before parking?' : `Save your ${n} changes before parking?`}
      description="Parking frees the worktree, so nothing unsaved can stay in it."
      footer={
        <>
          <Button variant="ghost" onClick={() => closeDialog()}>Cancel</Button>
          <Button onClick={discardAndPark}>Discard and park</Button>
          <Button variant="primary" onClick={saveAndPark} data-autofocus="">Save and park</Button>
        </>
      }
    >
      <div className="flex flex-col gap-2.5">
        <ul aria-label="Unsaved changes" className="flex flex-col rounded-md border border-line">
          {shown.map((c) => (
            <li key={c.id} className="flex min-h-7 items-center gap-2 border-b border-line px-2.5 py-1 text-sm last:border-b-0">
              <span className="size-1.5 shrink-0 rounded-full bg-warn" aria-hidden />
              <span className="min-w-0">{c.title}</span>
            </li>
          ))}
          {n > shown.length && <li className="flex h-7 items-center px-2.5 text-xs text-muted">and {n - shown.length} more</li>}
        </ul>
        {/* One sentence that wraps like text: nothing of the message is cut. */}
        <p className="text-xs leading-6 text-muted">
          Saving puts {n === 1 ? 'it' : 'them'} on <Pill icon={GitBranch} mono className="mx-0.5 align-middle">{ws.branch}</Pill> as "{message.split('\n')[0]}". Discarding cannot be undone.
        </p>
      </div>
    </Dialog>
  );
}
