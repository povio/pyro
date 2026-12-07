/**
 * What Cmd K lists: the places, things and actions of where you are, built from the store.
 * Nothing here is typed in by hand: modes, workspaces, screens, tests, tables and files come from
 * the project and the current workspace's spec, and an action is listed only when it applies.
 */
import type { ReactNode } from 'react';
import {
  AppWindow, Archive, ArrowDownToLine, CheckCheck, CircleDashed, Clock, Cloud, Database, FileCode, FlaskConical, Folder, GitBranch, GitBranchPlus,
  Hammer, House, LayoutDashboard, ListChecks, Monitor, PenTool, Play, Presentation, Redo2, RefreshCw, RotateCcw, Save, Share2, Sparkles, Table2, Undo2, Zap,
} from 'lucide-react';
import { draftTestsFromCriteria, relatedPlans } from '@/model/actions';
import { lastEdit } from '@/model/git';
import type { Demo, PersonId, Project, ProjectId, TestRun, WorkspaceSummary } from '@/model/types';
import { branchNameFor } from '@/model/workspace';
import { nodeMeta, nodeProps } from '@/sim/app/nodes';
import { nodeLabel, repoFiles } from '@/sim/files';
import { store } from '@/store';
import * as actions from '@/store/actions';
import { toast } from '@/ui';
import type { Tone } from '@/ui';
import { shell, unlock } from '../api';
import type { Selection, SpotlightItem, Where } from '../api';
import * as flows from '../flows';
import type { Here } from '../here';
import { MODE_LABEL, go } from '../router';
import type { Mode, To } from '../router';

export type SectionName = 'Suggestions' | 'Recent' | 'Go to' | 'Workspaces' | 'Tickets' | 'Screens' | 'Tests' | 'Demos' | 'Tables' | 'Files' | 'Actions' | 'Ask';
/** The order sections are listed in while nothing is typed, and the tie-break while something is. */
export const SECTION_ORDER: SectionName[] = ['Suggestions', 'Recent', 'Go to', 'Workspaces', 'Tickets', 'Screens', 'Tests', 'Demos', 'Tables', 'Files', 'Actions', 'Ask'];
/** Listed only while typing: there are too many of them to browse. */
export const SEARCH_ONLY: SectionName[] = ['Screens', 'Tests', 'Demos', 'Tables', 'Files', 'Tickets'];

export interface PromptSpec {
  title: string;
  placeholder: string;
  confirmLabel: string;
  /** A line under the input that follows what is typed. */
  preview?: (text: string) => string;
  run: (text: string) => void;
}

export interface Item {
  id: string;
  section: SectionName;
  title: string;
  /** Muted text at the right: a branch, a path, a count. */
  hint?: string;
  hintMono?: boolean;
  titleMono?: boolean;
  /** One short state word after the hint. */
  badge?: { text: string; tone: Tone };
  icon: ReactNode;
  keywords?: string;
  /** Closes Cmd K, then does this. */
  run?: () => void;
  /** Asks the assistant this, in the panel. */
  ask?: string;
  /** Asks for one line of text in the panel first. */
  prompt?: PromptSpec;
}

const ic = 'size-3.5';
const MODE_ICON: Record<Mode, ReactNode> = {
  overview: <LayoutDashboard className={ic} aria-hidden />,
  build: <Hammer className={ic} aria-hidden />,
  design: <PenTool className={ic} aria-hidden />,
  test: <FlaskConical className={ic} aria-hidden />,
  demo: <Presentation className={ic} aria-hidden />,
  backend: <Database className={ic} aria-hidden />,
};
const MODE_HINT: Record<Mode, string> = {
  overview: 'Every ticket, across all branches',
  build: 'Brief, plan, chat and changes',
  design: 'Canvas, states and tokens',
  test: 'Test plans and runs',
  demo: 'Walkthroughs, played live or as a video',
  backend: 'Schema, data and environments',
};
const DEMO_STATUS: Record<Demo['status'], { text: string; tone: Tone }> = { draft: { text: 'Draft', tone: 'neutral' }, ready: { text: 'Ready', tone: 'blue' }, published: { text: 'Published', tone: 'ok' } };
const plural = (n: number, one: string, many = `${one}s`): string => `${n} ${n === 1 ? one : many}`;

