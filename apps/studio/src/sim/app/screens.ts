/**
 * The screens of the simulated app "Acme web", as pure functions from (app, moment) to a tree
 * of plain elements. Everything a screen shows comes from the spec (tokens, features, nodes,
 * routes) and from the backend's answers (answerApi), so it follows the branch and the database.
 *
 * Frames are scaled boxes on a canvas: media queries do not apply, so the layout is chosen from
 * `app.viewport` here. Tailwind classes are full literal strings (Tailwind scans this file).
 */
import clsx from 'clsx';
import type { ApiId, AppSpec, FeatureId, Json, MockRule, Moment, NodeId, NodeProps, PersonId, RoutePath, Row, Viewport } from '@/model/types';
import { answerApi } from '@/sim/backend/api';
import type { ApiAnswer } from '@/sim/backend/api';
import { ME } from '@/sim/world/base';
import type { Act, El, ElRole } from './el';
import { nodeMeta, nodeProps } from './nodes';

export type Rows = Record<string, Row[] | undefined>;
/** One running copy of the app: a branch's spec, one database, one screen size. */
export interface App {
  spec: AppSpec;
  rows: Rows;
  viewport: Viewport;
}

// ───────────────────────────── helpers shared with the reducer ─────────────────────────────

/** The signed-in user of a moment, or null. */
export function userOf(m: Moment): PersonId | null {
  return m.vars.auth === 'signed-in' ? (typeof m.vars.user === 'string' ? m.vars.user : ME) : null;
}
export function mocksOf(app: App, m: Moment): MockRule[] {
  return (m.state ? app.spec.studio.states[m.state]?.mocks : undefined) ?? [];
}
/** One call to the backend, as the moment's user and with the moment's state mocks. */
export function call(app: App, m: Moment, id: ApiId, body?: Record<string, Json>): ApiAnswer {
  return answerApi(app.spec, app.rows, id, { body, as: userOf(m) }, mocksOf(app, m));
}
export const EMAIL = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
/** Emails typed into the bulk invite box: separated by commas, semicolons or new lines. */
export function parseEmails(text: Json | undefined): string[] {
  return String(text ?? '').split(/[\s,;]+/).map((e) => e.trim()).filter(Boolean);
}
export const money = (n: number) => '$' + Math.round(n).toLocaleString('en-US');
const num = (v: Json | undefined) => (typeof v === 'number' ? v : Number(v ?? 0) || 0);
const rowsOf = (body: Json): Row[] => (Array.isArray(body) ? (body.filter((x) => x !== null && typeof x === 'object' && !Array.isArray(x)) as Row[]) : []);
const obj = (v: Json | undefined): Row => (v !== null && typeof v === 'object' && !Array.isArray(v) ? v : {});
const list = (v: Json | undefined): string[] => (Array.isArray(v) ? v.map(String) : []);

/** What the checkout is about to charge: the chosen plan, the interval and the amount. */
export interface Order {
  status: 'ok' | 'failed' | 'none';
  plan?: Row;
  name: string;
  interval: 'month' | 'year';
  amount?: number;
}
export function orderOf(app: App, m: Moment): Order {
  const res = call(app, m, 'GET /api/plans');
  if (res.status !== 200) return { status: 'failed', name: '', interval: 'month' };
  const plans = rowsOf(res.body);
  const want = typeof m.vars.plan === 'string' ? m.vars.plan : 'pro';
  const plan = plans.find((p) => p.id === want) ?? plans.find((p) => num(p.price_monthly) > 0) ?? plans[0];
  if (!plan) return { status: 'none', name: '', interval: 'month' };
  // As on pricing: with annual billing the choice is Yearly until Monthly is picked. A checkout opened
  // directly (a canvas frame, a comparison, a test that starts here) therefore opens on Yearly too.
  const yearly = !!app.spec.features.annualBilling && m.vars.interval !== 'month';
  const amount = yearly ? (plan.price_yearly == null ? undefined : num(plan.price_yearly)) : num(plan.price_monthly);
  return { status: 'ok', plan, name: String(plan.name ?? plan.id), interval: yearly ? 'year' : 'month', amount };
}

// ───────────────────────────── building elements ─────────────────────────────

type Kid = El | string | number | false | null | undefined | Kid[];
export function h(tag: string, props?: Partial<Omit<El, 'tag' | 'children'>> | null, ...kids: Kid[]): El {
  const el: El = { tag };
  if (props) for (const [k, v] of Object.entries(props)) if (v !== undefined) (el as unknown as Record<string, unknown>)[k] = v;
  const children: El[] = [];
  const add = (k: Kid) => {
    if (k === false || k === null || k === undefined) return;
    if (Array.isArray(k)) k.forEach(add);
    else if (typeof k === 'object') children.push(k);
    else children.push({ tag: '#text', text: String(k) });
  };
  kids.forEach(add);
  if (children.length === 1 && children[0].tag === '#text' && el.text === undefined) el.text = children[0].text;
  else if (children.length) el.children = children;
  return el;
}
const icon = (name: string, cls: string): El => ({ tag: 'icon', icon: name, cls });
const by = <T,>(vp: Viewport, phone: T, tablet: T, desktop: T): T => (vp === 'phone' ? phone : vp === 'tablet' ? tablet : desktop);

interface Ctx {
  app: App;
  spec: AppSpec;
  vp: Viewport;
  m: Moment;
  v: Record<string, Json>;
  user: PersonId | null;
  props(id: NodeId): NodeProps;
  txt(id: NodeId, key?: string): string;
  on(feature: FeatureId): boolean;
  get(id: ApiId): ApiAnswer;
  has(route: RoutePath): boolean;
}
function ctx(app: App, m: Moment): Ctx {
  const props = new Map<NodeId, NodeProps>();
  const answers = new Map<ApiId, ApiAnswer>();
  const c: Ctx = {
    app, spec: app.spec, vp: app.viewport, m, v: m.vars, user: userOf(m),
    props(id) {
      let p = props.get(id);
      if (!p) props.set(id, (p = nodeProps(app.spec, id)));
      return p;
    },
    txt: (id, key = 'text') => String(c.props(id)[key] ?? ''),
    on: (feature) => app.spec.features[feature] === true,
    get(id) {
      let a = answers.get(id);
      if (!a) answers.set(id, (a = call(app, m, id)));
      return a;
    },
    has: (route) => route in app.spec.routes,
  };
  return c;
}

const MUTED = 'text-(--color-muted)';
// `rounded-lg` is the theme's --radius-lg and `rounded-md` its --radius-md: corners follow the tokens.
// A card gets other corners only when its node has a `radius` of its own (applyNodeProps).
const CARD = 'rounded-lg border border-(--color-border) bg-(--color-background)';
const SHADOW = { boxShadow: 'var(--shadow-card)' };

