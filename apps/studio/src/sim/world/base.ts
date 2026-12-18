/**
 * The demo app "Acme web" as it is on main. Prose version: sim/WORLD.md.
 * Every fact about the demo app lives here once. Modes read it through the store.
 */
import { EXTRA_NODES } from '@/sim/app/nodes';
import { setAt } from '@/model/spec';
import type { ApiSpec, AppSpec, Board, CanvasPage, DataSpec, NodeId, NodeProps, Person, Row, RouteSpec, StateDef, TestPlan, TestStep, StepAction, Demo } from '@/model/types';

export const ME = 'u-urban';
export const PEOPLE: Person[] = [
  { id: 'u-urban', name: 'Urban L.', initials: 'UL', role: 'Developer', color: '#2f6bff' },
  { id: 'u-ana', name: 'Ana Lopez', initials: 'AL', role: 'Product', color: '#7c3aed' },
  { id: 'u-maya', name: 'Maya Kovac', initials: 'MK', role: 'Design', color: '#e8590c' },
  { id: 'u-jon', name: 'Jon Rus', initials: 'JR', role: 'QA', color: '#14803d' },
];

export const BOARD: Board = {
  key: 'ACME',
  title: 'Acme web',
  url: 'https://boards.povio.dev/b/acme',
  columns: [
    { id: 'c-todo', title: 'To Do', statusGroup: 'todo', color: '#8b93a1' },
    { id: 'c-planning', title: 'Planning', statusGroup: 'todo', color: '#7c3aed' },
    { id: 'c-progress', title: 'In Progress', statusGroup: 'in_progress', color: '#2f6bff' },
    { id: 'c-review', title: 'Review', statusGroup: 'in_progress', color: '#e8590c' },
    { id: 'c-done', title: 'Done', statusGroup: 'done', color: '#14803d' },
  ],
  milestones: [
    { id: 'm-24', name: 'Release 2.4', phase: 'Q1 growth' },
    { id: 'm-25', name: 'Release 2.5', phase: 'Q1 growth' },
  ],
};

export const FE = 'apps/fe/src/';
export const BE = 'apps/robodev-be/src/api/';

export const ROUTES: Record<string, RouteSpec> = {
  '/login': { title: 'Sign in', file: FE + 'routes/login.tsx', auth: 'public' },
  '/pricing': { title: 'Pricing', file: FE + 'routes/pricing/index.tsx', auth: 'public', nav: true },
  '/checkout': { title: 'Checkout', file: FE + 'routes/checkout/index.tsx', auth: 'signed-in' },
  '/checkout/success': { title: 'Payment complete', file: FE + 'routes/checkout/success.tsx', auth: 'signed-in' },
  '/dashboard': { title: 'Dashboard', file: FE + 'routes/dashboard.tsx', auth: 'signed-in', nav: true },
  '/settings/team': { title: 'Team', file: FE + 'routes/settings/team.tsx', auth: 'signed-in', nav: true },
  '/settings/billing': { title: 'Billing', file: FE + 'routes/settings/billing.tsx', auth: 'signed-in', nav: true },
};
/** Exists only where the usagePage feature is on (ACME-163). */
export const USAGE_ROUTE: RouteSpec = { title: 'Usage', file: FE + 'routes/usage.tsx', auth: 'signed-in', nav: true };

/**
 * Blocks of UI a ticket turns on. All off on main.
 * `screens` are the screens the block shows on: what "related screens" and "related tests" follow.
 * A file says nothing about that (InviteForm.tsx sits in routes/settings next to billing.tsx and is only on the team screen).
 */
