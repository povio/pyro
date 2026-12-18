/**
 * How the simulated app behaves: where it starts, and what every event does to it.
 * One pure reducer over Moment, used by live frames and by the test runner alike,
 * so what you click through and what a test run sees can never disagree.
 *
 * Everything transient lives in `moment.vars`:
 *   auth 'signed-in' | 'signed-out' · user (person id) · plan (chosen plan id) · interval 'month' | 'year'
 *   paying (true while the card is checked) · paid { plan, name, interval, amount }
 *   error (the alert on the screen) · sent (emails of the last send) · invited ({ email, role } of every
 *   bulk invite sent since the screen opened) · invalid (emails refused before sending)
 *   role · revoked · resent · done · dismissed · and one variable per form field
 *   (email, password, card, expiry, cvc, invite, emails).
 */
import type { Json, Moment, NodeId, RoutePath, StateId } from '@/model/types';
import { FIXTURE_ROWS, ME } from '@/sim/world/base';
import type { Act, El } from './el';
import { fieldOf, findAll, nameOf, walk } from './el';
import { nodeMeta } from './nodes';
import type { NodeKind } from './nodes';
import { call, EMAIL, orderOf, parseEmails, render, SCREEN_ROUTES } from './screens';
import type { App, Rows } from './screens';

export type AppEvent =
  /** A click on an element of the current tree. */
  | { click: El }
  /** Type into the field with this label (what a test step does). */
  | { fill: { label: string; value: string } }
  /** Type into a field by its variable (what a live frame does). */
  | { input: { field: string; value: string } }
  /** Open a screen, as by typing its address. */
  | { goto: RoutePath }
  /** Let pending work finish (the card check behind the Pay spinner). */
  | { settle: true };

/** Variables that survive going to another screen. The rest belongs to the screen you leave. */
const SESSION = ['auth', 'user', 'plan', 'interval', 'paid'];
const TROUBLE = 'Something went wrong. Please try again.';

const withVars = (m: Moment, set: Record<string, Json>): Moment => {
  const vars = { ...m.vars };
  for (const [k, v] of Object.entries(set)) {
    if (v === null) delete vars[k];
    else vars[k] = v;
  }
  return { ...m, vars };
};
const errorOf = (body: Json, fallback: string): string => (body !== null && typeof body === 'object' && !Array.isArray(body) && typeof body.error === 'string' ? body.error : fallback);

/** Arriving on a screen: who you are there, and what the state pre-fills. */
function enter(app: App, m: Moment): Moment {
  const vars = { ...m.vars };
  const route = app.spec.routes[m.route];
  // Screens for signed-in people open signed in as you. This stands in for the trip through /login.
  if (route?.auth === 'signed-in') vars.auth = 'signed-in';
  else if (vars.auth !== 'signed-in') vars.auth = 'signed-out';
  if (vars.auth === 'signed-in' && typeof vars.user !== 'string') vars.user = ME;
  if (vars.auth !== 'signed-in') delete vars.user;
  let next: Moment = { ...m, vars };
  const prefill = m.state ? app.spec.studio.states[m.state]?.prefill : undefined;
  if (prefill && Object.keys(prefill).length) {
    const tree = render(app, next);
    const set: Record<string, Json> = {};
    for (const [label, value] of Object.entries(prefill)) {
      const f = fieldOf(tree, label);
      if (f?.field && next.vars[f.field] === undefined) set[f.field] = value;
    }
    if (Object.keys(set).length) next = withVars(next, set);
  }
  return next;
}

/** The moment a screen starts in: the state's variables and pre-filled fields applied. */
export function initialMoment(app: App, route: RoutePath, stateId?: StateId): Moment {
  const state = stateId ? app.spec.studio.states[stateId] : undefined;
  const m: Moment = { route, vars: { ...(state?.vars ?? {}) } };
  if (stateId) m.state = stateId;
  return enter(app, m);
}

function navigate(app: App, m: Moment, route: RoutePath, set: Record<string, Json> = {}): Moment {
  const vars: Record<string, Json> = {};
  for (const k of SESSION) if (m.vars[k] !== undefined) vars[k] = m.vars[k];
  const next: Moment = { route, vars };
  if (m.state) next.state = m.state;
  return enter(app, withVars(next, set));
}

/** True while something is still in flight (the Pay spinner). The next event, or `settle`, finishes it. */
export function isPending(m: Moment): boolean {
  return m.vars.paying === true;
}