interface ButtonOpts {
  node?: NodeId;
  text?: string;
  variant?: string;
  size?: string;
  act?: Act;
  disabled?: boolean;
  busy?: boolean;
  full?: boolean;
  role?: ElRole;
  name?: string;
}
function button(c: Ctx, o: ButtonOpts): El {
  const p = o.node ? c.props(o.node) : {};
  const variant = String(o.variant ?? p.variant ?? 'outline');
  const size = String(o.size ?? p.size ?? 'md');
  const text = o.text ?? String(p.text ?? '');
  const disabled = !!o.disabled || !!o.busy;
  const look =
    variant === 'primary' ? 'border-(--color-primary) bg-(--color-primary) text-(--color-primary-foreground)'
    : variant === 'ghost' ? 'border-transparent bg-transparent text-(--color-foreground)'
    : 'border-(--color-border) bg-(--color-background) text-(--color-foreground)';
  const state = disabled ? 'cursor-not-allowed opacity-60' : variant === 'primary' ? 'cursor-pointer hover:opacity-90' : 'cursor-pointer hover:bg-(--color-surface)';
  const pad = size === 'sm' ? 'px-3 text-sm' : size === 'lg' ? 'px-6 text-base' : 'px-4 text-sm';
  const height = size === 'sm' ? 'calc(var(--size-control) - 8px)' : size === 'lg' ? 'calc(var(--size-control) + 8px)' : 'var(--size-control)';
  const role = o.role ?? 'button';
  return h(role === 'link' ? 'a' : 'button', {
    role, node: o.node, act: o.act, name: o.name, disabled: disabled || undefined,
    cls: clsx('inline-flex shrink-0 items-center justify-center gap-2 rounded-md border font-medium whitespace-nowrap', pad, look, state, o.full && 'w-full'),
    style: { height },
  }, o.busy && icon('loader-circle', 'size-4 animate-spin'), h('span', null, text));
}

function field(c: Ctx, node: NodeId, key: string, type: 'text' | 'password' | 'multiline' = 'text', cls?: string): El {
  const p = c.props(node);
  const label = String(p.label ?? '');
  const control = 'w-full rounded-md border border-(--color-border) bg-(--color-background) px-3 text-sm text-(--color-foreground) outline-none placeholder:text-(--color-muted) focus:border-(--color-primary)';
  return h('label', { node, cls: clsx('flex min-w-0 flex-col gap-1.5', cls) },
    h('span', { cls: 'text-sm font-medium' }, label),
    type === 'multiline'
      ? h('textarea', { role: 'textbox', name: label, field: key, input: type, value: String(c.v[key] ?? ''), placeholder: String(p.placeholder ?? ''), cls: clsx(control, 'min-h-[88px] resize-none py-2') })
      : h('input', { role: 'textbox', name: label, field: key, input: type, value: String(c.v[key] ?? ''), placeholder: String(p.placeholder ?? ''), cls: control, style: { height: 'var(--size-control)' } }));
}

const alertBox = (text: string, more?: Kid): El =>
  h('div', { role: 'alert', cls: 'flex items-start gap-2 rounded-md border border-(--color-danger) bg-(--color-background) px-3 py-2 text-sm text-(--color-danger)' },
    icon('circle-alert', 'mt-0.5 size-4 shrink-0'), h('div', { cls: 'flex min-w-0 flex-col gap-1' }, h('span', null, text), more));
const statusBox = (...kids: Kid[]): El =>
  h('div', { role: 'status', cls: 'flex items-start gap-2 rounded-md border border-(--color-success) bg-(--color-background) px-3 py-2 text-sm text-(--color-success)' },
    icon('circle-check', 'mt-0.5 size-4 shrink-0'), h('div', { cls: 'flex min-w-0 flex-col gap-1' }, kids));

const initials = (name: string) => name.split(/\s+/).filter(Boolean).slice(0, 2).map((w) => w.charAt(0).toUpperCase()).join('');
const avatar = (name: string, cls = 'size-8 text-xs'): El =>
  h('span', { role: 'img', name, cls: clsx('flex shrink-0 items-center justify-center rounded-full bg-(--color-primary) font-semibold text-(--color-primary-foreground)', cls) }, initials(name) || '?');
const pill = (text: string, tone: 'muted' | 'success' | 'primary' = 'muted'): El =>
  h('span', { cls: clsx('rounded-full border px-2 py-0.5 text-xs font-medium whitespace-nowrap', tone === 'success' ? 'border-(--color-success) text-(--color-success)' : tone === 'primary' ? 'border-(--color-primary) text-(--color-primary)' : 'border-(--color-border) text-(--color-muted)') }, text);

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
/** '2026-12-01T00:00:00Z' → 'Dec 1, 2026'. No Date object: the same text in every time zone. */
function day(iso: Json | undefined): string {
  const m = /^(\d{4})-(\d{2})-(\d{2})/.exec(String(iso ?? ''));
  return m ? `${MONTHS[Number(m[2]) - 1] ?? ''} ${Number(m[3])}, ${m[1]}` : '';
}
const cap = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

/** "Something went wrong" with "Try again": shown when a screen's request fails. */
function errorView(c: Ctx, compact = false): El {
  return h('div', { cls: clsx('flex flex-col items-center text-center', compact ? 'gap-2 py-6' : 'mx-auto max-w-[420px] gap-3 py-16') },
    h('span', { cls: 'flex size-11 items-center justify-center rounded-full bg-(--color-surface) text-(--color-danger)' }, icon('triangle-alert', 'size-5')),
    h('h2', { role: 'heading', node: 'app.error.title', cls: compact ? 'text-base font-semibold' : 'text-xl font-semibold' }, c.txt('app.error.title')),
    h('p', { node: 'app.error.text', cls: 'text-sm' }, c.txt('app.error.text')),
    h('div', { cls: 'mt-1' }, button(c, { node: 'app.error.retry', act: { goto: c.m.route } })));
}

const pageTitle = (c: Ctx, node: NodeId): El =>
  h('h1', { role: 'heading', node, cls: clsx('font-semibold tracking-tight', by(c.vp, 'text-2xl', 'text-3xl', 'text-3xl')) }, c.txt(node));
const pageSub = (c: Ctx, node: NodeId): El => h('p', { node, cls: 'mt-1 text-base' }, c.txt(node));
const cardTitle = (c: Ctx, node: NodeId): El => h('h2', { role: 'heading', node, cls: 'text-base font-semibold' }, c.txt(node));

// ───────────────────────────── the shell ─────────────────────────────

