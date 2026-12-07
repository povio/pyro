/**
 * UI elements of the simulated app: every element a designer can select, with its label, kind,
 * the screen it is on and its editable props as they are on main.
 * Owned by the simulated app (sim/app). The world merges EXTRA_NODES into the app on main.
 *
 * This file imports nothing from the world (the world imports it).
 */
import type { FeatureId, Json, NodeId, NodeProps, RoutePath, StateId } from '@/model/types';

export type NodeKind = 'text' | 'button' | 'card' | 'grid' | 'badge' | 'input' | 'section' | 'image' | 'list' | 'nav';
export interface FieldDef {
  key: string;
  label: string;
  type: 'text' | 'number' | 'boolean' | 'choice' | 'token';
  min?: number;
  max?: number;
  step?: number;
  /** choice: the values. token: the token names to pick from. */
  options?: string[];
  unit?: string;
  /** What an unset value means, to show while the field is empty: a card's radius comes "From the theme". */
  empty?: string;
}
export interface NodeMeta {
  id: NodeId;
  label: string;
  kind: NodeKind;
  /** The screen it is on. '*' = every screen (header, shared error view). */
  route: RoutePath | '*';
  fields: FieldDef[];
  /** It exists only where this feature is on. */
  feature?: FeatureId;
  /** It shows only in this state. */
  state?: StateId;
  /** For '*' nodes: a screen where it can be seen. */
  example?: RoutePath;
}

const FG = '--color-foreground';
const MUTED = '--color-muted';
const title = (text: string): NodeProps => ({ text, color: FG });
const sub = (text: string): NodeProps => ({ text, color: MUTED });
/** A card has no `radius` of its own: its corners come from the theme (`--radius-lg`) until someone sets one. */
const card = (padding: number, more: NodeProps = {}): NodeProps => ({ ...more, padding, highlighted: false });
const btn = (text: string, variant: 'primary' | 'outline' | 'ghost', size: 'sm' | 'md' | 'lg' = 'md'): NodeProps => ({ text, variant, size });
const input = (label: string, placeholder: string): NodeProps => ({ label, placeholder });

type When = { feature?: FeatureId; state?: StateId; example?: RoutePath };
type Def = [label: string, kind: NodeKind, props: NodeProps, when?: When];

/**
 * Every node of the app, by screen. `props` are the values the code falls back to, so a spec
 * that lacks a node (a starter project) still renders. For the contract nodes they repeat the
 * world's CONTRACT_NODES (a test keeps the two equal) and add the props the world leaves out.
 */
