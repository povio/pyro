/**
 * What Overview shows, derived from the project. Nothing here is kept: every call reads the
 * store's project, so a ticket reads the same here, in the switcher and in Build.
 *
 * A ticket's Studio state is `summarize()` of its workspace (through the store's `summaryFor`),
 * plus the few things a card needs beyond it: plan progress, what the agent is doing, the files
 * it shares with other branches.
 */
import { branchOf, conflictsWithBase, specAt, workspaceSpec } from '@/model/git';
import { planOf, planProgress } from '@/model/plan';
import { AGENTS } from '@/model/types';
import type { AgentKind, BoardColumn, ChangePlan, Conflict, Milestone, Person, PersonId, Priority, Project, PullRequest, ThreadStatus, Ticket, TicketKey, TicketType, Workspace, WorkspaceId, WorkspaceSummary } from '@/model/types';
import { baseWorkspace, behindBase, isLive, mainThread, overlaps, ranAt, runsFor, visibleWorkspaces } from '@/model/workspace';
import type { WaitingItem } from '@/model/workspace';
import { summaryFor } from '@/store';
import { agentWords, baseName, firstName, list, plural, waitingWords } from './words';

/** Where a workspace is, for the person looking. */
export type Place = 'local' | 'preview' | 'cloud' | 'merged';

export interface Overlap {
  file: string;
  /** The other workspaces that change it. */
  with: { label: string; ticket?: TicketKey; workspace: WorkspaceId }[];
}

/** One workspace you can see, with what a card says about it. */
export interface SpaceFacts {
  ws: Workspace;
  sum: WorkspaceSummary;
  /** Active or parked: work that is not finished. */
  live: boolean;
  place: Place;
  parked: boolean;
  owner?: Person;
  plan?: { status: ChangePlan['status']; done: number; total: number; approvedBy?: PersonId; reviewers: PersonId[] };
  agent?: { kind: AgentKind; status: ThreadStatus; label: string; doing?: string; step?: string; question?: string };
  pr?: PullRequest;
  /** The tests that failed in the latest run. */
  failing: { id: string; title: string }[];
  /** Set when that run no longer describes the branch: why, in a few words ("the branch has moved since these tests ran"). */
  staleWhy?: string;
  overlaps: Overlap[];
  waiting?: WaitingItem;
  /** What "Update from main" would ask about. */
  conflicts: Conflict[];
}

export interface TicketFacts {
  ticket: Ticket;
  column?: BoardColumn;
  columnIndex: number;
  done: boolean;
  milestone?: Milestone;
  /** The ticket's workspace: the one in progress, else the one that was merged. */
  space?: SpaceFacts;
  /** A teammate started it and nothing is on GitHub yet: only the branch on the card is known. */
  hiddenBranch?: string;
  waiting?: WaitingItem;
  people: Person[];
  /** The Robodev agent works on it in the cloud. */
  robodev: boolean;
  mine: boolean;
}

export type Show = 'agents' | 'waiting' | 'prs' | 'tests' | 'plans' | 'behind';
export const SHOWS: Show[] = ['agents', 'waiting', 'prs', 'tests', 'plans', 'behind'];
export interface Tile {
  id: Show;
  label: string;
  value: number;
  /** A few words under the number. */
  hint: string;
  /** The full sentence, for the tooltip. */
  detail: string;
  tone: 'neutral' | 'accent' | 'blue' | 'ok' | 'warn' | 'bad' | 'violet';
}

export interface Facts {
  /** Board order: column, then priority, then key. */
  tickets: TicketFacts[];
  byKey: Record<TicketKey, TicketFacts>;
  /** Every workspace you can see that is not finished, base excluded. */
  spaces: SpaceFacts[];
  bySpace: Record<WorkspaceId, SpaceFacts>;
  tiles: Tile[];
}

export const PRIORITIES: Priority[] = ['highest', 'high', 'medium', 'low', 'lowest'];
export const PRIORITY_LABEL: Record<Priority, string> = { highest: 'Highest', high: 'High', medium: 'Medium', low: 'Low', lowest: 'Lowest' };
export const TYPES: TicketType[] = ['feature', 'bug', 'error', 'plan'];
export const TYPE_LABEL: Record<TicketType, string> = { feature: 'Feature', bug: 'Bug', error: 'Error', plan: 'Plan' };
export const keyNumber = (key: TicketKey): number => Number(key.split('-').pop()) || 0;

