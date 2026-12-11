/**
 * Build → Chat. The conversation with the agent of this workspace, or, when there is none to
 * show, exactly what is true and the one next step: start work, bring in an agent, open a
 * teammate's branch locally.
 */
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { Check, CircleDashed, CircleX, Cloud, ExternalLink, FolderDown, GitCommitHorizontal, GitMerge, GitPullRequest, Pause, PenTool, Play } from 'lucide-react';
import { branchCommits } from '@/model/git';
import { planOf } from '@/model/plan';
import { AGENTS } from '@/model/types';
import type { PullRequest, Thread } from '@/model/types';
import { runsFor } from '@/model/workspace';
import { shell } from '@/shell/api';
import { useHere } from '@/shell/here';
import { go } from '@/shell/router';
import { useThread } from '@/store';
import * as actions from '@/store/actions';
import { Avatar, Badge, Button, Spinner, cn, toast } from '@/ui';
import { agentLabel, clock, firstName, openTab, personOf, plural, sameDay, stamp } from '../lib';
import { approvePlanHere } from '../plan/shared';
import { Composer } from './Composer';
import { AgentMark, AgentText, CommitLine, NoteLine, PlanCard, QuestionCard, TestsCard, UserMessage, WorkLine } from './Messages';
import { timeline } from './timeline';
import type { Entry } from './timeline';

const HOUR = 3_600_000;

function Column({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cn('mx-auto flex w-full max-w-[720px] flex-col px-4', className)}>{children}</div>;
}

/** A calm centred statement with its one next step. */
function Statement({ icon, title, children, action }: { icon?: ReactNode; title: string; children?: ReactNode; action?: ReactNode }) {
  return (
    <div className="flex flex-col items-start gap-2 rounded-lg border border-line bg-panel px-4 py-3.5">
      <div className="flex items-center gap-2 text-base font-semibold text-ink">{icon}{title}</div>
      {children && <div className="text-sm leading-[20px] text-muted">{children}</div>}
      {action && <div className="mt-1 flex flex-wrap items-center gap-2">{action}</div>}
    </div>
  );
}

const CHECK_ICON = { pass: <Check className="size-3.5 text-ok-ink" aria-hidden />, fail: <CircleX className="size-3.5 text-bad-ink" aria-hidden />, pending: <Spinner size={12} /> };