const DEFS: Record<RoutePath | '*', Record<NodeId, Def>> = {
  '*': {
    'app.header': ['Header', 'section', {}, { example: '/dashboard' }],
    'app.logo': ['Logo', 'text', { text: 'Acme' }, { example: '/dashboard' }],
    'app.nav': ['Navigation', 'nav', { gap: 4 }, { example: '/dashboard' }],
    'app.signin': ['Sign in button', 'button', btn('Sign in', 'outline', 'sm'), { example: '/pricing' }],
    'app.error.title': ['Error title', 'text', title('Something went wrong'), { state: 'server-error', example: '/pricing' }],
    'app.error.text': ['Error text', 'text', sub('We could not load this. Please try again.'), { state: 'server-error', example: '/pricing' }],
    'app.error.retry': ['Try again button', 'button', btn('Try again', 'outline'), { state: 'server-error', example: '/pricing' }],
  },
  '/login': {
    'login.card': ['Sign-in card', 'card', card(32)],
    'login.title': ['Title', 'text', title('Sign in to Acme')],
    'login.subtitle': ['Subtitle', 'text', sub('Welcome back. Enter your details to continue.')],
    'login.email': ['Email field', 'input', input('Email', 'you@company.com')],
    'login.password': ['Password field', 'input', input('Password', 'Your password')],
    'login.submit': ['Sign in button', 'button', btn('Sign in', 'primary')],
  },
  '/pricing': {
    'pricing.hero': ['Intro', 'section', { align: 'center', gap: 12 }],
    'pricing.title': ['Title', 'text', title('Simple pricing for every team')],
    'pricing.subtitle': ['Subtitle', 'text', sub('Start free. Upgrade when your team grows.')],
    'pricing.toggle': ['Monthly / Yearly switch', 'section', { monthly: 'Monthly', yearly: 'Yearly' }, { feature: 'annualBilling' }],
    'pricing.grid': ['Plan cards', 'grid', { gap: 24 }],
    'pricing.card.starter': ['Starter card', 'card', card(24)],
    'pricing.card.pro': ['Pro card', 'card', { padding: 24, highlighted: true }],
    'pricing.card.team': ['Team card', 'card', card(24)],
    'pricing.card.pro.badge': ['Pro badge', 'badge', { text: 'Most popular', hidden: false, color: '--color-primary' }],
    'pricing.card.starter.cta': ['Starter button', 'button', btn('Start free', 'outline')],
    'pricing.card.pro.cta': ['Pro button', 'button', btn('Upgrade to Pro', 'primary')],
    'pricing.card.team.cta': ['Team button', 'button', btn('Talk to sales', 'outline')],
    'pricing.note': ['Footnote', 'text', sub('Prices in USD. Change or cancel your plan at any time.')],
    'pricing.empty.title': ['Empty state title', 'text', title('No plans available'), { state: 'no-plans' }],
    'pricing.empty.cta': ['Empty state link', 'button', btn('Contact sales', 'outline'), { state: 'no-plans' }],
  },
  '/checkout': {
    'checkout.title': ['Title', 'text', title('Checkout')],
    'checkout.subtitle': ['Subtitle', 'text', sub('One step left. You can change or cancel your plan at any time.')],
    'checkout.form': ['Payment card', 'card', card(24, { gap: 16 })],
    'checkout.cardNumber': ['Card number field', 'input', input('Card number', '1234 1234 1234 1234')],
    'checkout.expiry': ['Expiry field', 'input', input('Expiry', 'MM / YY')],
    'checkout.cvc': ['CVC field', 'input', input('CVC', '123')],
    'checkout.pay': ['Pay button', 'button', btn('Pay', 'primary')],
    'checkout.secure': ['Security note', 'text', sub('Payments are encrypted and processed securely.')],
    'checkout.summary': ['Order summary', 'card', card(24)],
  },
  '/checkout/success': {
    'checkout.success.card': ['Confirmation card', 'card', card(32)],
    'checkout.success.title': ['Title', 'text', title('Payment complete')],
    'checkout.success.text': ['Text', 'text', sub('Thank you. Your receipt is on its way to your inbox.')],
    'checkout.success.summary': ['Receipt', 'card', { padding: 16 }],
    'checkout.success.cta': ['Dashboard button', 'button', btn('Go to dashboard', 'primary')],
  },
  '/dashboard': {
    'dashboard.title': ['Title', 'text', title('Welcome back')],
    'dashboard.subtitle': ['Subtitle', 'text', sub('Here is what is happening with your team.')],
    'dashboard.checklist': ['Get started card', 'card', card(20), { feature: 'onboardingChecklist' }],
    'dashboard.checklist.title': ['Get started title', 'text', title('Get started'), { feature: 'onboardingChecklist' }],
    'dashboard.stats': ['Stats', 'grid', { gap: 16 }],
    'dashboard.stat.projects': ['Projects stat', 'card', card(20, { label: 'Active projects' })],
    'dashboard.stat.seats': ['Seats stat', 'card', card(20, { label: 'Team seats' })],
    'dashboard.stat.plan': ['Plan stat', 'card', card(20, { label: 'Current plan' })],
    'dashboard.activity': ['Recent activity', 'card', card(20)],
    'dashboard.activity.title': ['Activity title', 'text', title('Recent activity')],
    'dashboard.links': ['Shortcuts', 'list', { gap: 12 }],
    'dashboard.link.team': ['Team shortcut', 'card', { text: 'Invite your team', description: 'Add teammates and set their roles.', padding: 16 }],
    'dashboard.link.billing': ['Billing shortcut', 'card', { text: 'Billing and invoices', description: 'See your plan and past invoices.', padding: 16 }],
    'dashboard.link.pricing': ['Pricing shortcut', 'card', { text: 'Compare plans', description: 'Find the plan that fits your team.', padding: 16 }],
  },
  '/settings/team': {
    'team.title': ['Title', 'text', title('Team')],
    'team.subtitle': ['Subtitle', 'text', sub('Manage who has access to your workspace.')],
    'team.members': ['Members card', 'card', card(20)],
    'team.members.title': ['Members title', 'text', title('Members')],
    'team.invite': ['Invite card', 'card', card(20)],
    'team.invite.title': ['Invite title', 'text', title('Invite a teammate')],
    'team.invite.email': ['Email field', 'input', input('Email', 'name@company.com')],
    'team.invite.emails': ['Emails field', 'input', input('Emails', 'ana@company.com, jon@company.com'), { feature: 'bulkInvites' }],
    'team.invite.role': ['Role picker', 'section', { label: 'Role' }, { feature: 'bulkInvites' }],
    'team.invite.submit': ['Invite button', 'button', btn('Send invite', 'outline')],
    'team.pending': ['Pending invites card', 'card', card(20), { feature: 'pendingInvites' }],
    'team.pending.title': ['Pending invites title', 'text', title('Pending invites'), { feature: 'pendingInvites' }],
  },
  '/settings/billing': {
    'billing.title': ['Title', 'text', title('Billing')],
    'billing.subtitle': ['Subtitle', 'text', sub('Your plan and invoices.')],
    'billing.plan': ['Current plan card', 'card', card(24)],
    'billing.change': ['Change plan button', 'button', btn('Change plan', 'outline')],
    'billing.invoices': ['Invoices card', 'card', card(20)],
    'billing.invoices.title': ['Invoices title', 'text', title('Invoices')],
  },
  '/usage': {
    'usage.title': ['Title', 'text', title('Usage')],
    'usage.subtitle': ['Subtitle', 'text', sub('What your team has used in this billing period.')],
    'usage.meters': ['Meters', 'grid', { gap: 16 }],
    'usage.meter.seats': ['Seats meter', 'card', card(20, { label: 'Seats' })],
    'usage.meter.storage': ['Storage meter', 'card', card(20, { label: 'Storage' })],
    'usage.meter.apiCalls': ['API calls meter', 'card', card(20, { label: 'API calls' })],
  },
  '/': {
    'home.hero': ['Hero', 'section', { align: 'center', padding: 64, gap: 16 }],
    'home.title': ['Title', 'text', title('Build something people love')],
    'home.subtitle': ['Subtitle', 'text', sub('A clean starting point for your next product. Edit this page, add screens and ship.')],
    'home.cta': ['Main button', 'button', btn('Get started', 'primary', 'lg')],
    'home.features': ['Feature cards', 'grid', { gap: 24 }],
    'home.feature.1': ['Feature 1', 'card', card(24, { text: 'Ready on day one', description: 'Sign-in, billing and a dashboard are already wired up.' })],
    'home.feature.2': ['Feature 2', 'card', card(24, { text: 'Yours to shape', description: 'Every screen, colour and word can be changed in Studio.' })],
    'home.feature.3': ['Feature 3', 'card', card(24, { text: 'Tested as you go', description: 'Each change is checked by the tests your team already runs.' })],
    'home.footer': ['Footer', 'text', sub('Acme, Inc. All rights reserved.')],
  },
};

