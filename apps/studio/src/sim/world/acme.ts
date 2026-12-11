/**
 * The demo project "Acme web", built exactly as sim/WORLD.md describes it ("Tickets and workspaces").
 * Everything here is made through the same functions the buttons use (commits, Share, plan
 * approval, test runs, environments), so what the modes show is computed, not typed.
 */
import { addActivity, addTicketComment, approvePlan, commitChanges, commitRemote, patchPr, patchTicket, person, reviewPr, runTestsNow, settleChecks, share, CI } from '@/model/actions';
import { AGENTS } from '@/model/types';
import type { AgentKind, ApiSpec, Author, BranchName, ChangeInput, ChangePlan, CommitId, Json, Message, PersonId, PlanItem, Project, ScriptTurn, TableSpec, TestPlan, Ticket, TicketKey, Time, Workspace, WorkspaceId } from '@/model/types';
import { applyMigrations, baseEnvs, createLocalEnv, linkLogsToTicket, loadSampleData } from '@/sim/backend';
import { BE, BOARD, FE, ME, PEOPLE, PLAN_FILE, ROOT_SPEC, STATES, TESTS, TEST_FILE, USAGE_ROUTE, step } from './base';
import { SAMPLE_DATA_STEP, genericScript, holdThread, newThread, playBeat } from './play';

const MIN = 60_000;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;
const CLAUDE: Author = { kind: 'agent', agent: 'claude-code' };
const ROBODEV: Author = { kind: 'agent', agent: 'robodev' };
const json = (v: unknown): Json => v as Json;
const test = (id: string, title: string, steps: TestPlan['steps'], origin?: TestPlan['origin']): TestPlan => ({ id, title, file: TEST_FILE(id), steps, ...(origin ? { origin } : {}) });
const item = (id: string, layer: PlanItem['layer'], op: PlanItem['op'], target: string, title: string, effects: PlanItem['effects'], criteria?: number[], detail?: string): PlanItem => ({ id, layer, op, target, title, effects, ...(criteria ? { criteria } : {}), ...(detail ? { detail } : {}) });

// ───────────────────────────── what the tickets build ─────────────────────────────

const YEARLY_BILLING = test('yearly-billing', 'Pricing shows yearly prices by default', [
  step('Open the pricing page', { kind: 'goto', route: '/pricing' }),
  step('See Pro at $23 per month', { kind: 'expectText', text: '$23', within: 'Pro' }),
  step('See that it is billed yearly', { kind: 'expectText', text: 'billed yearly', within: 'Pro' }),
  step('Switch to Monthly', { kind: 'click', role: 'switch', name: 'Monthly' }),
  step('See Pro at $29 per month', { kind: 'expectText', text: '$29', within: 'Pro' }),
], { ticket: 'ACME-142', criterion: 0 });
const CHECKOUT_YEARLY = test('checkout-yearly', 'Checkout charges the yearly price', [
  step('Open the pricing page', { kind: 'goto', route: '/pricing' }),
  step('Click Upgrade to Pro on the Pro card', { kind: 'click', role: 'button', name: 'Upgrade to Pro', within: 'Pro' }),
  step('Land on checkout', { kind: 'expectUrl', route: '/checkout' }),
  step('See the yearly Pro plan in the order summary', { kind: 'expectText', text: 'Pro plan · yearly' }),
  step('See the yearly amount on the Pay button', { kind: 'expectVisible', role: 'button', name: 'Pay $276' }),
], { ticket: 'ACME-142', criterion: 2 });

const PLAN_142: ChangePlan = {
  ticket: 'ACME-142', status: 'draft', reviewers: ['u-ana'],
  items: [
    item('yearly-price', 'data', 'add', 'plans', 'Add plans.price_yearly', [{ path: ['data', 'tables', 'plans', 'columns', 'price_yearly'], value: { type: 'integer' } }], [1], 'integer'),
    item('interval', 'data', 'add', 'subscriptions', 'Add subscriptions.interval', [{ path: ['data', 'tables', 'subscriptions', 'columns', 'interval'], value: { type: 'text', enum: ['month', 'year'], default: 'month' } }], [3], 'text, month or year, default month'),
    item('plans-api', 'api', 'change', 'GET /api/plans', 'GET /api/plans returns yearly prices', [{ path: ['api', 'GET /api/plans', 'summary'], value: 'List plans with monthly and yearly prices' }], [1]),
    item('checkout-api', 'api', 'change', 'POST /api/checkout', 'POST /api/checkout accepts the interval', [{ path: ['api', 'POST /api/checkout', 'summary'], value: 'Start a monthly or yearly subscription' }], [2, 3]),
    item('pricing-toggle', 'screen', 'change', '/pricing', 'Monthly/Yearly switch on pricing, Yearly selected', [{ path: ['features', 'annualBilling'], value: true }], [0, 1]),
    item('checkout-interval', 'screen', 'change', '/checkout', 'Order summary and Pay button use the chosen interval', [{ path: ['features', 'annualBilling'], value: true }], [2]),
    item('test-yearly', 'test', 'add', 'yearly-billing', 'Test: pricing shows yearly prices by default', [{ path: ['tests', 'yearly-billing'], value: json(YEARLY_BILLING) }], [0, 1]),
    item('test-checkout', 'test', 'add', 'checkout-yearly', 'Test: checkout charges the yearly price', [{ path: ['tests', 'checkout-yearly'], value: json(CHECKOUT_YEARLY) }], [2]),
  ],
};

const INVITES_TABLE: TableSpec = {
  columns: {
    id: { type: 'uuid', pk: true },
    team_id: { type: 'uuid', ref: { table: 'teams', column: 'id', onDelete: 'cascade' } },
    email: { type: 'text' },
    role: { type: 'text', enum: ['admin', 'member'] },
    status: { type: 'text', enum: ['pending', 'accepted', 'revoked'], default: 'pending' },
    invited_by: { type: 'uuid', ref: { table: 'users', column: 'id' } },
    created_at: { type: 'timestamp', default: 'now()' },
  },
};
const INVITES_POST: ApiSpec = { method: 'POST', path: '/api/team/invites', file: BE + 'team/invites-create.ts', summary: 'Invite several teammates by email', auth: 'admin', reads: ['teams'], writes: ['invites'], usedBy: ['/settings/team'] };
const INVITES_GET: ApiSpec = { method: 'GET', path: '/api/team/invites', file: BE + 'team/invites-list.ts', summary: 'Pending invites of the team', auth: 'user', reads: ['invites'], writes: [], usedBy: ['/settings/team'] };
const INVITE_TEST_BULK: TestPlan = {
  ...TESTS['invite-teammate']!, title: 'Invite several teammates',
  steps: [
    step('Open the team page', { kind: 'goto', route: '/settings/team' }),
    step('Enter two emails', { kind: 'fill', label: 'Emails', value: 'new@acme.test, sam@acme.test' }),
    step('Click Send 2 invites', { kind: 'click', role: 'button', name: 'Send 2 invites' }),
    step('See that both invites were sent', { kind: 'expectText', text: '2 invites sent' }),
  ],
};
const PLAN_151: ChangePlan = {
  ticket: 'ACME-151', status: 'draft', reviewers: [ME],
  items: [
    item('invites-table', 'data', 'add', 'invites', 'Add table invites', [{ path: ['data', 'tables', 'invites'], value: json(INVITES_TABLE) }], [2], 'id, team, email, role, status, invited by, created at'),
    item('invites-post', 'api', 'add', 'POST /api/team/invites', 'POST /api/team/invites sends several invites', [{ path: ['api', 'POST /api/team/invites'], value: json(INVITES_POST) }], [0, 1, 3]),
    item('invites-get', 'api', 'add', 'GET /api/team/invites', 'GET /api/team/invites lists pending invites', [{ path: ['api', 'GET /api/team/invites'], value: json(INVITES_GET) }], [2]),
    item('bulk-form', 'screen', 'change', '/settings/team', 'Invite form takes several emails and one role', [{ path: ['features', 'bulkInvites'], value: true }, { path: ['nodes', 'team.invite.submit', 'text'], value: 'Send invites' }], [0, 1, 3]),
    item('pending-list', 'screen', 'change', '/settings/team', 'Pending invites list with Resend and Revoke', [{ path: ['features', 'pendingInvites'], value: true }], [2]),
    item('invite-test', 'test', 'change', 'invite-teammate', 'Update the invite test for several emails', [{ path: ['tests', 'invite-teammate'], value: json(INVITE_TEST_BULK) }], [0]),
  ],
};

