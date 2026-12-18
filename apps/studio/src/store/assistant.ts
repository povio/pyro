/**
 * The demo assistant behind the Cmd K spotlight and the chat composer.
 * It understands a short list of requests and answers questions from the model.
 * For anything else it says plainly what it can do.
 *
 * One understanding, two ways of doing (model.md, "Two kinds of AI help"):
 * - `ask` is the assistant (Cmd K): it edits the way you do. Its changes are unsaved in the
 *   workspace, by the agent: you look, then Save.
 * - the chat in Build (`sendMessage` in store/actions.ts) is an agent working on the ticket: the
 *   same edits become an agent turn that ends in a commit (`chatTurn`).
 * Both go through `understand`, and neither changes a workspace that cannot be edited.
 */
import { buildChanges, draftMessage, draftTestsFromCriteria, relatedPlans, routesTouched } from '@/model/actions';
import { branchOf, specAt, workspaceChanges } from '@/model/git';
import { drift, itemStatus, planOf } from '@/model/plan';
import { getAt } from '@/model/spec';
import { AGENTS } from '@/model/types';
import type { AgentKind, Author, Change, ChangeInput, ChangePlan, ColumnSpec, ColumnType, Editable, Json, NodeId, Project, ProjectId, RawLine, RoutePath, RunId, ScriptTurn, TicketKey, Time, Workspace, WorkspaceId } from '@/model/types';
import { baseWorkspace, isLive, mainThread, workspaceOfTicket } from '@/model/workspace';
import { nodeMeta } from '@/sim/app/nodes';
import { fileDiffs } from '@/sim/files';
import { scriptedPlan } from '@/sim/world/acme';
import { CONTRACT_NODES } from '@/sim/world/base';
import { criteriaPlan } from '@/sim/world/play';
import { change, loadSampleData, runTests, startVariant, startWork } from './actions';
import { contextFor, latestRun, store, waitingFor } from './index';

type Mode = 'build' | 'design' | 'test' | 'demo' | 'backend' | 'overview';
export interface AskResult {
  answer: string;
  /** What was done, one plain sentence each. */
  did?: string[];
  /** How many changes were made: unsaved ones from Cmd K, committed ones from the chat. */
  changes?: number;
  /** Where to take the user. Without `mode` the current mode is kept; `ticket` without `workspace` is a ticket whose work has not started. */
  goto?: { workspace?: WorkspaceId; ticket?: TicketKey; mode?: Mode; route?: RoutePath; run?: RunId; /** A variant to bring into view on the canvas. */ variant?: WorkspaceId };
  /** Set when the workspace cannot be edited: what to offer instead. */
  editable?: Editable;
  /** With `editable`: the edits that were asked for, to carry into a new branch (startScratch). */
  carry?: ChangeInput[];
}
type Goto = NonNullable<AskResult['goto']>;

/** What a request means, before anything is done about it. */
export type Understood =
  /** A question answered from the model, or a plain "I cannot tell what you mean". */
  | { kind: 'answer'; result: AskResult }
  /** Edits to the app. Cmd K makes them unsaved changes; the chat makes them an agent turn with a commit. */
  | { kind: 'edit'; inputs: ChangeInput[]; said?: string; more?: string; goto?: Goto; none?: string; /** The commit message (and the work's title) when the chat makes it a turn. Written from the changes when left out. */ message?: string }
  /** Something done through the store's actions that is not an edit: tests, a variant, starting work, sample data. */
  | { kind: 'act'; run: () => AskResult };

export const KNOWS = [
  'change an element: "make the invite button primary", "pro card padding 16", "rename the Pro button to Get Pro", "hide the badge"',
  'change the theme: "primary colour #7c3aed", "a violet primary colour", "radius 8"',
  'try any of those next to your work: "try a variant where the Pro button says Get Pro", "try a variant with a violet primary colour", "try a denser variant"',
  'change the data: "add a column expires_at timestamp to invites", "add a table notes with title text, body text"',
  '"run the tests", "run related tests", "draft tests from the criteria"',
  'take you somewhere: "open ACME-151", "switch to main", "show the data model", "open the tests", "start work on ACME-166"',
  '"load sample data" into this workspace\'s preview',
  'answer "what changed here?", "why is the test failing?", "which tickets touch pricing?", "what is waiting for me?"',
  'work from the change plan: "build the planned item …", "remove what was built beyond the plan: …", "draft the change plan for ACME-166"',
];

