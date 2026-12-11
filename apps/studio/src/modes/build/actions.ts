/**
 * The next actions of a workspace, derived from its state: one primary button for the next step,
 * a few plain buttons beside it for what should stay in sight, the rest in the action bar's menu.
 * An action that would be refused is never in the list.
 */
import { ArrowDownToLine, Check, CircleCheckBig, FlaskConical, FolderDown, GitPullRequestArrow, MessageCircleQuestion, Pause, Play, RefreshCw, Rocket, Save, Undo2 } from 'lucide-react';
import { relatedPlans } from '@/model/actions';
import type { Thread, WorkspaceSummary } from '@/model/types';
import { workspaceOfTicket } from '@/model/workspace';
import { shell } from '@/shell/api';
import type { Here } from '@/shell/here';
import * as actions from '@/store/actions';
import { toast } from '@/ui';
import type { IconLike } from '@/ui';
import { openTab, plural, signOffWait } from './lib';
import { approvePlanHere } from './plan/shared';

export interface BuildAction {
  id: string;
  label: string;
  icon?: IconLike;
  /** Asks for a note first. */
  note?: { placeholder: string };
  run: (note?: string) => void;
}

/** The actions of the bar, placed. */
export interface BuildActions {
  /** The one next step: the primary button. */
  primary?: BuildAction;
  /** Plain buttons beside it: what should stay in sight without being the next step. */
  shown: BuildAction[];
  /** The rest, in the menu. */
  more: BuildAction[];
  /** All of them, most useful first. */
  all: BuildAction[];
}

/** Brings the agent's open question into view and puts the focus on its first option. */
export function focusQuestion(): void {
  openTab('chat');
  setTimeout(() => {
    const q = document.querySelector<HTMLElement>('[data-open-question]');
    q?.scrollIntoView({ block: 'center' });
    q?.querySelector<HTMLElement>('button')?.focus();
  }, 60);
}

/** Resume: the worktree and the running app are back, on the same branch at the same commit. */
export function resumeHere(here: Pick<Here, 'projectId' | 'wsId' | 'ctx'>): boolean {
  const ok = actions.resume(here.projectId, here.wsId);
  toast(ok ? 'Resumed.' : 'This workspace cannot be resumed.', ok ? { tone: 'ok', description: `${here.ctx.workspace.branch} is back: its worktree, running app and local database, at the same commit.` } : { tone: 'warn' });
  return ok;
}

/** What may still be the primary button while the agent is mid-turn: what it waits for from you. */
const WHILE_WORKING = ['answer', 'approve-plan', 'start', 'approve', 'sign-off'];

