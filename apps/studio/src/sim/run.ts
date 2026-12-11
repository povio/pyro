/**
 * Runs test plans against the simulated app. No browser: a step is interpreted against the same
 * element tree and the same reducer a live frame uses, so a run and a click-through agree.
 */
import type { AppSpec, Moment, PlanResult, RoutePath, Row, StepAction, StepResult, TestPlan, TestPlanId, Viewport } from '@/model/types';
import { dispatch, initialMoment, isPending, settle } from '@/sim/app/core';
import { byRole, fieldOf, findAll, nameOf, regionOf, textOf, textPieces } from '@/sim/app/el';
import type { El } from '@/sim/app/el';
import { nodeMeta } from '@/sim/app/nodes';
import { BLANK, render } from '@/sim/app/screens';
import type { App } from '@/sim/app/screens';

export interface RunOptions {
  viewport: Viewport;
  /** The database of the environment the app runs against. */
  rows: Record<string, Row[] | undefined>;
}

const squash = (s: string) => s.replace(/\s+/g, ' ').trim();
const hash = (s: string) => {
  let x = 2166136261;
  for (let i = 0; i < s.length; i++) x = Math.imul(x ^ s.charCodeAt(i), 16777619);
  return x >>> 0;
};
/** How long a locator waits before it gives up. */
const TIMEOUT_MS = 5000;

const bigrams = (s: string) => {
  const out = new Map<string, number>();
  for (let i = 0; i < s.length - 1; i++) out.set(s.slice(i, i + 2), (out.get(s.slice(i, i + 2)) ?? 0) + 1);
  return out;
};
/** 0..1: how alike two names are. One containing the other counts as close. */
export function similarity(a: string, b: string): number {
  const x = squash(a).toLowerCase();
  const y = squash(b).toLowerCase();
  if (!x || !y) return 0;
  if (x === y) return 1;
  if (x.includes(y) || y.includes(x)) return 0.7 + 0.3 * (Math.min(x.length, y.length) / Math.max(x.length, y.length));
  const bx = bigrams(x);
  const by = bigrams(y);
  let shared = 0;
  for (const [g, n] of bx) shared += Math.min(n, by.get(g) ?? 0);
  const total = Math.max(1, x.length - 1) + Math.max(1, y.length - 1);
  return (2 * shared) / total * 0.7;
}
function closest(want: string, options: string[]): string | undefined {
  let best: string | undefined;
  let score = -1;
  for (const o of options) {
    if (!o) continue;
    const s = similarity(want, o);
    if (s > score) {
      score = s;
      best = o;
    }
  }
  return best;
}

const ROLE_WORD: Record<string, string> = { textbox: 'field', radio: 'option' };
const roleWord = (role: string) => ROLE_WORD[role] ?? role;

interface Outcome {
  ok: boolean;
  moment: Moment;
  message?: string;
  found?: string;
  /** Waited for something in flight to finish. */
  waited?: boolean;
}

/** The part of the screen a step looks at, and how to say where that is. */
function scopeOf(tree: El, within: string | undefined): { el?: El; where: string; message?: string; found?: string } {
  if (!within) return { el: tree, where: 'on this screen' };
  const region = regionOf(tree, within);
  if (!region) return { where: '', message: `There is no section named "${within}" on this screen.`, found: closest(within, byRole(tree, 'region').map(nameOf)) };
  const isCard = region.node ? nodeMeta(region.node).kind === 'card' : false;
  return { el: region, where: isCard ? `in the ${within} card` : `in "${within}"` };
}