function header(c: Ctx, minimal: boolean): El {
  const signedIn = c.user !== null;
  const entries = Object.entries(c.spec.routes).filter(([, r]) => r.nav && (signedIn || r.auth === 'public'));
  const home = signedIn && c.has('/dashboard') ? '/dashboard' : c.has('/') ? '/' : entries[0]?.[0];
  const logoText = c.txt('app.logo');
  const logo = h('a', { role: 'link', name: logoText, act: home ? { goto: home } : undefined, cls: 'flex shrink-0 cursor-pointer items-center gap-2' },
    h('span', { cls: 'flex size-7 items-center justify-center rounded-md bg-(--color-primary) text-(--color-primary-foreground)' }, icon('zap', 'size-4')),
    h('span', { node: 'app.logo', cls: 'text-lg font-semibold tracking-tight' }, logoText));
  if (minimal) return h('header', { role: 'banner', node: 'app.header', chrome: true, cls: 'border-b border-(--color-border) bg-(--color-background)' },
    h('div', { cls: clsx('mx-auto flex w-full max-w-[1120px] items-center', by(c.vp, 'h-14 px-4', 'h-16 px-6', 'h-16 px-8')) }, logo));

  const nav = h('nav', { role: 'navigation', name: 'Main', node: 'app.nav', cls: 'flex min-w-0 items-center' },
    entries.map(([path, r]) => h('a', {
      role: 'link', act: { goto: path }, current: path === c.m.route || undefined,
      cls: clsx('inline-flex cursor-pointer items-center rounded-md text-sm font-medium whitespace-nowrap', by(c.vp, 'px-2.5', 'px-3', 'px-3'), path === c.m.route ? 'bg-(--color-surface) text-(--color-foreground)' : 'text-(--color-muted) hover:text-(--color-foreground)'),
      // A nav entry is a small control: its height follows the theme's control size (30px at the 40px of main).
      style: { height: 'calc(var(--size-control) - 10px)' },
    }, r.title)));
  const me = signedIn ? obj(obj(c.get('GET /api/me').body).user) : {};
  const right = signedIn
    ? h('div', { cls: 'flex shrink-0 items-center gap-2.5' },
        c.vp !== 'phone' && typeof me.name === 'string' && h('span', { cls: clsx('text-sm', MUTED) }, me.name),
        avatar(typeof me.name === 'string' ? me.name : 'Account'))
    : c.has('/login') && button(c, { node: 'app.signin', act: { goto: '/login' } });

  if (c.vp === 'phone') return h('header', { role: 'banner', node: 'app.header', chrome: true, cls: 'flex flex-col border-b border-(--color-border) bg-(--color-background)' },
    h('div', { cls: 'flex h-14 items-center justify-between px-4' }, logo, right),
    entries.length > 0 && h('div', { cls: 'flex items-center overflow-hidden border-t border-(--color-border) px-2 py-1.5' }, nav));
  return h('header', { role: 'banner', node: 'app.header', chrome: true, cls: 'border-b border-(--color-border) bg-(--color-background)' },
    h('div', { cls: clsx('mx-auto flex h-16 w-full max-w-[1120px] items-center', by(c.vp, 'gap-4 px-4', 'gap-5 px-6', 'gap-8 px-8')) }, logo, h('div', { cls: 'flex min-w-0 flex-1 items-center' }, nav), right));
}

/** The CSS variables of the frame: the spec's tokens, plus the type scale derived from --text-base. */
function tokenStyle(spec: AppSpec): Record<string, string | number> {
  const style: Record<string, string | number> = {};
  for (const [name, value] of Object.entries(spec.tokens)) if (name.startsWith('--')) style[name] = value;
  const scale: Record<string, number> = { xs: 0.8, sm: 0.8667, lg: 1.2, xl: 1.3333, '2xl': 1.6, '3xl': 2, '4xl': 2.4, '5xl': 3.2 };
  for (const [name, k] of Object.entries(scale)) style[`--text-${name}`] = `calc(var(--text-base) * ${k})`;
  // Line heights grow with the text. Written as the pixels they are at the 15px of main, so main is unchanged.
  const leading: Record<string, number> = { xs: 16, sm: 18, base: 20, lg: 22, xl: 26 };
  for (const [name, px] of Object.entries(leading)) style[`--text-${name}--line-height`] = `calc(var(--text-base) * ${px} / 15)`;
  style.fontFamily = 'var(--font-sans), "Inter Variable", ui-sans-serif, system-ui, sans-serif';
  style.fontSize = 'var(--text-base)';
  style.lineHeight = 1.5;
  return style;
}

function shell(c: Ctx, body: Kid[], o: { surface?: boolean; minimal?: boolean; wide?: boolean } = {}): El {
  return h('div', { cls: 'flex min-h-full w-full shrink-0 grow flex-col bg-(--color-background) text-left text-(--color-foreground) antialiased', style: tokenStyle(c.spec) },
    header(c, !!o.minimal),
    h('main', { role: 'main', cls: clsx('flex flex-1 flex-col', o.surface && 'bg-(--color-surface)') },
      h('div', { cls: clsx('mx-auto flex w-full flex-col', o.wide ? '' : 'max-w-[1120px]', by(c.vp, 'px-4 py-6', 'px-6 py-8', 'px-8 py-10')) }, body)));
}

// ───────────────────────────── /login ─────────────────────────────

function login(c: Ctx): Kid[] {
  const error = typeof c.v.error === 'string' ? c.v.error : '';
  return [h('div', { cls: clsx('mx-auto flex w-full max-w-[400px] flex-col', by(c.vp, 'py-4', 'py-12', 'py-12')) },
    h('div', { node: 'login.card', cls: clsx('flex flex-col gap-5', CARD), style: SHADOW },
      h('div', { cls: 'flex flex-col gap-1' },
        h('h1', { role: 'heading', node: 'login.title', cls: 'text-2xl font-semibold tracking-tight' }, c.txt('login.title')),
        h('p', { node: 'login.subtitle', cls: 'text-sm' }, c.txt('login.subtitle'))),
      field(c, 'login.email', 'email'),
      field(c, 'login.password', 'password', 'password'),
      error && alertBox(error),
      button(c, { node: 'login.submit', full: true, act: { submit: 'login', to: c.has('/dashboard') ? '/dashboard' : undefined } })),
    c.has('/pricing') && h('p', { cls: clsx('mt-5 text-center text-sm', MUTED) }, 'New to Acme? ',
      h('a', { role: 'link', act: { goto: '/pricing' }, cls: 'cursor-pointer font-medium text-(--color-primary)' }, 'See plans and pricing')))];
}

// ───────────────────────────── /pricing ─────────────────────────────

