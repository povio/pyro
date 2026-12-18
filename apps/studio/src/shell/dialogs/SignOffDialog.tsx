/** Sign off: what to know first, in plain words, then the one step that changes main. */
import { CircleAlert, CircleCheck, GitMerge, SquareCheckBig, TriangleAlert, XCircle } from 'lucide-react';
import { baseOf, workspaceSpec } from '@/model/git';
import { planOf } from '@/model/plan';
import type { Project, PullRequest, Workspace } from '@/model/types';
import { runsFor } from '@/model/workspace';
import { useProject, useStudio } from '@/store';
import * as actions from '@/store/actions';
import { Banner, Button, Dialog, cn, toast } from '@/ui';
import type { Where } from '../api';
import { go } from '../router';
import { closeDialog, openDrawer } from './state';

export function SignOffDialog({ where }: { where: Where }) {
  const project = useProject(where.projectId);
  const ws = project?.workspaces[where.wsId];
  const pr = ws?.pr !== undefined ? project?.prs[ws.pr] : undefined;
  if (!project || !ws || !pr || pr.state !== 'open') return null;
  return <SignOffBody where={where} project={project} ws={ws} pr={pr} />;
}

function SignOffBody({ where, project, ws, pr }: { where: Where; project: Project; ws: Workspace; pr: PullRequest }) {
  // Read from the project in hand, so the list follows checks that finish while the dialog is open.
  const warnings = actions.signOffWarnings(where.projectId, where.wsId);
  const blocking = warnings.filter((w) => w.blocking);
  const target = baseOf(project, ws.branch).name;
  const what = ws.ticket ?? ws.title;
  const ticket = ws.ticket ? project.tickets[ws.ticket] : undefined;
  const hasPlan = !!planOf(workspaceSpec(project, ws), ws.ticket);
  const me = useStudio((s) => s.me);
  // A workspace checked out here frees its worktree, app and database; a cloud agent's (or a teammate's) had none of them here.
  const preview = pr.preview ? project.envs[pr.preview]?.name : undefined;
  const local = runsFor(ws, me) === 'local';
  const closes = local
    ? `This workspace is closed: its worktree, running app and local database are removed${preview ? `, and so is its preview ${preview}` : ''}.`
    : `This ${ws.cloud ? 'cloud ' : ''}workspace is closed: the branch ${preview ? `and its preview ${preview} go` : 'goes'} away. Nothing of it was on this machine.`;

  const signOff = () => {
    const res = actions.signOff(where.projectId, where.wsId);
    if (!res.ok) return void toast(res.text, { tone: 'warn' });
    closeDialog(true);
    go({ mode: 'overview' });
    toast(`${what} is on ${target}`, { tone: 'ok', description: `#${res.pr} was merged as ${res.commit}.${ticket ? ` ${ticket.key} is Done.` : ''} The workspace is closed.` });
  };

  return (
    <Dialog
      open
      onClose={() => closeDialog()}
      title={`Sign off ${what}?`}
      description={`#${pr.number} ${pr.title}`}
      footerStart={blocking.length ? 'Sort out the red items first.' : warnings.length ? `${warnings.length === 1 ? 'One thing' : `${warnings.length} things`} to know. None of them stops you.` : undefined}
      footer={
        <>
          <Button variant="ghost" onClick={() => closeDialog()}>Cancel</Button>
          {blocking.some((w) => w.kind === 'unsaved') && (
            <Button onClick={() => { closeDialog(); openDrawer(where, 'unsaved'); }}>Show changes</Button>
          )}
          {/* "Anyway" is for warnings that do not stop you. A red item does, so the button is plain and off. */}
          <Button variant="primary" icon={GitMerge} disabled={blocking.length > 0} onClick={signOff}>{warnings.length && !blocking.length ? 'Sign off anyway' : 'Sign off'}</Button>
        </>
      }
    >
      <div className="flex flex-col gap-3">
        {warnings.length === 0 ? (
          <Banner tone="ok">{hasPlan ? 'Checks pass, tests pass, and everything in the plan is built.' : 'Checks pass and tests pass. This work has no change plan to compare with.'}</Banner>
        ) : (
          <ul aria-label="Before you sign off" className="flex flex-col overflow-hidden rounded-md border border-line">
            {warnings.map((w, i) => (
              <li key={i} className={cn('flex items-start gap-2 px-3 py-2 text-sm', i > 0 && 'border-t border-line', w.blocking ? 'bg-bad-soft' : '')}>
                <span className={cn('flex h-[18px] shrink-0 items-center', w.blocking ? 'text-bad-ink' : 'text-warn-ink')}>
                  {w.blocking ? <CircleAlert className="size-3.5" aria-hidden /> : <TriangleAlert className="size-3.5" aria-hidden />}
                </span>
                <span className={cn('min-w-0 flex-1', w.blocking && 'text-bad-ink')}>{w.text}</span>
              </li>
            ))}
          </ul>
        )}
        <section aria-label="What happens" className="flex flex-col gap-1.5 rounded-md border border-line bg-panel-2 p-3 text-sm">
          <span className="text-xs font-semibold">What happens</span>
          {/* Each line is one run of text beside its icon, so the branch name flows in the sentence and a long line wraps under itself. */}
          <ul className="flex flex-col gap-1 text-muted">
            <li className="flex items-start gap-2"><GitMerge className="mt-0.5 size-3.5 shrink-0" aria-hidden /><span>#{pr.number} is approved and merged into <span className="font-mono text-xs text-ink">{target}</span> as one change.</span></li>
            {ticket && <li className="flex items-start gap-2"><SquareCheckBig className="mt-0.5 size-3.5 shrink-0" aria-hidden /><span>{ticket.key} moves to Done.</span></li>}
            <li className="flex items-start gap-2"><XCircle className="mt-0.5 size-3.5 shrink-0" aria-hidden /><span>{closes}</span></li>
            <li className="flex items-start gap-2"><CircleCheck className="mt-0.5 size-3.5 shrink-0" aria-hidden /><span>Other workspaces see {target} has moved and can update when they choose.</span></li>
          </ul>
        </section>
      </div>
    </Dialog>
  );
}