function pay(app: App, m: Moment): Moment {
  const order = orderOf(app, m);
  const tree = render(app, m);
  const button = findAll(tree, (x) => !!x.act && 'submit' in x.act && x.act.submit === 'checkout')[0];
  const to = button?.act && 'submit' in button.act ? button.act.to : undefined;
  const res = call(app, m, 'POST /api/checkout', { plan: order.plan ? String(order.plan.id) : null, card: String(m.vars.card ?? ''), interval: order.interval });
  if (res.status !== 200) return withVars(m, { paying: null, error: res.status >= 500 ? TROUBLE : errorOf(res.body, 'Your payment did not go through') });
  const sub = res.body !== null && typeof res.body === 'object' && !Array.isArray(res.body) ? res.body.subscription : undefined;
  const got = sub !== null && typeof sub === 'object' && !Array.isArray(sub) ? sub : {};
  const paid: Json = {
    plan: order.plan ? String(order.plan.id) : null,
    name: order.name,
    interval: got.interval === 'year' || got.interval === 'month' ? got.interval : order.interval,
    amount: typeof got.amount === 'number' ? got.amount : (order.amount ?? null),
  };
  const done = withVars(m, { paying: null, error: null, paid });
  return to ? navigate(app, done, to) : done;
}

function submit(app: App, m: Moment, act: Extract<Act, { submit: string }>): Moment {
  const v = m.vars;
  switch (act.submit) {
    case 'login': {
      const res = call(app, m, 'POST /api/auth/sign-in', { email: String(v.email ?? ''), password: String(v.password ?? '') });
      if (res.status !== 200) return withVars(m, { error: res.status >= 500 ? TROUBLE : errorOf(res.body, 'Could not sign you in') });
      const user = res.body !== null && typeof res.body === 'object' && !Array.isArray(res.body) ? res.body.user : undefined;
      const id = user !== null && typeof user === 'object' && !Array.isArray(user) && typeof user.id === 'string' ? user.id : ME;
      const signedIn = withVars(m, { auth: 'signed-in', user: id, error: null });
      return act.to ? navigate(app, signedIn, act.to) : signedIn;
    }
    case 'checkout':
      // With the spinner feature the click only starts the check; the next event finishes it.
      if (app.spec.features.checkoutSpinner) return withVars(m, { paying: true, error: null });
      return pay(app, m);
    case 'invite': {
      const res = call(app, m, 'POST /api/team/invite', { email: String(v.invite ?? '') });
      if (res.status !== 200) return withVars(m, { sent: null, error: res.status >= 500 ? TROUBLE : errorOf(res.body, 'Could not send the invite') });
      const invited = res.body !== null && typeof res.body === 'object' && !Array.isArray(res.body) && typeof res.body.invited === 'string' ? res.body.invited : String(v.invite ?? '').trim();
      return withVars(m, { sent: [invited], invite: null, error: null });
    }
    case 'invites': {
      const emails = parseEmails(v.emails);
      if (!emails.length) return withVars(m, { sent: null, invalid: null, error: 'Enter at least one email' });
      // Checked here first: invalid emails are shown before anything is sent.
      const invalid = emails.filter((e) => !EMAIL.test(e));
      if (invalid.length) return withVars(m, { sent: null, invalid, error: null });
      const res = call(app, m, 'POST /api/team/invites', { emails, role: v.role === 'admin' ? 'admin' : 'member' });
      if (res.status !== 200) {
        const refused = res.body !== null && typeof res.body === 'object' && !Array.isArray(res.body) && Array.isArray(res.body.invalid) ? res.body.invalid.map(String) : [];
        if (refused.length) return withVars(m, { sent: null, invalid: refused, error: null });
        return withVars(m, { sent: null, invalid: null, error: res.status >= 500 || res.status === 404 ? TROUBLE : errorOf(res.body, 'Could not send the invites') });
      }
      // What was sent stays on the screen: `sent` is the confirmation of this send, `invited` every
      // invite sent since the screen opened (the Pending invites list shows them as waiting).
      const role = v.role === 'admin' ? 'admin' : 'member';
      const before = Array.isArray(v.invited) ? v.invited : [];
      const known = new Set(before.map((x) => (x !== null && typeof x === 'object' && !Array.isArray(x) ? String(x.email) : '')));
      const invited: Json = [...before, ...emails.filter((e, i) => !known.has(e) && emails.indexOf(e) === i).map((email) => ({ email, role }))];
      return withVars(m, { sent: emails, invited, emails: null, invalid: null, error: null });
    }
    case 'onboarding': {
      const step = String(act.with?.step ?? '');
      const res = call(app, m, 'POST /api/onboarding/complete', { step });
      if (res.status !== 200) return withVars(m, { error: TROUBLE });
      const done = Array.isArray(v.done) ? v.done.map(String) : [];
      return withVars(m, { done: [...done.filter((s) => s !== step), step], error: null });
    }
    default:
      return m;
  }
}