function pricing(c: Ctx): Kid[] {
  const annual = c.on('annualBilling');
  const dense = c.on('denseCards');
  const interval: 'month' | 'year' = annual && c.v.interval !== 'month' ? 'year' : 'month';
  const res = c.get('GET /api/plans');
  const plans = res.status === 200 ? rowsOf(res.body) : [];
  const toggle = (label: string, value: 'month' | 'year') => h('button', {
    role: 'switch', checked: interval === value, act: { set: { interval: value } },
    cls: clsx('cursor-pointer rounded-full px-4 py-1.5 text-sm font-medium', interval === value ? 'bg-(--color-background) text-(--color-foreground)' : 'text-(--color-muted)'),
    style: interval === value ? SHADOW : undefined,
  }, label);
  const hero = h('section', { node: 'pricing.hero', cls: 'flex flex-col' },
    h('h1', { role: 'heading', node: 'pricing.title', cls: clsx('font-semibold tracking-tight', by(c.vp, 'text-3xl', 'text-4xl', 'text-4xl')) }, c.txt('pricing.title')),
    h('p', { node: 'pricing.subtitle', cls: by(c.vp, 'text-base', 'text-lg', 'text-lg') }, c.txt('pricing.subtitle')),
    annual && plans.length > 0 && h('div', { node: 'pricing.toggle', role: 'group', name: 'Billing interval', cls: 'mt-3 inline-flex items-center gap-1 rounded-full border border-(--color-border) bg-(--color-surface) p-1' },
      toggle(c.txt('pricing.toggle', 'monthly'), 'month'), toggle(c.txt('pricing.toggle', 'yearly'), 'year')));
  if (res.status !== 200) return [hero, errorView(c)];
  if (!plans.length) return [hero, h('div', { cls: 'mx-auto mt-10 flex w-full max-w-[460px] flex-col items-center gap-3 rounded-lg border border-dashed border-(--color-border) px-6 py-12 text-center' },
    h('span', { cls: clsx('flex size-11 items-center justify-center rounded-full bg-(--color-surface)', MUTED) }, icon('inbox', 'size-5')),
    h('h2', { role: 'heading', node: 'pricing.empty.title', cls: 'text-xl font-semibold' }, c.txt('pricing.empty.title')),
    h('p', { cls: clsx('text-sm', MUTED) }, 'We are updating our plans. Talk to us and we will find the right one for your team.'),
    h('div', { cls: 'mt-1' }, button(c, { node: 'pricing.empty.cta', role: 'link' })))];

  const mine = c.user ? obj(obj(c.get('GET /api/me').body).plan).id : undefined;
  const cols = by(c.vp, dense ? 'grid-cols-2' : 'grid-cols-1', 'grid-cols-2', 'grid-cols-3');
  const perRow = by(c.vp, dense ? 2 : 1, 2, 3);
  const cards = plans.map((plan, i) => {
    const id = String(plan.id);
    const name = String(plan.name ?? id);
    const node = `pricing.card.${id}`;
    const monthly = num(plan.price_monthly);
    const yearly = plan.price_yearly == null ? undefined : num(plan.price_yearly);
    const paid = monthly > 0;
    const byYear = interval === 'year';
    const perMonth = byYear ? (yearly === undefined ? undefined : Math.round(yearly / 12)) : monthly;
    const saving = byYear && yearly !== undefined ? monthly * 12 - yearly : 0;
    const badge = c.txt(`${node}.badge`);
    const current = mine !== undefined && mine === id;
    const act: Act | undefined = paid
      ? (c.has('/checkout') ? { goto: '/checkout', set: annual ? { plan: id, interval } : { plan: id } } : undefined)
      : c.user ? (c.has('/dashboard') ? { goto: '/dashboard' } : undefined) : c.has('/login') ? { goto: '/login' } : undefined;
    const alone = perRow > 1 && i === plans.length - 1 && plans.length % perRow === 1;
    return h('section', { role: 'region', name, node, cls: clsx('flex min-w-0 flex-col', CARD, dense ? 'gap-3' : 'gap-5', alone && perRow === 2 && 'col-span-2'), style: SHADOW },
      h('div', { cls: 'flex min-h-6 flex-wrap items-center justify-between gap-2' },
        h('h2', { role: 'heading', cls: 'text-lg font-semibold' }, name),
        badge && h('span', { node: `${node}.badge`, cls: 'rounded-full px-2.5 py-0.5 text-xs font-medium whitespace-nowrap text-(--color-primary-foreground)' }, badge)),
      h('div', { cls: 'flex flex-col gap-1' },
        h('div', { cls: 'flex flex-wrap items-baseline gap-x-1.5' },
          byYear && paid && perMonth !== undefined && perMonth < monthly && h('span', { cls: clsx('line-through', MUTED, dense ? 'text-sm' : 'text-lg') }, money(monthly)),
          h('span', { cls: clsx('font-semibold tracking-tight', dense ? 'text-3xl' : 'text-4xl') }, perMonth === undefined ? '$—' : money(perMonth)),
          h('span', { cls: clsx('text-sm', MUTED) }, '/mo')),
        h('p', { cls: clsx(dense ? 'text-xs' : 'text-sm', MUTED) }, !paid ? 'Free forever' : byYear ? 'billed yearly' : 'billed monthly'),
        c.on('yearlySavingLine') && saving > 0 && h('p', { cls: clsx('font-medium text-(--color-success)', dense ? 'text-xs' : 'text-sm') }, `Save ${money(saving)} a year`)),
      h('ul', { role: 'list', cls: clsx('flex flex-1 flex-col', dense ? 'gap-1.5 text-xs' : 'gap-2.5 text-sm') },
        list(plan.features).map((f) => h('li', { role: 'listitem', cls: 'flex items-start gap-2' }, icon('check', clsx('shrink-0 text-(--color-primary)', dense ? 'mt-px size-3.5' : 'mt-0.5 size-4')), h('span', { cls: 'min-w-0' }, f)))),
      button(c, { node: `${node}.cta`, full: true, text: current ? 'Current plan' : undefined, disabled: current, act, size: dense && c.vp === 'phone' ? 'sm' : undefined }));
  });
  return [hero,
    h('div', { node: 'pricing.grid', cls: clsx('grid items-stretch', cols, by(c.vp, 'mt-8', 'mt-10', 'mt-12')) }, cards),
    h('p', { node: 'pricing.note', cls: 'mt-8 text-center text-sm' }, c.txt('pricing.note'))];
}

// ───────────────────────────── /checkout ─────────────────────────────

const planLine = (name: string, interval: 'month' | 'year') => `${name} plan · ${interval === 'year' ? 'yearly' : 'monthly'}`;
const priceLine = (amount: number | undefined, interval: 'month' | 'year') => `${amount === undefined ? '$—' : money(amount)} / ${interval}`;

function checkout(c: Ctx): Kid[] {
  const order = orderOf(c.app, c.m);
  const head = h('div', null, pageTitle(c, 'checkout.title'), pageSub(c, 'checkout.subtitle'));
  if (order.status === 'failed') return [head, errorView(c)];
  if (order.status === 'none') return [head, h('div', { cls: clsx('mt-8 flex flex-col items-center gap-3 px-6 py-12 text-center', CARD) },
    h('h2', { role: 'heading', cls: 'text-xl font-semibold' }, 'No plan selected'),
    h('p', { cls: clsx('text-sm', MUTED) }, 'Choose a plan first, then come back to pay.'),
    c.has('/pricing') && button(c, { text: 'See plans', role: 'link', act: { goto: '/pricing' } }))];
  const paying = c.v.paying === true;
  const error = typeof c.v.error === 'string' ? c.v.error : '';
  const pay = `${c.txt('checkout.pay')} ${order.amount === undefined ? '' : money(order.amount)}`.trim();
  const form = h('div', { node: 'checkout.form', cls: clsx('flex min-w-0 flex-col', CARD), style: SHADOW },
    h('h2', { role: 'heading', cls: 'text-base font-semibold' }, 'Payment details'),
    field(c, 'checkout.cardNumber', 'card'),
    h('div', { cls: 'grid grid-cols-2 gap-3' }, field(c, 'checkout.expiry', 'expiry'), field(c, 'checkout.cvc', 'cvc')),
    error && alertBox(error),
    button(c, { node: 'checkout.pay', text: pay, full: true, busy: paying, act: { submit: 'checkout', to: c.has('/checkout/success') ? '/checkout/success' : undefined } }),
    h('p', { cls: 'flex items-center justify-center gap-1.5 text-xs' }, icon('lock', clsx('size-3.5 shrink-0', MUTED)), h('span', { node: 'checkout.secure' }, c.txt('checkout.secure'))));
  const summary = h('div', { node: 'checkout.summary', cls: clsx('flex min-w-0 flex-col gap-4', CARD), style: SHADOW },
    h('h2', { role: 'heading', cls: 'text-base font-semibold' }, 'Order summary'),
    h('div', { cls: 'flex items-baseline justify-between gap-3' },
      h('span', { cls: 'font-medium' }, planLine(order.name, order.interval)),
      h('span', { cls: 'font-medium whitespace-nowrap' }, priceLine(order.amount, order.interval))),
    h('ul', { role: 'list', cls: 'flex flex-col gap-2 text-sm' },
      list(order.plan?.features).map((f) => h('li', { role: 'listitem', cls: clsx('flex items-start gap-2', MUTED) }, icon('check', 'mt-0.5 size-4 shrink-0 text-(--color-primary)'), h('span', null, f)))),
    h('div', { cls: 'flex items-baseline justify-between gap-3 border-t border-(--color-border) pt-4' },
      h('span', { cls: clsx('text-sm', MUTED) }, 'Due today'),
      h('span', { cls: 'text-xl font-semibold tracking-tight' }, order.amount === undefined ? '$—' : money(order.amount))),
    c.has('/pricing') && h('a', { role: 'link', act: { goto: '/pricing' }, cls: 'cursor-pointer text-sm font-medium text-(--color-primary)' }, 'Choose another plan'));
  return [head, h('div', { cls: clsx('mt-8 grid items-start', by(c.vp, 'grid-cols-1 gap-4', 'grid-cols-2 gap-5', 'grid-cols-[minmax(0,1fr)_380px] gap-6')) }, c.vp === 'phone' ? [summary, form] : [form, summary])];
}

