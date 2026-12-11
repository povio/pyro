/**
 * One ticket, opened from a card: what the card on Boards says (column, people, brief, comments,
 * links) and what Studio knows about its work, in sentences, each with the link that follows.
 */
import { useState } from 'react';
import type { ReactNode } from 'react';
import { ArrowDownToLine, Bot, Brush, ChevronDown, CircleAlert, CircleDashed, CirclePause, ClipboardList, Cloud, Database, FlaskConical, GitBranch, GitMerge, GitPullRequest, Hammer, Laptop, Layers2, Palette, PencilLine, Play, Save } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import type { Priority, Project, ProjectId, PullRequest, TicketKey } from '@/model/types';
import type { WaitingItem } from '@/model/workspace';
import { shell } from '@/shell/api';
import { go } from '@/shell/router';
import type { Mode } from '@/shell/router';
import * as actions from '@/store/actions';
import { Banner, Button, Drawer, Link, Menu, SectionTitle, Select, Textarea, cn, toast } from '@/ui';
import type { Tone } from '@/ui';
import { AuthorAvatar, ColumnDot, Key, People, TONE_TEXT, TypeIcon, authorName, peopleNames, priorityIconOf } from './bits';
import { PRIORITIES, PRIORITY_LABEL, TYPE_LABEL } from './facts';
import type { Facts, TicketFacts } from './facts';
import { WAITING, waitingContext, waitingTitle } from './Waiting';
import { ago, agentWords, conflictWords, firstName, list, plural, possessive, useNow } from './words';

interface Sentence {
  id: string;
  icon: LucideIcon;
  tone: Tone;
  text: ReactNode;
  /** A quoted line under the sentence: the agent's question. */
  quote?: string;
  action?: { label: string; run: () => void };
}

const Branch = ({ children }: { children: ReactNode }) => <span className="inline-block max-w-full truncate align-bottom font-mono text-xs">{children}</span>;
const lowerFirst = (s: string): string => (/^[A-Z][a-z]/.test(s) ? s.charAt(0).toLowerCase() + s.slice(1) : s);

function checksSentence(pr: PullRequest): string {
  const pass = pr.checks.filter((c) => c.status === 'pass').map((c) => c.name);
  const pending = pr.checks.filter((c) => c.status === 'pending').map((c) => c.name);
  const parts: string[] = [];
  if (pass.length) parts.push(`${list(pass)} ${pass.length === 1 ? 'passes' : 'pass'}`);
  for (const c of pr.checks.filter((x) => x.status === 'fail')) parts.push(`${c.name} fails${c.detail ? ` (${lowerFirst(c.detail)})` : ''}`);
  if (pending.length) parts.push(`${list(pending)} ${pending.length === 1 ? 'is' : 'are'} still running`);
  return parts.length ? `${parts.join('; ')}.` : '';
}
function reviewSentence(pr: PullRequest, p: Project, me: string): string {
  const name = (id: string): string => firstName(p.people.find((x) => x.id === id)?.name ?? id);
  const out: string[] = [];
  for (const r of pr.reviews) {
    if (r.state === 'approved') out.push(`${r.by === me ? 'You' : name(r.by)} approved it.`);
    else if (r.state === 'requested') out.push(r.by === me ? 'Your review is requested.' : `${name(r.by)} has not reviewed it yet.`);
    else out.push(`${r.by === me ? 'You' : name(r.by)} asked for changes${r.note ? `: ${r.note}` : '.'}`);
  }
  return out.join(' ');
}

