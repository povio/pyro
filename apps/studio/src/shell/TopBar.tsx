/**
 * The product's top bar. It always says where you are (project, ticket, branch, what is unsaved,
 * what the agent is doing) and carries the buttons every mode shares: undo, redo, Save, Share.
 * Under it, the sync strip speaks up only when there is something to say.
 */
import { ChevronDown, ExternalLink, GitMerge, GitPullRequest, LayoutGrid, Redo2, Save, Share2, Undo2, Undo } from 'lucide-react';
import { branchCommits } from '@/model/git';
import type { Check, PullRequest } from '@/model/types';
import { useStudio, useSummary } from '@/store';
import * as actions from '@/store/actions';
import { Avatar, Button, Divider, IconButton, Logo, Menu, Popover, StatusDot, ToolbarSpacer, cn, toast } from '@/ui';
import type { MenuItem, Tone } from '@/ui';
import { shell } from './api';
import { DemoMenu } from './DemoMenu';
import { openDialog } from './dialogs/state';
import * as flows from './flows';
import type { Here } from './here';
import { useHereMaybe } from './here';
import { A, MODES, MODE_LABEL, go, useRoute } from './router';
import { SpotlightButton } from './SpotlightButton';
import { Switcher } from './Switcher';
import { SyncStrip } from './SyncStrip';
import { firstName, openedWords, personOf, plural } from './words';

const CHECK_TONE: Record<Check['status'], Tone> = { pass: 'ok', pending: 'warn', fail: 'bad' };
const CHECK_WORDS: Record<Check['status'], string> = { pass: 'passes', pending: 'running', fail: 'fails' };
const ROLLUP_WORDS: Record<Check['status'], string> = { pass: 'checks pass', pending: 'checks running', fail: 'a check fails' };

export function TopBar() {
  const here = useHereMaybe();
  const route = useRoute();

  // The projects home has its own header: one bar, never two.
  if (!route.project) return null;
  return (
    <header className="shrink-0">
      {/* The switcher fits its words to this row: it reads the free space from the spacers (see useBarFit in Switcher). */}
      <div data-topbar-row="" className="flex h-11 items-center gap-1.5 border-b border-line bg-panel pl-3 pr-2.5">
        <A to={{ home: true }} aria-label="All projects" className="flex shrink-0 rounded-sm">
          <Logo />
        </A>
        {here ? (
          <>
            <ProjectMenu here={here} />
            <Divider vertical className="mx-0.5 max-[1339px]:mx-0" />
            <Switcher here={here} />
            <ToolbarSpacer data-bar-spacer="" />
            <ModeTabs here={here} />
            <ToolbarSpacer data-bar-spacer="" />
            {here.mode !== 'overview' && <WorkspaceButtons here={here} />}
          </>
        ) : (
          <>
            {/* The address names a project that is not here: still a way home, Cmd K and the demo's reset. */}
            <span className="px-1.5 text-sm font-semibold">Pyro Studio</span>
            <ToolbarSpacer />
          </>
        )}
        <SpotlightButton compact />
        <DemoMenu />
      </div>
      {here && here.mode !== 'overview' && <SyncStrip here={here} />}
    </header>
  );
}

function ProjectMenu({ here }: { here: Here }) {
  const order = useStudio((s) => s.projectOrder);
  const projects = useStudio((s) => s.projects);
  const dot = (color: string) => <span className="size-2 rounded-full" style={{ backgroundColor: color }} aria-hidden />;
  const items: MenuItem[] = [
    { type: 'section', label: 'Projects' },
    ...order.filter((id) => projects[id]).map((id): MenuItem => ({ id, label: projects[id]!.name, icon: dot(projects[id]!.color), hint: projects[id]!.group, checked: id === here.projectId, onSelect: () => go({ project: id, mode: 'overview' }) })),
    { type: 'separator' },
    { label: 'All projects', icon: LayoutGrid, onSelect: () => go({ home: true }) },
  ];
  return (
    <Menu
      aria-label="Projects"
      minWidth={232}
      items={items}
      trigger={
        <Button variant="ghost" aria-label={`Project ${here.project.name}`} className="max-w-44 gap-1.5 px-2 font-semibold">
          {dot(here.project.color)}
          <span className="truncate">{here.project.name}</span>
          <ChevronDown className="size-3.5 shrink-0 text-muted max-[1339px]:hidden" aria-hidden />
        </Button>
      }
    />
  );
}

