/**
 * A branch with features turned on, for the dev gallery and the unit tests of the simulated app:
 * the feature flag plus what its ticket also brings (endpoints, columns, rows, the route).
 * The real branches of the demo are built by the world from commits; this is only a stand-in.
 */
import { setAt } from '@/model/spec';
import type { ApiSpec, AppSpec, FeatureId, Row } from '@/model/types';
import { BE, FIXTURE_ROWS, MAIN_SPEC, PREVIEW_EMPTY_TABLES, USAGE_ROUTE, YEARLY_PRICES } from '@/sim/world/base';
import { HOME_NODES } from './nodes';
import type { Rows } from './screens';

const api = (method: ApiSpec['method'], path: string, file: string, summary: string, reads: string[], writes: string[], usedBy: string[]): [string, ApiSpec] =>
  [`${method} ${path}`, { method, path, file: BE + file, summary, auth: 'user', reads, writes, usedBy }];

export const DEV_INVITES: Row[] = [
  { id: 'inv-a', team_id: 't-acme', email: 'sam@acme.test', role: 'member', status: 'pending', invited_by: 'u-urban', created_at: '2026-11-28T10:00:00Z' },
  { id: 'inv-b', team_id: 't-acme', email: 'lee@acme.test', role: 'admin', status: 'pending', invited_by: 'u-ana', created_at: '2026-11-30T15:30:00Z' },
];
export const DEV_ONBOARDING: Row[] = [
  { id: 'ob-1', team_id: 't-acme', step: 'invite', done_at: '2026-11-20T09:00:00Z' },
  { id: 'ob-2', team_id: 't-acme', step: 'project', done_at: '2026-11-21T09:00:00Z' },
  { id: 'ob-3', team_id: 't-acme', step: 'billing', done_at: null },
  { id: 'ob-4', team_id: 't-acme', step: 'profile', done_at: null },
];

/** main (or `from`) with these features on, and a database where their migrations have run. */
export function devWorld(features: FeatureId[], from: { spec?: AppSpec; rows?: Rows } = {}): { spec: AppSpec; rows: Rows } {
  let spec = from.spec ?? MAIN_SPEC;
  let rows: Rows = { ...(from.rows ?? FIXTURE_ROWS) };
  const on = (f: FeatureId) => features.includes(f);
  const add = (entry: [string, ApiSpec]) => { spec = setAt(spec, ['api', entry[0]], entry[1] as never); };
  for (const f of features) spec = setAt(spec, ['features', f], true);
  if (on('annualBilling')) {
    spec = setAt(spec, ['data', 'tables', 'plans', 'columns', 'price_yearly'], { type: 'integer' });
    spec = setAt(spec, ['data', 'tables', 'subscriptions', 'columns', 'interval'], { type: 'text', enum: ['month', 'year'], default: "'month'" });
    rows.plans = rows.plans?.map((p) => ({ ...p, price_yearly: YEARLY_PRICES[String(p.id)] ?? 0 }));
    rows.subscriptions = rows.subscriptions?.map((s) => ({ ...s, interval: 'month' }));
  }
  if (on('bulkInvites') || on('pendingInvites')) {
    add(api('POST', '/api/team/invites', 'team/invites-create.ts', 'Invite several teammates', ['teams'], ['invites'], ['/settings/team']));
    add(api('GET', '/api/team/invites', 'team/invites-list.ts', 'Pending invites of the team', ['invites'], [], ['/settings/team']));
    rows.invites = rows.invites ?? DEV_INVITES;
  }
  if (on('onboardingChecklist')) {
    add(api('GET', '/api/onboarding', 'onboarding/get.ts', 'Onboarding steps of the team', ['onboarding_steps'], [], ['/dashboard']));
    add(api('POST', '/api/onboarding/complete', 'onboarding/complete.ts', 'Mark an onboarding step done', ['onboarding_steps'], ['onboarding_steps'], ['/dashboard']));
    rows.onboarding_steps = rows.onboarding_steps ?? DEV_ONBOARDING;
  }
  if (on('usagePage')) {
    spec = setAt(spec, ['routes', '/usage'], USAGE_ROUTE as never);
    add(api('GET', '/api/usage', 'usage/get.ts', 'Seats, storage and API calls against the plan limits', ['teams', 'team_members'], [], ['/usage']));
    spec = setAt(spec, ['data', 'tables', 'teams', 'columns', 'storage_used'], { type: 'integer', default: '0' });
    rows.teams = rows.teams?.map((t) => ({ ...t, storage_used: t.id === 't-acme' ? 38 : 2 }));
  }
  return { spec, rows };
}

/** A preview database: tables and sign-in users, no app rows. */
export function previewRows(rows: Rows = FIXTURE_ROWS): Rows {
  const out: Rows = { ...rows };
  for (const t of PREVIEW_EMPTY_TABLES) if (out[t]) out[t] = [];
  return out;
}

/** A starter project: a home screen and sign-in, nothing else yet. */
export function starterSpec(): AppSpec {
  return {
    ...MAIN_SPEC,
    nodes: { ...MAIN_SPEC.nodes, ...HOME_NODES },
    routes: {
      '/': { title: 'Home', file: 'apps/fe/src/routes/index.tsx', auth: 'public', nav: true },
      '/login': MAIN_SPEC.routes['/login'],
    },
    tests: {},
    studio: { states: { default: MAIN_SPEC.studio.states.default }, pages: {}, demos: {}, plans: {}, whiteboards: {} },
  };
}
