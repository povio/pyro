/**
 * Demos as data: where each step starts, what its action does, how long it takes to say.
 * Pure (no React). The stills, the stage, the player and the export all read the same walk,
 * so they can never disagree about what a step shows.
 *
 * A demo is one visit to the app. A step starts where the step before left the app: on the same
 * screen it is the same moment (a filled field stays filled), on another screen the app goes
 * there and keeps who is signed in and what was chosen. A step that names another state starts
 * fresh in that state.
 */
import { deepEqual } from '@/model/spec';
import { VIEWPORTS } from '@/model/types';
import type { AppSpec, AriaRole, Context, Json, Moment, NodeId, Path, RoutePath, StateId, StepAction, Demo, DemoStep, Viewport } from '@/model/types';
import { slug } from '@/model/workspace';
import { byRole, dispatch, fieldOf, findAll, initialMoment, nameOf, regionOf, render, settle, walk } from '@/sim/app';
import type { App, Rows } from '@/sim/app';

export type Overlay = Demo['overlay'];
export const OVERLAYS: { value: Overlay; label: string }[] = [
  { value: 'none', label: 'None' },
  { value: 'outline', label: 'Outline' },
  { value: 'spotlight', label: 'Spotlight' },
];
export const STATUSES: { value: Demo['status']; label: string; tone: 'neutral' | 'blue' | 'ok' }[] = [
  { value: 'draft', label: 'Draft', tone: 'neutral' },
  { value: 'ready', label: 'Ready', tone: 'blue' },
  { value: 'published', label: 'Published', tone: 'ok' },
];
export const statusOf = (s: Demo['status']) => STATUSES.find((x) => x.value === s) ?? STATUSES[0];

/** The path of a demo, or of something in it, in the app spec. Every demo edit is made at one of these. */
export const demoPath = (id: string, ...rest: (string | number)[]): Path => ['studio', 'demos', id, ...rest];

export const viewportOf = (step: Pick<DemoStep, 'viewport'>): Viewport => step.viewport ?? 'desktop';
/** The named state of a step, or undefined for the default one. */
export const stateOf = (step: Pick<DemoStep, 'state'>): StateId | undefined => (step.state && step.state !== 'default' ? step.state : undefined);
export const appOf = (spec: AppSpec, rows: Rows, step: Pick<DemoStep, 'viewport'>): App => ({ spec, rows, viewport: viewportOf(step) });

// ───────────────────────────── walking a demo ─────────────────────────────

export interface Performed {
  ok: boolean;
  /** The app right after the action. Something may still be in flight (a spinner). */
  moment: Moment;
  /** Plain words when it could not be done. */
  problem?: string;
  /** The element that was clicked or filled in. */
  target?: NodeId;
}

/** Does a step's action for real: the same click or typing a person would do, through the app's own reducer. */
export function perform(app: App, from: Moment, action: StepAction): Performed {
  const moment = settle(app, from);
  const tree = render(app, moment);
  if (action.kind === 'fill') {
    const field = fieldOf(tree, action.label);
    if (!field) return { ok: false, moment, problem: `There is no field labelled "${action.label}" on this screen.` };
    if (field.disabled) return { ok: false, moment, problem: `The field "${action.label}" is disabled here.` };
    return { ok: true, moment: dispatch(app, moment, { fill: { label: action.label, value: action.value } }), target: field.node };
  }
  if (action.kind === 'click') {
    const scope = action.within ? regionOf(tree, action.within) : tree;
    if (!scope) return { ok: false, moment, problem: `There is no section named "${action.within}" on this screen.` };
    const el = byRole(scope, action.role, action.name)[0];
    if (!el) return { ok: false, moment, problem: `There is no ${action.role} named "${action.name}"${action.within ? ` in "${action.within}"` : ''} on this screen.` };
    if (el.disabled) return { ok: false, moment, problem: `"${action.name}" is disabled here, so it cannot be clicked.` };
    return { ok: true, moment: dispatch(app, moment, { click: el }), target: el.node };
  }
  if (action.kind === 'goto') return { ok: true, moment: dispatch(app, moment, { goto: action.route }) };
  // Expectations belong to tests. In a demo they do nothing.
  return { ok: true, moment };
}