const SYNONYMS: Record<string, string[]> = { cta: ['button'], submit: ['button'], pay: ['button'], title: ['heading', 'headline'], subtitle: ['subheading'], grid: ['cards', 'grid'] };
const STOP = new Set(['the', 'a', 'an', 'to', 'of', 'on', 'in', 'make', 'set', 'change', 'rename', 'hide', 'show', 'please', 'and', 'its', 'it', 'page', 'screen']);
const words = (text: string): string[] => text.toLowerCase().replace(/[^a-z0-9#_.\s-]/g, ' ').split(/\s+/).filter((w) => w && !STOP.has(w));

/**
 * The element a phrase names, by how many parts of its id the words hit. undefined when nothing fits, or
 * when several fit equally well and nothing tells them apart.
 * What the text names always wins: "the Pro button" is the Pro button whichever screen is selected.
 * `route` (the selected screen) only settles a tie between elements the words fit equally, so "the title"
 * is the selected screen's title. After that, the elements the stories name (the contract nodes) win.
 */
export function findNode(nodes: Record<NodeId, unknown>, phrase: string, route?: RoutePath): NodeId | undefined {
  const w = new Set(words(phrase));
  const hit = (seg: string) => w.has(seg) || (SYNONYMS[seg] ?? []).some((s) => w.has(s));
  let best: NodeId[] = [];
  let bestScore = 0;
  for (const id of Object.keys(nodes)) {
    const segs = id.split('.');
    const matched = segs.filter(hit).length;
    if (!matched || !hit(segs[segs.length - 1]!)) continue;
    const score = matched + 1 - 0.5 * (segs.length - matched);
    if (score > bestScore) {
      best = [id];
      bestScore = score;
    } else if (score === bestScore) best.push(id);
  }
  if (best.length <= 1) return best[0];
  if (route) {
    const onScreen = best.filter((id) => nodeMeta(id).route === route);
    if (onScreen.length === 1) return onScreen[0];
    if (onScreen.length) best = onScreen;
  }
  const named = best.filter((id) => id in CONTRACT_NODES);
  return named.length === 1 ? named[0] : undefined;
}

/** The colour names the assistant knows, as the values the demo uses for them. Anything else is given as a hex value. */
export const COLOR_NAMES: Record<string, string> = { violet: '#7c3aed', green: '#14803d', orange: '#e8590c', red: '#d8432f', black: '#16181d', blue: '#2f6bff' };
const COLOR_NAME = new RegExp(`\\b(${Object.keys(COLOR_NAMES).join('|')})\\b`);
/** The colour a request names: a hex value as written, or one of the names. */
const colorIn = (text: string): string | undefined => /#[0-9a-f]{3,8}\b/i.exec(text)?.[0].toLowerCase() ?? COLOR_NAMES[COLOR_NAME.exec(text.toLowerCase())?.[1] ?? ''];

const TOKEN_WORDS: [RegExp, string, 'color' | 'px'][] = [
  [/primary colou?r|brand colou?r|colou?r primary/, '--color-primary', 'color'],
  [/background( colou?r)?/, '--color-background', 'color'],
  [/border colou?r/, '--color-border', 'color'],
  [/text colou?r/, '--color-foreground', 'color'],
  // "a violet primary", "make the brand green": the primary colour, when a colour is named with it.
  [/\b(primary|brand|accent)\b/, '--color-primary', 'color'],
  [/small radius|radius small/, '--radius-sm', 'px'],
  [/large radius|radius large/, '--radius-lg', 'px'],
  [/radius/, '--radius-md', 'px'],
  [/(base )?(font|text) size/, '--text-base', 'px'],
  [/spacing/, '--spacing', 'px'],
  [/control height/, '--size-control', 'px'],
];
const COLUMN_TYPES: ColumnType[] = ['uuid', 'text', 'integer', 'numeric', 'boolean', 'timestamp', 'json'];
const DENSE: ChangeInput[] = [
  { path: ['features', 'denseCards'], value: true },
  { path: ['nodes', 'pricing.card.starter', 'padding'], value: 16 },
  { path: ['nodes', 'pricing.card.pro', 'padding'], value: 16 },
  { path: ['nodes', 'pricing.card.team', 'padding'], value: 16 },
  { path: ['nodes', 'pricing.grid', 'gap'], value: 16 },
];

/** A short name for a variant from what was asked for: "the Pro button says Get Pro" → "Pro button says Get Pro". */
export function variantTitle(wish: string): string {
  const clean = wish.trim().replace(/[.!?]+$/, '').replace(/^(?:the|a|an)\s+/i, '').replace(/["“”]/g, '');
  const short = clean.length > 44 ? clean.slice(0, 44).replace(/\s+\S*$/, '') : clean;
  return short ? short.charAt(0).toUpperCase() + short.slice(1) : 'Variant';
}

const OFFER: Record<string, string> = {
  'start-branch': 'main is read-only. Start a branch for this change and it comes along.',
  'start-work': 'Work on this ticket has not started. Start work first and I will make the change there.',
  'open-locally': 'This branch is not checked out on your machine. Open it locally to edit it.',
  resume: 'This workspace is parked. Resume it to edit.',
  none: 'This workspace is closed and cannot be edited.',
};
const offerText = (e: Editable): string => (e.ok ? '' : (OFFER[e.offer] ?? OFFER.none!));

/** For the chat: why the agent cannot change this workspace, and which button gets you somewhere it can. */
export function whyNotEditable(p: Project, e: Editable): string {
  if (e.ok) return '';
  switch (e.reason) {
    case 'base': return `${p.baseBranch} is read-only, so I cannot commit here and nothing was changed. Press "Start a branch": the change is carried over to a new workspace.`;
    case 'not-started': return 'Work on this ticket has not started, so there is no branch to commit on and nothing was changed. Press "Start work", then ask me again.';
    case 'preview': return 'This is a teammate\'s branch as GitHub has it, so nothing was changed. Press "Open locally" to get your own copy of it, then ask me again.';
    case 'cloud': return 'This branch belongs to the cloud agent and is not checked out on your machine, so nothing was changed. Press "Open locally" to get your own copy of it, then ask me again.';
    case 'parked': return 'This workspace is parked, so nothing was changed. Press "Resume", then ask me again.';
    default: return `This work is ${e.reason}, so nothing can change here. Start a new branch from ${p.baseBranch} for it.`;
  }
}

const MODE_WORDS: [RegExp, Mode, string][] = [
  [/\b(data model|schema|database|tables?|backend|migrations?|environments?|logs)\b/, 'backend', 'the data model'],
  [/\b(tests?|test plans?|test runs?)\b/, 'test', 'the tests'],
  [/\b(demos?|tours?|walkthroughs?)\b/, 'demo', 'the demos'],
  [/\b(design|canvas|tokens|variants?)\b/, 'design', 'the canvas'],
  [/\b(overview|board)\b/, 'overview', 'the overview'],
  [/\b(build|chat|plan|brief|changes)\b/, 'build', 'Build'],
];
const TICKET_KEY = /\b([a-z][a-z0-9]{1,9}-\d+)\b/i;
const ticketOf = (p: Project, phrase: string): TicketKey | undefined => {
  const key = TICKET_KEY.exec(phrase)?.[1]?.toUpperCase();
  return key && p.tickets[key] ? key : undefined;
};
const agentIn = (low: string): AgentKind | undefined => (/\b(robodev|cloud)\b/.test(low) ? 'robodev' : /\bclaude\b/.test(low) ? 'claude-code' : /\bcodex\b/.test(low) ? 'codex' : undefined);

/** Works out what a request means in a workspace. Nothing is changed here. */
export function understand(projectId: ProjectId, wsId: WorkspaceId, text: string, selection: { node?: NodeId; route?: RoutePath } = {}): Understood {
  const s = store.getState();
  const p = s.projects[projectId];
  const say = (answer: string, more: Partial<AskResult> = {}): Understood => ({ kind: 'answer', result: { answer, ...more } });
  if (!p) return say('This project is not open.');
  const ctx = contextFor(p, s.me, wsId);
  const ws = ctx.workspace;
  const q = text.trim().replace(/[.!]+$/, '');
  const low = q.toLowerCase();
  const thread = mainThread(p, ws, s.me);
  const who = AGENTS[thread?.agent ?? 'claude-code'].label;
  const nodes = ctx.spec.nodes;

  // ── the change plan: what Build's Plan and Compare tabs ask for, in exactly these shapes
  const quoted = (title: string): string => `"${title.toLowerCase()}"`;
  if (/^build the planned item\b/i.test(q)) {
    const plan = planOf(ctx.spec, ws.ticket ?? ctx.ticket?.key);
    if (!plan) return say('There is no change plan on this branch, so there is no planned item to build.');
    const asked = /^build the planned item\s*["“]?(.*?)["”]?$/i.exec(q)?.[1]?.trim() ?? '';
    const item = plan.items.find((i) => asked.toLowerCase() === i.title.toLowerCase()) ?? plan.items.filter((i) => low.includes(quoted(i.title))).sort((a, b) => b.title.length - a.title.length)[0];
    if (!item) return say(`The change plan has no such item.${plan.items.length ? ` Its items:\n${plan.items.map((i) => `- ${i.title}`).join('\n')}` : ' It has no items yet.'}`);
    if (!item.effects.length) return say(`Nothing was built. This is a free-text item (${item.title}): the plan says what to do, not what changes in the app, so I have nothing to build from. Give it a table, an endpoint, a screen or a test in the Plan tab, or build it by hand and tick it done.`);
    if (itemStatus(item, ctx.spec) === 'built') return say(`Already built on this branch, so nothing changed: ${item.title}.`);
    return { kind: 'edit', inputs: item.effects.map((e) => ({ path: e.path, value: e.value })), said: `Built the planned item: ${item.title}.`, message: `Build: ${item.title}`, goto: { workspace: ws.id, mode: 'build' } };
  }
  if (/^remove what was built beyond the plan\b/i.test(q)) {
    const plan = planOf(ctx.spec, ws.ticket ?? ctx.ticket?.key);
    const extra = plan ? drift(plan, ctx.spec, workspaceChanges(p, ws)).extra : [];
    // Build names a change by its title without "Turn on: ".
    const nameOf = (c: Change): string => c.title.replace(/^Turn on: /, '');
    const hits = extra.filter((c) => low.includes(quoted(nameOf(c))));
    if (!hits.length) return say(extra.length ? `Nothing built beyond the plan is called that. Beyond the plan right now:\n${extra.map((c) => `- ${nameOf(c)}`).join('\n')}` : 'Nothing on this branch goes beyond the change plan, so there is nothing to remove.');
    const names = hits.map(nameOf).join('; ');
    const one = hits.length === 1;
    // Back to main's values: what base has at the point this branch last met it.
    return { kind: 'edit', inputs: hits.map((c) => ({ path: c.path, value: getAt(ctx.now, c.path) })), said: `Removed what was built beyond the plan: ${names}. ${one ? 'It is' : 'They are'} back to how ${p.baseBranch} has ${one ? 'it' : 'them'}.`, message: `Remove ${nameOf(hits[0]!)}${one ? '' : ` and ${hits.length - 1} more`} (not in the plan)`, goto: { workspace: ws.id, mode: 'build' } };
  }
  const draftPlan = /^draft the change plan for ([a-z][a-z0-9]{1,9}-\d+)\b/i.exec(q);
  if (draftPlan) {
    const key = draftPlan[1]!.toUpperCase();
    const ticket = p.tickets[key];
    if (!ticket) return say(`There is no ticket ${key}.`);
    if (ws.kind !== 'base' && ws.ticket !== key) return say(`This is the workspace of ${ws.ticket ?? ws.title}. A change plan is a file on its ticket's branch: open ${key} and ask there.`);
    const existing = planOf(ctx.spec, key);
    if (existing?.items.length) return say(`${key} already has a change plan on this branch, with ${existing.items.length} ${existing.items.length === 1 ? 'item' : 'items'} (${existing.status === 'approved' ? 'approved' : 'a draft'}). Change it in the Plan tab.`);
    const scripted = scriptedPlan(p, key);
    const made = scripted ?? criteriaPlan(ticket);
    const reviewers = existing?.reviewers ?? made.reviewers;
    const plan: ChangePlan = { ticket: key, status: 'draft', items: made.items, ...(reviewers?.length ? { reviewers } : {}) };
    const n = plan.items.length;
    const layers = [...new Set(plan.items.map((i) => i.layer))].join(', ');
    const said = scripted
      ? `Drafted the change plan for ${key} from the plan this demo has scripted for the ticket: ${n} ${n === 1 ? 'item' : 'items'} (${layers}). It is a draft: read it in the Plan tab, change what you like, then approve it.`
      : ticket.brief.criteria.length
        ? `Drafted the change plan for ${key} with one item per acceptance criterion (${n}). I am a demo agent and this ticket has no scripted plan, so these are free-text items: they say what to do, not which tables, endpoints or screens change. Fill those in in the Plan tab.`
        : `Drafted the change plan for ${key} with one item, from the ticket's summary: it has no acceptance criteria. I am a demo agent and this ticket has no scripted plan, so it is a free-text item. Fill in what changes in the Plan tab.`;
    return { kind: 'edit', inputs: [{ path: ['studio', 'plans', key], value: plan as unknown as Json, title: `Draft the change plan for ${key}` }], said, message: `Plan: ${ticket.title.charAt(0).toLowerCase()}${ticket.title.slice(1)}`, goto: { workspace: ws.id, ticket: key, mode: 'build' } };
  }

  // ── questions, answered from the model
  if (/waiting (for|on) me|what is waiting|what's waiting|needs me/.test(low)) {
    const list = waitingFor(p, s.me);
    if (!list.length) return say('Nothing is waiting for you.');
    return say(`${list.length} ${list.length === 1 ? 'thing is' : 'things are'} waiting for you:\n${list.map((w) => `- ${w.ticket ?? w.workspace}: ${w.waiting.text}`).join('\n')}`, { goto: { workspace: list[0]!.workspace, ticket: list[0]!.ticket } });
  }
  if (/what (has )?changed|what did (you|i|we) change|what is different/.test(low)) {
    if (ws.kind === 'base') return say(`This is ${p.baseBranch} itself. Its last commit is "${p.commits[p.branches[p.baseBranch]!.head]?.message}".`);
    const changes = workspaceChanges(p, ws);
    if (!changes.length) return say(`Nothing yet: ${ws.title} is the same as ${p.baseBranch}.`);
    const unsaved = ws.working.length;
    return say(`${changes.length} ${changes.length === 1 ? 'change' : 'changes'} against ${p.baseBranch}${unsaved ? `, ${unsaved} of them unsaved` : ''}:\n${changes.map((c) => `- ${c.title}`).join('\n')}`, { goto: { workspace: ws.id, mode: 'build' } });
  }
  if (/why.*(test|e2e).*fail|failing test|why.*red/.test(low)) {
    const run = latestRun(p, ws.id);
    if (!run) return say('No tests have run on this branch yet. Say "run the tests".');
    if (run.status === 'running') return say('The tests are still running.');
    const failed = run.results.filter((r) => r.status === 'fail');
    if (!failed.length) return say(`Nothing is failing: the last run on ${run.branch} passed.`);
    const lines = failed.map((r) => {
      const plan = ctx.spec.tests[r.plan];
      const i = r.failedAt ?? r.steps.findIndex((x) => x.status === 'fail');
      const st = r.steps[i];
      return `- "${plan?.title ?? r.plan}" fails at step ${i + 1}${plan?.steps[i] ? ` (${plan.steps[i]!.text})` : ''}${st?.message ? `: ${st.message}` : ''}${st?.found ? ` The screen has "${st.found}".` : ''}`;
    });
    return say(`${failed.length} ${failed.length === 1 ? 'test fails' : 'tests fail'} on ${run.branch}:\n${lines.join('\n')}`, { goto: { workspace: ws.id, mode: 'test', run: run.id } });
  }
  const touch = /which tickets? (touch|touches|change|changes|affect|affects) (.+)/.exec(low);
  if (touch) {
    const term = touch[2]!.replace(/^(the )/, '').replace(/\?$/, '').trim();
    const hits: string[] = [];
    for (const w of Object.values(p.workspaces)) {
      if (!isLive(w) || w.kind === 'base') continue;
      const cs = workspaceChanges(p, w).filter((c) => c.layer !== 'plan' && (c.title.toLowerCase().includes(term) || c.path.join('/').toLowerCase().includes(term) || c.files.some((f) => f.file.toLowerCase().includes(term))));
      if (cs.length) hits.push(`- ${w.ticket ?? w.title} (${w.branch}): ${cs.slice(0, 3).map((c) => c.title).join('; ')}${cs.length > 3 ? `, and ${cs.length - 3} more` : ''}`);
    }
    for (const t of Object.values(p.tickets)) if (!hits.some((h) => h.includes(t.key)) && `${t.title} ${t.summary}`.toLowerCase().includes(term)) hits.push(`- ${t.key}: ${t.title} (not started or no changes yet)`);
    return say(hits.length ? `${hits.length} ${hits.length === 1 ? 'ticket touches' : 'tickets touch'} ${term}:\n${hits.join('\n')}` : `No ticket touches ${term}.`);
  }

  // ── starting work on a ticket
  const start = /^(?:start|begin) (?:work(?:ing)? )?on (.+)$/.exec(low) ?? /^(plan) (.+?)(?: first)?$/.exec(low);
  const startKey = start ? TICKET_KEY.exec(start[start.length - 1]!)?.[1]?.toUpperCase() : undefined;
  if (start && startKey) {
    const ticket = p.tickets[startKey];
    if (!ticket) return say(`There is no ticket ${startKey}.`);
    const existing = workspaceOfTicket(p, startKey);
    if (existing) return say(`Work on ${startKey} has already started, on ${existing.branch}. Opening it.`, { goto: { workspace: existing.id, ticket: startKey, mode: 'build' } });
    const planOnly = start[1] === 'plan' || /\bplan (first|only)\b/.test(low);
    const agent = planOnly ? undefined : agentIn(low);
    return {
      kind: 'act',
      run: () => {
        const res = startWork(projectId, startKey, { agent: agent ?? null, planOnly });
        if (!res.ok) return { answer: res.text };
        const branch = store.getState().projects[projectId]?.workspaces[res.workspace]?.branch ?? res.workspace;
        const how = planOnly ? 'Its plan is an empty draft to fill in, and the card is in Planning.' : agent ? `${AGENTS[agent].label} is on it.` : 'You are doing it yourself: say who else should, or start editing.';
        return { answer: `Started work on ${startKey} "${ticket.title}" on ${branch}. ${how}`, did: [`Started work on ${startKey}`], goto: { workspace: res.workspace, ticket: startKey, mode: 'build' } };
      },
    };
  }

  // ── sample data for the preview
  if (/\b(load|add|seed)\b.*\bsample data\b|\bseed the (preview|database)\b/.test(low)) {
    const pr = ws.pr !== undefined ? p.prs[ws.pr] : undefined;
    const envId = pr?.preview && p.envs[pr.preview] ? pr.preview : undefined;
    if (!envId) return say(ws.kind === 'base' ? `${p.baseBranch} has no preview: staging and production have their own data.` : `${ws.ticket ?? ws.title} has no preview yet. A preview comes with the pull request: Share first.${p.envs[`local:${ws.id}`] ? ' Its local database already has the sample data.' : ''}`);
    const name = p.envs[envId]!.name;
    return {
      kind: 'act',
      run: () => {
        const res = loadSampleData(projectId, envId);
        if (!res.ok) return { answer: res.text };
        return res.added
          ? { answer: `Loaded the sample data into ${name}: ${res.added} rows (plans, teams, subscriptions, invoices). Its screens show real-looking data now.`, did: [`Loaded sample data into ${name}`], goto: { workspace: ws.id, mode: 'backend' } }
          : { answer: `${name} already has the sample data.`, goto: { workspace: ws.id, mode: 'backend' } };
      },
    };
  }

  // ── a variant: any edit understood below, tried in a child workspace next to this one instead of in it
  const VARIANT_HELP = 'Say it like "try a variant where the Pro button says Get Pro", "try a variant with a violet primary colour" or "try a denser variant".';
  const variantOf = (phrase: string): Understood => {
    const wish = phrase.trim().replace(/^(?:that |which )/i, '');
    // "a violet variant" is a variant with that primary colour.
    const it = wish ? understand(projectId, wsId, COLOR_NAMES[wish.toLowerCase()] ? `primary colour ${wish}` : wish, selection) : undefined;
    if (!it || it.kind !== 'edit' || !it.inputs.length) return say(`I could not tell what the variant should change${wish ? ` from "${wish}"` : ''}. ${VARIANT_HELP}`);
    const inputs = it.inputs;
    const name = inputs === DENSE ? 'Dense cards' : variantTitle(wish);
    // The assistant made these changes, unsaved, as you would: the variant reads "You, with the assistant".
    const agent: AgentKind = 'claude-code';
    const by: Author = { kind: 'agent', agent };
    return {
      kind: 'act',
      run: () => {
        const res = startVariant(projectId, ws.id, name, inputs, by);
        if (!res.ok) return 'editable' in res ? { answer: offerText(res.editable), editable: res.editable, carry: inputs } : { answer: res.text };
        const now = store.getState().projects[projectId]!;
        const made = now.workspaces[res.workspace]!.working;
        const route = routesTouched(contextFor(now, s.me, res.workspace).spec, made)[0];
        const what = made.length ? `${made.length} unsaved ${made.length === 1 ? 'change' : 'changes'}: ${made.slice(0, 3).map((c) => c.title).join('; ')}${made.length > 3 ? `, and ${made.length - 3} more` : ''}` : 'nothing changed in it yet, because it is already like that here';
        // A variant lives on the parent's canvas, beside the screen it changes: go there, not into the variant.
        return { answer: `Made the variant "${name}" beside ${route ? 'that screen' : 'its screen'} on the canvas, with ${what}. Keep, park or discard it there.`, did: [`Made variant "${name}"`], changes: made.length, goto: { workspace: ws.id, mode: 'design', variant: res.workspace, ...(route ? { route } : {}) } };
      },
    };
  };
  const variantWith = /^(?:please )?(?:(?:try|make|start|create|add|give me|let'?s try)\s+)?(?:(?:a|an|another|one more)\s+)?(?:new\s+)?variant\b\s*(?:with|where|that has|which has|in which|of|:|,)?\s*(.*)$/i.exec(q);
  const variantKind = /^(?:please )?(?:try|make|start|create|add|give me|let'?s try)\s+(?:a|an|another|one more)\s+(.+?)\s+variant$/i.exec(q);
  if (variantWith) return variantWith[1]!.trim() ? variantOf(variantWith[1]!) : say(`Tell me what the variant should change. ${VARIANT_HELP}`);
  if (variantKind) return variantOf(variantKind[1]!);
  // Asked for a variant in words that fit neither shape: say so, never make the edit in place instead.
  if (/^(?:please )?(?:try|make|start|create|add|give me|let'?s try)\b.*\b(?:a|an|another|new) (?:\w+ )?variant\b/i.test(q)) return say(`I could not tell what the variant should change. ${VARIANT_HELP}`);

  // ── going somewhere: a ticket, a workspace, a mode
  const nav = /^(open|go to|goto|switch to|take me to|show(?: me)?) (.+)$/.exec(low);
  // "show the badge" is about an element when that element is hidden; otherwise "show ..." is a place to go.
  const hiddenNode = nav && nav[1]!.startsWith('show') ? findNode(nodes, nav[2]!, selection.route) : undefined;
  if (nav && !(hiddenNode && nodes[hiddenNode]?.hidden === true)) {
    const phrase = nav[2]!.replace(/\?$/, '').trim();
    const mode = MODE_WORDS.find(([re]) => re.test(phrase));
    const key = ticketOf(p, phrase);
    const named = phrase.replace(/^(the |workspace |branch )+/, '');
    const other = key ? workspaceOfTicket(p, key) : [p.baseBranch, 'base', `${p.baseBranch} branch`].includes(named) ? baseWorkspace(p) : Object.values(p.workspaces).find((w) => isLive(w) && (w.id === named || w.title.toLowerCase() === named || w.branch.toLowerCase() === named || w.branch.toLowerCase().endsWith(`/${named}`)));
    const m = mode ? { mode: mode[1] } : {};
    if (key && !other) return say(`${key} "${p.tickets[key]!.title}" has not been started. Opening it on ${p.baseBranch}: press Start work to give it a branch.`, { goto: { ticket: key, mode: mode?.[1] ?? 'build' } });
    if (other) {
      const what = other.kind === 'base' ? p.baseBranch : `${other.ticket ?? other.title} (${other.branch})`;
      return say(other.id === ws.id && !mode ? `You are on ${what} already.` : mode ? `Opening ${mode[2]} of ${what}.` : other.kind === 'base' ? `Switching to ${what}.` : `Opening ${what}.`, { goto: { workspace: other.id, ...(other.ticket ? { ticket: other.ticket } : {}), ...m } });
    }
    if (mode) return say(`Opening ${mode[2]}${mode[1] === 'overview' ? '' : ` of ${ws.kind === 'base' ? p.baseBranch : (ws.ticket ?? ws.title)}`}.`, { goto: mode[1] === 'overview' ? { mode: 'overview' } : { workspace: ws.id, mode: mode[1] } });
    if (TICKET_KEY.test(phrase)) return say(`There is no ticket ${TICKET_KEY.exec(phrase)![1]!.toUpperCase()}.`);
  }

  // ── tests
  if (/draft (the )?tests?/.test(low)) {
    const inputs = draftTestsFromCriteria(p, ws.id);
    return { kind: 'edit', inputs, said: `Drafted ${inputs.length} ${inputs.length === 1 ? 'test' : 'tests'} from the acceptance criteria. They are drafts: accept the ones you want in Test.`, goto: { workspace: ws.id, mode: 'test' }, none: ws.ticket ? 'Every acceptance criterion already has a test.' : 'This work has no ticket, so there are no criteria to draft tests from.' };
  }
  if (/run .*tests?|^test (this|it)/.test(low)) {
    const related = /related/.test(low);
    const plans = related ? relatedPlans(p, ws.id, s.me) : undefined;
    if (related && !plans!.length) return say('No test visits the screens this branch changes.');
    return {
      kind: 'act',
      run: () => {
        const run = runTests(projectId, ws.id, { plans: related ? 'related' : 'all' });
        return run ? { answer: `Running ${related ? `the ${plans!.length} related tests` : 'all tests'} on ${ws.branch}.`, did: ['Started a test run'], goto: { workspace: ws.id, mode: 'test', run } } : { answer: 'The tests could not be started here.' };
      },
    };
  }

  // ── denser plan cards (what "try a denser variant" carries)
  if (/^(?:make (?:the )?(?:plan )?cards? )?(?:dens(?:e|er)|tight(?:er)?|compact)(?: (?:plan )?cards?)?$/.test(low)) {
    return { kind: 'edit', inputs: DENSE, said: 'Made the plan cards denser: less padding, a smaller gap, and two columns on a phone.', goto: { workspace: ws.id, mode: 'design', route: '/pricing' } };
  }

  // ── data
  const col = /add (?:a )?column (\w+) (\w+) to (\w+)/.exec(low);
  if (col) {
    const [, name, type, table] = col as unknown as [string, string, string, string];
    if (!COLUMN_TYPES.includes(type as ColumnType)) return say(`"${type}" is not a column type. Use one of: ${COLUMN_TYPES.join(', ')}.`);
    if (!ctx.spec.data.tables[table]) return say(`There is no table ${table} on this branch. Tables here: ${Object.keys(ctx.spec.data.tables).join(', ')}.`);
    if (ctx.spec.data.tables[table]!.columns[name]) return say(`${table} already has a column ${name}.`);
    const spec: ColumnSpec = { type: type as ColumnType, nullable: true };
    return { kind: 'edit', inputs: [{ path: ['data', 'tables', table, 'columns', name], value: spec as unknown as Json }], more: 'The local database needs a migration for it: Backend shows it as pending.', goto: { workspace: ws.id, mode: 'backend' } };
  }
  const tbl = /add (?:a )?table (\w+)(?: with (.+))?/.exec(low);
  if (tbl) {
    const [, name, fields] = tbl as unknown as [string, string, string | undefined];
    if (ctx.spec.data.tables[name]) return say(`There is already a table ${name}.`);
    const columns: Record<string, ColumnSpec> = { id: { type: 'uuid', pk: true } };
    for (const part of (fields ?? '').split(/,| and /).map((x) => x.trim()).filter(Boolean)) {
      const [cname, ctype] = part.split(/\s+/) as [string, string | undefined];
      if (cname !== 'id') columns[cname] = { type: COLUMN_TYPES.includes(ctype as ColumnType) ? (ctype as ColumnType) : 'text' };
    }
    columns.created_at ??= { type: 'timestamp', default: 'now()' };
    return { kind: 'edit', inputs: [{ path: ['data', 'tables', name], value: { columns } as unknown as Json }], goto: { workspace: ws.id, mode: 'backend' } };
  }

  // ── an element (named, or the selected one)
  const rename = /^(?:rename|relabel) (.+?) (?:to|as) (.+)$/i.exec(q) ?? /^(?:change|set) (?:the )?(?:text|label) of (.+?) to (.+)$/i.exec(q);
  const padding = /(padding|gap|radius) (?:to |of |= ?)?(\d+)/.exec(low);
  const variant = /\b(primary|outline|ghost|secondary)\b/.exec(low);
  const hide = /^(hide|show|unhide) (.+)$/.exec(low);
  const named = (phrase: string) => findNode(nodes, phrase, selection.route) ?? (selection.node && nodes[selection.node] ? selection.node : undefined);
  const strip = (v: string) => v.trim().replace(/^["“']|["”']$/g, '');
  const unknown = (what: string): Understood => say(`I could not tell which element you mean by "${what.trim()}". Select it on the canvas, or name it like "the Pro button" or "the invite button".`);
  const edit = (input: ChangeInput): Understood => ({ kind: 'edit', inputs: [input] });
  if (rename) {
    const node = named(rename[1]!);
    return node ? edit({ path: ['nodes', node, 'text'], value: strip(rename[2]!) }) : unknown(rename[1]!);
  }
  // "the Pro button says Get Pro": the same edit, said as how it should be.
  const says = /^(.+?) (?:says|reads|should say|should read|is called|is labell?ed) (.+)$/i.exec(q);
  if (says) {
    const node = named(says[1]!);
    return node ? edit({ path: ['nodes', node, 'text'], value: strip(says[2]!) }) : unknown(says[1]!);
  }
  if (hide) {
    const node = named(hide[2]!);
    return node ? edit({ path: ['nodes', node, 'hidden'], value: hide[1] === 'hide' }) : unknown(hide[2]!);
  }
  const elementPhrase = low.replace(/(padding|gap|radius)( to| of| =)? ?\d+(px)?/, '').replace(/\b(primary|outline|ghost|secondary)\b/, '');
  const element = findNode(nodes, elementPhrase, selection.route);
  if (padding && (element || (selection.node && !TOKEN_WORDS.some(([re]) => re.test(low) && padding[1] !== 'radius')))) {
    const node = element ?? selection.node!;
    if (padding[1] !== 'radius' || element || selection.node) return nodes[node] ? edit({ path: ['nodes', node, padding[1]!], value: Number(padding[2]) }) : unknown(elementPhrase);
  }
  // "primary" with a colour ("a violet primary", "make the primary green") is about the theme, not a button's style.
  if (variant && !/colou?r/.test(low) && !colorIn(q)) {
    const node = element ?? (selection.node && nodes[selection.node] ? selection.node : undefined);
    if (node) return edit({ path: ['nodes', node, 'variant'], value: variant[1]! });
    if (/\b(button|make)\b/.test(low)) return unknown(elementPhrase);
  }

  // ── the theme
  for (const [re, token, kind] of TOKEN_WORDS) {
    if (!re.test(low)) continue;
    const value = kind === 'color' ? colorIn(q) : /(\d+(?:\.\d+)?)\s*(px)?/.exec(low.replace(re, ''))?.[1];
    // "primary" on its own names a button style: it is the primary colour only when a colour comes with it.
    if (!value && re.source.startsWith('\\b(primary')) continue;
    if (!value) return say(kind === 'color' ? `Give the colour as a hex value, like #7c3aed, or by name: ${Object.keys(COLOR_NAMES).join(', ')}.` : 'Give the size as a number, like 8.');
    return edit({ path: ['tokens', token], value: kind === 'color' ? value : `${value}px` });
  }

  return say(`I am a demo agent (${who}) and understand a short list of things:\n${KNOWS.map((k) => `- ${k}`).join('\n')}\nFor a ticket with a scripted run, start the agent on the ticket instead.`);
}

/**
 * The assistant (Cmd K): does what it understood. Edits arrive as unsaved changes in the workspace,
 * by the agent, and a workspace that cannot be edited is never changed (`editable` and `carry` say what to offer).
 */
export function ask(projectId: ProjectId, wsId: WorkspaceId, text: string, selection: { node?: NodeId; route?: RoutePath } = {}): AskResult {
  const it = understand(projectId, wsId, text, selection);
  if (it.kind === 'answer') return it.result;
  if (it.kind === 'act') return it.run();
  if (!it.inputs.length) return { answer: it.none ?? 'There is nothing to change.' };
  const s = store.getState();
  const p = s.projects[projectId]!;
  const ws = contextFor(p, s.me, wsId).workspace;
  const thread = mainThread(p, ws, s.me);
  const by: Author = { kind: 'agent', agent: thread?.agent ?? 'claude-code' };
  const before = ws.working;
  const res = change(projectId, ws.id, it.inputs, by);
  if (!res.ok) return { answer: offerText(res.editable), editable: res.editable, carry: it.inputs };
  const after = store.getState().projects[projectId]!.workspaces[ws.id]!.working;
  const made = after.filter((c) => !before.includes(c));
  if (!made.length) return { answer: 'It is already like that, so nothing changed.', changes: 0 };
  const did = made.map((c) => c.title);
  const answer = `${it.said ?? `Done: ${did.join('; ')}.`} ${made.length === 1 ? 'It is' : 'They are'} unsaved in ${ws.title}: look, then Save.${it.more ? ` ${it.more}` : ''}`;
  return { answer, did, changes: made.length, ...(it.goto ? { goto: it.goto } : {}) };
}

const baseName = (file: string): string => file.split('/').pop()!;
const listOf = (items: string[]): string => (items.length <= 1 ? (items[0] ?? '') : `${items.slice(0, -1).join(', ')} and ${items[items.length - 1]}`);

/**
 * The agent turn a chat follow-up becomes: one work summary (read the files, one step per change, a
 * build check), one commit by the agent with those changes, and closing words.
 * undefined when the edits change nothing on the branch.
 */
export function chatTurn(p: Project, ws: Workspace, it: Extract<Understood, { kind: 'edit' }>, by: Author, at: Time): { turn: ScriptTurn; changes: Change[] } | undefined {
  const b = branchOf(p, ws);
  if (!b) return undefined;
  // A cloud agent commits on the branch as GitHub has it; a local one in the worktree.
  const cloud = by.kind === 'agent' && AGENTS[by.agent].runs === 'cloud';
  const spec = specAt(p, cloud ? (b.remoteHead ?? b.head) : b.head);
  const changes = buildChanges(spec, it.inputs, by, at);
  if (!changes.length) return undefined;
  const diffs = fileDiffs(changes, spec);
  const files = diffs.map((d) => d.file);
  const shown = changes.slice(0, 5);
  const steps: NonNullable<ScriptTurn['work']>['steps'] = [
    { text: files.length ? `Read ${listOf(files.slice(0, 3).map(baseName))}${files.length > 3 ? ` and ${files.length - 3} more` : ''}` : 'Read the code', files: files.slice(0, 3) },
    ...shown.map((c) => ({ text: c.title, files: c.files.map((f) => f.file) })),
    ...(changes.length > shown.length ? [{ text: `${changes.length - shown.length} more ${changes.length - shown.length === 1 ? 'change' : 'changes'}` }] : []),
    { text: 'Check that it still builds' },
  ];
  const raw: RawLine[] = [
    ...files.slice(0, 3).map((file): RawLine => ({ tool: 'Read', text: file })),
    ...diffs.map((d): RawLine => ({ tool: d.isNew ? 'Write' : 'Edit', text: d.file, detail: d.isNew ? `+${d.added}` : `+${d.added} -${d.removed}` })),
    { tool: 'Bash', text: 'bun run typecheck', detail: 'ok' },
  ];
  const titles = changes.map((c) => c.title);
  const said = it.said ?? (titles.length === 1 ? `Done: ${titles[0]}.` : `Done:\n${titles.map((t) => `- ${t}`).join('\n')}\n`);
  const done = `${said} It is one commit on ${ws.branch}.${it.more ? ` ${it.more}` : ''}`.replace(/\n /g, '\n');
  const turn: ScriptTurn = {
    id: `chat-${at.toString(36)}-${Math.random().toString(36).slice(2, 6)}`,
    when: 'auto',
    work: { title: it.message ?? (titles.length === 1 ? titles[0]! : `${titles[0]} and ${titles.length - 1} more`), steps, raw, changes: it.inputs, commitMessage: it.message ?? draftMessage(changes) },
    done,
  };
  return { turn, changes };
}

/** True when a project has this workspace: used by callers that build links from an answer. */
export const hasWorkspace = (p: Project, id: WorkspaceId): boolean => !!p.workspaces[id];