/** The ids the world owns (CONTRACT_NODES in sim/world/base.ts) and the props it sets for them. */
const CONTRACT: Record<NodeId, string[]> = {
  'pricing.title': ['text'], 'pricing.subtitle': ['text'], 'pricing.grid': ['gap'],
  'pricing.card.starter': ['padding'], 'pricing.card.pro': ['padding', 'highlighted'], 'pricing.card.team': ['padding'],
  'pricing.card.pro.badge': ['text', 'hidden'],
  'pricing.card.starter.cta': ['text', 'variant'], 'pricing.card.pro.cta': ['text', 'variant'], 'pricing.card.team.cta': ['text', 'variant'],
  'checkout.title': ['text'], 'checkout.pay': ['text', 'variant'],
  'team.title': ['text'], 'team.invite.submit': ['text', 'variant'],
  'dashboard.title': ['text'], 'login.submit': ['text', 'variant'],
};
export const CONTRACT_NODE_IDS: NodeId[] = Object.keys(CONTRACT);

const ALL: Record<NodeId, { route: RoutePath | '*'; def: Def }> = {};
for (const [route, defs] of Object.entries(DEFS)) for (const [id, def] of Object.entries(defs)) ALL[id] = { route, def };

/** The props every node falls back to when the spec does not set them. */
export const NODE_DEFAULTS: Record<NodeId, NodeProps> = Object.fromEntries(Object.entries(ALL).map(([id, x]) => [id, x.def[2]]));

const pick = (route: (r: string) => boolean): Record<NodeId, NodeProps> =>
  Object.fromEntries(Object.entries(ALL).filter(([id, x]) => route(x.route) && !(id in CONTRACT)).map(([id, x]) => [id, x.def[2]]));

/** Editable props of the extra elements, as they are on main. */
export const EXTRA_NODES: Record<NodeId, NodeProps> = pick((r) => r !== '/');
/** The home screen of a starter project (route '/'), with the texts a new project starts with. */
export const HOME_NODES: Record<NodeId, NodeProps> = pick((r) => r === '/');

const FE = 'apps/fe/src/';
/** Source file per node-id prefix (longest prefix wins), like NODE_FILES in sim/world/base.ts. */
export const EXTRA_NODE_FILES: Record<string, string> = {
  'app.': FE + 'components/AppShell.tsx',
  'app.error': FE + 'components/ErrorState.tsx',
  'pricing.toggle': FE + 'routes/pricing/BillingToggle.tsx',
  'checkout.summary': FE + 'routes/checkout/OrderSummary.tsx',
  'checkout.success': FE + 'routes/checkout/success.tsx',
  'dashboard.checklist': FE + 'routes/dashboard/OnboardingChecklist.tsx',
  'team.pending': FE + 'routes/settings/PendingInvites.tsx',
  'billing.': FE + 'routes/settings/billing.tsx',
  'usage.': FE + 'routes/usage.tsx',
  'home.': FE + 'routes/index.tsx',
};