function ModeTabs({ here }: { here: Here }) {
  const modes = MODES.filter((m) => m !== 'backend' || here.project.backend.linked);
  return (
    <nav aria-label="Mode" className="flex shrink-0 items-center gap-0.5">
      {modes.map((m) => {
        const on = here.mode === m;
        return (
          <A
            key={m}
            to={{ mode: m }}
            aria-current={on ? 'page' : undefined}
            className={cn('inline-flex h-7 select-none items-center rounded-sm px-2.5 text-sm font-medium transition-colors duration-150 focus-ring-inset max-[1339px]:px-1.5', on ? 'bg-press text-ink' : 'text-muted hover:bg-hover hover:text-ink')}
          >
            {MODE_LABEL[m]}
          </A>
        );
      })}
    </nav>
  );
}

function WorkspaceButtons({ here }: { here: Here }) {
  const { project, ctx, projectId, wsId } = here;
  const ws = ctx.workspace;
  const sum = useSummary(projectId, wsId);
  const local = sum?.runs === 'local' && ws.kind !== 'base';
  const unsaved = local ? ws.working.length : 0;
  const pr = ws.pr !== undefined ? project.prs[ws.pr] : undefined;
  const open = pr?.state === 'open' ? pr : undefined;
  const live = ws.status === 'active' || ws.status === 'parked';
  const canShare = local && live && ws.kind !== 'variant' && (unsaved > 0 || branchCommits(project, ws.branch).length > 0);
  return (
    <>
      <IconButton label="Undo" icon={Undo2} shortcut="Cmd Z" disabled={!local || !ws.working.length} onClick={() => flows.undo(here)} />
      <IconButton label="Redo" icon={Redo2} shortcut="Shift Cmd Z" disabled={!local || !ws.redo.length} onClick={() => flows.redo(here)} className="-ml-1" />
      <Button
        variant={unsaved ? 'primary' : 'default'}
        disabled={!unsaved}
        aria-label={unsaved ? `Save ${plural(unsaved, 'unsaved change')}` : 'Save'}
        title={unsaved ? 'Save (Cmd S)' : ws.kind === 'base' ? `${project.baseBranch} is read-only` : 'Nothing to save'}
        onClick={() => shell.save(here)}
      >
        <Save className="hidden size-3.5 shrink-0 min-[1500px]:block" aria-hidden />
        Save
        {unsaved > 0 && <span className="-mr-0.5 rounded-full bg-on-solid/25 px-1.5 text-2xs leading-4 tnum">{unsaved}</span>}
      </Button>
      {open ? (
        <PullRequestButton here={here} pr={open} />
      ) : (
        <Button
          variant={!unsaved && canShare ? 'primary' : 'default'}
          disabled={!canShare}
          title={canShare ? 'Open a pull request for review' : ws.kind === 'base' ? `${project.baseBranch} is what everyone already has` : !local ? 'This branch is not checked out here' : 'Nothing is saved on this branch yet'}
          onClick={() => shell.share(here)}
        >
          <Share2 className="hidden size-3.5 shrink-0 min-[1500px]:block" aria-hidden />
          Share
        </Button>
      )}
    </>
  );
}