export const FEATURES = {
  annualBilling: { ticket: 'ACME-142', adds: 'Monthly/Yearly switch on pricing, yearly by default; checkout uses the chosen interval', screens: ['/pricing', '/checkout'], files: [FE + 'routes/pricing/BillingToggle.tsx', FE + 'routes/pricing/PlanCard.tsx', FE + 'routes/checkout/OrderSummary.tsx'] },
  yearlySavingLine: { ticket: 'ACME-142', adds: '"Save $72 a year" under each paid plan\'s yearly price', screens: ['/pricing'], files: [FE + 'routes/pricing/PlanCard.tsx'] },
  bulkInvites: { ticket: 'ACME-151', adds: 'Invite form takes several emails and one role', screens: ['/settings/team'], files: [FE + 'routes/settings/InviteForm.tsx'] },
  pendingInvites: { ticket: 'ACME-151', adds: 'Pending invites list with Resend and Revoke', screens: ['/settings/team'], files: [FE + 'routes/settings/PendingInvites.tsx'] },
  onboardingChecklist: { ticket: 'ACME-160', adds: '"Get started" checklist on the dashboard', screens: ['/dashboard'], files: [FE + 'routes/dashboard/OnboardingChecklist.tsx'] },
  usagePage: { ticket: 'ACME-163', adds: 'Usage page with seat, storage and API-call meters', screens: ['/usage'], files: [FE + 'routes/usage.tsx'] },
  checkoutSpinner: { ticket: 'ACME-166', adds: 'Pay shows a spinner and is disabled while the card is checked', screens: ['/checkout'], files: [FE + 'routes/checkout/PayButton.tsx'] },
  denseCards: { ticket: 'ACME-149', adds: 'Tighter plan cards, two columns on phone', screens: ['/pricing'], files: [FE + 'routes/pricing/PlanCard.tsx'] },
} as const;
export type FeatureKey = keyof typeof FEATURES;

/** Elements stories, tests and the assistant refer to. The simulated app may add more, never rename these. */
export const CONTRACT_NODES: Record<NodeId, NodeProps> = {
  'pricing.title': { text: 'Simple pricing for every team' },
  'pricing.subtitle': { text: 'Start free. Upgrade when your team grows.' },
  'pricing.grid': { gap: 24 },
  // No `radius`: a card's corners come from the theme (--radius-lg) until a branch gives one its own.
  'pricing.card.starter': { padding: 24 },
  'pricing.card.pro': { padding: 24, highlighted: true },
  'pricing.card.team': { padding: 24 },
  'pricing.card.pro.badge': { text: 'Most popular', hidden: false },
  'pricing.card.starter.cta': { text: 'Start free', variant: 'outline' },
  'pricing.card.pro.cta': { text: 'Upgrade to Pro', variant: 'primary' },
  'pricing.card.team.cta': { text: 'Talk to sales', variant: 'outline' },
  'checkout.title': { text: 'Checkout' },
  'checkout.pay': { text: 'Pay', variant: 'primary' },
  'team.title': { text: 'Team' },
  'team.invite.submit': { text: 'Send invite', variant: 'outline' },
  'dashboard.title': { text: 'Welcome back' },
  'login.submit': { text: 'Sign in', variant: 'primary' },
};
export const NODE_FILES: Record<string, string> = {
  'pricing.card': FE + 'routes/pricing/PlanCard.tsx',
  'pricing.': FE + 'routes/pricing/index.tsx',
  'checkout.pay': FE + 'routes/checkout/PayButton.tsx',
  'checkout.': FE + 'routes/checkout/index.tsx',
  'team.invite': FE + 'routes/settings/InviteForm.tsx',
  'team.': FE + 'routes/settings/team.tsx',
  'dashboard.': FE + 'routes/dashboard.tsx',
  'login.': FE + 'routes/login.tsx',
};

export const TOKENS: Record<string, string> = {
  '--color-primary': '#2f6bff',
  '--color-primary-foreground': '#ffffff',
  '--color-background': '#ffffff',
  '--color-surface': '#f6f7f9',
  '--color-foreground': '#16181d',
  '--color-muted': '#646a75',
  '--color-border': '#dfe2e7',
  '--color-success': '#14803d',
  '--color-danger': '#d8432f',
  '--radius-sm': '6px',
  '--radius-md': '10px',
  '--radius-lg': '14px',
  '--font-sans': 'Inter',
  '--text-base': '15px',
  '--spacing': '4px',
  '--shadow-card': '0 1px 2px rgb(0 0 0 / 0.06)',
  '--size-control': '40px',
};
export const TOKEN_FILE = FE + 'styles/theme.css';
export const TOKEN_GROUPS: { group: string; tokens: { name: string; label: string; type: 'color' | 'length' | 'font' | 'shadow'; min?: number; max?: number; step?: number }[] }[] = [
  { group: 'Colors', tokens: [
    { name: '--color-primary', label: 'Primary', type: 'color' }, { name: '--color-primary-foreground', label: 'On primary', type: 'color' },
    { name: '--color-background', label: 'Background', type: 'color' }, { name: '--color-surface', label: 'Surface', type: 'color' },
    { name: '--color-foreground', label: 'Text', type: 'color' }, { name: '--color-muted', label: 'Muted text', type: 'color' },
    { name: '--color-border', label: 'Border', type: 'color' }, { name: '--color-success', label: 'Success', type: 'color' }, { name: '--color-danger', label: 'Danger', type: 'color' } ] },
  { group: 'Typography', tokens: [ { name: '--font-sans', label: 'Font', type: 'font' }, { name: '--text-base', label: 'Base size', type: 'length', min: 12, max: 20, step: 1 } ] },
  { group: 'Spacing', tokens: [ { name: '--spacing', label: 'Spacing unit', type: 'length', min: 2, max: 8, step: 1 } ] },
  { group: 'Radius', tokens: [ { name: '--radius-sm', label: 'Small', type: 'length', min: 0, max: 16, step: 1 }, { name: '--radius-md', label: 'Medium', type: 'length', min: 0, max: 24, step: 1 }, { name: '--radius-lg', label: 'Large', type: 'length', min: 0, max: 32, step: 1 } ] },
  { group: 'Sizing', tokens: [ { name: '--size-control', label: 'Control height', type: 'length', min: 28, max: 56, step: 2 } ] },
  { group: 'Effects', tokens: [ { name: '--shadow-card', label: 'Card shadow', type: 'shadow' } ] },
];