const ONBOARDING_TABLE: TableSpec = {
  columns: {
    id: { type: 'uuid', pk: true },
    team_id: { type: 'uuid', ref: { table: 'teams', column: 'id', onDelete: 'cascade' } },
    step: { type: 'text', enum: ['invite', 'project', 'billing', 'profile'] },
    done_at: { type: 'timestamp', nullable: true },
  },
};
const ONBOARDING_GET: ApiSpec = { method: 'GET', path: '/api/onboarding', file: BE + 'onboarding/get.ts', summary: 'Onboarding steps of the team', auth: 'user', reads: ['onboarding_steps', 'teams'], writes: [], usedBy: ['/dashboard'] };
const ONBOARDING_POST: ApiSpec = { method: 'POST', path: '/api/onboarding/complete', file: BE + 'onboarding/complete.ts', summary: 'Mark an onboarding step as done', auth: 'user', reads: ['teams'], writes: ['onboarding_steps'], usedBy: ['/dashboard'] };
const ONBOARDING_TEST = test('onboarding-checklist', 'New teams see the Get started checklist', [
  step('Open the dashboard', { kind: 'goto', route: '/dashboard' }),
  step('See the Get started card', { kind: 'expectText', text: 'Get started' }),
  step('See four steps', { kind: 'expectText', text: '0 of 4 done' }),
], { ticket: 'ACME-160', criterion: 0 });
const PLAN_160: ChangePlan = {
  ticket: 'ACME-160', status: 'draft', reviewers: [ME],
  items: [
    item('steps-table', 'data', 'add', 'onboarding_steps', 'Add table onboarding_steps', [{ path: ['data', 'tables', 'onboarding_steps'], value: json(ONBOARDING_TABLE) }], [2], 'id, team, step (invite, project, billing, profile), done at'),
    item('onboarding-get', 'api', 'add', 'GET /api/onboarding', 'GET /api/onboarding returns the steps of the team', [{ path: ['api', 'GET /api/onboarding'], value: json(ONBOARDING_GET) }], [0, 1]),
    item('onboarding-post', 'api', 'add', 'POST /api/onboarding/complete', 'POST /api/onboarding/complete ticks a step', [{ path: ['api', 'POST /api/onboarding/complete'], value: json(ONBOARDING_POST) }], [1, 2]),
    item('checklist', 'screen', 'change', '/dashboard', '"Get started" checklist card on the dashboard', [{ path: ['features', 'onboardingChecklist'], value: true }], [0, 1, 3]),
    item('checklist-test', 'test', 'add', 'onboarding-checklist', 'Test: new teams see the checklist', [{ path: ['tests', 'onboarding-checklist'], value: json(ONBOARDING_TEST) }], [0]),
  ],
};

const USAGE_API: ApiSpec = { method: 'GET', path: '/api/usage', file: BE + 'usage/get.ts', summary: 'Seats, storage and API calls against the plan limits', auth: 'user', reads: ['teams', 'team_members', 'plans'], writes: [], usedBy: ['/usage'] };
const PLAN_163: ChangePlan = {
  ticket: 'ACME-163', status: 'draft', reviewers: [ME],
  items: [
    item('usage-route', 'route', 'add', '/usage', 'Add the Usage page', [{ path: ['features', 'usagePage'], value: true }, { path: ['routes', '/usage'], value: json(USAGE_ROUTE) }], [0, 1, 2]),
    item('usage-api', 'api', 'add', 'GET /api/usage', 'GET /api/usage returns the three meters', [{ path: ['api', 'GET /api/usage'], value: json(USAGE_API) }], [0, 1, 2]),
    item('storage-used', 'data', 'add', 'teams', 'Add teams.storage_used', [{ path: ['data', 'tables', 'teams', 'columns', 'storage_used'], value: { type: 'integer', default: '0' } }], [1], 'integer, default 0'),
  ],
};

const SPINNER_TEST = test('checkout-spinner', 'Checkout shows a spinner while paying', [
  step('Open checkout', { kind: 'goto', route: '/checkout' }),
  step('Enter a card number', { kind: 'fill', label: 'Card number', value: '4242 4242 4242 4242' }),
  step('Pay $29', { kind: 'click', role: 'button', name: 'Pay $29' }),
  step('See the payment complete', { kind: 'expectUrl', route: '/checkout/success' }),
], { ticket: 'ACME-166', criterion: 0 });
const PLAN_166: ChangePlan = {
  ticket: 'ACME-166', status: 'draft', reviewers: [ME],
  items: [
    item('spinner', 'screen', 'change', '/checkout', 'Pay shows a spinner and is disabled while the card is checked', [{ path: ['features', 'checkoutSpinner'], value: true }], [0, 1]),
    item('spinner-test', 'test', 'add', 'checkout-spinner', 'Test: checkout shows a spinner while paying', [{ path: ['tests', 'checkout-spinner'], value: json(SPINNER_TEST) }], [0]),
  ],
};
const PLANS_EMPTY_API = test('plans-empty-api', 'Pricing survives an empty plans list', [
  step('Open the pricing page with no plans', { kind: 'goto', route: '/pricing', state: 'no-plans' }),
  step('See the empty state', { kind: 'expectText', text: 'No plans available' }),
  step('See no server error', { kind: 'expectNoText', text: 'Something went wrong' }),
]);

// A step that is edited keeps its id, as Test's "Update the test" does: the same fix made there and by the agent is the same value.
const UPGRADE_STEP_FIXED = step('Click Upgrade to Pro on the Pro card', { kind: 'click', role: 'button', name: 'Upgrade to Pro', within: 'Pro' }, TESTS['upgrade-to-pro']!.steps[2]!.id);
/** Step 7 of `upgrade-to-pro` where Yearly is the default (ACME-142): the Pay button carries the yearly amount. */
const PAY_YEARLY_STEP = step('Pay $276', { kind: 'click', role: 'button', name: 'Pay $276' }, TESTS['upgrade-to-pro']!.steps[6]!.id);

// ───────────────────────────── scripts ─────────────────────────────