function failingOf(p: Project, sum: WorkspaceSummary | undefined): { id: string; title: string }[] {
  const run = sum?.tests ? p.runs[sum.tests.run] : undefined;
  if (!run) return [];
  const spec = specAt(p, ranAt(run));
  return [...new Set(run.results.filter((r) => r.status === 'fail').map((r) => r.plan))].map((id) => ({ id, title: spec.tests[id]?.title ?? id }));
}

/**
 * Why a workspace's latest run no longer describes it, or undefined while it still does.
 * The two reasons are different things to do: save or re-run with your changes, or just re-run.
 */
export function staleWhy(p: Project, ws: Workspace, sum: WorkspaceSummary | undefined): string | undefined {
  const t = sum?.tests;
  if (!t?.stale) return undefined;
  const run = p.runs[t.run];
  const head = branchOf(p, ws)?.head;
  return run && head && ranAt(run) !== head ? 'the branch has moved since these tests ran' : 'there are unsaved changes since these tests ran';
}

function spaceFacts(p: Project, ws: Workspace, me: PersonId, waiting: WaitingItem[], visible: Set<WorkspaceId>): SpaceFacts | undefined {
  const sum = summaryFor(p, me, ws.id);
  if (!sum) return undefined;
  const live = isLive(ws);
  const runs = runsFor(ws, me);
  const place: Place = ws.status === 'merged' ? 'merged' : runs;
  const out: SpaceFacts = { ws, sum, live, place, parked: ws.status === 'parked', owner: p.people.find((x) => x.id === ws.owner), pr: ws.pr !== undefined ? p.prs[ws.pr] : undefined, failing: [], overlaps: [], conflicts: [] };
  if (!live) return out;

  const b = branchOf(p, ws);
  // Your own worktree is shown with its unsaved changes; anyone else's branch as GitHub has it.
  const spec = runs === 'local' ? workspaceSpec(p, ws) : specAt(p, b?.remoteHead ?? b?.head ?? null);
  const plan = planOf(spec, ws.ticket);
  if (plan) out.plan = { status: plan.status, ...planProgress(plan, spec), approvedBy: plan.approvedBy, reviewers: plan.reviewers ?? [] };

  const thread = mainThread(p, ws, me);
  if (thread) {
    const work = [...thread.messages].reverse().find((m) => m.kind === 'work' && m.status === 'running');
    const question = [...thread.messages].reverse().find((m) => m.kind === 'question' && !m.answer);
    out.agent = {
      kind: thread.agent, status: thread.status, label: AGENTS[thread.agent].label,
      ...(work && work.kind === 'work' ? { doing: work.title, step: work.steps.find((s) => s.status === 'running')?.text } : {}),
      ...(question && question.kind === 'question' ? { question: question.text } : {}),
    };
  }
  out.failing = failingOf(p, sum);
  const stale = staleWhy(p, ws, sum);
  if (stale) out.staleWhy = stale;

  const byFile = new Map<string, Overlap>();
  for (const o of overlaps(p, ws.id)) {
    const other = p.workspaces[o.workspace];
    if (!other || !visible.has(other.id)) continue;
    for (const file of o.files) {
      const name = baseName(file);
      if (!byFile.has(name)) byFile.set(name, { file: name, with: [] });
      byFile.get(name)!.with.push({ label: other.ticket ?? other.title, ticket: other.ticket, workspace: other.id });
    }
  }
  out.overlaps = [...byFile.values()];
  out.waiting = waiting.find((w) => w.workspace === ws.id);
  if (out.waiting?.waiting.kind === 'conflict') out.conflicts = conflictsWithBase(p, ws.id);
  return out;
}

const spaceLabel = (s: SpaceFacts): string => s.ws.ticket ?? s.ws.title;
/** A tile has room for one name: "ACME-160", "main +2". */
const short = (names: string[]): string => (names.length > 1 ? `${names[0]} +${names.length - 1}` : (names[0] ?? ''));

