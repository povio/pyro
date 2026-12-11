/**
 * Test mode's state: what the address names (plan, run, step, tab), resolved against the
 * current workspace. Everything here follows the workspace: its plans, its runs, its head.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { relatedPlans } from '@/model/actions';
import { pathsOverlap } from '@/model/spec';
import type { AppSpec, Change, ChangeInput, Commit, EnvId, PlanResult, Project, ProjectId, TestPlan, TestPlanId, TestRun, Viewport, WorkspaceId } from '@/model/types';
import { unlock, useEdit } from '@/shell/api';
import type { EditOptions } from '@/shell/api';
import { useHere } from '@/shell/here';
import type { Here } from '@/shell/here';
import { currentRoute, setParams } from '@/shell/router';
import { setUi, useUi } from '@/store';
import * as actions from '@/store/actions';
import { toast } from '@/ui';
import { failingOnBase, headOf, outcomeOf, runsOf, specOfRun, staleFor, targetsOf } from './data';
import type { Head, Outcome, StaleFn, Target, WhoChanged } from './data';

export type Tab = 'plans' | 'drafts' | 'runs';
export type Which = TestPlanId[] | 'related' | 'all';
/** An editor of this branch's tests: rename the test in focus, edit one of its steps, add a step after one, delete it, a new test. */
export type Opener = { kind: 'rename' } | { kind: 'edit'; step: string } | { kind: 'add'; after: number } | { kind: 'delete' } | { kind: 'new' };
/** An editor that was asked for, and the test it is for, until the pane that shows it opens it. */
export interface PendingEditor {
  plan?: TestPlanId;
  what: Opener;
}

export interface Model {
  here: Here;
  /** The commit this workspace shows, and its unsaved changes. */
  head: Head;
  /** This workspace's runs, newest first. */
  runs: TestRun[];
  /** The run the address names. Results then come from it alone. */
  lens?: TestRun;
  /** Why a run no longer describes this workspace, if it does not. */
  stale: StaleFn;
  plans: TestPlan[];
  drafts: TestPlan[];
  outcomes: Map<TestPlanId, Outcome>;
  /** Plans failing on the base branch now, for "also failing on main". */
  onBase: Set<TestPlanId>;
  /** Plans touching what this branch changed. Empty on base. */
  related: TestPlanId[];
  tab: Tab;
  plan?: TestPlan;
  outcome: Outcome;
  /** The result in view: the plan's outcome at the chosen size. */
  result?: PlanResult;
  /** The app and the plan as they were when that result was made. */
  ran?: { spec: AppSpec; plan?: TestPlan };
  /** Selected step, 0-based. */
  step: number;
  sizes: Viewport[];
  target: EnvId;
  targets: Target[];
  who: WhoChanged;
  edit: (input: ChangeInput | ChangeInput[], opts?: EditOptions) => Promise<boolean>;
  /**
   * Opens an editor only where its Save can work. On a branch you cannot edit (main, a teammate's or a
   * cloud agent's) the first try offers the way in at once, through the shell's edit gate (start a branch,
   * open locally); the editor then opens there, on the same test. Cancel leaves everything as it was.
   */
  openEditor: (what: Opener) => void;
  /** The editor waiting to open. The pane that shows it opens it and calls `tookEditor`. */
  pending?: PendingEditor;
  tookEditor: () => void;
  setTab: (tab: Tab) => void;
  openPlan: (id: TestPlanId, tab?: Tab) => void;
  openStep: (index: number) => void;
  openRun: (id: string | undefined) => void;
  setSize: (v: Viewport) => void;
  setSizes: (v: Viewport[]) => void;
  setTarget: (id: EnvId) => void;
  run: (which: Which) => void;
}

const NONE: Outcome = { status: 'none', results: [] };
const DEFAULT_SIZES: Viewport[] = ['desktop'];
const ORDER: Viewport[] = ['phone', 'tablet', 'desktop'];