// The two turns in progress when the demo opens take long enough to watch at live speed: counted from when the
// project is first opened, ACME-151's ends about 45 s later and ACME-163's about 75 s later (WORLD.md).
const TURN_151_PENDING: ScriptTurn = {
  id: 'acme-151-pending', when: 'auto',
  work: {
    title: 'Pending invites list',
    steps: [
      { text: 'Read the team page', files: [FE + 'routes/settings/team.tsx', FE + 'routes/settings/InviteForm.tsx'] },
      { text: 'Add PendingInvites', files: [FE + 'routes/settings/PendingInvites.tsx'], ms: 15_000 },
      { text: 'Wire Resend and Revoke', files: [FE + 'routes/settings/PendingInvites.tsx', BE + 'team/invites-list.ts'], ms: 14_000 },
      { text: 'Update the invite test', files: [TEST_FILE('invite-teammate')], ms: 14_000 },
    ],
    raw: [
      { tool: 'Read', text: FE + 'routes/settings/team.tsx' },
      { tool: 'Grep', text: 'InviteForm', detail: '2 files' },
      { tool: 'Write', text: FE + 'routes/settings/PendingInvites.tsx', detail: '+64' },
      { tool: 'Edit', text: FE + 'routes/settings/team.tsx', detail: '+3 -0' },
      { tool: 'Edit', text: TEST_FILE('invite-teammate'), detail: '+4 -4' },
      { tool: 'Bash', text: 'bun run typecheck', detail: 'ok' },
    ],
    changes: [
      { path: ['features', 'pendingInvites'], value: true },
      { path: ['tests', 'invite-teammate'], value: json(INVITE_TEST_BULK), title: 'Invite test covers several emails' },
    ],
    commitMessage: 'Pending invites list with Resend and Revoke',
  },
  done: 'Pending invites are listed under the invite form, each with Resend and Revoke, and the invite test now sends two emails. The invites table is already in this workspace\'s local database, so you can try it right away. Run the related tests when you want to check it.',
  then: 'done',
};
const SAMPLE_DATA_RAW = { tool: 'Bash' as const, text: 'robodev preview seed', detail: 'sample data loaded' };
const TURN_163_USAGE: ScriptTurn = {
  id: 'acme-163-usage', when: 'auto',
  work: {
    title: 'Building the usage page',
    steps: [
      { text: 'Add the /usage route and the nav item', files: [FE + 'routes/usage.tsx'] },
      { text: 'Draw the seats, storage and API-call meters', files: [FE + 'routes/usage.tsx'], ms: 20_000 },
      { text: 'Read the numbers from GET /api/usage', files: [FE + 'routes/usage.tsx', BE + 'usage/get.ts'], ms: 18_000 },
      { text: 'Check the page against the plan limits', ms: 18_000 },
      { text: SAMPLE_DATA_STEP, ms: 16_500 },
    ],
    raw: [
      { tool: 'Write', text: FE + 'routes/usage.tsx', detail: '+88' },
      { tool: 'Edit', text: FE + 'components/Nav.tsx', detail: '+1 -0' },
      { tool: 'Bash', text: 'bun run build', detail: 'ok' },
      SAMPLE_DATA_RAW,
    ],
    changes: [{ path: ['features', 'usagePage'], value: true }, { path: ['routes', '/usage'], value: json(USAGE_ROUTE), title: 'Add the Usage page (/usage)' }],
    commitMessage: 'Usage page with seat, storage and API-call meters',
  },
  openPr: true,
  done: 'The usage page is built: seats, storage and API calls, each against the limit of the team\'s plan. The pull request has a preview, and I loaded the sample data into it, so the meters there show the Acme team.',
  then: 'done',
};
const afterFix = (what: string): Pick<ScriptTurn, 'runTests' | 'openPr' | 'done' | 'then'> => ({ runTests: 'related', openPr: true, done: `${what} The Upgrade test passes on this branch now, and the pull request is open. It still fails on main and on other branches until this is signed off and they update from main.`, then: 'done' });
const TURNS_155: ScriptTurn[] = [
  {
    id: 'acme-155-test', when: 'answer:test',
    say: 'I will keep the new button name and update the test.',
    work: {
      title: 'Update the Upgrade test', steps: [{ text: 'Open the Upgrade test', files: [TEST_FILE('upgrade-to-pro')] }, { text: 'Click "Upgrade to Pro" in step 3', files: [TEST_FILE('upgrade-to-pro')] }],
      raw: [{ tool: 'Read', text: TEST_FILE('upgrade-to-pro') }, { tool: 'Edit', text: TEST_FILE('upgrade-to-pro'), detail: '+1 -1' }],
      changes: [{ path: ['tests', 'upgrade-to-pro', 'steps', 2], value: json(UPGRADE_STEP_FIXED), title: 'Upgrade test clicks "Upgrade to Pro"' }],
      commitMessage: 'Update Upgrade test for the new button name',
    },
    ...afterFix('Step 3 now clicks "Upgrade to Pro".'),
  },
  {
    id: 'acme-155-app', when: 'answer:app',
    say: 'I will rename the button back so the test passes as written.',
    work: {
      title: 'Rename the Pro button back', steps: [{ text: 'Open the plan card', files: [FE + 'routes/pricing/PlanCard.tsx'] }, { text: 'Set the Pro button text to "Upgrade"', files: [FE + 'routes/pricing/PlanCard.tsx'] }],
      raw: [{ tool: 'Read', text: FE + 'routes/pricing/PlanCard.tsx' }, { tool: 'Edit', text: FE + 'routes/pricing/PlanCard.tsx', detail: '+1 -1' }],
      changes: [{ path: ['nodes', 'pricing.card.pro.cta', 'text'], value: 'Upgrade' }],
      commitMessage: 'Rename the Pro button back to Upgrade',
    },
    ...afterFix('The Pro button says "Upgrade" again, which undoes Maya\'s rename (a1b2c3d).'),
  },
];

/**
 * Pull request numbers the stories name (WORLD.md), set aside so they do not depend on which agent finishes first.
 * A workspace of one of these tickets carries its number as `reservedPr`, and Share uses it. Everything else gets
 * the numbers after them.
 */
export const RESERVED_PRS: Record<TicketKey, number> = { 'ACME-155': 132, 'ACME-163': 133, 'ACME-166': 134 };
const FIRST_FREE_PR = 135;
/** The number set aside for a ticket's pull request, while nothing has used it. */
export function reservedPrFor(p: Project, key: TicketKey): number | undefined {
  const n = p.id === 'acme-web' ? RESERVED_PRS[key] : undefined;
  return n !== undefined && !p.prs[n] ? n : undefined;
}
/** The change plan a ticket's scripted run writes, when it has one. */
export function scriptedPlan(p: Project, key: TicketKey): ChangePlan | undefined {
  if (p.id !== 'acme-web') return undefined;
  for (const turn of START_SCRIPTS[key] ?? []) {
    const hit = turn.work?.changes?.find((c) => c.path.length === 3 && c.path[0] === 'studio' && c.path[1] === 'plans' && c.path[2] === key);
    if (hit?.value) return hit.value as unknown as ChangePlan;
  }
  return undefined;
}