/** After Share: the pull request, its checks at a glance, and what you can do with it. */
function PullRequestButton({ here, pr }: { here: Here; pr: PullRequest }) {
  const { project, me, projectId, wsId } = here;
  const sum = useSummary(projectId, wsId);
  const rollup = sum?.pr?.checks ?? 'pending';
  const preview = pr.preview ? project.envs[pr.preview] : undefined;
  const reviewing = pr.reviews.some((r) => r.by === me && r.state === 'requested');
  const mine = pr.author === me || here.ctx.workspace.owner === me || !!here.ctx.ticket?.assignees.includes(me);
  return (
    <Popover
      aria-label={`Pull request #${pr.number}`}
      placement="bottom-end"
      padded={false}
      width={380}
      autoFocus="panel"
      trigger={
        <Button icon={GitPullRequest} aria-label={`Pull request #${pr.number}, ${ROLLUP_WORDS[rollup]}`} className="gap-1.5 tnum">
          #{pr.number}
          <StatusDot tone={CHECK_TONE[rollup]} pulse={rollup === 'pending'} />
        </Button>
      }
    >
      {({ close }) => (
        <div className="flex flex-col">
          <div className="flex flex-col gap-0.5 border-b border-line px-3 py-2.5">
            <div className="flex items-center gap-2 text-xs text-muted">
              <GitPullRequest className="size-3.5 text-ok-ink" aria-hidden />
              {/* Who opened it comes from the pull request itself: an agent opens it for the person it works for. */}
              <span>Pull request #{pr.number} · {openedWords(project, pr, me)}</span>
            </div>
            <span className="text-sm font-semibold">{pr.title}</span>
          </div>
          <div className="flex flex-col gap-3 px-3 py-2.5">
            {pr.body.trim() && (
              <section aria-label="Description" className="flex flex-col gap-1">
                <h3 className="text-2xs font-medium text-faint">Description</h3>
                <p className="max-h-[92px] overflow-y-auto whitespace-pre-line break-words text-xs leading-[18px] text-muted scroll-thin">{pr.body.trim()}</p>
              </section>
            )}
            <section aria-label="Checks" className="flex flex-col gap-1">
              <h3 className="text-2xs font-medium text-faint">Checks</h3>
              <ul className="flex flex-col gap-1">
                {pr.checks.map((c) => (
                  <li key={c.name} className="flex items-start gap-2 text-sm">
                    <span className="flex h-[18px] items-center"><StatusDot tone={CHECK_TONE[c.status]} pulse={c.status === 'pending'} /></span>
                    <span className="shrink-0">{c.name}</span>
                    <span className={cn('min-w-0 flex-1 text-xs leading-[18px]', c.status === 'fail' ? 'text-bad-ink' : 'text-muted')}>{c.detail && c.status !== 'pass' ? c.detail : CHECK_WORDS[c.status]}</span>
                  </li>
                ))}
              </ul>
            </section>
            <section aria-label="Reviews" className="flex flex-col gap-1">
              <h3 className="text-2xs font-medium text-faint">Reviews</h3>
              {pr.reviews.length === 0 ? (
                <p className="text-xs text-muted">Nobody was asked to review.</p>
              ) : (
                <ul className="flex flex-col gap-1">
                  {pr.reviews.map((r) => {
                    const person = personOf(project, r.by);
                    return (
                      <li key={r.by} className="flex items-center gap-2 text-sm">
                        <Avatar name={person?.name ?? r.by} color={person?.color} size="sm" />
                        <span className="flex-1 truncate">{r.by === me ? 'You' : (person?.name ?? r.by)}</span>
                        <span className={cn('text-xs', r.state === 'approved' ? 'text-ok-ink' : r.state === 'changes-requested' ? 'text-bad-ink' : 'text-muted')}>
                          {r.state === 'approved' ? 'Approved' : r.state === 'changes-requested' ? 'Asked for changes' : 'Review requested'}
                        </span>
                      </li>
                    );
                  })}
                </ul>
              )}
            </section>
            {preview && (
              <section aria-label="Preview" className="flex flex-col gap-1">
                <h3 className="text-2xs font-medium text-faint">Preview</h3>
                <a href={preview.url} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1.5 self-start rounded-xs text-sm font-medium text-blue-ink underline-offset-2 hover:underline">
                  <span className="truncate font-mono text-xs">{preview.url.replace(/^https?:\/\//, '')}</span>
                  <ExternalLink className="size-3 shrink-0" aria-hidden />
                </a>
              </section>
            )}
          </div>
          <div className="flex items-center justify-end gap-2 border-t border-line bg-panel-2 px-3 py-2">
            <Button size="sm" icon={Undo} onClick={() => { close(); openDialog({ kind: 'send-back', where: here, review: reviewing && !mine }); }}>Send back</Button>
            {reviewing && !mine ? (
              <Button size="sm" variant="primary" onClick={() => { close(); actions.reviewPr(projectId, wsId, 'approved'); toast(`Approved #${pr.number}`, { tone: 'ok', description: `${firstName(project, pr.author)} signs off their own ticket.` }); }}>Approve</Button>
            ) : (
              <Button size="sm" variant="primary" icon={GitMerge} onClick={() => { close(); shell.signOff(here); }}>Sign off</Button>
            )}
          </div>
        </div>
      )}
    </Popover>
  );
}