function success(c: Ctx): Kid[] {
  const paid = obj(c.v.paid);
  const order = orderOf(c.app, c.m);
  const name = typeof paid.name === 'string' ? paid.name : order.name || 'Pro';
  const interval: 'month' | 'year' = (paid.interval ?? order.interval) === 'year' ? 'year' : 'month';
  const amount = typeof paid.amount === 'number' ? paid.amount : order.amount;
  return [h('div', { cls: clsx('mx-auto flex w-full max-w-[480px] flex-col', by(c.vp, 'py-4', 'py-10', 'py-10')) },
    h('div', { node: 'checkout.success.card', cls: clsx('flex flex-col items-center gap-4 text-center', CARD), style: SHADOW },
      h('span', { cls: 'flex size-12 items-center justify-center rounded-full bg-(--color-success) text-(--color-primary-foreground)' }, icon('check', 'size-6')),
      h('div', { cls: 'flex flex-col gap-1' },
        h('h1', { role: 'heading', node: 'checkout.success.title', cls: 'text-2xl font-semibold tracking-tight' }, c.txt('checkout.success.title')),
        h('p', { cls: 'text-base' }, `Your team is now on the ${name} plan.`),
        h('p', { node: 'checkout.success.text', cls: 'text-sm' }, c.txt('checkout.success.text'))),
      h('div', { node: 'checkout.success.summary', cls: 'flex w-full items-center justify-between gap-3 rounded-md border border-(--color-border) bg-(--color-surface) text-left text-sm' },
        h('span', { cls: 'font-medium' }, planLine(name, interval)),
        h('span', { cls: 'font-medium whitespace-nowrap' }, `${amount === undefined ? '$—' : money(amount)} paid`)),
      button(c, { node: 'checkout.success.cta', full: true, act: c.has('/dashboard') ? { goto: '/dashboard' } : undefined })))];
}

// ───────────────────────────── /dashboard ─────────────────────────────

const ACTIVITY = [
  { who: 'Ana Lopez', what: 'created the project Website refresh', when: '2 hours ago' },
  { who: 'Maya Kovac', what: 'uploaded 3 files to Brand assets', when: '5 hours ago' },
  { who: 'Jon Rus', what: 'closed 4 tasks in Mobile app', when: 'Yesterday' },
  { who: 'Urban L.', what: 'invited Jon Rus to the team', when: '2 days ago' },
];
export const ONBOARDING_STEPS: [id: string, label: string][] = [
  ['invite', 'Invite a teammate'], ['project', 'Create a project'], ['billing', 'Add billing details'], ['profile', 'Complete your profile'],
];

function checklist(c: Ctx): El | false {
  if (c.v.dismissed === true) return false;
  const res = c.get('GET /api/onboarding');
  const fromApi = res.status === 200 ? rowsOf(res.body).filter((s) => s.done === true).map((s) => String(s.step)) : [];
  const done = new Set([...fromApi, ...list(c.v.done)]);
  const count = ONBOARDING_STEPS.filter(([id]) => done.has(id)).length;
  const error = typeof c.v.error === 'string' ? c.v.error : '';
  return h('section', { role: 'region', name: c.txt('dashboard.checklist.title'), node: 'dashboard.checklist', cls: clsx('flex flex-col gap-4', CARD), style: SHADOW },
    h('div', { cls: 'flex items-center justify-between gap-3' },
      cardTitle(c, 'dashboard.checklist.title'),
      res.status === 200 && h('span', { cls: clsx('text-sm', MUTED) }, `${count} of ${ONBOARDING_STEPS.length} done`)),
    res.status !== 200 ? errorView(c, true) : [
      h('div', { role: 'progressbar', name: 'Progress', progress: Math.round((count / ONBOARDING_STEPS.length) * 100), cls: 'h-2 w-full overflow-hidden rounded-full bg-(--color-surface)' },
        h('div', { cls: 'h-full rounded-full bg-(--color-primary)', style: { width: `${(count / ONBOARDING_STEPS.length) * 100}%` } })),
      h('div', { cls: clsx('grid gap-2', by(c.vp, 'grid-cols-1', 'grid-cols-2', 'grid-cols-4')) },
        ONBOARDING_STEPS.map(([id, label]) => h('button', {
          role: 'checkbox', name: label, checked: done.has(id), act: done.has(id) ? undefined : { submit: 'onboarding', with: { step: id } },
          cls: clsx('flex items-center gap-2 rounded-md border border-(--color-border) px-3 py-2.5 text-left text-sm', done.has(id) ? 'bg-(--color-surface) text-(--color-muted)' : 'cursor-pointer bg-(--color-background) font-medium hover:bg-(--color-surface)'),
        }, icon(done.has(id) ? 'circle-check' : 'circle', clsx('size-4 shrink-0', done.has(id) ? 'text-(--color-success)' : MUTED)), h('span', { cls: clsx('min-w-0', done.has(id) && 'line-through') }, label)))),
      error && alertBox(error),
      count === ONBOARDING_STEPS.length && h('div', { cls: 'flex items-center justify-between gap-3' },
        h('span', { cls: 'text-sm font-medium text-(--color-success)' }, 'All done. Your team is ready to go.'),
        button(c, { text: 'Dismiss', variant: 'ghost', size: 'sm', act: { set: { dismissed: true } } })),
    ]);
}