export const DB_FILE = 'robodev/database.ts';
export const DATA: DataSpec = {
  tables: {
    users: { columns: { id: { type: 'uuid', pk: true }, email: { type: 'text', unique: true }, name: { type: 'text' }, created_at: { type: 'timestamp', default: 'now()' } } },
    teams: { columns: { id: { type: 'uuid', pk: true }, name: { type: 'text' }, plan_id: { type: 'text', ref: { table: 'plans', column: 'id' } }, seats_limit: { type: 'integer', default: '5' }, created_at: { type: 'timestamp', default: 'now()' } } },
    team_members: { columns: { id: { type: 'uuid', pk: true }, team_id: { type: 'uuid', ref: { table: 'teams', column: 'id', onDelete: 'cascade' } }, user_id: { type: 'uuid', ref: { table: 'users', column: 'id', onDelete: 'cascade' } }, role: { type: 'text', enum: ['admin', 'member'] } } },
    plans: { columns: { id: { type: 'text', pk: true }, name: { type: 'text' }, price_monthly: { type: 'integer' }, features: { type: 'json' }, sort: { type: 'integer' } } },
    subscriptions: { columns: { id: { type: 'uuid', pk: true }, team_id: { type: 'uuid', ref: { table: 'teams', column: 'id', onDelete: 'cascade' } }, plan_id: { type: 'text', ref: { table: 'plans', column: 'id' } }, status: { type: 'text', enum: ['active', 'past_due', 'canceled'] }, current_period_end: { type: 'timestamp' } } },
    invoices: { columns: { id: { type: 'uuid', pk: true }, subscription_id: { type: 'uuid', ref: { table: 'subscriptions', column: 'id', onDelete: 'cascade' } }, amount: { type: 'integer' }, status: { type: 'text', enum: ['paid', 'open', 'refunded'] }, issued_at: { type: 'timestamp' } } },
  },
};

/** What `price_yearly` is once ACME-142's migration has run. */
export const YEARLY_PRICES: Record<string, number> = { starter: 0, pro: 276, team: 564 };