export function buildActions(here: Here, summary: WorkspaceSummary | undefined, thread: Thread | undefined): BuildActions {
  const { projectId, project, wsId, ticketKey, ctx, me } = here;
  const ws = ctx.workspace;
  const out: BuildAction[] = [];
  const add = (a: BuildAction) => void (out.some((x) => x.id === a.id) || out.push(a));
  /** The first action is the next step, unless the agent is mid-turn. */
  const placed = (): BuildActions => {
    const first = out[0];
    const primary = first && (thread?.status !== 'working' || WHILE_WORKING.includes(first.id)) ? first : undefined;
    return { primary, shown: [], more: out.filter((a) => a !== primary), all: out };
  };

  if (ws.kind === 'base') {
    if (ticketKey && !workspaceOfTicket(project, ticketKey)) add({ id: 'start', label: 'Start work', icon: Play, run: () => shell.startWork(projectId, ticketKey) });
    return placed();
  }
  if (!summary || ws.status === 'merged' || ws.status === 'discarded') return placed();

  const runs = summary.runs;
  const waiting = summary.waiting?.kind;
  const prOpen = summary.pr?.state === 'open';
  const openLocally: BuildAction = {
    id: 'open-locally', label: 'Open locally', icon: FolderDown,
    run: () => {
      const r = actions.openLocally(projectId, wsId);
      toast(r.ok ? `Opened ${ws.branch} locally. It has its own running app and database now.` : r.text, { tone: r.ok ? 'ok' : 'warn' });
    },
  };
  const approvePlan: BuildAction = { id: 'approve-plan', label: 'Approve plan', icon: Check, run: () => void approvePlanHere(projectId, wsId) };
  const planChanges: BuildAction = { id: 'plan-changes', label: 'Request changes to the plan', icon: Undo2, note: { placeholder: 'What should change in the plan?' }, run: (note) => void (note && actions.requestPlanChanges(projectId, wsId, note)) };
  const answer: BuildAction = { id: 'answer', label: 'Answer', icon: MessageCircleQuestion, run: focusQuestion };
  const signOff: BuildAction = { id: 'sign-off', label: 'Sign off', icon: CircleCheckBig, run: () => shell.signOff(here) };
  const sendBack: BuildAction = {
    id: 'send-back', label: 'Send back', icon: Undo2, note: { placeholder: 'What needs to change before this can be signed off?' },
    run: (note) => void (note && actions.sendBack(projectId, wsId, note) && toast('Sent back. Nothing was merged.', { tone: 'ok' })),
  };
  const related = relatedPlans(project, wsId, runs === 'local' ? me : null).length;
  const runTests: BuildAction = {
    id: 'tests', label: 'Run related tests', icon: FlaskConical,
    run: () => {
      openTab('chat');
      if (actions.runTests(projectId, wsId, { plans: 'related' })) toast(`Running ${plural(related, 'related test')} on ${ws.branch}.`);
    },
  };
  /**
   * Signing off. While the pull request's checks run or a review is still requested, Sign off is not the
   * next step: it stays in sight as a plain button, and the bar says what it waits for. Tests that have not
   * run on the branch as it is now (after an update from main, a pull, a save) stay in sight too.
   */
  const signOffPhase = (set: BuildActions, stale?: BuildAction): BuildActions => {
    if (set.primary?.id !== 'sign-off') return set;
    const wait = !!signOffWait(project, summary);
    const primary = wait ? (thread?.status === 'working' ? undefined : stale) : signOff;
    const shown = wait ? [signOff] : stale ? [stale] : [];
    return { primary, shown, more: out.filter((a) => a !== primary && !shown.includes(a)), all: out };
  };

  if (runs === 'preview') {
    if (waiting === 'review') {
      add({ id: 'approve', label: 'Approve', icon: Check, run: () => void (actions.reviewPr(projectId, wsId, 'approved') && toast(`Approved pull request #${summary.pr?.number}. The owner signs it off.`, { tone: 'ok' })) });
      add({ id: 'request-changes', label: 'Request changes', icon: Undo2, note: { placeholder: 'What should change?' }, run: (note) => void (note && actions.reviewPr(projectId, wsId, 'changes-requested', note) && toast('Asked for changes.', { tone: 'ok' })) });
    }
    if (waiting === 'approve-plan') {
      add(approvePlan);
      add(planChanges);
    }
    add(openLocally);
    return placed();
  }

  if (runs === 'cloud') {
    if (thread?.status === 'question') add(answer);
    if (thread?.status === 'plan-review') {
      add(approvePlan);
      add(planChanges);
    }
    if (waiting === 'sign-off') {
      add(signOff);
      add(sendBack);
    }
    add(openLocally);
    return signOffPhase(placed());
  }

  // A local workspace of yours.
  if (ws.status === 'parked') {
    add({ id: 'resume', label: 'Resume', icon: Play, run: () => void resumeHere(here) });
    return placed();
  }
  if (thread?.status === 'question') add(answer);
  // A plan waits for you when the agent proposed one, and when a draft on this branch names you as its reviewer.
  if (thread?.status === 'plan-review' || waiting === 'approve-plan') {
    add(approvePlan);
    add(planChanges);
  }
  if (waiting === 'conflict') add({ id: 'update', label: `Update from ${project.baseBranch}`, icon: RefreshCw, run: () => shell.updateFromMain(here) });
  if (summary.incoming > 0) add({ id: 'pull', label: 'Pull', icon: ArrowDownToLine, run: () => shell.pull(here) });
  if (thread?.status === 'stopped' && thread.script.length > 0) add({ id: 'continue', label: 'Continue', icon: Play, run: () => void actions.sendMessage(projectId, wsId, 'Continue') });
  if (summary.unsaved > 0) add({ id: 'save', label: 'Save', icon: Save, run: () => shell.save(here) });
  if (waiting === 'sign-off') {
    add(signOff);
    add(sendBack);
  }
  const tested = summary.tests && !summary.tests.stale;
  const untested = related > 0 && summary.ahead > 0 && !tested;
  if (untested) add(runTests);
  if (!prOpen && summary.ahead > 0 && ws.kind !== 'variant') add({ id: 'share', label: 'Share', icon: GitPullRequestArrow, run: () => shell.share(here) });
  if (related > 0) add(runTests);
  if (prOpen && waiting !== 'sign-off' && summary.unpushed > 0) add({ id: 'share', label: 'Share', icon: Rocket, run: () => shell.share(here) });
  if (summary.behind > 0) add({ id: 'update', label: `Update from ${project.baseBranch}`, icon: RefreshCw, run: () => shell.updateFromMain(here) });
  // Offered with unsaved changes too: the shell then asks whether to save or discard them first.
  add({ id: 'park', label: 'Park', icon: Pause, run: () => shell.park(here) });
  return signOffPhase(placed(), untested ? runTests : undefined);
}