/** Finishes pending work. A moment with nothing pending is returned as it is. */
export function settle(app: App, m: Moment): Moment {
  return isPending(m) ? pay(app, m) : m;
}

/** What one event does. Returns the same moment when nothing changes. */
export function dispatch(app: App, moment: Moment, event: AppEvent): Moment {
  if ('settle' in event) return settle(app, moment);
  const m = settle(app, moment);
  if ('goto' in event) return navigate(app, m, event.goto);
  if ('input' in event) return m.vars[event.input.field] === event.input.value ? m : withVars(m, { [event.input.field]: event.input.value, error: null, invalid: null });
  if ('fill' in event) {
    const f = fieldOf(render(app, m), event.fill.label);
    return f?.field ? withVars(m, { [f.field]: event.fill.value, error: null, invalid: null }) : m;
  }
  const el = event.click;
  if (!el.act || el.disabled || el.hidden) return m;
  // While something was pending the tree the click came from is gone: the click only settles it.
  if (m !== moment) return m;
  const act = el.act;
  if ('goto' in act) return navigate(app, m, act.goto, act.set);
  if ('submit' in act) return submit(app, m, act);
  return withVars(m, act.set);
}

// ───────────────────────────── for Design mode ─────────────────────────────

export interface LayerNode {
  id: NodeId;
  label: string;
  kind: NodeKind;
  hidden: boolean;
  children: LayerNode[];
}
/** The editable elements of a moment's screen as a tree, in document order. */
export function layers(app: App, moment: Moment): LayerNode[] {
  const build = (el: El, into: LayerNode[], hiddenAbove: boolean) => {
    let target = into;
    const hidden = hiddenAbove || el.hidden === true;
    if (el.node) {
      const meta = nodeMeta(el.node);
      const layer: LayerNode = { id: el.node, label: meta.label, kind: meta.kind, hidden, children: [] };
      into.push(layer);
      target = layer.children;
    }
    if (el.children) for (const k of el.children) build(k, target, hidden);
  };
  const out: LayerNode[] = [];
  build(render(app, moment), out, false);
  return out;
}

export interface AppLink {
  from: RoutePath;
  node?: NodeId;
  to: RoutePath;
  label: string;
}
/**
 * Every way from one screen to another: links, buttons and forms that lead somewhere, found by
 * rendering each screen in each state it is offered for. The user flow and the sitemap are
 * generated from this. The header's navigation is left out unless `nav` is set (it links every
 * screen to every other one).
 */
export function linksOf(spec: App['spec'], opts: { rows?: Rows; nav?: boolean } = {}): AppLink[] {
  const app: App = { spec, rows: opts.rows ?? FIXTURE_ROWS, viewport: 'desktop' };
  const out = new Map<string, AppLink>();
  for (const route of Object.keys(spec.routes)) {
    const states: (StateId | undefined)[] = [undefined, ...Object.values(spec.studio.states).filter((s) => s.id !== 'default' && (!s.routes || s.routes.includes(route))).map((s) => s.id)];
    for (const state of states) {
      walk(render(app, initialMoment(app, route, state)), (el, parents) => {
        if (!el.act || el.hidden || parents.some((p) => p.hidden)) return;
        if (!opts.nav && (el.chrome || parents.some((p) => p.chrome))) return;
        const to = 'goto' in el.act ? el.act.goto : 'submit' in el.act ? el.act.to : undefined;
        if (!to || to === route) return;
        const node = el.node ?? [...parents].reverse().find((p) => p.node)?.node;
        const key = `${route} ${node ?? ''} ${to}`;
        if (!out.has(key)) out.set(key, node ? { from: route, node, to, label: nameOf(el) } : { from: route, to, label: nameOf(el) });
      });
    }
  }
  return [...out.values()];
}

/** The states a screen is offered in, 'default' first. */
export function statesFor(spec: App['spec'], route: RoutePath): StateId[] {
  const ids = Object.values(spec.studio.states).filter((s) => !s.routes || s.routes.includes(route)).map((s) => s.id);
  return ids.includes('default') ? ['default', ...ids.filter((i) => i !== 'default')] : ids;
}

export { SCREEN_ROUTES };