export const COLOR_TOKENS = ['--color-foreground', '--color-muted', '--color-primary', '--color-success', '--color-danger'];
const FIELDS: Record<string, Omit<FieldDef, 'key'>> = {
  text: { label: 'Text', type: 'text' },
  label: { label: 'Label', type: 'text' },
  description: { label: 'Description', type: 'text' },
  placeholder: { label: 'Placeholder', type: 'text' },
  monthly: { label: 'Monthly label', type: 'text' },
  yearly: { label: 'Yearly label', type: 'text' },
  variant: { label: 'Style', type: 'choice', options: ['primary', 'outline', 'ghost'] },
  size: { label: 'Size', type: 'choice', options: ['sm', 'md', 'lg'] },
  align: { label: 'Align', type: 'choice', options: ['left', 'center', 'right'] },
  color: { label: 'Colour', type: 'token', options: COLOR_TOKENS },
  padding: { label: 'Padding', type: 'number', min: 0, max: 96, step: 2, unit: 'px' },
  gap: { label: 'Gap', type: 'number', min: 0, max: 64, step: 2, unit: 'px' },
  // Unset on every card of main: the corners then follow the theme's --radius-lg. A number here overrides the theme for that one card.
  radius: { label: 'Corner radius', type: 'number', min: 0, max: 40, step: 1, unit: 'px', empty: 'From the theme' },
  highlighted: { label: 'Highlighted', type: 'boolean' },
  hidden: { label: 'Hidden', type: 'boolean' },
};
const fieldFor = (key: string, value: Json): FieldDef => {
  const known = FIELDS[key];
  if (known) return { key, ...known };
  const label = key.charAt(0).toUpperCase() + key.slice(1);
  return { key, label, type: typeof value === 'number' ? 'number' : typeof value === 'boolean' ? 'boolean' : 'text' };
};
const fieldsOf = (props: NodeProps, kind?: NodeKind): FieldDef[] => {
  const keys = Object.keys(props);
  // Every card can be given its own corner radius, though none has one to start with.
  if (kind === 'card' && !keys.includes('radius')) keys.splice(keys.includes('padding') ? keys.indexOf('padding') + 1 : keys.length, 0, 'radius');
  if (!keys.includes('hidden')) keys.push('hidden');
  return keys.map((k) => fieldFor(k, props[k] ?? (k === 'radius' ? 0 : false)));
};

const cap = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);
/** Plan cards of plans the catalogue does not know (a new row in `plans`). */
function planNode(id: NodeId): { def: Def; route: RoutePath } | undefined {
  const m = /^pricing\.card\.([^.]+)(?:\.(cta|badge))?$/.exec(id);
  if (!m) return undefined;
  const name = cap(m[1]);
  if (m[2] === 'cta') return { route: '/pricing', def: [`${name} button`, 'button', btn(`Choose ${name}`, 'outline')] };
  if (m[2] === 'badge') return { route: '/pricing', def: [`${name} badge`, 'badge', { text: '', hidden: false, color: '--color-primary' }] };
  return { route: '/pricing', def: [`${name} card`, 'card', card(24)] };
}

/** What the code falls back to for a node, known or not. */
export function nodeDefaults(id: NodeId): NodeProps {
  return NODE_DEFAULTS[id] ?? planNode(id)?.def[2] ?? {};
}

/** The catalogue entry of a node, for the inspector and the Layers panel. Unknown ids get a plain entry. */
export function nodeMeta(id: NodeId): NodeMeta {
  const known = ALL[id] ?? planNode(id);
  if (!known) return { id, label: id, kind: 'section', route: '*', fields: fieldsOf({}) };
  const [label, kind, props, when] = known.def;
  return { id, label, kind, route: known.route, fields: fieldsOf(props, kind), ...(when ?? {}) };
}

/** Every node id the catalogue knows, in screen order. */
export const NODE_IDS: NodeId[] = Object.keys(ALL);
/** The nodes of one screen ('*' = the shared ones). */
export function nodesOf(route: RoutePath | '*'): NodeId[] {
  return Object.keys(DEFS[route] ?? {});
}

/** A node's props as the given app has them: what the spec sets, over what the code falls back to. */
export function nodeProps(spec: { nodes: Record<NodeId, NodeProps> }, id: NodeId): NodeProps {
  const own = spec.nodes[id];
  const base = nodeDefaults(id);
  return own ? { ...base, ...own } : base;
}