/** Where a project opens: Overview when it has a board, else Design on its base branch. */
export function projectEntry(p: Project): To {
  return p.board ? { project: p.id, mode: 'overview', sub: [], params: {} } : { project: p.id, w: p.baseBranch, mode: 'design', sub: [], params: {} };
}

/** The address conventions Cmd K links with. The modes read these params. */
export const linkTo = {
  screen: (route: string): To => ({ mode: 'design', sub: [], params: { screen: route } }),
  test: (plan: string): To => ({ mode: 'test', sub: [], params: { plan } }),
  run: (run: string): To => ({ mode: 'test', sub: [], params: { run } }),
  demo: (id: string): To => ({ mode: 'demo', sub: [id], params: {} }),
  table: (table: string): To => ({ mode: 'backend', sub: ['database'], params: { table } }),
  // Build shows a file in its Details pane, which opens with `details=files`.
  file: (file: string): To => ({ mode: 'build', sub: [], params: { file, details: 'files' } }),
  chat: (): To => ({ mode: 'build', sub: ['chat'], params: {} }),
};

/** The one-word state of a workspace, for a row or a chip. */
export function workspaceState(p: Project, s: WorkspaceSummary): { text: string; tone: Tone } | undefined {
  if (s.kind === 'base') return { text: 'Read-only', tone: 'neutral' };
  if (s.status === 'parked') return { text: 'Parked', tone: 'neutral' };
  if (s.runs === 'cloud') return { text: 'Cloud', tone: 'blue' };
  if (s.runs === 'preview') return { text: `${p.people.find((x) => x.id === s.owner)?.name.split(' ')[0] ?? 'Teammate'}'s branch`, tone: 'violet' };
  if (s.unsaved > 0) return { text: `${s.unsaved} unsaved`, tone: 'warn' };
  if (s.agent?.status === 'working') return { text: 'Agent working', tone: 'blue' };
  if (s.agent?.status === 'question') return { text: 'Agent asks', tone: 'accent' };
  if (s.pr?.state === 'open') return { text: `#${s.pr.number}`, tone: 'neutral' };
  return undefined;
}

/** Follows a test run started from Cmd K and says how it ended, wherever you are by then. */
function watchRun(projectId: ProjectId, runId: string, label: string): void {
  const id = `spotlight-run-${runId}`;
  const open = { label: 'Open Test', onClick: () => go({ project: projectId, ...linkTo.run(runId) }) };
  const done = (run: TestRun): boolean => {
    if (run.status === 'running') return false;
    const failed = new Set(run.results.filter((r) => r.status === 'fail').map((r) => r.plan)).size;
    const all = new Set(run.results.map((r) => r.plan)).size;
    toast(failed ? `${plural(failed, 'test')} of ${all} failed on ${run.branch}` : `${all === 1 ? 'The test' : `All ${all} tests`} passed on ${run.branch}`, { id, tone: failed ? 'bad' : 'ok', action: open });
    return true;
  };
  const first = store.getState().projects[projectId]?.runs[runId];
  if (!first || done(first)) return;
  toast(label, { id, tone: 'busy', action: open });
  const stop = store.subscribe((s) => {
    const run = s.projects[projectId]?.runs[runId];
    if (!run || done(run)) {
      stop();
      if (!run) toast.dismiss(id);
    }
  });
}

export function runTestsFromHere(where: Where, plans: 'all' | 'related', count: number, branch: string): void {
  const run = actions.runTests(where.projectId, where.wsId, { plans });
  if (!run) return void toast('The tests could not be started here.', { tone: 'warn' });
  watchRun(where.projectId, run, `Running ${plans === 'related' ? plural(count, 'related test') : plural(count, 'test')} on ${branch}`);
}