/** Fixture rows: what a fresh local database and staging contain. */
export const FIXTURE_ROWS: Record<string, Row[]> = {
  users: [
    { id: 'u-urban', email: 'urban@acme.test', name: 'Urban L.', created_at: '2026-01-12T09:00:00Z' },
    { id: 'u-ana', email: 'ana@acme.test', name: 'Ana Lopez', created_at: '2026-01-12T09:05:00Z' },
    { id: 'u-maya', email: 'maya@acme.test', name: 'Maya Kovac', created_at: '2026-01-14T11:20:00Z' },
    { id: 'u-jon', email: 'jon@acme.test', name: 'Jon Rus', created_at: '2026-02-02T08:40:00Z' },
    { id: 'u-lee', email: 'lee@globex.test', name: 'Lee Park', created_at: '2026-03-18T14:02:00Z' },
    { id: 'u-sam', email: 'sam@globex.test', name: 'Sam Ortiz', created_at: '2026-03-18T14:30:00Z' },
  ],
  teams: [
    { id: 't-acme', name: 'Acme', plan_id: 'pro', seats_limit: 10, created_at: '2026-01-12T09:00:00Z' },
    { id: 't-globex', name: 'Globex', plan_id: 'starter', seats_limit: 5, created_at: '2026-03-18T14:02:00Z' },
  ],
  team_members: [
    { id: 'tm-1', team_id: 't-acme', user_id: 'u-urban', role: 'admin' },
    { id: 'tm-2', team_id: 't-acme', user_id: 'u-ana', role: 'admin' },
    { id: 'tm-3', team_id: 't-acme', user_id: 'u-maya', role: 'member' },
    { id: 'tm-4', team_id: 't-acme', user_id: 'u-jon', role: 'member' },
    { id: 'tm-5', team_id: 't-globex', user_id: 'u-lee', role: 'admin' },
    { id: 'tm-6', team_id: 't-globex', user_id: 'u-sam', role: 'member' },
  ],
  plans: [
    { id: 'starter', name: 'Starter', price_monthly: 0, features: ['3 projects', 'Community support', '1 GB storage'], sort: 1 },
    { id: 'pro', name: 'Pro', price_monthly: 29, features: ['Unlimited projects', 'Priority support', '100 GB storage'], sort: 2 },
    { id: 'team', name: 'Team', price_monthly: 59, features: ['Everything in Pro', 'SSO and audit log', '1 TB storage'], sort: 3 },
  ],
  subscriptions: [
    { id: 's-acme', team_id: 't-acme', plan_id: 'pro', status: 'active', current_period_end: '2027-01-01T00:00:00Z' },
    { id: 's-globex', team_id: 't-globex', plan_id: 'starter', status: 'active', current_period_end: '2027-01-01T00:00:00Z' },
  ],
  invoices: [
    { id: 'inv-1042', subscription_id: 's-acme', amount: 29, status: 'paid', issued_at: '2026-12-01T00:00:00Z' },
    { id: 'inv-1031', subscription_id: 's-acme', amount: 29, status: 'paid', issued_at: '2026-11-01T00:00:00Z' },
    { id: 'inv-1020', subscription_id: 's-acme', amount: 29, status: 'paid', issued_at: '2026-10-01T00:00:00Z' },
    { id: 'inv-1009', subscription_id: 's-acme', amount: 29, status: 'refunded', issued_at: '2026-09-01T00:00:00Z' },
  ],
};
/** Tables a preview starts without: it copies tables and sign-in users, not app rows. */
export const PREVIEW_EMPTY_TABLES = ['teams', 'team_members', 'plans', 'subscriptions', 'invoices'];
/** Production is read-only sample data: show these counts, not the rows. */
export const PRODUCTION_COUNTS: Record<string, number> = { users: 4812, teams: 1204, team_members: 5630, plans: 3, subscriptions: 1204, invoices: 9377 };

export const API: Record<string, ApiSpec> = {
  'GET /api/plans': { method: 'GET', path: '/api/plans', file: BE + 'plans/list.ts', summary: 'List plans with prices', auth: 'public', reads: ['plans'], writes: [], usedBy: ['/pricing', '/checkout', '/settings/billing'], flags: { handlesEmpty: false } },
  'POST /api/checkout': { method: 'POST', path: '/api/checkout', file: BE + 'checkout/create.ts', summary: 'Start a subscription', auth: 'user', reads: ['plans', 'teams'], writes: ['subscriptions', 'invoices'], usedBy: ['/checkout'] },
  'GET /api/me': { method: 'GET', path: '/api/me', file: BE + 'me/get.ts', summary: 'Signed-in user and team', auth: 'user', reads: ['users', 'teams', 'team_members'], writes: [], usedBy: ['/dashboard', '/settings/team', '/settings/billing'] },
  'GET /api/team/members': { method: 'GET', path: '/api/team/members', file: BE + 'team/members.ts', summary: 'Team members', auth: 'user', reads: ['team_members', 'users'], writes: [], usedBy: ['/settings/team'] },
  'POST /api/team/invite': { method: 'POST', path: '/api/team/invite', file: BE + 'team/invite.ts', summary: 'Invite one teammate by email', auth: 'admin', reads: ['teams'], writes: ['team_members'], usedBy: ['/settings/team'] },
  'GET /api/billing/invoices': { method: 'GET', path: '/api/billing/invoices', file: BE + 'billing/invoices.ts', summary: 'Invoices of the team', auth: 'user', reads: ['invoices', 'subscriptions'], writes: [], usedBy: ['/settings/billing'] },
  'POST /api/auth/sign-in': { method: 'POST', path: '/api/auth/sign-in', file: BE + 'auth/sign-in.ts', summary: 'Sign in with email', auth: 'public', reads: ['users'], writes: [], usedBy: ['/login'] },
};