/** Scripted runs for tickets whose work has not started. Used when the user starts them with an agent. */
export const START_SCRIPTS: Record<TicketKey, ScriptTurn[]> = {
  'ACME-166': [
    {
      id: 'acme-166-plan', when: 'auto',
      say: 'I read ACME-166. The change is small: one screen and one test.',
      work: { title: 'Planning the checkout spinner', steps: [{ text: 'Read the ticket' }, { text: 'Look at the Pay button', files: [FE + 'routes/checkout/PayButton.tsx'] }, { text: 'Write the plan', files: [PLAN_FILE('ACME-166')] }], changes: [{ path: ['studio', 'plans', 'ACME-166'], value: json(PLAN_166), title: 'Plan for ACME-166' }], commitMessage: 'Plan: checkout spinner' },
      proposePlan: 'Screen: the Pay button on /checkout shows a spinner and is disabled while the card is checked.\nTest: add "Checkout shows a spinner while paying".\nNo data or API changes.',
    },
    {
      id: 'acme-166-build', when: 'plan-approved',
      work: {
        title: 'Spinner on the Pay button',
        steps: [{ text: 'Add a pending state to PayButton', files: [FE + 'routes/checkout/PayButton.tsx'] }, { text: 'Disable the button while the card is checked', files: [FE + 'routes/checkout/PayButton.tsx'] }, { text: 'Add the checkout spinner test', files: [TEST_FILE('checkout-spinner')] }],
        raw: [{ tool: 'Edit', text: FE + 'routes/checkout/PayButton.tsx', detail: '+12 -2' }, { tool: 'Write', text: TEST_FILE('checkout-spinner'), detail: '+14' }, { tool: 'Test', text: 'checkout-spinner', detail: 'pass' }],
        changes: [{ path: ['features', 'checkoutSpinner'], value: true }, { path: ['tests', 'checkout-spinner'], value: json(SPINNER_TEST), title: 'Add test: checkout shows a spinner while paying' }],
        commitMessage: 'Checkout shows a spinner while the card is checked',
      },
      runTests: 'related', openPr: true,
      done: 'Pay now shows a spinner and cannot be clicked twice while the card is checked. The pull request is open with a preview.',
      then: 'done',
    },
  ],
  'ACME-169': [
    {
      id: 'acme-169-fix', when: 'auto',
      say: 'The handler reads plans[0].price_monthly before checking that there are any plans. A preview has no plan rows, so it throws. I will return an empty list instead.',
      work: {
        title: 'Return an empty list when there are no plans',
        steps: [{ text: 'Read the plans handler', files: [BE + 'plans/list.ts'] }, { text: 'Return [] when the table is empty', files: [BE + 'plans/list.ts'] }, { text: 'Add a test for the empty list', files: [TEST_FILE('plans-empty-api')] }],
        raw: [{ tool: 'Read', text: BE + 'plans/list.ts' }, { tool: 'Edit', text: BE + 'plans/list.ts', detail: '+2 -1' }, { tool: 'Write', text: TEST_FILE('plans-empty-api'), detail: '+11' }],
        changes: [{ path: ['api', 'GET /api/plans', 'flags', 'handlesEmpty'], value: true, title: 'GET /api/plans returns an empty list when there are no plans' }, { path: ['tests', 'plans-empty-api'], value: json(PLANS_EMPTY_API), title: 'Add test: pricing survives an empty plans list' }],
        commitMessage: 'Return an empty list when there are no plans',
      },
      runTests: 'related',
      done: 'GET /api/plans now answers with an empty list instead of a server error, and pricing shows its "No plans available" state. Share it when you are ready; the pr-128 preview stops failing once this is on main and that branch is updated.',
      then: 'done',
    },
  ],
};
/** Tickets of the demo that have a full scripted run. */
export const SCRIPTED_TICKETS: TicketKey[] = ['ACME-151', 'ACME-155', 'ACME-163', 'ACME-166', 'ACME-169'];
/** A cloud agent fills the preview it creates: the turn that opens the pull request says so in its work and its closing words. */
const withSampleData = (turn: ScriptTurn): ScriptTurn =>
  !turn.openPr || !turn.work || turn.work.steps.some((s) => s.text === SAMPLE_DATA_STEP)
    ? turn
    : { ...turn, work: { ...turn.work, steps: [...turn.work.steps, { text: SAMPLE_DATA_STEP }], raw: [...(turn.work.raw ?? []), SAMPLE_DATA_RAW] }, ...(turn.done ? { done: `${turn.done} I loaded the sample data into the preview.` } : {}) };
/**
 * The turns an agent plays when it is started on a ticket: the scripted run, or the honest generic one.
 * With a cloud agent (`robodev`) the turn that opens the pull request also loads sample data into its preview.
 */
export function scriptFor(p: Project, key: TicketKey, agent?: AgentKind): ScriptTurn[] {
  const ticket = p.tickets[key];
  if (!ticket) return [];
  const turns = (p.id === 'acme-web' ? START_SCRIPTS[key] : undefined) ?? genericScript(ticket, p.id === 'acme-web' ? SCRIPTED_TICKETS : []);
  return agent && AGENTS[agent].runs === 'cloud' ? turns.map(withSampleData) : turns;
}

// ───────────────────────────── tickets ─────────────────────────────