/** The moment a step starts in, given where the step before left the app (null for the first step). */
export function startOf(app: App, prev: Moment | null, step: DemoStep): Moment {
  const state = stateOf(step);
  if (!prev || (prev.state ?? undefined) !== state || !(step.route in app.spec.routes)) return initialMoment(app, step.route, state);
  const moment = settle(app, prev);
  return moment.route === step.route ? moment : dispatch(app, moment, { goto: step.route });
}

export interface Walked {
  /** The moment the step starts in. */
  start: Moment;
  /** Where the app is after the step's action. The same moment when it has none. */
  end: Moment;
  action: 'none' | 'done' | 'failed';
  problem?: string;
  target?: NodeId;
}

/** Walks the demo from its first step: every step's starting moment and what its action leads to. */
export function walkDemo(spec: AppSpec, rows: Rows, steps: readonly DemoStep[]): Walked[] {
  const out: Walked[] = [];
  let prev: Moment | null = null;
  for (const step of steps) {
    const app = appOf(spec, rows, step);
    const start = startOf(app, prev, step);
    let walked: Walked = { start, end: start, action: 'none' };
    if (step.do) {
      const res = perform(app, start, step.do);
      walked = res.ok ? { start, end: settle(app, res.moment), action: 'done', target: res.target } : { start, end: start, action: 'failed', problem: res.problem };
    }
    out.push(walked);
    prev = walked.end;
  }
  return out;
}
/** What decides a walk: a change to a title or to the narration leaves every picture as it is. */
export const walkKey = (steps: readonly DemoStep[]): string => JSON.stringify(steps.map((s) => [s.route, s.state ?? '', s.viewport ?? '', s.do ?? null]));

// ───────────────────────────── what a step can do ─────────────────────────────

const CLICKABLE: AriaRole[] = ['button', 'link', 'tab', 'switch', 'radio', 'checkbox'];
export type ClickAction = Extract<StepAction, { kind: 'click' }>;
export const clickKey = (a: Pick<ClickAction, 'role' | 'name' | 'within'>): string => `${a.role}|${a.name}|${a.within ?? ''}`;

/** Everything on the screen that a click does something with, by role, name and the section it is in. */
export function clickTargets(app: App, moment: Moment): ClickAction[] {
  const out = new Map<string, ClickAction>();
  walk(render(app, moment), (el, parents) => {
    if (!el.act || el.hidden || el.disabled || parents.some((p) => p.hidden)) return;
    if (!el.role || !CLICKABLE.includes(el.role as AriaRole)) return;
    const name = nameOf(el);
    if (!name) return;
    const region = [...parents].reverse().find((p) => p.role === 'region' && p.name);
    const target: ClickAction = { kind: 'click', role: el.role as AriaRole, name, ...(region?.name ? { within: region.name } : {}) };
    if (!out.has(clickKey(target))) out.set(clickKey(target), target);
  });
  return [...out.values()];
}
/** The labels of the fields on the screen. */
export function fieldLabels(app: App, moment: Moment): string[] {
  return [...new Set(findAll(render(app, moment), (x) => x.field !== undefined && x.role === 'textbox' && !x.disabled).map(nameOf).filter(Boolean))];
}
export function actionText(action: StepAction | undefined): string {
  if (!action) return 'No action';
  if (action.kind === 'click') return `Click "${action.name}"${action.within ? ` in ${action.within}` : ''}`;
  if (action.kind === 'fill') return `Fill in ${action.label}`;
  if (action.kind === 'goto') return `Open ${action.route}`;
  return 'No action';
}

// ───────────────────────────── words and time ─────────────────────────────