function dashboard(c: Ctx): Kid[] {
  const head = h('div', null, pageTitle(c, 'dashboard.title'), pageSub(c, 'dashboard.subtitle'));
  const res = c.get('GET /api/me');
  if (res.status !== 200) return [head, errorView(c)];
  const team = obj(obj(res.body).team);
  const plan = obj(obj(res.body).plan);
  const stat = (node: NodeId, value: string, hint: string) => h('div', { node, cls: clsx('flex min-w-0 flex-col gap-1', CARD), style: SHADOW },
    h('span', { cls: clsx('text-sm', MUTED) }, c.txt(node, 'label')),
    h('span', { cls: 'text-3xl font-semibold tracking-tight' }, value),
    h('span', { cls: clsx('text-xs', MUTED) }, hint));
  const link = (node: NodeId, to: RoutePath, ic: string) => c.has(to) && h('a', {
    role: 'link', name: c.txt(node), node, act: { goto: to },
    cls: clsx('flex cursor-pointer items-center gap-3 hover:bg-(--color-surface)', CARD), style: SHADOW,
  }, h('span', { cls: 'flex shrink-0 items-center justify-center rounded-md bg-(--color-surface) text-(--color-primary)', style: { width: 'calc(var(--size-control) - 4px)', height: 'calc(var(--size-control) - 4px)' } }, icon(ic, 'size-4')),
    h('span', { cls: 'flex min-w-0 flex-1 flex-col' }, h('span', { cls: 'text-sm font-medium' }, c.txt(node)), h('span', { cls: clsx('text-xs', MUTED) }, c.txt(node, 'description'))),
    icon('chevron-right', clsx('size-4 shrink-0', MUTED)));
  return [head,
    c.on('onboardingChecklist') && h('div', { cls: 'mt-6' }, checklist(c)),
    h('div', { node: 'dashboard.stats', cls: clsx('mt-6 grid', by(c.vp, 'grid-cols-1', 'grid-cols-3', 'grid-cols-3')) },
      stat('dashboard.stat.projects', '12', '2 started this week'),
      stat('dashboard.stat.seats', team.seats_limit === undefined ? '—' : String(team.seats_limit), typeof team.name === 'string' ? `included for ${team.name}` : 'No team yet'),
      stat('dashboard.stat.plan', typeof plan.name === 'string' ? plan.name : 'No plan', plan.price_monthly === undefined ? 'Choose a plan to get started' : `${money(num(plan.price_monthly))} / month`)),
    h('div', { cls: clsx('mt-4 grid items-start gap-4', by(c.vp, 'grid-cols-1', 'grid-cols-2', 'grid-cols-[minmax(0,1fr)_360px]')) },
      h('section', { role: 'region', name: c.txt('dashboard.activity.title'), node: 'dashboard.activity', cls: clsx('flex min-w-0 flex-col gap-3', CARD), style: SHADOW },
        cardTitle(c, 'dashboard.activity.title'),
        h('ul', { role: 'list', cls: 'flex flex-col' }, ACTIVITY.map((a, i) => h('li', { role: 'listitem', cls: clsx('flex items-start gap-3 py-2.5', i > 0 && 'border-t border-(--color-border)') },
          avatar(a.who, 'size-7 text-[11px]'),
          h('div', { cls: 'flex min-w-0 flex-1 flex-col' },
            h('span', { cls: 'text-sm' }, h('span', { cls: 'font-medium' }, a.who), ` ${a.what}`),
            h('span', { cls: clsx('text-xs', MUTED) }, a.when)))))),
      h('div', { node: 'dashboard.links', cls: 'flex min-w-0 flex-col' },
        link('dashboard.link.team', '/settings/team', 'user-plus'),
        link('dashboard.link.billing', '/settings/billing', 'credit-card'),
        link('dashboard.link.pricing', '/pricing', 'layers')))];
}

// ───────────────────────────── /settings/team ─────────────────────────────

function inviteCard(c: Ctx): El {
  const bulk = c.on('bulkInvites');
  const error = typeof c.v.error === 'string' ? c.v.error : '';
  const invalid = list(c.v.invalid);
  const sent = list(c.v.sent);
  const count = parseEmails(c.v.emails).length;
  const role = c.v.role === 'admin' ? 'admin' : 'member';
  const radio = (label: string, value: string) => h('button', {
    role: 'radio', name: label, checked: role === value, act: { set: { role: value } },
    cls: clsx('flex cursor-pointer items-center gap-2 rounded-md border px-3 text-sm font-medium', role === value ? 'border-(--color-primary) text-(--color-foreground)' : 'border-(--color-border) text-(--color-muted)'),
    style: { height: 'var(--size-control)' },
  }, h('span', { cls: clsx('flex size-4 shrink-0 items-center justify-center rounded-full border', role === value ? 'border-(--color-primary)' : 'border-(--color-border)') }, role === value && h('span', { cls: 'size-2 rounded-full bg-(--color-primary)' })), h('span', null, label));
  return h('section', { role: 'region', name: c.txt('team.invite.title'), node: 'team.invite', cls: clsx('flex min-w-0 flex-col gap-4', CARD), style: SHADOW },
    cardTitle(c, 'team.invite.title'),
    bulk ? [
      field(c, 'team.invite.emails', 'emails', 'multiline'),
      h('div', { node: 'team.invite.role', cls: 'flex flex-col gap-1.5' },
        h('span', { cls: 'text-sm font-medium' }, c.txt('team.invite.role', 'label')),
        h('div', { role: 'radiogroup', name: c.txt('team.invite.role', 'label'), cls: 'grid grid-cols-2 gap-2' }, radio('Member', 'member'), radio('Admin', 'admin'))),
    ] : field(c, 'team.invite.email', 'invite'),
    invalid.length > 0 && alertBox(invalid.length === 1 ? 'This email is not valid. Nothing was sent.' : 'These emails are not valid. Nothing was sent.',
      h('ul', { role: 'list', cls: 'flex flex-col' }, invalid.map((e) => h('li', { role: 'listitem', cls: 'font-medium' }, e)))),
    error && alertBox(error),
    button(c, { node: 'team.invite.submit', full: true, text: bulk && count > 0 ? `Send ${count} invite${count === 1 ? '' : 's'}` : undefined, act: { submit: bulk ? 'invites' : 'invite' } }),
    sent.length === 1 && statusBox(h('span', null, `Invite sent to ${sent[0]}`)),
    sent.length > 1 && statusBox(h('span', { cls: 'font-medium' }, `${sent.length} invites sent`), sent.map((e) => h('span', null, `Invite sent to ${e}`))));
}

function pendingCard(c: Ctx): El {
  const res = c.get('GET /api/team/invites');
  const revoked = list(c.v.revoked);
  const resent = list(c.v.resent);
  const stored = res.status === 200 ? rowsOf(res.body) : [];
  // Invites sent from this screen (kept in `vars.invited`) are waiting too, until the screen is left.
  const sentNow = rowsOf(c.v.invited ?? null).filter((x) => !stored.some((i) => i.email === x.email)).map((x): Row => ({ id: `new:${String(x.email)}`, email: x.email ?? '', role: x.role ?? 'member', created_at: null }));
  const invites = res.status === 200 ? [...stored, ...sentNow].filter((i) => !revoked.includes(String(i.id))) : [];
  return h('section', { role: 'region', name: c.txt('team.pending.title'), node: 'team.pending', cls: clsx('flex min-w-0 flex-col gap-2', CARD), style: SHADOW },
    h('div', { cls: 'flex items-center justify-between gap-3' }, cardTitle(c, 'team.pending.title'), res.status === 200 && h('span', { cls: clsx('text-sm', MUTED) }, `${invites.length} waiting`)),
    res.status !== 200 ? errorView(c, true)
    : !invites.length ? h('p', { cls: clsx('py-4 text-sm', MUTED) }, 'No pending invites')
    : h('div', { cls: 'flex flex-col' }, invites.map((inv, i) => {
        const id = String(inv.id);
        const email = String(inv.email ?? '');
        return h('div', { role: 'region', name: email, cls: clsx('flex items-center gap-3 py-2.5', c.vp === 'phone' && 'flex-wrap', i > 0 && 'border-t border-(--color-border)') },
          h('span', { cls: clsx('flex size-8 shrink-0 items-center justify-center rounded-full bg-(--color-surface)', MUTED) }, icon('mail', 'size-4')),
          h('div', { cls: 'flex min-w-0 flex-1 flex-col' },
            h('span', { cls: 'truncate text-sm font-medium' }, email),
            h('span', { cls: clsx('text-xs', MUTED) }, resent.includes(id) ? 'Invite sent again' : `${cap(String(inv.role ?? 'member'))} · invited ${inv.created_at === null ? 'just now' : day(inv.created_at).replace(/, \d{4}$/, '')}`)),
          h('div', { cls: 'flex shrink-0 items-center gap-1' },
            button(c, { text: 'Resend', variant: 'ghost', size: 'sm', act: { set: { resent: [...resent.filter((x) => x !== id), id] } } }),
            button(c, { text: 'Revoke', variant: 'ghost', size: 'sm', act: { set: { revoked: [...revoked, id] } } })));
      })));
}

