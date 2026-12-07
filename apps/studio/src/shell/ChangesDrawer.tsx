/**
 * The changes of a workspace: what is unsaved, what is saved on the branch, and the files.
 * Opened by `shell.openChanges` and by the unsaved count in the top bar.
 */
import { useMemo, useState } from 'react';
import { ChevronRight, GitBranch, GitCommitHorizontal, Trash2 } from 'lucide-react';
import { branchCommits, branchOf, chain, incomingCommits, nowSpec, specAt, unpushedCommits, workspaceChanges } from '@/model/git';
import type { Commit, PersonId, Project, Workspace } from '@/model/types';
import { overlaps, runsFor } from '@/model/workspace';
import { fileDiffs } from '@/sim/files';
import { useMe, useProject } from '@/store';
import { Avatar, Badge, Banner, Button, DiffView, Drawer, EmptyState, IconButton, Pill, Tabs, cn } from '@/ui';
import type { Where } from './api';
import { LAYER_ICON } from './dialogs/ChangePicker';
import { closeDrawer, setDrawerTab } from './dialogs/state';
import type { ChangesTab } from './dialogs/state';
import { discardChanges, pull, save } from './flows';
import { ago, authorColor, authorWords, baseName, editorWords, plural } from './words';

export function ChangesDrawer({ where, tab }: { where: Where; tab: ChangesTab }) {
  const project = useProject(where.projectId);
  const me = useMe();
  const ws = project?.workspaces[where.wsId];
  if (!project || !ws) return null;
  return <Body where={where} tab={tab} project={project} ws={ws} me={me} />;
}

function Body({ where, tab, project, ws, me }: { where: Where; tab: ChangesTab; project: Project; ws: Workspace; me: PersonId }) {
  const isBase = ws.kind === 'base';
  const local = runsFor(ws, me) === 'local';
  const b = branchOf(project, ws);
  // Someone else's branch is listed as GitHub has it.
  const commits = useMemo(() => (isBase ? chain(project, b.head) : local ? branchCommits(project, ws.branch) : chain(project, b.remoteHead ?? b.head, b.forkPoint)).slice().reverse(), [project, ws, isBase, local, b]);
  const incoming = useMemo(() => (local ? incomingCommits(project, ws.branch).slice().reverse() : []), [project, ws, local]);
  const unpushed = useMemo(() => new Set(local && !isBase ? unpushedCommits(project, ws.branch).map((c) => c.id) : []), [project, ws, local, isBase]);
  const files = useMemo(() => (isBase ? [] : fileDiffs(workspaceChanges(project, ws), nowSpec(project, ws))), [project, ws, isBase]);
  const shared = useMemo(() => (isBase ? [] : overlaps(project, ws.id)), [project, ws, isBase]);
  const unsaved = local ? ws.working : [];

  return (
    <Drawer
      open
      onClose={closeDrawer}
      width={560}
      flush
      title="Changes"
      description={
        <span className="flex items-center gap-1.5">
          {ws.ticket && <span className="font-mono text-xs">{ws.ticket}</span>}
          <Pill icon={GitBranch} mono>{ws.branch}</Pill>
        </span>
      }
      footer={
        tab === 'unsaved' && unsaved.length > 0 ? (
          <>
            <Button variant="ghost" icon={Trash2} onClick={() => void discardChanges(where)}>Discard all</Button>
            <Button variant="primary" onClick={() => save(where)}>Save…</Button>
          </>
        ) : undefined
      }
    >
      <Tabs<ChangesTab>
        aria-label="Changes"
        className="px-4"
        value={tab}
        onChange={setDrawerTab}
        items={[
          { value: 'unsaved', label: 'Unsaved', count: unsaved.length },
          { value: 'branch', label: isBase ? `On ${project.baseBranch}` : 'On this branch', count: commits.length },
          { value: 'files', label: 'Files', count: files.length },
        ]}
      />
      <div className="flex flex-col gap-3 p-4">
        {shared.length > 0 && tab !== 'unsaved' && (
          <Banner tone="warn">
            {shared.map((o) => {
              const other = project.workspaces[o.workspace];
              return `${other?.ticket ?? other?.title ?? o.workspace} also changes ${o.files.map(baseName).join(', ')}`;
            }).join('. ')}
            . The same file, not necessarily the same value.
          </Banner>
        )}

        {tab === 'unsaved' &&
          (unsaved.length === 0 ? (
            <EmptyState compact title="No unsaved changes" text={isBase ? `${project.baseBranch} is read-only. Your first change starts a branch.` : local ? 'Edits you or the assistant make show up here until you save them.' : 'This branch is not checked out here, so there is nothing unsaved.'} />
          ) : (
            <ul aria-label="Unsaved changes" className="flex flex-col overflow-hidden rounded-md border border-line">
              {unsaved.map((c, i) => {
                const Icon = LAYER_ICON[c.layer];
                return (
                  <li key={c.id} className={cn('flex items-center gap-2.5 py-1.5 pl-3 pr-1.5', i > 0 && 'border-t border-line')}>
                    <Icon className="size-3.5 shrink-0 text-muted" aria-hidden />
                    <div className="flex min-w-0 flex-1 flex-col">
                      <span className="truncate text-sm text-ink">{c.title}</span>
                      <span className="truncate text-2xs text-muted">
                        {editorWords(c.by, me)} · {ago(c.at)}
                        {c.files[0] && <span className="font-mono"> · {baseName(c.files[0].file)}</span>}
                      </span>
                    </div>
                    <IconButton label={`Discard: ${c.title}`} icon={Trash2} size="sm" onClick={() => void discardChanges(where, [c.id])} />
                  </li>
                );
              })}
            </ul>
          ))}

        {tab === 'branch' && (
          <>
            {incoming.length > 0 && (
              <Banner tone="info" action={<Button size="sm" onClick={() => pull(where)}>Pull</Button>}>
                {plural(incoming.length, 'change')} pushed to this branch {incoming.length === 1 ? 'is' : 'are'} not here yet: {incoming.map((c) => c.message.split('\n')[0]).join('; ')}.
              </Banner>
            )}
            {commits.length === 0 ? (
              <EmptyState compact icon={GitCommitHorizontal} title="Nothing saved on this branch yet" text="Save puts your changes on the branch as one saved change with a message." />
            ) : (
              <ul aria-label="Saved changes" className="flex flex-col overflow-hidden rounded-md border border-line">
                {commits.map((c, i) => (
                  <CommitRow key={c.id} project={project} me={me} commit={c} first={i === 0} unpushed={unpushed.has(c.id)} />
                ))}
              </ul>
            )}
          </>
        )}

        {tab === 'files' &&
          (files.length === 0 ? (
            <EmptyState compact title={isBase ? `This is ${project.baseBranch}` : 'No files changed'} text={isBase ? 'Changes are listed per branch. Pick a workspace to see its files.' : `This branch has the same files as ${project.baseBranch} where it last met it.`} />
          ) : (
            <DiffView key={ws.id} files={files} defaultOpen={2} />
          ))}
      </div>
    </Drawer>
  );
}