export const STATES: Record<string, StateDef> = {
  default: { id: 'default', name: 'Default', color: '#8b93a1', description: 'Signed out on public screens. On the others: signed in as Urban, team Acme on Pro.' },
  'signed-in': { id: 'signed-in', name: 'Signed in', color: '#2f6bff', routes: ['/pricing'], vars: { auth: 'signed-in' }, description: 'The header shows the avatar; the Pro card says "Current plan".' },
  'no-plans': { id: 'no-plans', name: 'No plans', color: '#b7791f', routes: ['/pricing'], mocks: [{ api: 'GET /api/plans', status: 200, body: 'empty' }], description: 'The plans request answers with an empty list.' },
  'server-error': { id: 'server-error', name: 'Server error', color: '#d8432f', routes: ['/pricing', '/dashboard', '/settings/team'], mocks: [{ api: 'GET /api/plans', status: 500, body: 'error' }, { api: 'GET /api/me', status: 500, body: 'error' }, { api: 'GET /api/team/members', status: 500, body: 'error' }], description: 'The main request of the screen fails.' },
  // The order is pinned (Pro, monthly), so the state shows the same $29 on a branch where checkout opens on Yearly.
  'card-declined': { id: 'card-declined', name: 'Card declined', color: '#d8432f', routes: ['/checkout'], vars: { plan: 'pro', interval: 'month' }, prefill: { 'Card number': '4000 0000 0000 0002' }, mocks: [{ api: 'POST /api/checkout', status: 402, body: { error: 'Your card was declined' } }], description: 'Paying for Pro, monthly, fails with a declined card.' },
  'empty-team': { id: 'empty-team', name: 'Just you', color: '#b7791f', routes: ['/settings/team'], mocks: [{ api: 'GET /api/team/members', status: 200, body: [{ id: 'tm-1', user_id: 'u-urban', name: 'Urban L.', email: 'urban@acme.test', role: 'admin' }] }], description: 'You are the only member.' },
};
export const STATE_FILE = (id: string) => `.pyro-studio/states/${id}.ts`;

const sel = (a: { role: string; name: string; within?: string }) => (a.within ? `page.getByRole('region', { name: '${a.within}' }).getByRole('${a.role}', { name: '${a.name}' })` : `page.getByRole('${a.role}', { name: '${a.name}' })`);
const scope = (within?: string) => (within ? `page.getByRole('region', { name: '${within}' })` : 'page');
/** The Playwright line a step maps to. */
export function codeFor(a: StepAction): string {
  switch (a.kind) {
    case 'goto': return a.state && a.state !== 'default' ? `await studio.open(page, '${a.route}', { state: '${a.state}' });` : `await page.goto('${a.route}');`;
    case 'click': return `await ${sel(a)}.click();`;
    case 'fill': return `await page.getByLabel('${a.label}').fill('${a.value}');`;
    case 'expectText': return `await expect(${scope(a.within)}.getByText('${a.text}')).toBeVisible();`;
    case 'expectNoText': return `await expect(${scope(a.within)}.getByText('${a.text}')).toHaveCount(0);`;
    case 'expectVisible': return `await expect(${sel(a)}).toBeVisible();`;
    case 'expectUrl': return `await expect(page).toHaveURL('${a.route}');`;
  }
}
/** A step from plain words and what it does. */
export function step(text: string, action: StepAction, id?: string): TestStep {
  return { id: id ?? text.toLowerCase().replace(/[^a-z0-9]+/g, '-').slice(0, 40), text, code: codeFor(action), do: action };
}
export const TEST_FILE = (id: string) => `tests/e2e/${id}.spec.ts`;
const plan = (id: string, title: string, steps: TestStep[]): TestPlan => ({ id, title, file: TEST_FILE(id), steps });