function tickets(ago: (d: number, h?: number) => Time): Record<TicketKey, Ticket> {
  const t = (key: string, title: string, summary: string, x: Partial<Ticket> & Pick<Ticket, 'brief' | 'column' | 'priority' | 'type' | 'assignees' | 'reporter' | 'createdAt'>): Ticket => ({ key, title, summary, comments: [], design: 'none', ...x });
  const list: Ticket[] = [
    t('ACME-142', 'Annual billing toggle on pricing', 'Teams can pay yearly and save 20%; yearly is the default, monthly one click away.', {
      type: 'feature', priority: 'high', column: 'c-review', milestone: 'm-24', assignees: [ME], reporter: 'u-ana', design: 'approved', createdAt: ago(9), related: ['ACME-149', 'ACME-169'],
      brief: {
        problem: 'We only sell monthly plans. Teams that would commit for a year have no way to do it, and we lose the cash up front and the lower churn that yearly plans bring.',
        stories: ['As a team admin I want to pay for a year at once so that I save 20%.', 'As a visitor I want to switch between monthly and yearly prices so that I can compare them.', 'As a finance lead I want the billing interval stored on the subscription so that invoices are right.'],
        criteria: ['Pricing shows a Monthly/Yearly switch with Yearly selected.', 'Yearly shows the monthly equivalent and "billed yearly".', 'Checkout charges the chosen interval.', 'The choice is stored on the subscription.'],
        outOfScope: ['Switching the interval of an existing subscription', 'Coupons'],
      },
    }),
    t('ACME-151', 'Invite several teammates at once', 'Admins paste several emails, pick a role and see pending invites in one place.', {
      type: 'feature', priority: 'high', column: 'c-progress', milestone: 'm-24', assignees: [ME, 'u-maya'], reporter: 'u-ana', design: 'requested', createdAt: ago(7),
      brief: {
        problem: 'Inviting a team of ten means filling in the same form ten times, and nobody can see who has not accepted yet.',
        stories: ['As an admin I want to paste a list of emails so that I invite my whole team in one go.', 'As an admin I want to see pending invites so that I can resend or revoke them.'],
        criteria: ['The invite form accepts several emails separated by commas or new lines.', 'A role is chosen once for all of them.', 'Pending invites are listed with Resend and Revoke.', 'Invalid emails are shown before anything is sent.'],
        outOfScope: ['Importing a CSV file'],
      },
    }),
    t('ACME-155', 'Upgrade test fails after button rename', 'E2E "Upgrade to Pro from pricing" fails at step 3: no button named "Upgrade" on the Pro card.', {
      type: 'bug', priority: 'highest', column: 'c-progress', milestone: 'm-24', assignees: [ME], reporter: 'u-jon', createdAt: ago(2, 6),
      brief: {
        problem: 'The end-to-end test "Upgrade to Pro from pricing" fails on main at step 3. It looks for a button named "Upgrade" on the Pro card and there is none any more.',
        stories: ['As QA I want the Upgrade test green on main so that a real break in the upgrade flow is noticed.', 'As a developer I want to know whether the test or the app is wrong so that the right one is fixed.'],
        criteria: ['"Upgrade to Pro from pricing" passes on main.', 'The test and the button agree on one name.'],
      },
    }),
    t('ACME-160', 'Onboarding checklist on the dashboard', 'New teams see 4 steps to get started; progress is saved per team.', {
      type: 'feature', priority: 'medium', column: 'c-planning', milestone: 'm-25', assignees: ['u-ana'], reporter: 'u-ana', createdAt: ago(4),
      brief: {
        problem: 'New teams land on an empty dashboard and do not know what to do first. Half of them never invite a teammate.',
        stories: ['As a new admin I want a short list of first steps so that I know how to set my team up.', 'As a teammate I want to see what is already done so that we do not do it twice.'],
        criteria: ['New teams see a "Get started" card with 4 steps.', 'A step is ticked when it is done.', 'Progress is saved per team.', 'The card can be dismissed when all steps are done.'],
      },
    }),
    t('ACME-163', 'Usage page with seat and storage meters', 'Show seats used, storage and API calls against the plan limits.', {
      type: 'feature', priority: 'medium', column: 'c-progress', milestone: 'm-25', assignees: [], reporter: 'u-ana', createdAt: ago(3, 12),
      brief: {
        problem: 'Teams find out they hit a plan limit when something stops working. They cannot see how close they are.',
        stories: ['As an admin I want to see how many seats we use so that I know when to upgrade.', 'As an admin I want to see storage and API calls against our limits so that nothing stops by surprise.'],
        criteria: ['The usage page shows seats used against the seat limit.', 'It shows storage used against the plan\'s storage.', 'It shows API calls this period against the limit.'],
      },
    }),
    t('ACME-149', 'Dense plan cards', 'Explore a denser card layout for small screens.', {
      type: 'plan', priority: 'low', column: 'c-review', milestone: 'm-25', assignees: ['u-maya'], reporter: 'u-maya', design: 'requested', createdAt: ago(6), related: ['ACME-142'],
      brief: {
        problem: 'On a phone only one plan card fits on the screen, so people scroll past the plan we want them to see.',
        stories: ['As a visitor on a phone I want to see the plans side by side so that I can compare them without scrolling.', 'As a designer I want to try a denser card so that we can judge it on real screens.'],
        criteria: ['Plan cards use less padding.', 'Two cards fit next to each other on a phone.'],
      },
    }),
    t('ACME-158', 'Empty state when no plans are available', 'Pricing shows a clear empty state when there are no plans.', {
      type: 'feature', priority: 'low', column: 'c-done', milestone: 'm-24', assignees: ['u-maya'], reporter: 'u-ana', design: 'approved', createdAt: ago(8), branch: 'studio/acme-158-empty-plans',
      brief: {
        problem: 'When the plans request comes back empty the pricing page is blank.',
        stories: ['As a visitor I want to be told when no plans can be shown so that I know what to do next.'],
        criteria: ['Pricing shows "No plans available" when there are no plans.', 'It offers a way to contact sales.'],
      },
    }),
    t('ACME-166', 'Checkout shows a spinner while the card is checked', 'Pay gives no feedback while the card is checked, so people click it twice.', {
      type: 'feature', priority: 'medium', column: 'c-todo', milestone: 'm-25', assignees: [ME], reporter: 'u-jon', createdAt: ago(2),
      brief: {
        problem: 'After clicking Pay nothing happens for a moment while the card is checked. People click again, and some are charged twice.',
        stories: ['As a buyer I want to see that my payment is being processed so that I do not click Pay twice.'],
        criteria: ['Pay shows a spinner while the card is checked.', 'Pay is disabled meanwhile.'],
      },
    }),
    t('ACME-167', 'Dark mode for pricing and checkout', 'Pricing and checkout follow the visitor\'s dark mode setting.', {
      type: 'feature', priority: 'low', column: 'c-todo', milestone: 'm-25', assignees: ['u-maya'], reporter: 'u-maya', createdAt: ago(1, 20),
      brief: {
        problem: 'The app is light only. Visitors who use dark mode get a bright page at night.',
        stories: ['As a visitor who uses dark mode I want pricing and checkout to be dark so that they are easy on the eyes.', 'As a designer I want dark values for every colour token so that new screens are dark for free.'],
        criteria: ['Pricing follows the system dark mode setting.', 'Checkout follows the system dark mode setting.', 'Text keeps enough contrast in both modes.'],
      },
    }),
    t('ACME-169', 'Server error on /api/plans in the preview', 'GET /api/plans returns 500 on pr-128; the preview has no plan rows.', {
      type: 'error', priority: 'high', column: 'c-todo', milestone: 'm-24', assignees: [], reporter: ME, createdAt: ago(0, 5), related: ['ACME-142'],
      brief: {
        problem: 'GET /api/plans returns 500 on the pr-128 preview. A preview copies tables and sign-in users but no app rows, and the handler reads the first plan without checking that there is one.',
        stories: ['As a reviewer I want the pricing page to load in a preview so that I can review a pull request.', 'As a developer I want the plans endpoint to cope with an empty table so that an empty database is not a server error.'],
        criteria: ['GET /api/plans returns an empty list when there are no plans.', 'Pricing shows "No plans available" instead of an error.'],
      },
    }),
  ];
  return Object.fromEntries(list.map((x) => [x.key, x]));
}

// ───────────────────────────── the project ─────────────────────────────