function check(tree: El, m: Moment, a: Exclude<StepAction, { kind: 'goto' | 'click' | 'fill' }>): Omit<Outcome, 'moment'> {
  if (a.kind === 'expectUrl') return m.route === a.route ? { ok: true } : { ok: false, message: `Expected the address ${a.route}, but the app is on ${m.route}.`, found: m.route };
  const scope = scopeOf(tree, a.within);
  if (!scope.el) return { ok: false, message: scope.message, found: scope.found };
  if (a.kind === 'expectVisible') {
    if (byRole(scope.el, a.role, a.name).length) return { ok: true };
    return { ok: false, message: `No ${roleWord(a.role)} ${a.role === 'alert' ? 'saying' : 'named'} "${a.name}" ${scope.where}.`, found: closest(a.name, byRole(scope.el, a.role).map(nameOf)) };
  }
  const has = textOf(scope.el).includes(squash(a.text));
  if (a.kind === 'expectText') return has ? { ok: true } : { ok: false, message: `The text "${a.text}" is not ${scope.where}.`, found: closest(a.text, textPieces(scope.el)) };
  return has ? { ok: false, message: `The text "${a.text}" is ${scope.where}, and it should not be.`, found: a.text } : { ok: true };
}

function runStep(app: App, m: Moment | null, a: StepAction): Outcome {
  if (a.kind === 'goto') {
    const here = m ?? { route: BLANK, vars: {} };
    if (!(a.route in app.spec.routes)) return { ok: false, moment: here, message: `There is no screen at ${a.route} in this version of the app.`, found: closest(a.route, Object.keys(app.spec.routes)) };
    if (a.state && !(a.state in app.spec.studio.states)) return { ok: false, moment: here, message: `There is no state named "${a.state}" in this version of the app.`, found: closest(a.state, Object.keys(app.spec.studio.states)) };
    // With a state the screen opens fresh in it. Without one, a later goto keeps who is signed in.
    return { ok: true, moment: a.state || !m ? initialMoment(app, a.route, a.state) : dispatch(app, m, { goto: a.route }) };
  }
  if (!m) return { ok: false, moment: { route: BLANK, vars: {} }, message: 'No screen is open yet. Start with a step that opens one.' };

  if (a.kind === 'click' || a.kind === 'fill') {
    // Acting on the screen lets anything in flight finish first.
    const waited = isPending(m);
    const now = settle(app, m);
    const tree = render(app, now);
    if (a.kind === 'fill') {
      const f = fieldOf(tree, a.label);
      if (!f) return { ok: false, moment: now, waited, message: `No field labelled "${a.label}" on this screen.`, found: closest(a.label, findAll(tree, (x) => x.field !== undefined).map(nameOf)) };
      if (f.disabled) return { ok: false, moment: now, waited, message: `The field "${a.label}" is disabled, so it cannot be filled in.` };
      return { ok: true, moment: dispatch(app, now, { fill: { label: a.label, value: a.value } }), waited };
    }
    const scope = scopeOf(tree, a.within);
    if (!scope.el) return { ok: false, moment: now, waited, message: scope.message, found: scope.found };
    const target = byRole(scope.el, a.role, a.name)[0];
    if (!target) return { ok: false, moment: now, waited, message: `No ${roleWord(a.role)} named "${a.name}" ${scope.where}.`, found: closest(a.name, byRole(scope.el, a.role).map(nameOf)) };
    if (target.disabled) return { ok: false, moment: now, waited, message: `The ${roleWord(a.role)} "${a.name}" is disabled, so it cannot be clicked.` };
    return { ok: true, moment: dispatch(app, now, { click: target }), waited };
  }

  // Expectations wait, as Playwright's do: if it is not true yet and something is in flight, let it finish and look again.
  const first = check(render(app, m), m, a);
  if (first.ok || !isPending(m)) return { ...first, moment: m };
  const later = settle(app, m);
  return { ...check(render(app, later), later, a), moment: later, waited: true };
}

function msOf(plan: TestPlan, i: number, a: StepAction, before: Moment | null, out: Outcome): number {
  if (!out.ok) return a.kind === 'goto' ? 240 : TIMEOUT_MS + (hash(`${plan.id}:${i}`) % 60);
  const j = hash(`${plan.id}:${i}:${a.kind}`);
  const wait = out.waited ? 900 : 0;
  switch (a.kind) {
    case 'goto': return 320 + (j % 180);
    case 'click': return wait + 70 + (j % 90) + (before && before.route !== out.moment.route ? 240 + (j % 110) : 0);
    case 'fill': return wait + 40 + a.value.length * 6 + (j % 20);
    default: return wait + 12 + (j % 30);
  }
}