/** The store's `whoChanged`, when it has one. Its answer is read loosely: a commit, its id, or `{ commit, change }`. */
function storeWho(project: Project, projectId: ProjectId, wsId: WorkspaceId): WhoChanged {
  return (path) => {
    const fn = (actions as unknown as Record<string, unknown>).whoChanged;
    if (typeof fn !== 'function') return undefined;
    try {
      const res = fn(projectId, wsId, path) as unknown;
      if (!res) return undefined;
      const bag = (typeof res === 'object' ? res : {}) as Record<string, unknown>;
      const c = bag.commit ?? res;
      const commit = typeof c === 'string' ? project.commits[c] : (c as Commit);
      if (!commit || typeof commit.id !== 'string' || typeof commit.message !== 'string' || !commit.author) return undefined;
      const change = (bag.change as Change | undefined) ?? commit.changes?.find((x) => pathsOverlap(x.path, path));
      return { commit, change, ...(bag.unsaved === true ? { unsaved: true } : {}) };
    } catch {
      return undefined;
    }
  };
}

export function useModel(): Model {
  const here = useHere();
  const { projectId, project, wsId, ctx, me, route } = here;
  const edit = useEdit();
  const ws = ctx.workspace;
  const spec = ctx.spec;
  const params = route.params;

  const head = useMemo(() => headOf(project, ws, me), [project, ws, me]);
  const runs = useMemo(() => runsOf(project, wsId), [project.runs, wsId]);
  const lens = params.run ? runs.find((r) => r.id === params.run) : undefined;

  const all = useMemo(() => Object.values(spec.tests), [spec.tests]);
  const plans = useMemo(() => all.filter((p) => !p.draft), [all]);
  const drafts = useMemo(() => all.filter((p) => p.draft), [all]);
  // A run remembers the commit and the unsaved changes it ran on: it is stale when the workspace shows anything else.
  const stale = useMemo(() => staleFor(head), [head]);
  const outcomes = useMemo(() => new Map(all.map((p) => [p.id, outcomeOf(runs, p.id, stale, lens)])), [all, runs, stale, lens]);
  const onBase = useMemo(() => failingOnBase(project, me), [project.runs, project.branches, project.workspaces, me]);
  const related = useMemo(() => (ws.kind === 'base' ? [] : relatedPlans(project, wsId, me)), [project, wsId, me, ws.kind]);

  // The plan in focus stays in focus across a workspace switch when that branch has it too.
  const remembered = useRef<TestPlanId | undefined>(undefined);
  const askedTab: Tab | undefined = params.tab === 'plans' || params.tab === 'drafts' || params.tab === 'runs' ? params.tab : undefined;
  const firstFailing = plans.find((p) => outcomes.get(p.id)?.status === 'fail');
  let planId = params.plan && spec.tests[params.plan] ? params.plan : remembered.current && spec.tests[remembered.current] ? remembered.current : undefined;
  if (!planId) planId = (askedTab === 'drafts' ? drafts[0]?.id : undefined) ?? firstFailing?.id ?? plans[0]?.id ?? drafts[0]?.id;
  const plan = planId ? spec.tests[planId] : undefined;
  const tab: Tab = askedTab ?? (plan?.draft ? 'drafts' : 'plans');
  useEffect(() => {
    remembered.current = plan?.id;
  }, [plan?.id]);

  const outcome = (plan && outcomes.get(plan.id)) || NONE;
  const [size, setSize] = useState<Viewport | undefined>(undefined);
  const result = outcome.results.find((r) => r.viewport === size) ?? outcome.result;
  const ranRun = outcome.run;
  const ran = useMemo(() => {
    if (!ranRun || !plan) return undefined;
    const s = specOfRun(project, ranRun, ctx, head, stale(ranRun));
    return { spec: s, plan: s.tests[plan.id] };
  }, [project, ranRun, plan?.id, ctx, head, stale]);

  const count = Math.max(plan?.steps.length ?? 0, result?.steps.length ?? 0);
  const asked = Number.parseInt(params.step ?? '', 10);
  const step = Math.min(Math.max(Number.isFinite(asked) ? asked - 1 : (result?.failedAt ?? 0), 0), Math.max(0, count - 1));

  const savedSizes = useUi<Viewport[]>('test.sizes', DEFAULT_SIZES);
  const sizes = savedSizes.length ? savedSizes : DEFAULT_SIZES;
  const { options: targets, preferred } = useMemo(() => targetsOf(project, ws, me), [project.envs, project.prs, ws, me]);
  const targetKey = `test.target.${projectId}.${wsId}`;
  const savedTarget = useUi<string>(targetKey, '');
  const target = targets.some((t) => t.id === savedTarget) ? savedTarget : preferred;

  const who = useMemo(() => storeWho(project, projectId, wsId), [project, projectId, wsId]);

  const firstId = (firstFailing ?? plans[0])?.id;
  const firstDraft = drafts[0]?.id;
  const isDraft = !!plan?.draft;
  const setTab = useCallback((next: Tab) => {
    if (next === 'drafts' && firstDraft && !isDraft) setParams({ tab: next, plan: firstDraft, step: undefined });
    else if (next === 'plans' && isDraft && firstId) setParams({ tab: next, plan: firstId, step: undefined });
    else setParams({ tab: next });
  }, [firstDraft, firstId, isDraft]);
  const openPlan = useCallback((id: TestPlanId, next?: Tab) => setParams({ plan: id, step: undefined, ...(next ? { tab: next } : {}) }), []);
  const openStep = useCallback((index: number) => setParams({ step: String(index + 1) }), []);
  const openRun = useCallback((id: string | undefined) => setParams({ run: id, step: undefined }), []);
  const setSizes = useCallback((v: Viewport[]) => setUi('test.sizes', ORDER.filter((x) => v.includes(x))), []);
  const setTarget = useCallback((id: EnvId) => setUi(targetKey, id), [targetKey]);
  const run = useCallback((which: Which) => {
    const id = actions.runTests(projectId, wsId, { plans: which, viewports: sizes, target });
    if (!id) return void toast('The tests could not be started here.', { tone: 'warn' });
    // A new run is the latest one: stop looking at an older run.
    if (currentRoute().params.run) setParams({ run: undefined, step: undefined });
    else if (currentRoute().params.step) setParams({ step: undefined });
  }, [projectId, wsId, sizes, target]);

  // The pending editor lives here, in the mode, so it survives the switch to a branch started for it
  // (the plan pane is drawn anew there; the test in focus stays in focus, see `remembered`).
  const [pending, setPending] = useState<PendingEditor | undefined>(undefined);
  const editable = ctx.editable;
  const ticketKey = here.ticketKey;
  const focus = plan?.id;
  const focusTitle = plan?.title;
  const openEditor = useCallback((what: Opener) => {
    const want: PendingEditor = { plan: what.kind === 'new' ? undefined : focus, what };
    if (editable.ok) return setPending(want);
    // The label names a branch started for it, as the edit itself would ("Edit the test …").
    const label = what.kind === 'new' ? 'New test' : what.kind === 'delete' ? `Delete the test "${focusTitle}"` : `Edit the test "${focusTitle}"`;
    void unlock({ projectId, wsId, ticketKey }, editable, [], { label }).then((ok) => {
      if (ok) setPending(want);
    });
  }, [editable, projectId, wsId, ticketKey, focus, focusTitle]);
  const tookEditor = useCallback(() => setPending(undefined), []);

  return { here, head, runs, lens, stale, plans, drafts, outcomes, onBase, related, tab, plan, outcome, result, ran, step, sizes, target, targets, who, edit, openEditor, pending, tookEditor, setTab, openPlan, openStep, openRun, setSize, setSizes, setTarget, run };
}