export interface BuildInput {
  here: Here | undefined;
  projects: Record<ProjectId, Project>;
  order: ProjectId[];
  me: PersonId;
  summaries: WorkspaceSummary[];
  latest: TestRun | undefined;
  selection: Selection | null;
  modeItems: SpotlightItem[];
}

/** Everything Cmd K can list right now, except Recent and Ask. */
export function buildItems({ here, projects, order, me, summaries, latest, selection, modeItems }: BuildInput): Item[] {
  const out: Item[] = [];
  const add = (item: Item) => void out.push(item);

  // ── Go to
  if (here) {
    const modes: Mode[] = ['build', 'design', 'test', 'demo', ...(here.project.backend.linked ? (['backend'] as Mode[]) : []), 'overview'];
    for (const m of modes) add({ id: `go:${m}`, section: 'Go to', title: MODE_LABEL[m], hint: here.mode === m ? 'You are here' : MODE_HINT[m], icon: MODE_ICON[m], keywords: `mode open ${m}${m === 'demo' ? ' tours walkthroughs video' : ''}`, run: () => go({ mode: m }) });
  }
  add({ id: 'go:home', section: 'Go to', title: 'Projects', hint: 'All your projects', icon: <House className={ic} aria-hidden />, keywords: 'home all projects start', run: () => go({ home: true }) });
  for (const id of order) {
    const p = projects[id];
    if (!p || p.id === here?.projectId) continue;
    add({ id: `project:${id}`, section: 'Go to', title: p.name, hint: p.repo, hintMono: true, icon: <Folder className={ic} aria-hidden />, keywords: `project ${p.stack.join(' ')} ${p.group ?? ''}`, run: () => go(projectEntry(p)) });
  }

  if (here) {
    const { project: p, projectId, wsId, ticketKey, ctx } = here;
    const where: Where = { projectId, wsId, ticketKey };
    const ws = ctx.workspace;
    const spec = ctx.spec;
    const sum = summaries.find((s) => s.id === wsId);

    // ── Workspaces: the ones you can see, then the tickets nobody has started
    for (const s of summaries) {
      if (s.status !== 'active' && s.status !== 'parked') continue;
      const parent = s.kind === 'variant' ? p.workspaces[p.workspaces[s.id]?.parent ?? ''] : undefined;
      const title = s.kind === 'base' ? s.branch : s.kind === 'ticket' && s.ticket ? `${s.ticket} ${s.title}` : parent ? `${s.title} (variant of ${parent.ticket ?? parent.title})` : s.title;
      add({
        id: `ws:${s.id}`, section: 'Workspaces', title, hint: s.kind === 'base' ? undefined : s.branch, hintMono: true,
        badge: s.id === wsId && !ticketKeyOnBase(here) ? { text: 'You are here', tone: 'accent' } : workspaceState(p, s),
        icon: s.runs === 'cloud' ? <Cloud className={ic} aria-hidden /> : <GitBranch className={ic} aria-hidden />,
        keywords: `workspace branch switch ${s.branch} ${s.ticket ?? ''} ${(s.ticket ?? '').replace('-', '')} ${p.people.find((x) => x.id === s.owner)?.name ?? ''}`,
        run: () => go({ w: s.id }),
      });
    }
    for (const t of Object.values(p.tickets)) {
      if (summaries.some((s) => s.ticket === t.key && s.kind === 'ticket' && s.status !== 'discarded')) continue;
      const col = p.board?.columns.find((c) => c.id === t.column);
      if (col?.statusGroup === 'done') continue;
      add({
        id: `ws:${t.key.toLowerCase()}`, section: 'Workspaces', title: `${t.key} ${t.title}`, hint: 'No branch yet',
        badge: ticketKey === t.key ? { text: 'You are here', tone: 'accent' } : { text: 'Not started', tone: 'neutral' },
        icon: <CircleDashed className={ic} aria-hidden />, keywords: `ticket not started ${t.key.replace('-', '')} ${col?.title ?? ''} ${t.type}`,
        run: () => go({ w: t.key.toLowerCase() }),
      });
    }

    // ── Screens, tests, demos, tables, files of this workspace
    for (const [path, r] of Object.entries(spec.routes)) add({ id: `screen:${path}`, section: 'Screens', title: r.title, hint: path, hintMono: true, icon: <Monitor className={ic} aria-hidden />, keywords: `screen route page ${r.file}`, run: () => go(linkTo.screen(path)) });
    for (const t of Object.values(spec.tests)) {
      const results = latest?.results.filter((r) => r.plan === t.id) ?? [];
      const badge: Item['badge'] = t.draft ? { text: 'Draft', tone: 'neutral' } : results.some((r) => r.status === 'fail') ? { text: 'Failing', tone: 'bad' } : results.length ? { text: 'Passing', tone: 'ok' } : undefined;
      add({ id: `test:${t.id}`, section: 'Tests', title: t.title, hint: t.id, hintMono: true, badge, icon: <FlaskConical className={ic} aria-hidden />, keywords: `test plan e2e ${t.file}`, run: () => go(linkTo.test(t.id)) });
    }
    for (const d of Object.values(spec.studio.demos)) {
      add({ id: `demo:${d.id}`, section: 'Demos', title: d.name, hint: `${d.folder} · ${plural(d.steps.length, 'step')}`, badge: DEMO_STATUS[d.status], icon: <Presentation className={ic} aria-hidden />, keywords: `demo tour walkthrough video narration ${d.folder} ${d.id}`, run: () => go(linkTo.demo(d.id)) });
    }
    if (p.backend.linked) {
      for (const [name, table] of Object.entries(spec.data.tables)) add({ id: `table:${name}`, section: 'Tables', title: name, titleMono: true, hint: plural(Object.keys(table.columns).length, 'column'), icon: <Table2 className={ic} aria-hidden />, keywords: `table database data schema ${Object.keys(table.columns).join(' ')}`, run: () => go(linkTo.table(name)) });
    }
    for (const file of repoFiles(spec)) {
      const cut = file.lastIndexOf('/');
      add({ id: `file:${file}`, section: 'Files', title: file.slice(cut + 1), titleMono: true, hint: cut > 0 ? file.slice(0, cut) : undefined, hintMono: true, icon: <FileCode className={ic} aria-hidden />, keywords: `file ${file}`, run: () => go(linkTo.file(file)) });
    }

    // ── Actions, each only when it applies
    const act = (id: string, title: string, hint: string | undefined, icon: ReactNode, run: () => void, keywords = ''): void => add({ id: `act:${id}`, section: 'Actions', title, hint, icon, keywords: `action ${keywords}`, run });
    const local = sum?.runs === 'local';
    const active = ws.status === 'active';
    const name = ws.ticket ?? ws.title;
    const ticket = ws.ticket ? p.tickets[ws.ticket] : undefined;
    const mine = ws.owner === me || !!ticket?.assignees.includes(me);
    if (sum && sum.unsaved > 0) act('save', 'Save', plural(sum.unsaved, 'unsaved change'), <Save className={ic} aria-hidden />, () => shell.save(where), 'commit');
    if (sum && ws.kind !== 'base' && local && active) {
      const open = sum.pr?.state === 'open';
      if (!open && (sum.ahead > 0 || sum.unsaved > 0)) act('share', 'Share', `Open a pull request to ${p.baseBranch}`, <Share2 className={ic} aria-hidden />, () => shell.share(where), 'pull request pr push review');
      else if (open && (sum.unpushed > 0 || sum.unsaved > 0)) act('share', 'Share', `Update pull request #${sum.pr!.number}`, <Share2 className={ic} aria-hidden />, () => shell.share(where), 'pull request pr push review');
    }
    if (sum?.pr?.state === 'open' && mine && active) act('sign-off', 'Sign off', `Merge #${sum.pr.number} into ${p.baseBranch}`, <CheckCheck className={ic} aria-hidden />, () => shell.signOff(where), 'merge approve done');
    if (sum && sum.behind > 0 && local && active && ws.kind !== 'base') act('update', `Update from ${p.baseBranch}`, `${sum.behind} behind`, <RefreshCw className={ic} aria-hidden />, () => shell.updateFromMain(where), 'rebase main behind');
    if (sum && sum.incoming > 0) act('pull', 'Pull', `${sum.incoming} incoming`, <ArrowDownToLine className={ic} aria-hidden />, () => shell.pull(where), 'teammate fetch incoming');
    if (!ctx.editable.ok && ctx.editable.offer === 'start-work' && ticketKey) act('start-work', 'Start work on this ticket', ticketKey, <Play className={ic} aria-hidden />, () => shell.startWork(projectId, ticketKey), 'begin branch agent');
    if (!ctx.editable.ok && ctx.editable.offer === 'open-locally') { const editable = ctx.editable; act('open-locally', 'Open locally', ws.branch, <ArrowDownToLine className={ic} aria-hidden />, () => void unlock(where, editable), 'checkout worktree edit'); }
    // Park and Resume are the shell's flows: the same words, and the same refusal (with the store's reason), as from the switcher.
    if (ws.kind !== 'base' && active && local) act('park', 'Park', `Stop ${name}'s running app, keep the branch`, <Archive className={ic} aria-hidden />, () => flows.park(where), 'pause stop free');
    if (ws.status === 'parked') act('resume', 'Resume', `Bring back ${name}'s running app`, <Play className={ic} aria-hidden />, () => void flows.resume(where), 'unpark continue');
    add({
      id: 'act:new-branch', section: 'Actions', title: 'New branch without a ticket', hint: `From ${p.baseBranch}`, icon: <GitBranchPlus className={ic} aria-hidden />, keywords: 'action scratch workspace start new work',
      prompt: {
        title: 'New branch without a ticket', placeholder: 'Name the work, for example Pricing polish', confirmLabel: 'Start the branch',
        preview: (text) => (text.trim() ? `Branch ${branchNameFor({ kind: 'scratch', title: text })}, from ${p.baseBranch}` : `A new branch from ${p.baseBranch}, in its own workspace`),
        run: (text) => {
          const res = actions.startScratch(projectId, text);
          if (!res.ok) return void toast(res.text, { tone: 'warn' });
          go({ w: res.workspace });
          toast(`Started ${store.getState().projects[projectId]?.workspaces[res.workspace]?.branch ?? 'a new branch'}.`, { tone: 'ok' });
        },
      },
    });
    const runnable = Object.values(spec.tests).filter((t) => !t.draft).length;
    if (runnable) act('run-all', 'Run all tests', `${plural(runnable, 'test')} on ${ws.branch}`, <ListChecks className={ic} aria-hidden />, () => runTestsFromHere(where, 'all', runnable, ws.branch), 'e2e check');
    const related = ws.kind === 'base' ? [] : relatedPlans(p, wsId, me);
    if (related.length) act('run-related', 'Run related tests', `${plural(related.length, 'test')} for what this branch changes`, <ListChecks className={ic} aria-hidden />, () => runTestsFromHere(where, 'related', related.length, ws.branch), 'e2e check');
    const drafts = ws.kind === 'ticket' ? draftTestsFromCriteria(p, wsId).length : 0;
    if (drafts) {
      act('draft-tests', 'Draft tests from the criteria', `${plural(drafts, 'criterion', 'criteria')} without a test`, <Sparkles className={ic} aria-hidden />, () => {
        const res = actions.draftTests(projectId, wsId);
        if (!res.ok) return void unlock(where, res.editable);
        toast(`Drafted ${plural(res.added.length, 'test')}. They are unsaved drafts.`, { tone: 'ok', action: { label: 'Open Test', onClick: () => go({ project: projectId, w: wsId, mode: 'test', sub: [], params: {} }) } });
      }, 'acceptance generate write');
    }
    if (local && ws.working.length) act('undo', 'Undo', flows.editWords(lastEdit(ws.working)), <Undo2 className={ic} aria-hidden />, () => flows.undo(where), 'revert last change');
    if (local && ws.redo.length) act('redo', 'Redo', flows.editWords(lastEdit(ws.redo).reverse()), <Redo2 className={ic} aria-hidden />, () => flows.redo(where), 'again');
  }

  // ── What the mode on screen offers
  for (const m of modeItems) add({ id: `mode:${m.id}`, section: m.group, title: m.title, hint: m.hint, icon: m.icon ?? <Zap className={ic} aria-hidden />, keywords: m.keywords, run: m.run });

  add({
    id: 'act:reset-demo', section: 'Actions', title: 'Reset the prototype', hint: 'Back to the prototype as first opened', icon: <RotateCcw className={ic} aria-hidden />, keywords: 'action start over seed',
    run: () => void flows.resetDemo(),
  });
  return out;
}