/** The pace the narration voice reads at. feature-video aims at about 40 words in 15 to 20 seconds. */
const WORDS_PER_SECOND = 2.5;
export const wordCount = (text: string): number => text.trim().split(/\s+/).filter(Boolean).length;
/** Whole seconds it takes to say a text. 0 for no text. */
export function speakingSeconds(text: string): number {
  const words = wordCount(text);
  return words ? Math.max(1, Math.round(words / WORDS_PER_SECOND)) : 0;
}
/** How long the player stays on a step before it moves on by itself. */
export const holdSeconds = (step: DemoStep): number => Math.max(3, speakingSeconds(step.narration) + 1);

// The renderer's pauses around a narration and its crossfade (feature-video, scripts/lib.mjs).
const LEAD = 0.55;
const TAIL = 0.5;
const CROSSFADE = 0.45;
/** The length of the rendered video in seconds: `card` is the intro card's narration, the rest one per step. */
export function videoSeconds(narrations: string[], card?: string): number {
  const scenes = narrations.map((t) => Math.max(4, LEAD + speakingSeconds(t) + TAIL));
  if (card !== undefined) scenes.unshift(Math.max(3.2, LEAD + speakingSeconds(card) + TAIL - 0.3));
  if (!scenes.length) return 0;
  return Math.round(scenes.reduce((a, b) => a + b, 0) - CROSSFADE * (scenes.length - 1));
}
export const clock = (seconds: number): string => `${Math.floor(seconds / 60)}:${String(Math.round(seconds) % 60).padStart(2, '0')}`;

// ───────────────────────────── labels and ids ─────────────────────────────

export const screenTitle = (spec: AppSpec, route: RoutePath): string => spec.routes[route]?.title ?? route;
export const stateName = (spec: AppSpec, state: StateId | undefined): string => spec.studio.states[state ?? 'default']?.name ?? (state ?? 'Default');
/** "Pricing", "Team · Just you", "Pricing · Phone": the screen, then what is not the default. */
export function stepPlace(spec: AppSpec, step: DemoStep): string {
  const parts = [screenTitle(spec, step.route)];
  if (stateOf(step)) parts.push(stateName(spec, step.state));
  if (viewportOf(step) !== 'desktop') parts.push(VIEWPORTS[viewportOf(step)].label);
  return parts.join(' · ');
}
/** The screens a demo visits, in order, each once. */
export const screensOf = (demo: Demo): RoutePath[] => [...new Set(demo.steps.map((s) => s.route))];
export const foldersOf = (demos: Demo[]): string[] => [...new Set(demos.map((t) => t.folder).filter(Boolean))].sort((a, b) => a.localeCompare(b));

export function newDemoId(demos: Record<string, Demo>, name: string, also: Record<string, Demo> = {}): string {
  const base = slug(name) || 'demo';
  let id = base;
  for (let n = 2; demos[id] || also[id]; n++) id = `${base}-${n}`;
  return id;
}
export function newStepId(steps: readonly DemoStep[]): string {
  const used = new Set(steps.map((s) => s.id));
  let n = steps.length + 1;
  while (used.has(`s${n}`)) n++;
  return `s${n}`;
}
/** A step without the keys that say nothing (an empty focus, the default state), as the file should have it. */
export function tidyStep(step: DemoStep): DemoStep {
  const out: DemoStep = { id: step.id, route: step.route, title: step.title, narration: step.narration };
  if (stateOf(step)) out.state = step.state;
  if (step.viewport && step.viewport !== 'desktop') out.viewport = step.viewport;
  if (step.focus?.length) out.focus = step.focus;
  if (step.notes) out.notes = step.notes;
  if (step.do) out.do = step.do;
  return out;
}
export const asJson = (value: unknown): Json => value as Json;

/** How a demo differs here from base at the point this branch last met it. */
export function demoChange(ctx: Pick<Context, 'spec' | 'now'>, id: string): 'new' | 'changed' | null {
  const here = ctx.spec.studio.demos[id];
  const there = ctx.now.studio.demos[id];
  if (!there) return here ? 'new' : null;
  return deepEqual(here, there) ? null : 'changed';
}