function CommitRow({ project, me, commit, first, unpushed }: { project: Project; me: PersonId; commit: Commit; first: boolean; unpushed: boolean }) {
  const [open, setOpen] = useState(false);
  const files = useMemo(() => (open ? fileDiffs(commit.changes, specAt(project, commit.parent)) : []), [open, commit, project]);
  const who = authorWords(project, commit.author, me);
  const [title] = commit.message.split('\n');
  return (
    <li className={cn(!first && 'border-t border-line')}>
      <button type="button" aria-expanded={open} onClick={() => setOpen(!open)} className="flex w-full items-center gap-2.5 py-2 pl-2 pr-3 text-left hover:bg-hover focus-ring-inset">
        <ChevronRight className={cn('size-3.5 shrink-0 text-muted transition-transform duration-150', open && 'rotate-90')} aria-hidden />
        <Avatar name={who === 'You' ? (project.people.find((x) => x.id === me)?.name ?? 'You') : who} color={authorColor(project, commit.author)} size="sm" />
        <div className="flex min-w-0 flex-1 flex-col">
          <span className="truncate text-sm font-medium text-ink">{title}</span>
          <span className="truncate text-2xs text-muted">
            {who} · {ago(commit.at)} · {plural(commit.changes.length, 'change')}
          </span>
        </div>
        {commit.merged && <Badge tone="violet">#{commit.merged.pr}</Badge>}
        {unpushed && <Badge tone="warn">not pushed</Badge>}
        <span className="shrink-0 font-mono text-2xs text-muted">{commit.id}</span>
      </button>
      {open && (
        <div className="flex flex-col gap-2 border-t border-line bg-panel-2 p-3">
          <ul className="flex flex-col gap-0.5 text-xs text-muted">
            {commit.changes.map((c) => (
              <li key={c.id} className="truncate">{c.title}</li>
            ))}
          </ul>
          {files.length > 0 ? <DiffView files={files} defaultOpen={1} /> : <p className="text-xs text-muted">No file changes to show.</p>}
        </div>
      )}
    </li>
  );
}