function team(c: Ctx): Kid[] {
  const head = h('div', null, pageTitle(c, 'team.title'), pageSub(c, 'team.subtitle'));
  const res = c.get('GET /api/team/members');
  if (res.status !== 200) return [head, errorView(c)];
  const members = rowsOf(res.body);
  const limit = obj(obj(c.get('GET /api/me').body).team).seats_limit;
  const membersCard = h('section', { role: 'region', name: c.txt('team.members.title'), node: 'team.members', cls: clsx('flex min-w-0 flex-col gap-2', CARD), style: SHADOW },
    h('div', { cls: 'flex items-center justify-between gap-3' },
      cardTitle(c, 'team.members.title'),
      h('span', { cls: clsx('text-sm', MUTED) }, limit === undefined ? `${members.length} ${members.length === 1 ? 'person' : 'people'}` : `${members.length} of ${String(limit)} seats used`)),
    !members.length ? h('p', { cls: clsx('py-4 text-sm', MUTED) }, 'No members yet')
    : h('ul', { role: 'list', cls: 'flex flex-col' }, members.map((mb, i) => h('li', { role: 'listitem', cls: clsx('flex items-center gap-3 py-2.5', i > 0 && 'border-t border-(--color-border)') },
        avatar(String(mb.name ?? '')),
        h('div', { cls: 'flex min-w-0 flex-1 flex-col' },
          h('span', { cls: 'flex items-center gap-2 text-sm font-medium' }, h('span', { cls: 'truncate' }, String(mb.name ?? '')), mb.user_id === c.user && h('span', { cls: clsx('text-xs font-normal', MUTED) }, 'You')),
          h('span', { cls: clsx('truncate text-xs', MUTED) }, String(mb.email ?? ''))),
        pill(cap(String(mb.role ?? 'member')), mb.role === 'admin' ? 'primary' : 'muted')))));
  const left = h('div', { cls: 'flex min-w-0 flex-col gap-4' }, membersCard, c.on('pendingInvites') && pendingCard(c));
  return [head, h('div', { cls: clsx('mt-6 grid items-start gap-4', by(c.vp, 'grid-cols-1', 'grid-cols-2', 'grid-cols-[minmax(0,1fr)_360px]')) }, left, inviteCard(c))];
}

// ───────────────────────────── /settings/billing ─────────────────────────────

function billing(c: Ctx): Kid[] {
  const head = h('div', null, pageTitle(c, 'billing.title'), pageSub(c, 'billing.subtitle'));
  const me = c.get('GET /api/me');
  if (me.status !== 200) return [head, errorView(c)];
  const plan = obj(obj(me.body).plan);
  const team = obj(obj(me.body).team);
  const res = c.get('GET /api/billing/invoices');
  const invoices = res.status === 200 ? rowsOf(res.body) : [];
  return [head,
    h('section', { role: 'region', name: 'Current plan', node: 'billing.plan', cls: clsx('mt-6 flex gap-4', by(c.vp, 'flex-col', 'flex-row items-center justify-between', 'flex-row items-center justify-between'), CARD), style: SHADOW },
      h('div', { cls: 'flex min-w-0 flex-col gap-1' },
        h('span', { cls: clsx('text-sm', MUTED) }, 'Current plan'),
        h('div', { cls: 'flex flex-wrap items-baseline gap-x-3' },
          h('h2', { role: 'heading', cls: 'text-2xl font-semibold tracking-tight' }, typeof plan.name === 'string' ? plan.name : 'No plan'),
          plan.price_monthly !== undefined && h('span', { cls: 'text-base font-medium' }, `${money(num(plan.price_monthly))} / month`)),
        h('span', { cls: clsx('text-sm', MUTED) }, list(plan.features).join(' · ') || (typeof team.name === 'string' ? `${team.name} has no plan yet.` : 'Choose a plan to get started.'))),
      button(c, { node: 'billing.change', act: c.has('/pricing') ? { goto: '/pricing' } : undefined })),
    h('section', { role: 'region', name: c.txt('billing.invoices.title'), node: 'billing.invoices', cls: clsx('mt-4 flex flex-col gap-2', CARD), style: SHADOW },
      cardTitle(c, 'billing.invoices.title'),
      res.status !== 200 ? errorView(c, true)
      : !invoices.length ? h('p', { cls: clsx('py-4 text-sm', MUTED) }, 'No invoices yet')
      : h('ul', { role: 'list', cls: 'flex flex-col' }, invoices.map((inv, i) => h('li', { role: 'listitem', cls: clsx('flex items-center gap-3 py-2.5 text-sm', i > 0 && 'border-t border-(--color-border)') },
          h('span', { cls: clsx('flex size-8 shrink-0 items-center justify-center rounded-md bg-(--color-surface)', MUTED) }, icon('receipt', 'size-4')),
          h('div', { cls: 'flex min-w-0 flex-1 flex-col' },
            h('span', { cls: 'font-medium' }, String(inv.id ?? '').toUpperCase()),
            h('span', { cls: clsx('text-xs', MUTED) }, day(inv.issued_at))),
          h('span', { cls: 'font-medium' }, money(num(inv.amount))),
          h('span', { cls: 'flex w-[76px] shrink-0 justify-end' }, pill(cap(String(inv.status ?? '')), inv.status === 'paid' ? 'success' : 'muted'))))))];
}

// ───────────────────────────── /usage ─────────────────────────────

function usage(c: Ctx): Kid[] {
  const head = h('div', null, pageTitle(c, 'usage.title'), pageSub(c, 'usage.subtitle'));
  const res = c.get('GET /api/usage');
  if (res.status !== 200) return [head, errorView(c)];
  const body = obj(res.body);
  const meter = (node: NodeId, key: string, unit: string) => {
    const x = obj(body[key]);
    const used = num(x.used);
    const limit = num(x.limit);
    const pct = limit > 0 ? Math.min(100, Math.round((used / limit) * 100)) : 0;
    const label = c.txt(node, 'label');
    return h('section', { role: 'region', name: label, node, cls: clsx('flex min-w-0 flex-col gap-3', CARD), style: SHADOW },
      h('div', { cls: 'flex items-center justify-between gap-2' }, h('h2', { role: 'heading', cls: clsx('text-sm font-medium', MUTED) }, label), h('span', { cls: clsx('text-xs font-medium', pct >= 90 ? 'text-(--color-danger)' : MUTED) }, `${pct}%`)),
      h('div', { cls: 'flex flex-wrap items-baseline gap-x-1.5' },
        h('span', { cls: 'text-3xl font-semibold tracking-tight' }, used.toLocaleString('en-US')),
        h('span', { cls: clsx('text-sm', MUTED) }, `of ${limit.toLocaleString('en-US')} ${String(x.unit ?? unit)}`)),
      h('div', { role: 'progressbar', name: label, progress: pct, cls: 'h-2 w-full overflow-hidden rounded-full bg-(--color-surface)' },
        h('div', { cls: clsx('h-full rounded-full', pct >= 90 ? 'bg-(--color-danger)' : 'bg-(--color-primary)'), style: { width: `${pct}%` } })));
  };
  return [head, h('div', { node: 'usage.meters', cls: clsx('mt-6 grid', by(c.vp, 'grid-cols-1', 'grid-cols-2', 'grid-cols-3')) },
    meter('usage.meter.seats', 'seats', 'seats'), meter('usage.meter.storage', 'storage', 'GB'), meter('usage.meter.apiCalls', 'apiCalls', 'calls'))];
}