function tiles(p: Project, me: PersonId, spaces: SpaceFacts[], waiting: WaitingItem[]): Tile[] {
  const live = spaces.filter((s) => s.live);
  const base = summaryFor(p, me, baseWorkspace(p).id);

  const working = live.filter((s) => s.agent?.status === 'working');
  const cloud = working.filter((s) => s.place === 'cloud').length;
  const agents: Tile = {
    // The colour of a working agent is the shell's, as in the switcher.
    id: 'agents', label: 'Agents working', value: working.length, tone: working.length ? (agentWords(working[0]!.agent)?.tone ?? 'blue') : 'neutral',
    hint: working.length ? [working.length - cloud ? `${working.length - cloud} local` : '', cloud ? `${cloud} cloud` : ''].filter(Boolean).join(', ') : 'None right now',
    detail: working.length ? list(working.map((s) => `${agentWords(s.agent)?.text ?? `${s.agent!.label} is working`} on ${spaceLabel(s)}`)) : 'No agent is working right now.',
  };

  const waitingTile: Tile = {
    id: 'waiting', label: 'Waiting for you', value: waiting.length, tone: waiting.length ? 'warn' : 'neutral',
    hint: waiting.length ? `on ${plural(new Set(waiting.map((w) => w.ticket ?? w.workspace)).size, 'ticket')}` : 'Nothing needs you',
    detail: waiting.length ? list(waiting.map((w) => `${waitingWords(w.waiting.kind, w.waiting.text)} (${w.ticket ?? p.workspaces[w.workspace ?? '']?.title ?? ''})`)) : 'Nothing is waiting for you.',
  };

  const open = live.filter((s) => s.sum.pr?.state === 'open');
  const failingChecks = open.filter((s) => s.sum.pr!.checks === 'fail');
  const running = open.filter((s) => s.sum.pr!.checks === 'pending');
  const prs: Tile = {
    id: 'prs', label: 'Pull requests open', value: open.length, tone: failingChecks.length ? 'bad' : open.length ? 'blue' : 'neutral',
    hint: !open.length ? 'None open' : failingChecks.length ? `${failingChecks.length} failing checks` : running.length ? `${running.length} running checks` : 'All checks pass',
    detail: open.length ? list(open.map((s) => `#${s.sum.pr!.number} ${spaceLabel(s)}: checks ${s.sum.pr!.checks === 'fail' ? 'failing' : s.sum.pr!.checks === 'pending' ? 'running' : 'pass'}`)) : 'No pull request is open.',
  };

  // Failing tests: main first, then every branch whose latest run failed. A run made before its branch
  // changed is not counted as failing: it is named as not re-run, because nobody knows what it would say now.
  const ran = [
    { label: p.baseBranch, failing: failingOf(p, base), stale: !!base?.tests?.stale },
    ...live.map((s) => ({ label: spaceLabel(s), failing: s.failing, stale: !!s.sum.tests?.stale })),
  ].filter((x) => x.failing.length);
  const fresh = ran.filter((x) => !x.stale);
  const old = ran.filter((x) => x.stale);
  const distinct = new Map<string, string>();
  for (const f of fresh.flatMap((x) => x.failing)) distinct.set(f.id, f.title);
  const where = fresh.map((x) => x.label);
  const oldTests = [...new Map(old.flatMap((x) => x.failing).map((f) => [f.id, f.title])).values()];
  const notRerun = old.length ? `${old.length} not re-run since ${old.length === 1 ? 'it' : 'they'} changed` : '';
  const hasRuns = !!base?.tests || live.some((s) => s.sum.tests);
  const failingWords = distinct.size ? `${list([...distinct.values()])} ${distinct.size === 1 ? 'fails' : 'fail'} on ${list(where)}.` : '';
  const oldWords = old.length ? `${list(old.map((x) => x.label))} ${old.length === 1 ? 'has' : 'have'} changed since ${old.length === 1 ? 'its' : 'their'} last run, where ${list(oldTests)} failed: run ${old.length === 1 ? 'it' : 'them'} again to know.` : '';
  const tests: Tile = {
    id: 'tests', label: 'Failing tests', value: distinct.size, tone: distinct.size ? 'bad' : old.length ? 'warn' : 'neutral',
    hint: old.length ? `${distinct.size ? `${short(where)}, ` : ''}${old.length} not re-run` : distinct.size ? short(where) : hasRuns ? 'All passing' : 'No runs yet',
    detail: distinct.size || old.length ? `${distinct.size} failing${notRerun ? `, ${notRerun}` : ''}. ${[failingWords, oldWords].filter(Boolean).join(' ')}` : hasRuns ? 'Every test passed on its latest run.' : 'No tests have run yet.',
  };

  const drafts = live.filter((s) => (s.plan?.status === 'draft' && s.plan.total > 0) || s.agent?.status === 'plan-review');
  const plans: Tile = {
    id: 'plans', label: 'Plans to approve', value: drafts.length, tone: drafts.length ? 'violet' : 'neutral',
    hint: drafts.length ? short(drafts.map(spaceLabel)) : 'None waiting',
    detail: drafts.length ? list(drafts.map((s) => `${spaceLabel(s)}${s.owner && s.owner.id !== me ? `, by ${firstName(s.owner.name)}` : ''}`)) : 'No change plan is waiting for approval.',
  };

  // The same branches, in the same order, as the news of a merge into base names them (behindBase).
  const behindOrder = behindBase(p, me).map((w) => w.id);
  const behindSpaces = live.filter((s) => s.sum.behind > 0).sort((a, b) => behindOrder.indexOf(a.ws.id) - behindOrder.indexOf(b.ws.id));
  const behind: Tile = {
    id: 'behind', label: `Behind ${p.baseBranch}`, value: behindSpaces.length, tone: behindSpaces.length ? 'warn' : 'neutral',
    hint: behindSpaces.length ? short(behindSpaces.map(spaceLabel)) : 'All up to date',
    detail: behindSpaces.length ? list(behindSpaces.map((s) => `${spaceLabel(s)} is ${s.sum.behind} behind`)) : `Every workspace has what ${p.baseBranch} has.`,
  };
  return [agents, waitingTile, prs, tests, plans, behind];
}