/** Studio's state of a ticket, one sentence per fact, each with what you can do about it. */
function sentences(f: TicketFacts, project: Project, projectId: ProjectId, me: string, openTicket: (key: TicketKey) => void): Sentence[] {
  const key = f.ticket.key;
  const base = project.baseBranch;
  const s = f.space;
  const to = (mode: Mode, sub?: string[]) => () => go({ w: key.toLowerCase(), mode, ...(sub ? { sub } : {}) });
  const out: Sentence[] = [];

  if (!s) {
    if (f.hiddenBranch) out.push({ id: 'place', icon: GitBranch, tone: 'neutral', text: <>A teammate started this on <Branch>{f.hiddenBranch}</Branch>. Nothing is on GitHub yet, so there is nothing to look at until they save.</> });
    else out.push({ id: 'place', icon: CircleDashed, tone: 'neutral', text: 'Work has not started, so there is no branch yet. Start work creates the branch and its workspace, and you choose who does it: you, Claude Code, Codex or the Robodev agent.' });
    if (f.waiting?.waiting.kind === 'triage') out.push({ id: 'triage', icon: CircleAlert, tone: 'bad', text: 'Nobody is assigned to this error. Assign someone under Details, or start work on it.' });
    return out;
  }

  const where = { projectId, wsId: s.ws.id, ticketKey: key };
  const branch = <Branch>{s.ws.branch}</Branch>;
  const pr = s.sum.pr;
  if (s.place === 'merged') {
    out.push({ id: 'place', icon: GitMerge, tone: 'violet', text: <>Merged into {base}{pr ? ` with pull request #${pr.number}` : ''}. The workspace is closed; its branch {branch} is kept for history.</> });
    return out;
  }

  // Where it runs, and who is on it.
  const a = s.agent;
  // What the agent is doing, in the shell's words ("Claude Code is working"); only "finished" and "ready" are said here alone.
  const doing = !a ? '' : (agentWords(a)?.text ?? (a.status === 'done' ? `${a.label} finished its work` : `${a.label} is ready`));
  const now = a?.status === 'working' && a.doing ? ` Now: ${a.doing}${a.step ? `, ${lowerFirst(a.step)}` : ''}.` : '';
  const openLocally = {
    label: 'Open locally',
    run: () => {
      const res = actions.openLocally(projectId, s.ws.id);
      toast(res.ok ? `${key} is on your machine now, on ${s.ws.branch}.` : res.text, { tone: res.ok ? 'ok' : 'warn' });
    },
  };
  if (s.parked) {
    out.push({
      id: 'place', icon: CirclePause, tone: 'neutral',
      text: <>Parked: the branch {branch} is kept, with its commits{pr?.state === 'open' ? ` and pull request #${pr.number}` : ''}. Nothing runs on your machine. Resume brings the worktree, the running app and the local database back.</>,
      action: {
        label: 'Resume',
        run: () => {
          const ok = actions.resume(projectId, s.ws.id);
          toast(ok ? `Resumed ${key}` : 'This workspace cannot be resumed.', { tone: ok ? 'ok' : 'warn', description: ok ? `${s.ws.branch} is back, at the same commit.` : undefined });
        },
      },
    });
  }
  else if (s.place === 'local') {
    out.push({
      id: 'place', icon: a ? Bot : Laptop, tone: a?.status === 'working' ? 'blue' : a?.status === 'question' ? 'warn' : a?.status === 'plan-review' ? 'violet' : a?.status === 'done' ? 'ok' : 'neutral',
      text: a ? <>{doing} on your machine, on {branch}.{now}</> : <>You are working on this on your machine, on {branch}.</>,
      quote: a?.status === 'question' ? a.question : undefined,
      action: a ? { label: a.status === 'question' ? 'Answer' : a.status === 'plan-review' ? 'Review plan' : 'Open the chat', run: to('build', [a.status === 'plan-review' ? 'plan' : 'chat']) } : undefined,
    });
  } else if (s.place === 'cloud') {
    out.push({
      id: 'place', icon: Cloud, tone: a?.status === 'working' ? 'blue' : a?.status === 'question' ? 'warn' : 'neutral',
      text: <>{a ? doing : 'A cloud agent works on this'} in the cloud, on {branch}.{now} Nothing runs on your machine. You can follow its plan, messages and pull request, review the result, or open the branch locally to change it yourself.</>,
      quote: a?.status === 'question' ? a.question : undefined,
      action: openLocally,
    });
  } else {
    const who = possessive(firstName(s.owner?.name ?? 'A teammate'));
    out.push({ id: 'place', icon: GitBranch, tone: 'neutral', text: <>This is {who} branch, {branch}, shown as GitHub has it. Nothing is checked out on your machine. You can look at it and review it here, or open it locally to change it.</>, action: openLocally });
  }

  // Saved and shared.
  const local = s.place === 'local';
  if (pr?.state === 'open' && s.pr) {
    out.push({ id: 'pr', icon: GitPullRequest, tone: pr.checks === 'fail' ? 'bad' : pr.checks === 'pending' ? 'warn' : 'ok', text: `Shared as pull request #${pr.number}. ${[checksSentence(s.pr), reviewSentence(s.pr, project, me)].filter(Boolean).join(' ')}`, action: { label: 'Review changes', run: to('build', ['compare']) } });
  } else if (s.sum.ahead) {
    out.push({ id: 'saved', icon: Save, tone: 'neutral', text: local ? `${plural(s.sum.ahead, 'commit')} ${s.sum.ahead === 1 ? 'is' : 'are'} saved, nothing is shared yet.` : `${plural(s.sum.ahead, 'commit')} ${s.sum.ahead === 1 ? 'is' : 'are'} on GitHub, and there is no pull request yet.` });
  } else out.push({ id: 'saved', icon: Save, tone: 'neutral', text: 'Nothing is saved on this branch yet.' });
  if (s.sum.unsaved) out.push({ id: 'unsaved', icon: PencilLine, tone: 'warn', text: `${plural(s.sum.unsaved, 'change')} ${s.sum.unsaved === 1 ? 'is' : 'are'} unsaved on your machine.`, action: { label: 'Save', run: () => shell.save(where) } });
  if (s.sum.incoming) out.push({ id: 'incoming', icon: ArrowDownToLine, tone: 'blue', text: `A teammate pushed ${plural(s.sum.incoming, 'commit')} to this branch that you do not have yet.`, action: { label: 'Pull', run: () => shell.pull(where) } });

  // The plan.
  if (s.plan) {
    const by = s.plan.approvedBy ? (s.plan.approvedBy === me ? 'you' : firstName(project.people.find((x) => x.id === s.plan!.approvedBy)?.name ?? '')) : '';
    const text = s.plan.status === 'draft'
      ? `The change plan is a draft with ${plural(s.plan.total, 'item')}${s.plan.reviewers.includes(me) ? ', and you were asked to approve it.' : ', waiting for approval.'}`
      : s.plan.status === 'changes-requested'
        ? 'Changes were requested on the change plan.'
        : `The plan is approved${by ? ` by ${by}` : ''}${s.plan.total ? `: ${s.plan.done === s.plan.total ? `all ${plural(s.plan.total, 'item')} are built` : `${s.plan.done} of ${plural(s.plan.total, 'item')} are built`}` : ''}.`;
    out.push({ id: 'plan', icon: ClipboardList, tone: s.plan.status === 'draft' ? 'violet' : s.plan.status === 'approved' && s.plan.done === s.plan.total ? 'ok' : 'neutral', text, action: { label: s.plan.status === 'draft' ? 'Review plan' : 'Open the plan', run: to('build', ['plan']) } });
  }

  // Tests.
  const t = s.sum.tests;
  const stale = s.staleWhy ? ` Not re-run since: ${s.staleWhy}.` : '';
  if (t) {
    const total = t.pass + t.fail;
    out.push({ id: 'tests', icon: FlaskConical, tone: t.fail ? (t.stale ? 'neutral' : 'bad') : t.stale ? 'neutral' : 'ok', text: t.fail ? `${t.pass} of ${plural(total, 'test')} passed on the last run. Failing: ${list(s.failing.map((x) => x.title))}.${stale}` : `All ${plural(total, 'test')} passed on the last run.${stale}`, action: { label: 'Open tests', run: to('test') } });
  } else out.push({ id: 'tests', icon: FlaskConical, tone: 'neutral', text: 'No tests have run on this branch yet.', action: { label: 'Open tests', run: to('test') } });

  if (f.ticket.design !== 'none') out.push({ id: 'design', icon: Palette, tone: f.ticket.design === 'approved' ? 'ok' : 'warn', text: f.ticket.design === 'approved' ? 'Design is approved.' : 'A design review is requested on this work.', action: { label: 'Open in Design', run: to('design') } });

  // Main moved, and files shared with other branches.
  const update = local ? { label: `Update from ${base}`, run: () => shell.updateFromMain(where) } : undefined;
  if (s.conflicts.length) out.push({ id: 'behind', icon: ArrowDownToLine, tone: 'bad', text: `${base} has ${plural(s.sum.behind, 'new commit')}, and updating will ask one question. ${conflictWords(s.conflicts[0]!, base)}`, action: update });
  else if (s.sum.behind) out.push({ id: 'behind', icon: ArrowDownToLine, tone: 'warn', text: `${base} has ${plural(s.sum.behind, 'new commit')} this branch does not have yet.`, action: update });
  s.overlaps.forEach((o, index) => {
    out.push({
      id: `overlap-${o.file}`, icon: Layers2, tone: 'warn',
      text: (
        <>
          {o.with.map((w, i) => (
            <span key={w.workspace}>
              {i > 0 && (i === o.with.length - 1 ? ' and ' : ', ')}
              {w.ticket ? <Link onClick={() => openTicket(w.ticket!)} className="font-mono text-xs">{w.label}</Link> : w.label}
            </span>
          ))}
          {o.with.length === 1 ? ' also changes ' : ' also change '}
          <Branch>{o.file}</Branch>.{index === 0 ? ' An overlap is the same file, not necessarily the same value.' : ''}
        </>
      ),
    });
  });
  return out;
}