// ───────────────────────────── / (starter projects) ─────────────────────────────

function home(c: Ctx): Kid[] {
  const to = ['/pricing', '/login', '/dashboard'].find((r) => c.has(r));
  const feature = (node: NodeId, ic: string) => h('div', { node, cls: clsx('flex min-w-0 flex-col gap-2', CARD), style: SHADOW },
    h('span', { cls: 'flex size-9 items-center justify-center rounded-md bg-(--color-surface) text-(--color-primary)' }, icon(ic, 'size-4')),
    h('h3', { role: 'heading', cls: 'text-base font-semibold' }, c.txt(node)),
    h('p', { cls: clsx('text-sm', MUTED) }, c.txt(node, 'description')));
  return [
    h('section', { node: 'home.hero', cls: 'flex flex-col' },
      h('h1', { role: 'heading', node: 'home.title', cls: clsx('max-w-[720px] font-semibold tracking-tight', by(c.vp, 'text-3xl', 'text-4xl', 'text-5xl')) }, c.txt('home.title')),
      h('p', { node: 'home.subtitle', cls: clsx('max-w-[560px]', by(c.vp, 'text-base', 'text-lg', 'text-lg')) }, c.txt('home.subtitle')),
      h('div', { cls: 'mt-2' }, button(c, { node: 'home.cta', act: to ? { goto: to } : undefined }))),
    h('div', { node: 'home.features', cls: clsx('grid', by(c.vp, 'grid-cols-1', 'grid-cols-2', 'grid-cols-3')) },
      feature('home.feature.1', 'rocket'), feature('home.feature.2', 'sparkles'), feature('home.feature.3', 'shield-check')),
    h('footer', { role: 'contentinfo', chrome: true, cls: 'mt-12 border-t border-(--color-border) pt-6 text-center text-sm' }, h('span', { node: 'home.footer' }, c.txt('home.footer')))];
}

// ───────────────────────────── other ─────────────────────────────

function notFound(c: Ctx): Kid[] {
  const signedIn = c.user !== null;
  const back = Object.entries(c.spec.routes).find(([, r]) => r.nav && (signedIn || r.auth === 'public')) ?? Object.entries(c.spec.routes)[0];
  return [h('div', { cls: 'mx-auto flex max-w-[420px] flex-col items-center gap-3 py-16 text-center' },
    h('span', { cls: clsx('flex size-11 items-center justify-center rounded-full bg-(--color-surface)', MUTED) }, icon('search-x', 'size-5')),
    h('h1', { role: 'heading', cls: 'text-2xl font-semibold tracking-tight' }, 'Page not found'),
    h('p', { cls: clsx('text-sm', MUTED) }, `There is no screen at ${c.m.route} in this version of the app.`),
    back && h('div', { cls: 'mt-1' }, button(c, { text: `Go to ${back[1].title}`, role: 'link', act: { goto: back[0] } })))];
}
/** A screen the spec has but the simulated app has no content for (a route a ticket just added). */
function placeholder(c: Ctx, title: string): Kid[] {
  return [h('div', null,
    h('h1', { role: 'heading', cls: 'text-3xl font-semibold tracking-tight' }, title),
    h('p', { cls: clsx('mt-1 text-base', MUTED) }, 'This screen is new. Its content has not been built yet.'))];
}

const SCREENS: Record<RoutePath, { body: (c: Ctx) => Kid[]; surface?: boolean; minimal?: boolean }> = {
  '/': { body: home },
  '/login': { body: login, surface: true, minimal: true },
  '/pricing': { body: pricing },
  '/checkout': { body: checkout, surface: true },
  '/checkout/success': { body: success, surface: true },
  '/dashboard': { body: dashboard, surface: true },
  '/settings/team': { body: team, surface: true },
  '/settings/billing': { body: billing, surface: true },
  '/usage': { body: usage, surface: true },
};
/** Routes the simulated app has a screen for. */
export const SCREEN_ROUTES: RoutePath[] = Object.keys(SCREENS);
/** The moment before any screen is open (a test run starts here). */
export const BLANK: RoutePath = 'about:blank';

/** Editable props that work the same on every element: hidden, padding, gap, radius, colour, align, highlighted. */
function applyNodeProps(c: Ctx, root: El): void {
  const visit = (el: El) => {
    if (el.node) {
      const p = c.props(el.node);
      const s: Record<string, string | number> = {};
      // A section's padding is its breathing room above and below (halved on a phone); a card's is all round.
      if (typeof p.padding === 'number') {
        if (nodeMeta(el.node).kind === 'section') s.paddingTop = s.paddingBottom = c.vp === 'phone' ? p.padding / 2 : p.padding;
        else s.padding = p.padding;
      }
      if (typeof p.gap === 'number') s.gap = p.gap;
      if (typeof p.radius === 'number') s.borderRadius = p.radius;
      if (typeof p.color === 'string') s[nodeMeta(el.node).kind === 'badge' ? 'backgroundColor' : 'color'] = `var(${p.color})`;
      if (typeof p.align === 'string') {
        s.textAlign = p.align;
        s.alignItems = p.align === 'left' ? 'flex-start' : p.align === 'right' ? 'flex-end' : 'center';
      }
      if (p.highlighted === true) {
        s.borderColor = 'var(--color-primary)';
        s.boxShadow = '0 0 0 1px var(--color-primary), 0 14px 30px -16px rgb(0 0 0 / 0.3)';
      }
      if (p.hidden === true) el.hidden = true;
      if (Object.keys(s).length) el.style = { ...(el.style ?? {}), ...s };
    }
    if (el.children) for (const k of el.children) visit(k);
  };
  visit(root);
}

/** The whole screen of a moment, including the app's header. Pure: same arguments, same tree. */
export function render(app: App, m: Moment): El {
  const c = ctx(app, m);
  let root: El;
  if (m.route === BLANK) root = h('div', { cls: 'min-h-full w-full shrink-0 grow bg-(--color-background)', style: tokenStyle(app.spec) });
  else {
    const route = app.spec.routes[m.route];
    const screen = route ? SCREENS[m.route] : undefined;
    root = !route ? shell(c, notFound(c)) : screen ? shell(c, screen.body(c), screen) : shell(c, placeholder(c, route.title), { surface: true });
  }
  applyNodeProps(c, root);
  return root;
}