/** A pull request with its checks and reviews, as GitHub has it. */
function PullRequestCard({ pr }: { pr: PullRequest }) {
  const { project, me } = useHere();
  const preview = pr.preview ? project.envs[pr.preview] : undefined;
  return (
    <section aria-label={`Pull request #${pr.number}`} className="overflow-hidden rounded-lg border border-line bg-panel">
      <div className="flex min-h-9 items-center gap-2 border-b border-line bg-panel-2 px-3 py-1.5">
        <GitPullRequest className="size-4 shrink-0 text-muted" aria-hidden />
        <span className="min-w-0 flex-1 truncate text-sm font-semibold">Pull request #{pr.number} <span className="font-normal text-muted">{pr.title}</span></span>
        <Badge tone={pr.state === 'open' ? 'blue' : pr.state === 'merged' ? 'ok' : 'neutral'}>{pr.state === 'open' ? 'Open' : pr.state === 'merged' ? 'Merged' : 'Closed'}</Badge>
      </div>
      <ul className="flex flex-col gap-1.5 px-3 py-2.5">
        {pr.checks.map((c) => (
          <li key={c.name} className="flex items-start gap-2 text-sm">
            <span className="flex h-[18px] w-4 shrink-0 items-center justify-center">{CHECK_ICON[c.status]}</span>
            <span className="w-28 shrink-0 text-ink">{c.name}</span>
            <span className="min-w-0 flex-1 text-xs leading-[18px] text-muted">{c.detail ?? (c.status === 'pending' ? 'Running' : c.status === 'pass' ? 'Passed' : 'Failed')}</span>
          </li>
        ))}
      </ul>
      {(pr.reviews.length > 0 || preview) && (
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-line px-3 py-2 text-xs text-muted">
          {pr.reviews.map((r) => (
            <span key={r.by}>{r.by === me ? 'Your review' : `${firstName(project, r.by)}'s review`}: <span className={cn('font-medium', r.state === 'approved' ? 'text-ok-ink' : r.state === 'requested' ? 'text-accent-ink' : 'text-warn-ink')}>{r.state === 'approved' ? 'approved' : r.state === 'requested' ? 'requested' : 'changes requested'}</span></span>
          ))}
          {preview && <span className="flex items-center gap-1">Preview <span className="font-mono text-ink">{preview.url.replace(/^https?:\/\//, '')}</span><ExternalLink className="size-3" aria-hidden /></span>}
        </div>
      )}
    </section>
  );
}

/** A teammate's branch you have not checked out: what they pushed, never their chat. */
function TeammateBranch() {
  const { projectId, project, wsId, ctx, me } = useHere();
  const ws = ctx.workspace;
  const owner = personOf(project, ws.owner);
  const name = owner?.name.split(' ')[0] ?? 'A teammate';
  const commits = [...branchCommits(project, ws.branch)].reverse();
  const pr = ws.pr !== undefined ? project.prs[ws.pr] : undefined;
  const plan = planOf(ctx.spec, ws.ticket);
  const askedMe = plan?.status === 'draft' && plan.reviewers?.includes(me);
  const [note, setNote] = useState<string | null>(null);
  const open = () => {
    const r = actions.openLocally(projectId, wsId);
    toast(r.ok ? `Opened ${ws.branch} locally.` : r.text, { tone: r.ok ? 'ok' : 'warn' });
  };
  return (
    <Column className="gap-3 py-5">
      <Statement
        icon={owner ? <Avatar name={owner.name} color={owner.color} size="sm" /> : undefined}
        title={`${name} is working on this on their own machine`}
        action={<><Button icon={FolderDown} onClick={open}>Open locally</Button><span className="text-xs text-faint">Gives you your own copy of the branch to run and edit.</span></>}
      >
        You see what {name} pushed to <span className="font-mono text-xs text-ink">{ws.branch}</span>: the commits, the pull request and the preview. Their chat with an agent stays on their machine.
      </Statement>
      {askedMe && plan && (
        <Statement icon={<CircleDashed className="size-4 text-violet-ink" aria-hidden />} title={`${name} asked you to approve the change plan`}
          action={note === null ? (
            <><Button variant="primary" icon={Check} onClick={() => void approvePlanHere(projectId, wsId)}>Approve plan</Button><Button onClick={() => setNote('')}>Request changes</Button><Button variant="ghost" onClick={() => openTab('plan')}>Open the plan</Button></>
          ) : (
            <><input autoFocus aria-label="What should change in the plan" value={note} onChange={(e) => setNote(e.target.value)} placeholder="What should change?" className="h-7 w-72 rounded-sm border border-line bg-field px-2 text-sm text-ink outline-none field-ring" /><Button variant="primary" disabled={!note.trim()} onClick={() => { actions.requestPlanChanges(projectId, wsId, note.trim()); setNote(null); toast('Asked for changes to the plan.', { tone: 'ok' }); }}>Send</Button><Button variant="ghost" onClick={() => setNote(null)}>Cancel</Button></>
          )}
        >
          {plural(plan.items.length, 'planned change')}: {plan.items.slice(0, 3).map((i) => i.title).join('; ')}{plan.items.length > 3 ? `, and ${plan.items.length - 3} more` : ''}.
        </Statement>
      )}
      {pr && <PullRequestCard pr={pr} />}
      <section aria-label="Commits" className="px-1">
        <h3 className="pb-1.5 text-2xs font-semibold uppercase tracking-wide text-faint">Pushed commits</h3>
        {commits.length ? (
          <ul className="flex flex-col">
            {commits.map((c) => (
              <li key={c.id} className="flex items-center gap-2 py-1 text-sm">
                <GitCommitHorizontal className="size-3.5 shrink-0 text-faint" aria-hidden />
                <span className="min-w-0 flex-1 truncate text-ink">{c.message.split('\n')[0]}</span>
                <span className="shrink-0 font-mono text-xs text-muted">{c.id}</span>
                <span className="w-28 shrink-0 text-right text-xs text-faint">{stamp(c.at)}</span>
              </li>
            ))}
          </ul>
        ) : <p className="text-sm text-muted">Nothing is pushed on this branch yet.</p>}
      </section>
    </Column>
  );
}

function Thread_({ thread, entries, readOnly }: { thread: Thread; entries: Entry[]; readOnly: boolean }) {
  const { project } = useHere();
  const [open, setOpen] = useState<string | null>(null);
  // A work summary that was opened closes again when the next message arrives.
  const count = thread.messages.length;
  const seen = useRef(count);
  useEffect(() => {
    if (seen.current !== count) setOpen(null);
    seen.current = count;
  }, [count]);
  const toggle = (id: string) => setOpen((cur) => (cur === id ? null : id));
  const lastPlan = thread.messages.findLast((m) => m.kind === 'plan' && !m.decision)?.id;
  const out: ReactNode[] = [];
  let prev: Entry | undefined;
  let prevAgent = false;
  for (const e of entries) {
    // Time, sparingly: when a day starts and after a long pause.
    if (!prev || !sameDay(prev.at, e.at) || e.at - prev.at > 2 * HOUR) {
      out.push(<div key={`t-${e.id}`} className="pb-1 pt-3 text-center text-2xs text-faint">{!prev || !sameDay(prev.at, e.at) ? stamp(e.at) : clock(e.at)}</div>);
      prevAgent = false;
    }
    const m = e.kind === 'message' ? e.message : undefined;
    const fromAgent = e.kind === 'message' ? m!.kind === 'agent' || m!.kind === 'work' || m!.kind === 'question' || m!.kind === 'plan' || m!.kind === 'tests' : false;
    let body: ReactNode;
    if (e.kind === 'run') body = <TestsCard run={e.run} />;
    else if (e.kind === 'note') body = <NoteLine text={e.text} tone={e.tone} />;
    else if (e.kind === 'commit') body = <CommitLine commit={e.commit} open={open === e.id} onToggle={() => toggle(e.id)} />;
    else if (m!.kind === 'user') body = <UserMessage m={m as never} />;
    else if (m!.kind === 'agent') body = <AgentText m={m as never} />;
    else if (m!.kind === 'work') body = <WorkLine m={m as never} open={open === e.id} onToggle={() => toggle(e.id)} />;
    else if (m!.kind === 'question') body = <QuestionCard m={m as never} thread={thread} />;
    else if (m!.kind === 'plan') body = <PlanCard m={m as never} actionable={!readOnly && m!.id === lastPlan && thread.status === 'plan-review'} />;
    else if (m!.kind === 'tests') body = <TestsCard run={project.runs[(m as { run: string }).run]} />;
    else body = <NoteLine text={(m as { text: string }).text} tone={(m as { tone?: 'info' | 'ok' | 'warn' }).tone} />;

    if (fromAgent) {
      out.push(
        <div key={e.id} className={cn('flex gap-2.5', prevAgent ? 'pt-1.5' : 'pt-3')}>
          <div className="w-6 shrink-0">{!prevAgent && <AgentMark agent={thread.agent} />}</div>
          <div className="flex min-w-0 flex-1 flex-col gap-1">
            {!prevAgent && <span className="flex h-6 items-center text-xs font-semibold text-ink">{agentLabel(thread.agent)}</span>}
            {body}
          </div>
        </div>,
      );
    } else out.push(<div key={e.id} className={cn(e.kind === 'message' || e.kind === 'note' ? 'pt-3' : 'pl-[34px] pt-2')}>{body}</div>);
    prevAgent = fromAgent;
    prev = e;
  }
  return <>{out}</>;
}

export function Chat({ bar }: { bar?: ReactNode }) {
  const here = useHere();
  const { projectId, project, wsId, ctx, me } = here;
  const thread = useThread(projectId, wsId);
  const ws = ctx.workspace;
  const runs = runsFor(ws, me);
  const entries = useMemo(() => (thread ? timeline(project, ws, thread) : []), [project, ws, thread]);

  // Stay at the newest message while it grows, unless you scrolled up to read.
  const scroller = useRef<HTMLDivElement>(null);
  const pinned = useRef(true);
  const size = entries.length + (thread?.messages.at(-1)?.kind === 'work' ? (thread.messages.at(-1) as { steps: { status: string }[] }).steps.filter((s) => s.status === 'done').length : 0);
  useLayoutEffect(() => {
    const el = scroller.current;
    if (el && pinned.current) el.scrollTop = el.scrollHeight;
  }, [size, wsId, thread?.status]);
  useLayoutEffect(() => {
    pinned.current = true;
    const el = scroller.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [wsId]);
  const onScroll = () => {
    const el = scroller.current;
    if (el) pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
  };

  const ticket = ctx.ticket;
  const merged = ws.status === 'merged';
  const pr = ws.pr !== undefined ? project.prs[ws.pr] : undefined;
  let body: ReactNode;
  let composer = false;

  if (ws.kind === 'base' && ticket) {
    body = (
      <Column className="py-5">
        <Statement title={`${ticket.key} has not been started`} action={<><Button variant="primary" icon={Play} onClick={() => shell.startWork(projectId, ticket.key)}>Start work</Button><Button variant="ghost" onClick={() => openTab('brief')}>Read the brief</Button></>}>
          <p className="line-clamp-2 text-ink">{ticket.brief.problem}</p>
          <p className="mt-1.5">Starting work creates its branch and workspace. You choose who does it: you, Claude Code, Codex or the Robodev agent in the cloud.</p>
        </Statement>
      </Column>
    );
  } else if (ws.kind === 'base') {
    body = (
      <Column className="py-5">
        <Statement title={`This is ${project.baseBranch}`}>Nothing is built on {project.baseBranch} directly: it changes when work is signed off. Pick a ticket from the list to see its work, or start one that has not been started.</Statement>
      </Column>
    );
  } else if (runs === 'preview' && !merged) {
    body = <TeammateBranch />;
  } else if (!thread) {
    body = (
      <Column className="gap-3 py-5">
        {merged ? (
          <Statement icon={<GitMerge className="size-4 text-ok-ink" aria-hidden />} title={`Merged into ${project.baseBranch} as ${pr?.mergeCommit ?? 'one commit'}`}>
            {personOf(project, ws.owner)?.name ?? 'A teammate'} signed this off{pr ? ` as pull request #${pr.number}` : ''}. There is no chat to show: it was done on another machine.
          </Statement>
        ) : (
          <Statement title="No agent is working here yet" action={<><Button icon={PenTool} onClick={() => go({ mode: 'design' })}>Open Design</Button><Button variant="primary" onClick={() => void actions.startAgent(projectId, wsId, 'claude-code')}>Claude Code</Button><Button onClick={() => void actions.startAgent(projectId, wsId, 'codex')}>Codex</Button></>}>
            Work on it yourself in Design, or bring in an agent. An agent works on <span className="font-mono text-xs text-ink">{ws.branch}</span> and saves a commit at the end of each turn.
          </Statement>
        )}
        {merged && pr && <PullRequestCard pr={pr} />}
      </Column>
    );
  } else {
    composer = !merged && ws.status === 'active';
    body = (
      <Column className="pb-4 pt-1">
        {runs === 'cloud' && !merged && (
          <div className="mt-3 flex items-center gap-2 rounded-md bg-violet-soft px-3 py-2 text-sm text-violet-ink">
            <Cloud className="size-4 shrink-0" aria-hidden />
            <span>Runs in the cloud on <span className="font-mono text-xs">{ws.branch}</span>. Nothing is on your machine; everyone on the board sees this thread.</span>
          </div>
        )}
        <Thread_ thread={thread} entries={entries} readOnly={merged} />
        {merged && <div className="pt-3"><NoteLine tone="ok" text={`Merged into ${project.baseBranch} as ${pr?.mergeCommit ?? 'one commit'}`} /></div>}
        {ws.status === 'parked' && (
          <div className="mt-3 flex items-center gap-2 rounded-md bg-panel-2 px-3 py-2 text-sm text-muted">
            <Pause className="size-4 shrink-0" aria-hidden />
            <span className="flex-1">Parked. The branch and this chat are kept; resume to go on.</span>
            <Button size="sm" onClick={() => actions.resume(projectId, wsId)}>Resume</Button>
          </div>
        )}
        {thread.status === 'stopped' && ws.status === 'active' && <div className="pt-3"><NoteLine tone="warn" text={`You stopped ${AGENTS[thread.agent].label}. Press Continue, or say what to do instead.`} /></div>}
      </Column>
    );
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div ref={scroller} onScroll={onScroll} className="min-h-0 flex-1 overflow-y-auto scroll-thin" aria-label="Conversation" role="log">
        {body}
      </div>
      {bar}
      {composer && <Composer key={wsId} thread={thread} />}
    </div>
  );
}