function Composer({ onAdd }: { onAdd: (text: string) => void }) {
  const [text, setText] = useState('');
  const send = () => {
    if (!text.trim()) return;
    onAdd(text.trim());
    setText('');
  };
  return (
    <div className="flex flex-col items-end gap-1.5">
      <Textarea
        aria-label="Add a comment"
        placeholder="Add a comment"
        autoGrow
        minRows={2}
        maxRows={6}
        value={text}
        onValueChange={setText}
        onKeyDown={(event) => {
          if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
            event.preventDefault();
            send();
          }
        }}
      />
      <Button size="sm" disabled={!text.trim()} onClick={send}>Comment</Button>
    </div>
  );
}

/** The other places a ticket's workspace opens in. Build is the primary button once work has started. */
const MODES: { mode: Mode; label: string; icon: LucideIcon }[] = [
  { mode: 'build', label: 'Build', icon: Hammer },
  { mode: 'design', label: 'Design', icon: Brush },
  { mode: 'test', label: 'Test', icon: FlaskConical },
  { mode: 'backend', label: 'Backend', icon: Database },
];

export function TicketDrawer({ f, facts, project, projectId, me, top, onClose, onOpen, onAct }: {
  f: TicketFacts | undefined;
  facts: Facts;
  project: Project;
  projectId: ProjectId;
  me: string;
  /** Where the mode starts, so the top bar stays in view. */
  top: number;
  onClose: () => void;
  onOpen: (key: TicketKey) => void;
  onAct: (item: WaitingItem) => void;
}) {
  const now = useNow();
  if (!f) return null;
  const t = f.ticket;
  const key = t.key;
  const columns = project.board?.columns ?? [];
  const lines = sentences(f, project, projectId, me, onOpen);
  const waiting = f.waiting;
  const reporter = project.people.find((x) => x.id === t.reporter);
  const linked = (keys: TicketKey[] | undefined) => (keys ?? []).map((k) => facts.byKey[k]).filter((x): x is TicketFacts => !!x);
  const related = linked(t.related);
  const blockedBy = linked(t.blockedBy);
  const toMode = (mode: Mode) => go({ w: key.toLowerCase(), mode });
  const startable = !f.space && !f.hiddenBranch && !f.done;

  const row = (label: string, value: ReactNode) => (
    <div className="flex min-h-7 items-center gap-3">
      <dt className="w-[84px] shrink-0 text-xs text-muted">{label}</dt>
      <dd className="flex min-w-0 flex-1 items-center gap-1.5">{value}</dd>
    </div>
  );

  return (
    <Drawer
      open
      onClose={onClose}
      modal={false}
      top={top}
      width={480}
      title={t.title}
      description={
        <span className="flex items-center gap-1.5">
          <TypeIcon type={t.type} />
          <Key className="text-xs">{key}</Key>
          <span>{TYPE_LABEL[t.type]}</span>
          {f.milestone && <span className="truncate">· {f.milestone.name}</span>}
        </span>
      }
      footer={
        <>
          <div className="mr-auto flex items-center gap-0.5">
            {MODES.filter((m) => (m.mode !== 'backend' || project.backend.linked) && (m.mode !== 'build' || startable)).map((m) => (
              <Button key={m.mode} size="sm" variant="ghost" icon={m.icon} aria-label={`Open ${key} in ${m.label}`} onClick={() => toMode(m.mode)}>{m.label}</Button>
            ))}
          </div>
          {startable ? <Button variant="primary" icon={Play} onClick={() => shell.startWork(projectId, key)}>Start work</Button> : <Button variant="primary" icon={Hammer} onClick={() => toMode('build')}>Open in Build</Button>}
        </>
      }
    >
      <div className="flex flex-col gap-5">
        {waiting && (
          <Banner
            tone={waiting.waiting.kind === 'triage' || waiting.waiting.kind === 'conflict' ? 'bad' : 'warn'}
            icon={WAITING[waiting.waiting.kind].icon}
            title={waitingTitle(waiting)}
            action={waiting.waiting.kind === 'triage' ? undefined : <Button size="sm" onClick={() => onAct(waiting)}>{waiting.waiting.kind === 'conflict' ? `Update from ${project.baseBranch}` : WAITING[waiting.waiting.kind].button}</Button>}
          >
            <span className="block text-muted">{waitingContext(waiting, facts, project)}</span>
          </Banner>
        )}

        <section aria-label="Studio state">
          <SectionTitle>Studio state</SectionTitle>
          <ul className="flex flex-col">
            {lines.map((line) => (
              <li key={line.id} className="flex items-start gap-2 border-t border-line py-2 first:border-t-0">
                <line.icon className={cn('mt-0.5 size-3.5 shrink-0', TONE_TEXT[line.tone])} aria-hidden />
                <div className="min-w-0 flex-1 leading-[18px]">
                  {line.text}
                  {line.quote && <span className="mt-1 block border-l-2 border-line-strong pl-2 text-muted">{line.quote}</span>}
                </div>
                {line.action && <Link onClick={line.action.run} className="shrink-0 whitespace-nowrap text-xs leading-[18px]">{line.action.label}</Link>}
              </li>
            ))}
          </ul>
        </section>

        <section aria-label="Details">
          <SectionTitle>Details</SectionTitle>
          <dl className="flex flex-col">
            {row('Column', (
              <Select
                variant="ghost"
                aria-label="Column"
                value={t.column}
                onChange={(column) => actions.moveTicket(projectId, key, column)}
                options={columns.map((c) => ({ value: c.id, label: c.title, icon: <ColumnDot column={c} /> }))}
                className="-ml-2"
              />
            ))}
            {row('Assignees', (
              <Menu
                aria-label="Assignees"
                items={project.people.map((p) => ({
                  id: p.id, label: p.id === me ? `${p.name} (you)` : p.name, hint: p.role, checked: t.assignees.includes(p.id), keepOpen: true,
                  onSelect: () => actions.setAssignees(projectId, key, t.assignees.includes(p.id) ? t.assignees.filter((x) => x !== p.id) : [...t.assignees, p.id]),
                }))}
                trigger={
                  <button type="button" aria-label={`Assignees: ${peopleNames(f) || 'nobody'}`} className="-ml-2 flex h-7 min-w-0 items-center gap-1.5 rounded-sm px-2 text-left hover:bg-hover">
                    <People f={f} />
                    <span className={cn('truncate', !f.people.length && !f.robodev && 'text-muted')}>{peopleNames(f) || 'Nobody yet'}</span>
                    <ChevronDown className="size-3.5 shrink-0 text-muted" aria-hidden />
                  </button>
                }
              />
            ))}
            {row('Priority', (
              <Select
                variant="ghost"
                aria-label="Priority"
                value={t.priority}
                onChange={(priority: Priority) => actions.setPriority(projectId, key, priority)}
                options={PRIORITIES.map((p) => ({ value: p, label: PRIORITY_LABEL[p], icon: priorityIconOf(p) }))}
                className="-ml-2"
              />
            ))}
            {row('Milestone', f.milestone ? <span>{f.milestone.name} <span className="text-muted">· {f.milestone.phase}</span></span> : <span className="text-muted">None</span>)}
            {row('Reporter', reporter ? <><AuthorAvatar project={project} by={{ kind: 'person', id: reporter.id }} /><span>{reporter.name}</span><span className="text-muted">· {ago(t.createdAt, now)}</span></> : <span className="text-muted">Unknown</span>)}
          </dl>
        </section>

        <section aria-label="Brief">
          <SectionTitle>Problem</SectionTitle>
          <p className="leading-[18px]">{t.brief.problem}</p>
          {t.brief.criteria.length > 0 && (
            <>
              <SectionTitle className="mt-3">Acceptance criteria</SectionTitle>
              <ol className="flex flex-col gap-1">
                {t.brief.criteria.map((c, i) => (
                  <li key={i} className="flex gap-2 leading-[18px]">
                    <span className="w-4 shrink-0 text-right text-muted tnum">{i + 1}.</span>
                    <span>{c}</span>
                  </li>
                ))}
              </ol>
            </>
          )}
        </section>

        {(related.length > 0 || blockedBy.length > 0) && (
          <section aria-label="Linked tickets">
            {[{ title: 'Blocked by', list: blockedBy }, { title: 'Related', list: related }].filter((g) => g.list.length).map((g) => (
              <div key={g.title}>
                <SectionTitle>{g.title}</SectionTitle>
                <ul className="-mx-2 flex flex-col">
                  {g.list.map((x) => (
                    <li key={x.ticket.key}>
                      <button type="button" onClick={() => onOpen(x.ticket.key)} aria-label={`Open ${x.ticket.key} ${x.ticket.title}`} className="flex h-7 w-full items-center gap-2 rounded-sm px-2 text-left hover:bg-hover focus-ring-inset">
                        <TypeIcon type={x.ticket.type} />
                        <Key>{x.ticket.key}</Key>
                        <span className="min-w-0 flex-1 truncate">{x.ticket.title}</span>
                        <span className="flex shrink-0 items-center gap-1.5 text-xs text-muted"><ColumnDot column={x.column} className="size-1.5" />{x.column?.title}</span>
                      </button>
                    </li>
                  ))}
                </ul>
              </div>
            ))}
          </section>
        )}

        <section aria-label="Comments">
          <SectionTitle meta={t.comments.length || undefined}>Comments</SectionTitle>
          <ul className="mb-2 flex flex-col gap-2.5">
            {t.comments.map((c) => (
              <li key={c.id} className="flex gap-2">
                <span className="mt-0.5 flex shrink-0"><AuthorAvatar project={project} by={c.by} /></span>
                <div className="min-w-0 flex-1">
                  <div className="flex items-baseline gap-1.5 text-xs">
                    <span className="font-medium">{authorName(project, c.by)}</span>
                    <span className="text-faint">{ago(c.at, now)}</span>
                  </div>
                  <p className="whitespace-pre-wrap break-words leading-[18px]">{c.text}</p>
                </div>
              </li>
            ))}
            {!t.comments.length && <li className="text-xs text-muted">No comments yet.</li>}
          </ul>
          <Composer key={key} onAdd={(text) => actions.addTicketComment(projectId, key, text)} />
        </section>
      </div>
    </Drawer>
  );
}