export function buildAcme(now: Time): Project {
  const ago = (days: number, hours = 0, mins = 0): Time => now - days * DAY - hours * HOUR - mins * MIN;
  const baseWs: Workspace = { id: 'main', kind: 'base', title: 'main', branch: 'main', owner: ME, cloud: false, checkedOutBy: [ME], status: 'active', worktree: '.', devPort: 5173, working: [], redo: [], threads: [], comments: [], createdAt: ago(40) };
  let p: Project = {
    id: 'acme-web', name: 'Acme web', repo: 'povio/acme-web', folder: '~/Povio/acme-web', stack: ['React', 'Vite', 'Tailwind', 'Povio UI', 'Robodev'], color: '#2f6bff', group: 'Acme',
    baseBranch: 'main', people: PEOPLE, board: BOARD, tickets: tickets(ago), rootSpec: ROOT_SPEC, commits: {},
    branches: { main: { name: 'main', head: null as unknown as CommitId, forkPoint: null as unknown as CommitId, remoteHead: null } },
    workspaces: { main: baseWs }, prs: {}, threads: {}, runs: {}, envs: {},
    backend: {
      linked: true, name: 'acme-web',
      secrets: [
        { name: 'STRIPE_SECRET_KEY', envs: ['preview', 'staging', 'production'], updatedAt: ago(30) },
        { name: 'RESEND_API_KEY', envs: ['staging', 'production'], updatedAt: ago(21) },
        { name: 'SESSION_SECRET', envs: ['local', 'preview', 'staging', 'production'], updatedAt: ago(38) },
      ],
      signIn: [{ method: 'Email and password', enabled: true }, { method: 'Google', enabled: true }, { method: 'Magic link', enabled: false }],
      backups: [
        { id: 'bk-prod-2', env: 'production', at: ago(0, 6), kind: 'auto', sizeMb: 412 },
        { id: 'bk-prod-1', env: 'production', at: ago(1, 6), kind: 'auto', sizeMb: 409 },
        { id: 'bk-staging-1', env: 'staging', at: ago(0, 6), kind: 'auto', sizeMb: 3 },
      ],
    },
    activity: [], next: { pr: FIRST_FREE_PR, ticket: 170, port: 5174 }, createdAt: ago(40), openedAt: now,
  };
  const act = (at: Time, by: Author, kind: Project['activity'][number]['kind'], text: string, ticket?: TicketKey, workspace?: WorkspaceId) => {
    p = addActivity(p, { at, by, kind, text, ...(ticket ? { ticket } : {}), ...(workspace ? { workspace } : {}) });
  };
  const commit = (branch: BranchName, message: string, author: Author, at: Time, changes: ChangeInput[], id?: CommitId): CommitId => {
    p = commitChanges(p, branch, changes, { message, author, at, id }).project;
    return p.branches[branch]!.head;
  };
  const pushAll = (branch: BranchName) => {
    p = { ...p, branches: { ...p.branches, [branch]: { ...p.branches[branch]!, remoteHead: p.branches[branch]!.head } } };
  };

  // ── main: the three commits of WORLD.md, History
  commit('main', 'Empty state when no plans are available (#121)', person('u-maya'), ago(4, 20), [
    { path: ['studio', 'states', 'no-plans'], value: json(STATES['no-plans']) },
    { path: ['tests', 'pricing-empty'], value: json(TESTS['pricing-empty']) },
  ], '4e1f9a2');
  p = { ...p, commits: { ...p.commits, '4e1f9a2': { ...p.commits['4e1f9a2']!, merged: { pr: 121, branch: 'studio/acme-158-empty-plans', ticket: 'ACME-158' } } } };
  commit('main', 'Clearer CTA on the Pro card', person('u-maya'), ago(3, 4), [{ path: ['nodes', 'pricing.card.pro.cta', 'text'], value: 'Upgrade to Pro' }], 'a1b2c3d');
  commit('main', 'Bump Povio UI to 6.0', person(ME), ago(2, 8), [{ path: ['tokens', '--radius-lg'], value: '14px' }], '9a37cff');
  p = { ...p, branches: { ...p.branches, main: { name: 'main', head: '9a37cff', forkPoint: '9a37cff', remoteHead: '9a37cff' } } };
  act(ago(4, 20), person('u-maya'), 'pr', 'Merged #121 Empty state when no plans are available', 'ACME-158', 'acme-158');
  act(ago(3, 4), person('u-maya'), 'commit', 'Clearer CTA on the Pro card', undefined, 'main');
  act(ago(2, 8), person(ME), 'commit', 'Bump Povio UI to 6.0', undefined, 'main');

  // ACME-158: merged as 4e1f9a2 (#121). The branch record stays for history.
  p = {
    ...p,
    branches: { ...p.branches, 'studio/acme-158-empty-plans': { name: 'studio/acme-158-empty-plans', head: '4e1f9a2', forkPoint: '4e1f9a2', remoteHead: '4e1f9a2' } },
    workspaces: { ...p.workspaces, 'acme-158': { id: 'acme-158', kind: 'ticket', title: 'Empty state when no plans are available', ticket: 'ACME-158', branch: 'studio/acme-158-empty-plans', owner: 'u-maya', cloud: false, checkedOutBy: [], status: 'merged', working: [], redo: [], threads: [], pr: 121, comments: [], createdAt: ago(6) } },
    prs: { ...p.prs, 121: { number: 121, branch: 'studio/acme-158-empty-plans', title: 'Empty state when no plans are available', body: 'ACME-158: Pricing shows a clear empty state when there are no plans.', author: 'u-maya', state: 'merged', checks: ['Build', 'Unit tests', 'E2E', 'Preview deploy'].map((name) => ({ name, status: 'pass' as const })), reviews: [{ by: ME, state: 'approved', at: ago(4, 21) }], createdAt: ago(5, 2), mergedAt: ago(4, 20), mergeCommit: '4e1f9a2' } },
  };

  // ── staging and production, main's own local database, and CI's run on main
  p = baseEnvs(p, now);
  // main is checked out on your machine like any workspace, so it has a local environment too: main's schema, fixture rows.
  p = createLocalEnv(p, 'main', ago(2, 7, 55));
  // CI does not run on your machine: its run on main is stamped as CI against staging.
  p = runTestsNow(p, 'main', { plans: 'all', by: CI, at: ago(2, 7, 50), target: 'staging' }).project;

  /** A workspace and its branch, forked at main's head. A local one of yours gets its own database. */
  const seed = (x: { id: WorkspaceId; ticket: TicketKey; branch: BranchName; owner: PersonId; at: Time; cloud?: boolean; pushed?: boolean }) => {
    const mine = x.owner === ME && !x.cloud;
    const head = p.branches.main!.head;
    const port = p.next.port;
    const ws: Workspace = {
      id: x.id, kind: 'ticket', title: p.tickets[x.ticket]!.title, ticket: x.ticket, branch: x.branch, owner: x.owner, cloud: !!x.cloud, checkedOutBy: x.cloud ? [] : [x.owner], status: 'active',
      ...(mine ? { worktree: `../acme-web.worktrees/${x.branch.split('/').pop()}`, devPort: port } : {}), working: [], redo: [], threads: [], comments: [], createdAt: x.at,
      ...(RESERVED_PRS[x.ticket] !== undefined ? { reservedPr: RESERVED_PRS[x.ticket] } : {}),
    };
    // Your own branches are on GitHub from the start: Save and agent turns push.
    p = { ...p, branches: { ...p.branches, [x.branch]: { name: x.branch, head, forkPoint: head, remoteHead: x.cloud || x.pushed || mine ? head : null } }, workspaces: { ...p.workspaces, [x.id]: ws }, next: mine ? { ...p.next, port: port + 1 } : p.next };
    p = patchTicket(p, x.ticket, { branch: x.branch });
    if (mine) p = createLocalEnv(p, x.id, x.at);
    act(x.at, x.cloud ? ROBODEV : person(x.owner), 'workspace', `Started work on ${x.ticket} ${ws.title}`, x.ticket, x.id);
  };
  const msg = (at: Time, m: Message extends infer M ? (M extends Message ? Omit<M, 'id' | 'at'> : never) : never): Message => ({ id: `m-${Math.round((now - at) / 1000)}-${m.kind}`, at, ...m }) as Message;
  const work = (at: Time, title: string, steps: string[], commitId?: CommitId): Message => msg(at, { kind: 'work', title, status: 'done', steps: steps.map((text) => ({ text, status: 'done' as const })), raw: [], endedAt: at + 4 * MIN, ...(commitId ? { commit: commitId } : {}) });

  // ── ACME-142 · Annual billing toggle on pricing (yours, in Review, PR #128)
  {
    const b = 'studio/acme-142-annual-billing';
    seed({ id: 'acme-142', ticket: 'ACME-142', branch: b, owner: ME, at: ago(2, 6) });
    const c1 = commit(b, 'Plan: annual billing', CLAUDE, ago(2, 5, 40), [{ path: ['studio', 'plans', 'ACME-142'], value: json(PLAN_142), title: 'Plan for ACME-142' }]);
    pushAll(b);
    p = approvePlan(p, 'acme-142', 'u-ana', ago(2, 3));
    p = { ...p, branches: { ...p.branches, [b]: { ...p.branches[b]!, head: p.branches[b]!.remoteHead! } } };
    const c2 = commit(b, 'Yearly prices and billing interval', CLAUDE, ago(2, 2), [
      { path: ['data', 'tables', 'plans', 'columns', 'price_yearly'], value: PLAN_142.items[0]!.effects[0]!.value },
      { path: ['data', 'tables', 'subscriptions', 'columns', 'interval'], value: PLAN_142.items[1]!.effects[0]!.value },
      { path: ['api', 'GET /api/plans', 'summary'], value: 'List plans with monthly and yearly prices' },
      { path: ['api', 'POST /api/checkout', 'summary'], value: 'Start a monthly or yearly subscription' },
    ]);
    const c3 = commit(b, 'Billing toggle on pricing, yearly by default', CLAUDE, ago(2, 1), [{ path: ['features', 'annualBilling'], value: true }, { path: ['features', 'yearlySavingLine'], value: true }]);
    const c4 = commit(b, 'Tests for yearly billing', CLAUDE, ago(2, 0, 30), [
      { path: ['tests', 'yearly-billing'], value: json(YEARLY_BILLING) },
      { path: ['tests', 'checkout-yearly'], value: json(CHECKOUT_YEARLY) },
      // Yearly is the default now, so the Upgrade test pays the yearly amount. Only that step changes.
      { path: ['tests', 'upgrade-to-pro', 'steps', 6], value: json(PAY_YEARLY_STEP), title: 'Upgrade test pays the yearly price ($276)' },
    ]);
    p = applyMigrations(p, 'local:acme-142', ME, ago(2, 1, 50));
    const run = runTestsNow(p, 'acme-142', { plans: 'related', by: CLAUDE, at: ago(2, 0, 20) });
    p = run.project;
    p = { ...p, next: { ...p.next, pr: 128 } };
    const shared = share(p, 'acme-142', ME, ago(2, 0, 10), { by: CLAUDE });
    if (shared.ok) p = shared.project;
    p = { ...p, next: { ...p.next, pr: FIRST_FREE_PR } };
    p = applyMigrations(p, 'preview:128', ME, ago(2, 0, 9));
    p = linkLogsToTicket(p, 'preview:128', 'GET /api/plans', 'ACME-169');
    p = reviewPr(p, 'acme-142', 'u-ana', 'approved', 'Yearly by default reads well. Good to go from my side.', ago(1, 3));
    p = settleChecks(p, 128, ago(2, 0, 2));
    // The preview deploy check is still running when the demo opens; the clock lets it pass.
    if (p.prs[128]) p = patchPr(p, 128, { checks: p.prs[128]!.checks.map((c) => (c.name === 'Preview deploy' ? { name: c.name, status: 'pending' as const } : c)) });
    p = patchTicket(p, 'ACME-142', { column: 'c-review' });
    p = newThread(p, 'acme-142', {
      agent: 'claude-code', startedBy: ME, at: ago(2, 6), status: 'done', id: 'th-acme-142',
      messages: [
        msg(ago(2, 6), { kind: 'note', text: `Workspace created on ${b}`, tone: 'info' }),
        msg(ago(2, 5, 55), { kind: 'user', by: ME, text: 'Plan this ticket. Build it once the plan is approved.' }),
        work(ago(2, 5, 45), 'Planning annual billing', ['Read the ticket', 'Look at pricing, checkout and the plans table', 'Write the plan'], c1),
        msg(ago(2, 5, 40), { kind: 'plan', text: 'Data: add plans.price_yearly and subscriptions.interval.\nAPI: GET /api/plans returns yearly prices; POST /api/checkout accepts the interval.\nScreens: a Monthly/Yearly switch on pricing with Yearly selected; checkout uses the chosen interval.\nTests: yearly prices on pricing; checkout charges the yearly price.', decision: 'approved', note: 'Approved by Ana Lopez' }),
        work(ago(2, 2), 'Yearly prices and billing interval', ['Add plans.price_yearly and subscriptions.interval', 'Return yearly prices from GET /api/plans', 'Accept the interval in POST /api/checkout'], c2),
        work(ago(2, 1), 'Billing toggle on pricing, yearly by default', ['Add BillingToggle', 'Show yearly prices on the plan cards', 'Use the chosen interval in the order summary'], c3),
        work(ago(2, 0, 30), 'Tests for yearly billing', ['Add the yearly pricing test', 'Add the yearly checkout test', 'Update the Upgrade test to pay $276'], c4),
        ...(run.run ? [msg(ago(2, 0, 20), { kind: 'tests', run: run.run.id })] : []),
        msg(ago(2, 0, 10), { kind: 'note', text: 'Pull request #128 opened', tone: 'ok' }),
        msg(ago(2, 0, 8), { kind: 'agent', text: 'Annual billing is built: pricing opens on Yearly with the monthly equivalent and "billed yearly", and checkout charges the interval you chose. Every item of the plan is done.\n\nOne thing goes beyond the plan: I added a saving line under the yearly price ("Save $72 a year"). It is listed as a change outside the plan, so remove it if you do not want it.\n\nOf the 4 related tests 3 pass. "Upgrade to Pro from pricing" fails, as it does on main (ACME-155).' }),
      ],
    }).project;
    act(ago(2, 2), CLAUDE, 'commit', 'Yearly prices and billing interval', 'ACME-142', 'acme-142');
    act(ago(2, 1), CLAUDE, 'commit', 'Billing toggle on pricing, yearly by default', 'ACME-142', 'acme-142');
  }

  // ── ACME-151 · Invite several teammates at once (yours, the agent is working)
  {
    const b = 'studio/acme-151-bulk-invites';
    seed({ id: 'acme-151', ticket: 'ACME-151', branch: b, owner: ME, at: ago(1, 5) });
    const c1 = commit(b, 'Plan: bulk invites', CLAUDE, ago(1, 4, 40), [{ path: ['studio', 'plans', 'ACME-151'], value: json(PLAN_151), title: 'Plan for ACME-151' }]);
    p = approvePlan(p, 'acme-151', ME, ago(1, 4, 20));
    const c2 = commit(b, 'invites table and endpoints', CLAUDE, ago(1, 3), [
      { path: ['data', 'tables', 'invites'], value: json(INVITES_TABLE) },
      { path: ['api', 'POST /api/team/invites'], value: json(INVITES_POST) },
      { path: ['api', 'GET /api/team/invites'], value: json(INVITES_GET) },
    ]);
    // The agent applied the invites migration to this workspace's local database.
    p = applyMigrations(p, 'local:acme-151', ME, ago(1, 2, 58));
    const c3 = commit(b, 'Invite form takes several emails', CLAUDE, ago(0, 2), [{ path: ['features', 'bulkInvites'], value: true }, { path: ['nodes', 'team.invite.submit', 'text'], value: 'Send invites' }]);
    // Agent turns push, so the branch is on GitHub with everything that is on it.
    pushAll(b);
    const thread = newThread(p, 'acme-151', {
      agent: 'claude-code', startedBy: ME, at: ago(1, 5), status: 'working', id: 'th-acme-151', script: [TURN_151_PENDING],
      messages: [
        msg(ago(1, 5), { kind: 'note', text: `Workspace created on ${b}`, tone: 'info' }),
        msg(ago(1, 4, 55), { kind: 'user', by: ME, text: 'Plan bulk invites, then build it step by step.' }),
        work(ago(1, 4, 45), 'Planning bulk invites', ['Read the ticket', 'Look at the team page and the invite endpoint', 'Write the plan'], c1),
        msg(ago(1, 4, 40), { kind: 'plan', text: 'Data: a new invites table.\nAPI: POST /api/team/invites for several emails; GET /api/team/invites for the pending ones.\nScreens: the invite form takes several emails and one role; a Pending invites list with Resend and Revoke.\nTests: update "Invite a teammate".', decision: 'approved' }),
        work(ago(1, 3), 'invites table and endpoints', ['Add the invites table', 'Add POST /api/team/invites', 'Add GET /api/team/invites', 'Apply the migration to the local database'], c2),
        msg(ago(1, 2, 55), { kind: 'agent', text: 'The invites table and both endpoints are on the branch. I applied the migration to this workspace\'s local database, so the table is there to try.' }),
        msg(ago(0, 2, 10), { kind: 'user', by: ME, text: 'Go on with the form.' }),
        work(ago(0, 2), 'Invite form takes several emails', ['Turn the email field into a list of emails', 'Add the role picker', 'Rename the button to "Send invites"'], c3),
        msg(ago(0, 1, 50), { kind: 'agent', text: 'The form takes several emails and one role now. Next is the pending invites list.' }),
      ],
    });
    p = thread.project;
    // The turn "Pending invites list" is in progress: its first step is done, the second is running. It goes on
    // once the project is opened (see holdThread), so the story can watch it.
    p = playBeat(p, thread.thread.id, ago(0, 0, 2));
    p = playBeat(p, thread.thread.id, ago(0, 0, 1));
    p = holdThread(p, thread.thread.id);
    act(ago(0, 2), CLAUDE, 'commit', 'Invite form takes several emails', 'ACME-151', 'acme-151');
  }

  // ── ACME-155 · Upgrade test fails after button rename (yours, the agent asks)
  {
    const b = 'studio/acme-155-upgrade-test';
    seed({ id: 'acme-155', ticket: 'ACME-155', branch: b, owner: ME, at: ago(0, 4) });
    p = newThread(p, 'acme-155', {
      agent: 'claude-code', startedBy: ME, at: ago(0, 4), status: 'question', id: 'th-acme-155', script: TURNS_155,
      messages: [
        msg(ago(0, 4), { kind: 'note', text: `Workspace created on ${b}`, tone: 'info' }),
        msg(ago(0, 3, 58), { kind: 'user', by: ME, text: 'Find out why the Upgrade test fails and fix it.' }),
        work(ago(0, 3, 55), 'Looking into the failing test', ['Run "Upgrade to Pro from pricing"', 'Read the Pro card', 'Find when the button name changed']),
        msg(ago(0, 3, 50), { kind: 'question', text: 'The Pro button was renamed from "Upgrade" to "Upgrade to Pro" in a1b2c3d (Clearer CTA on the Pro card, Maya). Should I update the test, or rename the button back?', options: [{ id: 'test', label: 'Update the test', detail: 'Keeps the new name' }, { id: 'app', label: 'Rename the button back', detail: 'Undoes a1b2c3d' }] }),
      ],
    }).project;
    p = addTicketComment(p, 'ACME-155', person('u-jon'), 'Fails on every run since yesterday. Step 3 cannot find the Upgrade button.', ago(2, 5));
  }

  // ── ACME-160 · Onboarding checklist (Ana's branch on GitHub, plan waits for you)
  {
    const b = 'studio/acme-160-onboarding-checklist';
    seed({ id: 'acme-160', ticket: 'ACME-160', branch: b, owner: 'u-ana', at: ago(1, 8), pushed: true });
    commit(b, 'Plan: onboarding checklist', person('u-ana'), ago(1, 7), [{ path: ['studio', 'plans', 'ACME-160'], value: json(PLAN_160), title: 'Plan for ACME-160' }]);
    pushAll(b);
    p = patchTicket(p, 'ACME-160', { column: 'c-planning' });
    p = addTicketComment(p, 'ACME-160', person('u-ana'), 'Urban, can you look at the plan before I hand this to an agent? I am not sure about the table.', ago(1, 6, 50));
    act(ago(1, 7), person('u-ana'), 'plan', 'Proposed a change plan for ACME-160 and asked Urban to review it', 'ACME-160', 'acme-160');
  }

  // ── ACME-163 · Usage page (Robodev agent in the cloud, working)
  {
    const b = 'robodev/acme-163';
    seed({ id: 'acme-163', ticket: 'ACME-163', branch: b, owner: ME, at: ago(1, 10), cloud: true });
    const remote = (message: string, at: Time, changes: ChangeInput[]): CommitId => {
      p = commitRemote(p, b, changes, { message, author: ROBODEV, at }).project;
      return p.branches[b]!.head;
    };
    const c1 = remote('Plan: usage page', ago(1, 9, 30), [{ path: ['studio', 'plans', 'ACME-163'], value: json(PLAN_163), title: 'Plan for ACME-163' }]);
    p = approvePlan(p, 'acme-163', ME, ago(1, 2));
    const c2 = remote('Usage endpoint and storage counter', ago(0, 3), [{ path: ['api', 'GET /api/usage'], value: json(USAGE_API) }, { path: ['data', 'tables', 'teams', 'columns', 'storage_used'], value: { type: 'integer', default: '0' } }]);
    const thread = newThread(p, 'acme-163', {
      agent: 'robodev', startedBy: ME, at: ago(1, 10), status: 'working', id: 'th-acme-163', script: [TURN_163_USAGE],
      messages: [
        msg(ago(1, 10), { kind: 'note', text: `${AGENTS.robodev.label} started on ${b}`, tone: 'info' }),
        work(ago(1, 9, 35), 'Planning the usage page', ['Read the ticket', 'Look at teams, plans and the navigation', 'Write the plan'], c1),
        msg(ago(1, 9, 30), { kind: 'plan', text: 'Route: add /usage with seats, storage and API-call meters, and a nav item.\nAPI: add GET /api/usage.\nData: add teams.storage_used (integer, default 0).', decision: 'approved' }),
        work(ago(0, 3), 'Usage endpoint and storage counter', ['Add teams.storage_used', 'Add GET /api/usage'], c2),
      ],
    });
    p = thread.project;
    p = playBeat(p, thread.thread.id, ago(0, 0, 3));
    p = playBeat(p, thread.thread.id, ago(0, 0, 2));
    p = holdThread(p, thread.thread.id);
    act(ago(0, 3), ROBODEV, 'commit', 'Usage endpoint and storage counter', 'ACME-163', 'acme-163');
  }

  // ── ACME-149 · Dense plan cards (Maya's, PR #131, your review is requested)
  {
    const b = 'studio/acme-149-dense-cards';
    seed({ id: 'acme-149', ticket: 'ACME-149', branch: b, owner: 'u-maya', at: ago(1, 12), pushed: true });
    commit(b, 'Denser plan cards', person('u-maya'), ago(1, 1), [
      { path: ['features', 'denseCards'], value: true },
      { path: ['nodes', 'pricing.card.starter', 'padding'], value: 16 },
      { path: ['nodes', 'pricing.card.pro', 'padding'], value: 16 },
      { path: ['nodes', 'pricing.card.team', 'padding'], value: 16 },
      { path: ['nodes', 'pricing.grid', 'gap'], value: 16 },
    ]);
    p = { ...p, next: { ...p.next, pr: 131 } };
    const shared = share(p, 'acme-149', 'u-maya', ago(1, 0, 50), { reviewers: [ME] });
    if (shared.ok) p = shared.project;
    p = { ...p, next: { ...p.next, pr: FIRST_FREE_PR } };
    // Maya loaded the sample data into her preview, so pr-131 shows plans. pr-128 has none (ACME-169).
    const loaded = loadSampleData(p, 'preview:131', ago(1, 0, 47));
    if (loaded.ok) p = loaded.project;
    act(ago(1, 0, 47), person('u-maya'), 'deploy', 'Loaded sample data into pr-131', 'ACME-149', 'acme-149');
    p = runTestsNow(p, 'acme-149', { plans: 'related', by: CI, at: ago(1, 0, 45) }).project;
    p = settleChecks(p, 131, ago(1, 0, 40));
    p = patchTicket(p, 'ACME-149', { column: 'c-review' });
    p = addTicketComment(p, 'ACME-149', person('u-maya'), 'Two cards fit side by side on a phone now. Urban, could you review? It touches the same plan card as annual billing.', ago(1, 0, 48));
  }

  // ── tickets nobody started
  p = addTicketComment(p, 'ACME-169', person(ME), 'Filed from the pr-128 logs: GET /api/plans answers 500 because the preview has no plan rows.', ago(0, 5), true);
  act(ago(0, 5), person(ME), 'board', 'Filed ACME-169 Server error on /api/plans in the preview from the pr-128 logs', 'ACME-169');
  act(ago(2), person('u-jon'), 'board', 'Created ACME-166 Checkout shows a spinner while the card is checked', 'ACME-166');
  act(ago(2, 6), person('u-jon'), 'board', 'Created ACME-155 Upgrade test fails after button rename', 'ACME-155');

  return { ...p, activity: [...p.activity].sort((a, b) => b.at - a.at) };
}