export function buildFacts(p: Project, me: PersonId, waiting: WaitingItem[]): Facts {
  const seen = visibleWorkspaces(p, me).filter((w) => w.kind !== 'base' && w.status !== 'discarded');
  const visible = new Set(seen.map((w) => w.id));
  const all: SpaceFacts[] = [];
  for (const ws of seen) {
    const s = spaceFacts(p, ws, me, waiting, visible);
    if (s) all.push(s);
  }
  const bySpace: Record<WorkspaceId, SpaceFacts> = Object.fromEntries(all.map((s) => [s.ws.id, s]));
  const columns = p.board?.columns ?? [];

  const tickets: TicketFacts[] = Object.values(p.tickets).map((ticket) => {
    const own = all.filter((s) => s.ws.ticket === ticket.key && s.ws.kind === 'ticket');
    const space = own.find((s) => s.live) ?? own.filter((s) => s.place === 'merged').sort((a, b) => b.ws.createdAt - a.ws.createdAt)[0];
    const columnIndex = columns.findIndex((c) => c.id === ticket.column);
    const column = columns[columnIndex];
    // The card knows its branch even when the teammate who started it has not pushed anything.
    const elsewhere = !space && Object.values(p.workspaces).some((w) => w.ticket === ticket.key && w.kind === 'ticket' && isLive(w) && !visible.has(w.id));
    return {
      ticket, column, columnIndex: columnIndex < 0 ? columns.length : columnIndex, done: column?.statusGroup === 'done',
      milestone: p.board?.milestones.find((m) => m.id === ticket.milestone),
      space, ...(elsewhere && ticket.branch ? { hiddenBranch: ticket.branch } : {}),
      waiting: waiting.find((w) => w.ticket === ticket.key),
      people: ticket.assignees.map((id) => p.people.find((x) => x.id === id)).filter((x): x is Person => !!x),
      robodev: !!space?.live && (space.ws.cloud || space.agent?.kind === 'robodev'),
      mine: ticket.assignees.includes(me),
    };
  });
  tickets.sort((a, b) => a.columnIndex - b.columnIndex || PRIORITIES.indexOf(a.ticket.priority) - PRIORITIES.indexOf(b.ticket.priority) || keyNumber(a.ticket.key) - keyNumber(b.ticket.key));

  const spaces = all.filter((s) => s.live);
  return { tickets, byKey: Object.fromEntries(tickets.map((t) => [t.ticket.key, t])), spaces, bySpace, tiles: tiles(p, me, all, waiting) };
}

/** Does a ticket belong to what a tile counts? */
export function inShow(f: TicketFacts, show: Show): boolean {
  const s = f.space?.live ? f.space : undefined;
  switch (show) {
    case 'agents': return s?.agent?.status === 'working';
    case 'waiting': return !!f.waiting;
    case 'prs': return s?.sum.pr?.state === 'open';
    case 'tests': return !!s && s.failing.length > 0;
    case 'plans': return !!s && ((s.plan?.status === 'draft' && s.plan.total > 0) || s.agent?.status === 'plan-review');
    case 'behind': return !!s && s.sum.behind > 0;
  }
}
