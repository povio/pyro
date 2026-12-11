/**
 * The pieces of the chat. A conversation first: text bubbles, and everything an agent did in a
 * turn folded into one line that opens into steps, files, the commit and the raw log.
 */
import { useEffect, useRef, useState } from 'react';
import { Bot, Check, ChevronRight, CircleCheck, CircleX, Cloud, FlaskConical, GitCommitHorizontal, Sparkles, Square, SquareTerminal } from 'lucide-react';
import type { AgentKind, Commit, Message, RawLine, TestRun, Thread } from '@/model/types';
import { specAt } from '@/model/git';
import { useHere } from '@/shell/here';
import { go } from '@/shell/router';
import * as actions from '@/store/actions';
import { Avatar, Badge, Button, DiffView, Input, Link, Spinner, Steps, Textarea, cn, toast } from '@/ui';
import { agentLabel, authorLabel, diffSummary, diffsOfCommit, openTab, personOf, plural } from '../lib';
import { approvePlanHere } from '../plan/shared';
import { commitOnBranch } from './timeline';

type Of<K extends Message['kind']> = Extract<Message, { kind: K }>;

const AGENT_ICON: Record<AgentKind, typeof Bot> = { 'claude-code': Sparkles, codex: SquareTerminal, robodev: Cloud };
export function AgentMark({ agent, className }: { agent: AgentKind; className?: string }) {
  const Icon = AGENT_ICON[agent];
  return (
    <span role="img" aria-label={agentLabel(agent)} className={cn('flex size-6 shrink-0 items-center justify-center rounded-md bg-accent-soft text-accent-ink', agent === 'robodev' && 'bg-violet-soft text-violet-ink', className)}>
      <Icon className="size-3.5" aria-hidden />
    </span>
  );
}

/** Paragraphs and line breaks of a plain-text message. */
function Prose({ text, className }: { text: string; className?: string }) {
  return (
    <div className={cn('flex flex-col gap-2 text-base leading-[21px]', className)}>
      {text.split(/\n{2,}/).map((para, i) => (
        <p key={i} className="whitespace-pre-line break-words">{para}</p>
      ))}
    </div>
  );
}

export function UserMessage({ m }: { m: Of<'user'> }) {
  const { project, me } = useHere();
  const who = personOf(project, m.by);
  return (
    <div className="flex flex-col items-end gap-1 pl-12">
      {m.by !== me && who && <span className="flex items-center gap-1.5 text-xs text-muted"><Avatar name={who.name} color={who.color} size="xs" />{who.name}</span>}
      <div className="max-w-full rounded-lg rounded-br-xs bg-blue-soft px-3 py-2 text-ink">
        <Prose text={m.text} />
      </div>
      {m.context && m.context.length > 0 && (
        <div className="flex flex-wrap justify-end gap-1">
          {m.context.map((c) => (
            <span key={c} className="rounded-xs bg-panel-2 px-1.5 py-px font-mono text-2xs text-muted">{c.replace(/^(file|node|route):/, '')}</span>
          ))}
        </div>
      )}
    </div>
  );
}

export function AgentText({ m }: { m: Of<'agent'> }) {
  return <Prose text={m.text} className="text-ink" />;
}

/** A thin centred line: something Studio did. */
export function NoteLine({ text, tone }: { text: string; tone?: 'info' | 'ok' | 'warn' }) {
  return (
    <div className="flex items-center gap-3 py-0.5 text-xs text-faint" role="note">
      <span className="h-px flex-1 bg-line" aria-hidden />
      <span className={cn(tone === 'ok' && 'text-ok-ink', tone === 'warn' && 'text-warn-ink')}>{text}</span>
      <span className="h-px flex-1 bg-line" aria-hidden />
    </div>
  );
}

function rawOf(m: Of<'work'>, files: { file: string; added: number; removed: number; isNew: boolean }[]): RawLine[] {
  if (m.raw.length) return m.raw;
  // A turn that kept no tool lines: what it wrote is still known from its commit.
  return files.map((f) => ({ tool: f.isNew ? 'Write' : 'Edit', text: f.file, detail: f.isNew ? `+${f.added}` : `+${f.added} -${f.removed}` }));
}

/**
 * The files, the commit line and the raw log of one commit. `message` says the commit's message on the
 * commit line, for an agent's turn, whose own title is the agent's words for it.
 */