export const TESTS: Record<string, TestPlan> = {
  'upgrade-to-pro': plan('upgrade-to-pro', 'Upgrade to Pro from pricing', [
    step('Open the pricing page', { kind: 'goto', route: '/pricing' }),
    step('See Pro at $29 per month', { kind: 'expectText', text: '$29', within: 'Pro' }),
    step('Click Upgrade on the Pro card', { kind: 'click', role: 'button', name: 'Upgrade', within: 'Pro' }),
    step('Land on checkout', { kind: 'expectUrl', route: '/checkout' }),
    step('See the Pro plan in the order summary', { kind: 'expectText', text: 'Pro plan' }),
    step('Enter a card number', { kind: 'fill', label: 'Card number', value: '4242 4242 4242 4242' }),
    step('Pay $29', { kind: 'click', role: 'button', name: 'Pay $29' }),
    step('See the payment complete', { kind: 'expectUrl', route: '/checkout/success' }),
  ]),
  'pricing-three-plans': plan('pricing-three-plans', 'Pricing shows three plans', [
    step('Open the pricing page', { kind: 'goto', route: '/pricing' }),
    step('See the Starter plan', { kind: 'expectVisible', role: 'heading', name: 'Starter' }),
    step('See the Pro plan', { kind: 'expectVisible', role: 'heading', name: 'Pro' }),
    step('See the Team plan', { kind: 'expectVisible', role: 'heading', name: 'Team' }),
    step('Pro is marked as most popular', { kind: 'expectText', text: 'Most popular', within: 'Pro' }),
  ]),
  'pricing-empty': plan('pricing-empty', 'Pricing with no plans', [
    step('Open the pricing page with no plans', { kind: 'goto', route: '/pricing', state: 'no-plans' }),
    step('See the empty state', { kind: 'expectText', text: 'No plans available' }),
    step('See a way to contact sales', { kind: 'expectVisible', role: 'link', name: 'Contact sales' }),
  ]),
  'sign-in': plan('sign-in', 'Sign in with email', [
    step('Open the sign-in page', { kind: 'goto', route: '/login' }),
    step('Enter the email', { kind: 'fill', label: 'Email', value: 'urban@acme.test' }),
    step('Enter the password', { kind: 'fill', label: 'Password', value: 'correct-horse' }),
    step('Click Sign in', { kind: 'click', role: 'button', name: 'Sign in' }),
    step('Land on the dashboard', { kind: 'expectUrl', route: '/dashboard' }),
    step('See the welcome', { kind: 'expectText', text: 'Welcome back' }),
  ]),
  'invite-teammate': plan('invite-teammate', 'Invite a teammate', [
    step('Open the team page', { kind: 'goto', route: '/settings/team' }),
    step('Enter an email', { kind: 'fill', label: 'Email', value: 'new@acme.test' }),
    step('Click Send invite', { kind: 'click', role: 'button', name: 'Send invite' }),
    step('See the confirmation', { kind: 'expectText', text: 'Invite sent to new@acme.test' }),
  ]),
  'checkout-declined': plan('checkout-declined', 'Checkout declines a bad card', [
    step('Open checkout with a card that will be declined', { kind: 'goto', route: '/checkout', state: 'card-declined' }),
    step('Pay $29', { kind: 'click', role: 'button', name: 'Pay $29' }),
    step('See that the card was declined', { kind: 'expectVisible', role: 'alert', name: 'Your card was declined' }),
    step('Stay on checkout', { kind: 'expectUrl', route: '/checkout' }),
  ]),
};

const frame = (id: string, route: string, x: number, y: number, viewports: ('phone' | 'tablet' | 'desktop')[] = ['desktop'], states: string[] = ['default']) => ({ id, route, x, y, viewports, states });
export const PAGES: Record<string, CanvasPage> = {
  pricing: { id: 'pricing', name: 'Pricing page', frames: [frame('f-pricing', '/pricing', 0, 0, ['phone', 'desktop'])], links: [], notes: [] },
  'upgrade-flow': {
    id: 'upgrade-flow', name: 'Upgrade flow',
    frames: [frame('f-up-pricing', '/pricing', 0, 0), frame('f-up-checkout', '/checkout', 1500, 0), frame('f-up-success', '/checkout/success', 3000, 0)],
    links: [
      { id: 'l-1', from: { frame: 'f-up-pricing', node: 'pricing.card.pro.cta' }, to: { frame: 'f-up-checkout' }, label: 'Upgrade to Pro' },
      { id: 'l-2', from: { frame: 'f-up-checkout', node: 'checkout.pay' }, to: { frame: 'f-up-success' }, label: 'Pay' },
    ],
    notes: [],
  },
  app: { id: 'app', name: 'App', frames: [frame('f-dashboard', '/dashboard', 0, 0), frame('f-team', '/settings/team', 1500, 0), frame('f-billing', '/settings/billing', 3000, 0)], links: [], notes: [] },
};
export const PAGE_FILE = (id: string) => `.pyro-studio/pages/${id}.json`;