/** Runs one plan from a fresh app. Deterministic: same spec, rows and plan give the same result. */
export function runPlan(spec: AppSpec, plan: TestPlan, opts: RunOptions): PlanResult {
  const app: App = { spec, rows: opts.rows, viewport: opts.viewport };
  const steps: StepResult[] = [];
  let m: Moment | null = null;
  let failedAt: number | undefined;
  for (let i = 0; i < plan.steps.length; i++) {
    const last: Moment = m ?? { route: BLANK, vars: {} };
    if (failedAt !== undefined) {
      steps.push({ status: 'skipped', ms: 0, moment: last });
      continue;
    }
    const a = plan.steps[i].do;
    const out = runStep(app, m, a);
    const result: StepResult = { status: out.ok ? 'pass' : 'fail', ms: msOf(plan, i, a, m, out), moment: out.moment };
    if (!out.ok) {
      failedAt = i;
      result.message = out.message ?? 'The step failed.';
      if (out.found !== undefined) result.found = out.found;
    }
    steps.push(result);
    m = out.moment;
  }
  const result: PlanResult = { plan: plan.id, viewport: opts.viewport, status: failedAt === undefined ? 'pass' : 'fail', steps, ms: steps.reduce((sum, s) => sum + s.ms, 0) };
  if (failedAt !== undefined) result.failedAt = failedAt;
  return result;
}

export interface Explanation {
  /** One or two plain sentences: what the step looked for and what was there instead. */
  summary: string;
  /** A change to the test that would make the step match what the screen shows now. */
  suggestion?: { kind: 'update-step'; step: number; action: StepAction; text: string };
}
/**
 * Why a run failed, from what the screen showed. Who changed it, and in which commit, is added by
 * the store from the branch's history.
 */
export function explainFailure(_spec: AppSpec, plan: TestPlan, result: PlanResult): Explanation {
  const i = result.failedAt;
  const failed = i === undefined ? undefined : result.steps[i];
  const step = i === undefined ? undefined : plan.steps[i];
  if (i === undefined || !failed || !step) return { summary: 'Every step passed.' };
  const a = step.do;
  const message = failed.message ?? 'The step failed.';
  const found = failed.found;
  if (found === undefined || a.kind === 'expectNoText' || a.kind === 'expectUrl' || a.kind === 'goto') return { summary: message };
  if (a.kind === 'expectText') return { summary: `${message} The closest text there is "${found}".` };

  const old = a.kind === 'fill' ? a.label : a.name;
  // The step named a section that is not there: say which one is, nothing to rewrite safely.
  if (message.startsWith('There is no section')) return { summary: `${message} There is one named "${found}".` };
  const summary = `${message} There is one ${a.kind === 'fill' ? 'labelled' : 'named'} "${found}".`;
  // Only offer the rewrite when the two are plainly the same thing renamed.
  if (similarity(old, found) < 0.5) return { summary };
  const action: StepAction = a.kind === 'fill' ? { ...a, label: found } : { ...a, name: found };
  const text = step.text.includes(old)
    ? step.text.replace(old, found)
    : a.kind === 'fill' ? `Fill in ${found}` : a.kind === 'click' ? `Click ${found}${a.within ? ` on the ${a.within} card` : ''}` : `See ${found}${a.within ? ` on the ${a.within} card` : ''}`;
  return { summary, suggestion: { kind: 'update-step', step: i, action, text } };
}

/** The screens a plan visits (from its goto and expectUrl steps). */
export function routesOf(plan: TestPlan): RoutePath[] {
  const out = new Set<RoutePath>();
  for (const s of plan.steps) if (s.do.kind === 'goto' || s.do.kind === 'expectUrl') out.add(s.do.route);
  return [...out];
}
/** Plans that visit any of the given screens: "related tests". Drafts are left out. */
export function plansTouching(spec: AppSpec, routes: RoutePath[]): TestPlanId[] {
  return Object.values(spec.tests).filter((p) => !p.draft && routesOf(p).some((r) => routes.includes(r))).map((p) => p.id);
}