function CommitDetails({ commit, raw, message }: { commit: Commit; raw?: RawLine[]; message?: boolean }) {
  const { project, ctx } = useHere();
  const [showRaw, setShowRaw] = useState(false);
  const files = diffsOfCommit(project, commit);
  const branch = <span className="whitespace-nowrap font-mono">{ctx.workspace.branch}</span>;
  return (
    <>
      {files.length > 0 && <DiffView files={files} defaultOpen={files.length > 3 ? 1 : 2} />}
      <p className="flex items-start gap-1.5 text-xs leading-[17px] text-muted">
        <GitCommitHorizontal className="mt-px size-3.5 shrink-0" aria-hidden />
        {message ? (
          <span className="min-w-0">Saved as <span className="font-mono text-ink">{commit.id}</span>: <span className="text-ink">{commit.message.split('\n')[0]}</span> · {branch}</span>
        ) : (
          <span className="min-w-0">Saved as <span className="font-mono text-ink">{commit.id}</span> on {branch}</span>
        )}
      </p>
      {raw && raw.length > 0 && (
        <div>
          <button type="button" aria-expanded={showRaw} onClick={() => setShowRaw(!showRaw)} className="flex items-center gap-1 rounded-xs text-xs text-muted hover:text-ink focus-ring">
            <ChevronRight className={cn('size-3 transition-transform', showRaw && 'rotate-90')} aria-hidden />
            Raw log
            <span className="text-faint">{plural(raw.length, 'tool call')}</span>
          </button>
          {showRaw && (
            <div className="mt-1.5 overflow-x-auto rounded-md border border-line bg-panel-2 px-3 py-2 font-mono text-xs leading-[18px] scroll-thin" aria-label="Raw log">
              {raw.map((l, i) => (
                <div key={i} className="flex min-w-max gap-3 whitespace-pre">
                  <span className="w-10 shrink-0 text-faint">{l.tool}</span>
                  <span className="text-ink">{l.text}</span>
                  {l.detail && <span className="text-muted">{l.detail}</span>}
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </>
  );
}

/** Brings a summary that was just opened into view. */
function useReveal(open: boolean) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (open) ref.current?.scrollIntoView({ block: 'nearest' });
  }, [open]);
  return ref;
}

/** One agent turn's work as one line. Opens into steps, files, the commit and the raw log. */
export function WorkLine({ m, open, onToggle }: { m: Of<'work'>; open: boolean; onToggle: () => void }) {
  const { project, ctx } = useHere();
  const commit = commitOnBranch(project, ctx.workspace, m.commit);
  const files = commit ? diffsOfCommit(project, commit) : [];
  const running = m.steps.find((s) => s.status === 'running');
  const summary = m.status === 'running' ? (running?.text ?? 'Working') : m.status === 'stopped' ? 'Stopped' : files.length ? diffSummary(files) : plural(m.steps.length, 'step');
  const ref = useReveal(open);
  return (
    <div ref={ref} className={cn('scroll-my-3 rounded-md', open && 'border border-line bg-panel')}>
      <button
        type="button"
        aria-expanded={open}
        aria-label={`${m.title}: ${summary}`}
        onClick={onToggle}
        className={cn('flex h-8 w-full items-center gap-2 rounded-md px-2 text-left text-sm focus-ring-inset', open ? 'border-b border-line' : '-mx-2 w-[calc(100%+16px)] hover:bg-hover')}
      >
        <span className="flex size-4 shrink-0 items-center justify-center">
          {m.status === 'running' ? <Spinner size={13} /> : m.status === 'stopped' ? <Square className="size-3 text-warn-ink" aria-hidden /> : <Check className="size-3.5 text-ok-ink" aria-hidden />}
        </span>
        <span className="shrink-0 font-medium text-ink">{m.title}</span>
        <span className={cn('min-w-0 flex-1 truncate text-muted', m.status === 'done' && 'tnum')}>{summary}</span>
        <ChevronRight className={cn('size-3.5 shrink-0 text-faint transition-transform duration-150', open && 'rotate-90')} aria-hidden />
      </button>
      {open && (
        <div className="flex flex-col gap-3 p-3">
          <Steps compact steps={m.steps.map((s) => ({ label: s.text, status: s.status, meta: s.files?.length ? plural(s.files.length, 'file') : undefined }))} />
          {commit ? <CommitDetails commit={commit} raw={rawOf(m, files)} message /> : m.status === 'done' ? <p className="text-xs text-muted">Nothing was changed in this turn.</p> : m.status === 'running' && m.raw.length > 0 ? <RunningLog raw={m.raw} /> : null}
        </div>
      )}
    </div>
  );
}
function RunningLog({ raw }: { raw: RawLine[] }) {
  return (
    <div className="rounded-md border border-line bg-panel-2 px-3 py-2 font-mono text-xs leading-[18px]" aria-label="Raw log">
      {raw.map((l, i) => (
        <div key={i} className="flex gap-3 whitespace-pre"><span className="w-10 shrink-0 text-faint">{l.tool}</span><span className="truncate text-ink">{l.text}</span>{l.detail && <span className="text-muted">{l.detail}</span>}</div>
      ))}
    </div>
  );
}

/** A commit that is not part of an agent's work summary: your own save, a teammate's commit. */
export function CommitLine({ commit, open, onToggle }: { commit: Commit; open: boolean; onToggle: () => void }) {
  const { project, me } = useHere();
  const files = diffsOfCommit(project, commit);
  // An assistant's edits keep their author when you save them.
  const by = commit.changes.length && commit.changes.every((c) => c.by.kind === 'agent') ? commit.changes[0]!.by : commit.author;
  const who = authorLabel(project, by, me);
  const ref = useReveal(open);
  return (
    <div ref={ref} className={cn('scroll-my-3 rounded-md', open && 'border border-line bg-panel')}>
      <button type="button" aria-expanded={open} aria-label={`${who} saved ${commit.message.split('\n')[0]}`} onClick={onToggle} className={cn('flex h-8 w-full items-center gap-2 rounded-md px-2 text-left text-sm focus-ring-inset', open ? 'border-b border-line' : '-mx-2 w-[calc(100%+16px)] hover:bg-hover')}>
        <GitCommitHorizontal className="size-4 shrink-0 text-muted" aria-hidden />
        <span className="min-w-0 shrink truncate font-medium text-ink">{commit.message.split('\n')[0]}</span>
        <span className="min-w-0 flex-1 truncate text-muted tnum">{who === 'You' ? 'saved by you' : `saved by ${who}`} · {diffSummary(files)}</span>
        <ChevronRight className={cn('size-3.5 shrink-0 text-faint transition-transform duration-150', open && 'rotate-90')} aria-hidden />
      </button>
      {open && <div className="flex flex-col gap-3 p-3"><CommitDetails commit={commit} /></div>}
    </div>
  );
}

/** The agent needs an answer: its options as buttons, or your own words. */
export function QuestionCard({ m, thread }: { m: Of<'question'>; thread: Thread }) {
  const { projectId, wsId } = useHere();
  const [own, setOwn] = useState<string | null>(null);
  const answered = m.options.find((o) => o.id === m.answer);
  const open = !m.answer && thread.status === 'question';
  const answer = (value: string) => {
    const res = actions.answerQuestion(projectId, wsId, m.id, value);
    if (!res.ok) toast(res.text, { tone: 'warn' });
    setOwn(null);
  };
  return (
    <div className="flex flex-col gap-2.5" {...(open ? { 'data-open-question': '' } : {})}>
      <Prose text={m.text} className="text-ink" />
      {answered ? (
        <p className="flex items-center gap-1.5 text-sm text-muted"><Check className="size-3.5 text-ok-ink" aria-hidden />You chose <span className="font-medium text-ink">{answered.label}</span></p>
      ) : open ? (
        <>
          <div className="flex flex-wrap gap-2">
            {m.options.map((o) => (
              <button key={o.id} type="button" onClick={() => answer(o.id)} className="flex flex-col items-start rounded-md border border-line-strong bg-panel px-3 py-1.5 text-left hover:border-blue hover:bg-blue-soft focus-ring">
                <span className="text-sm font-medium text-ink">{o.label}</span>
                {o.detail && <span className="text-xs text-muted">{o.detail}</span>}
              </button>
            ))}
          </div>
          {own === null ? (
            <button type="button" onClick={() => setOwn('')} className="self-start rounded-xs text-xs text-blue-ink hover:underline focus-ring">Answer in your own words</button>
          ) : (
            <div className="flex items-center gap-2">
              <Input autoFocus aria-label="Your answer" value={own} onValueChange={setOwn} placeholder="Your answer" className="flex-1" onKeyDown={(e) => { if (e.key === 'Enter' && own.trim()) answer(own); if (e.key === 'Escape') setOwn(null); }} />
              <Button variant="primary" disabled={!own.trim()} onClick={() => answer(own)}>Send answer</Button>
            </div>
          )}
        </>
      ) : null}
    </div>
  );
}

/** The agent's proposal, waiting for a go-ahead. */
export function PlanCard({ m, actionable }: { m: Of<'plan'>; actionable: boolean }) {
  const { projectId, wsId } = useHere();
  const [note, setNote] = useState<string | null>(null);
  const send = () => {
    if (!note?.trim()) return;
    actions.requestPlanChanges(projectId, wsId, note.trim());
    setNote(null);
  };
  return (
    <div className="overflow-hidden rounded-md border border-line bg-panel">
      <div className="flex h-9 items-center gap-2 border-b border-line bg-panel-2 px-3">
        <span className="flex-1 text-sm font-semibold">Proposed plan</span>
        {m.decision === 'approved' && <Badge tone="ok" icon={Check}>Approved</Badge>}
        {m.decision === 'changes-requested' && <Badge tone="warn">Changes requested</Badge>}
        {!m.decision && <Badge tone="violet">Waiting for you</Badge>}
      </div>
      <ul className="flex flex-col gap-1.5 px-3 py-2.5 text-sm">
        {m.text.split('\n').filter(Boolean).map((line, i) => {
          const at = line.indexOf(': ');
          const head = at > 0 && at < 14 ? line.slice(0, at) : undefined;
          return (
            <li key={i} className="flex gap-2">
              {head ? <span className="w-14 shrink-0 text-xs font-medium leading-[18px] text-muted">{head}</span> : null}
              <span className="min-w-0 flex-1">{head ? line.slice(at + 2) : line}</span>
            </li>
          );
        })}
      </ul>
      {m.note && <p className="border-t border-line px-3 py-2 text-xs text-muted">{m.note}</p>}
      <div className="flex items-center gap-2 border-t border-line px-3 py-2">
        {actionable && note === null && (
          <>
            <Button variant="primary" icon={Check} onClick={() => void approvePlanHere(projectId, wsId)}>Approve plan</Button>
            <Button onClick={() => setNote('')}>Request changes</Button>
          </>
        )}
        {actionable && note !== null && (
          <div className="flex flex-1 flex-col gap-2">
            <Textarea autoFocus aria-label="What should change in the plan" value={note} onValueChange={setNote} minRows={2} placeholder="What should change?" />
            <div className="flex gap-2">
              <Button variant="primary" disabled={!note.trim()} onClick={send}>Send to the agent</Button>
              <Button variant="ghost" onClick={() => setNote(null)}>Cancel</Button>
            </div>
          </div>
        )}
        {note === null && <span className="flex-1" />}
        {note === null && <Link onClick={(e) => { e.preventDefault(); openTab('plan'); }} href="#">Open the plan</Link>}
      </div>
    </div>
  );
}

/** The result of one test run: these tests, on this branch at this commit, against this target. */
export function TestsCard({ run }: { run: TestRun | undefined }) {
  const { project, me } = useHere();
  if (!run) return <NoteLine text="A test run that is no longer kept" />;
  const all = new Set(run.results.map((r) => r.plan));
  const failed = [...new Set(run.results.filter((r) => r.status === 'fail').map((r) => r.plan))];
  const passed = [...all].filter((id) => !failed.includes(id));
  const spec = specAt(project, run.commit);
  const total = all.size + (run.queue?.length ?? 0);
  const running = run.status === 'running';
  const target = project.envs[run.target]?.name ?? run.target;
  const names = (ids: readonly string[]): string => ids.map((id) => spec.tests[id]?.title ?? id).join(', ');
  // Test opens on this run, with the test that ran in view: the one that failed, else the first.
  const plan = failed[0] ?? [...all][0] ?? run.queue?.[0];
  return (
    <div className="flex items-start gap-2.5 rounded-md border border-line bg-panel px-3 py-2.5">
      <span className="flex size-5 shrink-0 items-center justify-center">
        {running ? <Spinner size={14} /> : failed.length ? <CircleX className="size-4 text-bad-ink" aria-hidden /> : <CircleCheck className="size-4 text-ok-ink" aria-hidden />}
      </span>
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <p className="flex flex-wrap items-center gap-x-2 text-sm">
          <span className="font-medium text-ink">{running ? `Running ${plural(total, 'test')}` : 'Tests'}</span>
          {running ? <span className="text-muted tnum">{all.size} of {total} done</span> : (
            <span className="tnum"><span className="text-ok-ink">{all.size - failed.length} passed</span>{failed.length > 0 && <span className="text-bad-ink"> · {failed.length} failed</span>}</span>
          )}
        </p>
        {failed.length > 0 && <p className="text-sm text-ink">Failing: {names(failed)}</p>}
        {passed.length > 0 && <p className={cn('text-sm', failed.length || running ? 'text-muted' : 'text-ink')}>{failed.length || running ? 'Passed: ' : ''}{names(passed)}</p>}
        {running && !!run.queue?.length && <p className="text-sm text-muted">{all.size ? 'To run: ' : ''}{names(run.queue)}</p>}
        <p className="text-xs leading-[17px] text-muted">
          <FlaskConical className="mr-1 inline size-3 align-[-2px]" aria-hidden />
          <span className="font-mono">{run.branch}</span> at <span className="font-mono">{run.commit}</span>{run.dirty ? ' with unsaved changes' : ''} · against {target} · by {authorLabel(project, run.by, me).replace(/^You$/, 'you')}
        </p>
      </div>
      <Button size="sm" onClick={() => go({ mode: 'test', params: { run: run.id, plan } })}>Open in Test</Button>
    </div>
  );
}