export const DEMOS: Record<string, Demo> = {
  'upgrade-to-pro': {
    id: 'upgrade-to-pro', name: 'Upgrade to Pro', folder: 'Release notes', status: 'ready', overlay: 'none', description: 'How a team moves from Starter to Pro.',
    steps: [
      { id: 's1', route: '/pricing', title: 'Pricing', narration: 'Every plan is on one page. Starter is free, and Pro adds unlimited projects.', focus: ['pricing.grid'] },
      { id: 's2', route: '/pricing', title: 'Choose Pro', narration: 'Pro is marked as the most popular plan. One button starts the upgrade.', focus: ['pricing.card.pro'], notes: 'Check the price with finance before recording.', do: { kind: 'click', role: 'button', name: 'Upgrade to Pro', within: 'Pro' } },
      { id: 's3', route: '/checkout', title: 'Checkout', narration: 'The order summary shows the plan and what you pay today.', focus: ['checkout.title'] },
      { id: 's4', route: '/checkout', title: 'Pay', narration: 'Enter a card and pay. Nothing else to fill in.', focus: ['checkout.pay'] },
      { id: 's5', route: '/checkout/success', title: 'Done', narration: 'The team is on Pro right away, and the receipt is in Billing.' },
    ],
  },
  'invite-your-team': {
    id: 'invite-your-team', name: 'Invite your team', folder: 'Onboarding', status: 'draft', overlay: 'none',
    steps: [
      { id: 's1', route: '/settings/team', title: 'Your team', narration: 'Everyone on the team is listed with their role.', focus: ['team.title'] },
      { id: 's2', route: '/settings/team', title: 'Invite', narration: 'Enter an email and send the invite.', focus: ['team.invite.submit'] },
      { id: 's3', route: '/settings/team', state: 'empty-team', title: 'Starting alone', narration: 'A new team starts with just you.' },
    ],
  },
  'first-day': {
    id: 'first-day', name: 'Your first day', folder: 'Onboarding', status: 'draft', overlay: 'none',
    steps: [
      { id: 's1', route: '/login', title: 'Sign in', narration: 'Sign in with your work email.', focus: ['login.submit'] },
      { id: 's2', route: '/dashboard', title: 'Dashboard', narration: 'The dashboard shows what your team is working on.', focus: ['dashboard.title'] },
      { id: 's3', route: '/settings/team', title: 'Team', narration: 'Invite the people you work with.' },
      { id: 's4', route: '/settings/billing', title: 'Billing', narration: 'Your plan and invoices are in Billing.' },
    ],
  },
};
export const DEMO_FILE = (id: string) => `.pyro-studio/demos/${id}.ts`;
export const PLAN_FILE = (ticket: string) => `.pyro-studio/plans/${ticket.toLowerCase()}.json`;

/** The app on main today (commit 9a37cff). */
export const MAIN_SPEC: AppSpec = {
  tokens: TOKENS,
  features: Object.fromEntries(Object.keys(FEATURES).map((k) => [k, false])),
  nodes: { ...EXTRA_NODES, ...CONTRACT_NODES },
  routes: ROUTES,
  data: DATA,
  api: API,
  tests: TESTS,
  studio: { states: STATES, pages: PAGES, demos: DEMOS, plans: {}, whiteboards: {} },
};

/**
 * The app at the very first commit: main without its three later commits
 * (4e1f9a2 empty state, a1b2c3d button rename, 9a37cff radius bump). See WORLD.md, History.
 */
export const ROOT_SPEC: AppSpec = [
  { path: ['tokens', '--radius-lg'], value: '12px' },
  { path: ['nodes', 'pricing.card.pro.cta', 'text'], value: 'Upgrade' },
  { path: ['tests', 'pricing-empty'], value: undefined },
  { path: ['studio', 'states', 'no-plans'], value: undefined },
].reduce<AppSpec>((spec, c) => setAt(spec, c.path, c.value as never), MAIN_SPEC);