const ticketKeyOnBase = (here: Here): boolean => !!here.ticketKey && here.ctx.workspace.kind === 'base';

/** Things worth asking where you are. Each is offered only when the assistant can do it here. */
export function suggestionsFor(here: Here | undefined, selection: Selection | null, latest: TestRun | undefined, waiting: number): string[] {
  if (!here) return [];
  const { ctx, mode } = here;
  const spec = ctx.spec;
  const out: string[] = [];
  const node = selection?.node && (spec.nodes[selection.node] || nodeMeta(selection.node).label !== selection.node) ? selection.node : undefined;
  const onPricing = selection?.route === '/pricing' || node?.startsWith('pricing.');
  const dense = !!spec.routes['/pricing'] && !spec.features.denseCards;
  if (node) {
    const meta = nodeMeta(node);
    const props = nodeProps(spec, node);
    const label = (selection?.label ?? nodeLabel(node)).toLowerCase();
    if (meta.kind === 'button' && props.variant !== 'primary') out.push('make this button primary');
    if (meta.kind === 'button' && props.variant === 'primary') out.push('make this button outline');
    if (meta.kind === 'card' && typeof props.padding === 'number') out.push(`${label} padding ${props.padding === 16 ? 12 : 16}`);
    if (meta.kind === 'text' || meta.kind === 'badge') out.push(`hide the ${label}`);
  }
  if (dense && (onPricing || mode === 'design')) out.unshift('try a denser variant');
  if (mode === 'backend') {
    const tables = Object.keys(spec.data.tables);
    const table = tables.includes('invites') ? 'invites' : tables[tables.length - 1];
    if (table) {
      const cols = spec.data.tables[table]!.columns;
      out.push(cols.expires_at ? `add a column note text to ${table}` : `add a column expires_at timestamp to ${table}`);
    }
  }
  if (mode === 'test') {
    if (latest && latest.status === 'fail') out.push('why is the test failing?');
    out.push('run related tests');
    if (ctx.ticket?.brief.criteria.length && ctx.workspace.kind === 'ticket') out.push('draft tests from the criteria');
  }
  if (mode === 'build' && !node) {
    const invite = spec.nodes['team.invite.submit'] ? nodeProps(spec, 'team.invite.submit') : undefined;
    if (invite && invite.variant !== 'primary' && ctx.workspace.kind !== 'base' && spec.features.bulkInvites) out.push('make the invite button primary');
  }
  if (mode === 'overview') {
    if (spec.routes['/pricing']) out.push('which tickets touch pricing?');
  } else out.push('what changed here?');
  if (waiting > 0 || mode === 'overview') out.push('what is waiting for me?');
  return [...new Set(out)].slice(0, 4);
}

export const askIcon = <Sparkles className={`${ic} text-accent-ink`} aria-hidden />;
export const recentIcon = <Clock className={ic} aria-hidden />;
export const screenIcon = <AppWindow className={ic} aria-hidden />;
