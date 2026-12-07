/**
 * How the simulated backend answers an API call, from a branch's spec and one database's rows.
 * The screens, the test runner, Backend's "Try it" and the logs all use this one function,
 * so an endpoint behaves the same wherever it is called.
 *
 * `rows[table] === undefined` means the table does not exist in that database
 * (its migration has not been applied there).
 */
import type { ApiId, AppSpec, Json, MockRule, PersonId, Row } from '@/model/types';

export interface ApiRequest {
  body?: Record<string, Json>;
  /** The signed-in user. null or omitted = signed out. */
  as?: PersonId | null;
}
export interface ApiAnswer {
  status: number;
  body: Json;
  ms: number;
  /** Set on a crash (5xx): what was thrown and where. */
  error?: { message: string; stack: string[] };
}

type Rows = Record<string, Row[] | undefined>;
const ok = (body: Json, ms = 42): ApiAnswer => ({ status: 200, body, ms });
const fail = (status: number, message: string): ApiAnswer => ({ status, body: { error: message }, ms: 18 });
const crash = (message: string, at: string): ApiAnswer => ({ status: 500, body: { error: 'Internal server error' }, ms: 31, error: { message, stack: [at, 'at handle (node_modules/@robodev/runtime/src/router.ts:88:16)'] } });

/** Reads a table, or reports the Postgres error when it does not exist in this database. */
function table(rows: Rows, name: string, file: string): Row[] | ApiAnswer {
  const t = rows[name];
  return t ?? crash(`relation "${name}" does not exist`, `at query (${file}:9:20)`);
}
const isAnswer = (x: Row[] | ApiAnswer): x is ApiAnswer => !Array.isArray(x);
const EMAIL = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
export const DECLINED_CARD = '4000 0000 0000 0002';

function teamOf(rows: Rows, user: PersonId | null | undefined): Row | undefined {
  const member = (rows.team_members ?? []).find((m) => m.user_id === user);
  return (rows.teams ?? []).find((t) => t.id === member?.team_id);
}

export function answerApi(spec: AppSpec, rows: Rows, id: ApiId, req: ApiRequest = {}, mocks: MockRule[] = []): ApiAnswer {
  const api = spec.api[id];
  if (!api) return fail(404, `No handler for ${id}`);
  const mock = mocks.find((m) => m.api === id);
  if (mock) {
    if (mock.body === 'error') return { status: mock.status >= 400 ? mock.status : 500, body: { error: 'Internal server error' }, ms: 20 };
    return { status: mock.status, body: mock.body === 'empty' || mock.body === undefined ? [] : mock.body, ms: 20 };
  }
  if (api.auth !== 'public' && !req.as) return fail(401, 'Sign in to continue');
  const body = req.body ?? {};
  const team = teamOf(rows, req.as);

  switch (id) {
    case 'GET /api/plans': {
      const plans = table(rows, 'plans', api.file);
      if (isAnswer(plans)) return plans;
      if (!plans.length && !api.flags?.handlesEmpty) return crash("Cannot read properties of undefined (reading 'price_monthly')", `at listPlans (${api.file}:14:28)`);
      return ok([...plans].sort((a, b) => Number(a.sort) - Number(b.sort)));
    }
    case 'POST /api/checkout': {
      const plans = table(rows, 'plans', api.file);
      if (isAnswer(plans)) return plans;
      const plan = plans.find((p) => p.id === body.plan);
      if (!plan) return fail(422, 'Choose a plan');
      if (String(body.card ?? '').replace(/\s+/g, ' ').trim() === DECLINED_CARD) return fail(402, 'Your card was declined');
      const yearly = body.interval === 'year' && 'interval' in (spec.data.tables.subscriptions?.columns ?? {});
      if (yearly && !(rows.subscriptions ?? []).every((s) => 'interval' in s) && (rows.subscriptions ?? []).length) return crash('column "interval" of relation "subscriptions" does not exist', `at createSubscription (${api.file}:31:12)`);
      const amount = yearly ? Number(plan.price_yearly ?? 0) : Number(plan.price_monthly ?? 0);
      return ok({ subscription: { plan: plan.id, interval: yearly ? 'year' : 'month', amount } }, 380);
    }
    case 'GET /api/me': {
      const user = (rows.users ?? []).find((u) => u.id === req.as);
      if (!user) return fail(401, 'Sign in to continue');
      const plan = (rows.plans ?? []).find((p) => p.id === team?.plan_id);
      return ok({ user, team: team ?? null, plan: plan ?? null });
    }
    case 'GET /api/team/members': {
      const members = table(rows, 'team_members', api.file);
      if (isAnswer(members)) return members;
      return ok(members.filter((m) => m.team_id === team?.id).map((m) => {
        const u = (rows.users ?? []).find((x) => x.id === m.user_id);
        return { id: m.id, user_id: m.user_id, name: u?.name ?? '', email: u?.email ?? '', role: m.role };
      }));
    }
    case 'POST /api/team/invite': {
      const email = String(body.email ?? '').trim();
      if (!EMAIL.test(email)) return fail(422, 'Enter a valid email');
      return ok({ invited: email }, 120);
    }
    case 'POST /api/team/invites': {
      const invites = table(rows, 'invites', api.file);
      if (isAnswer(invites)) return invites;
      const emails = (Array.isArray(body.emails) ? body.emails : String(body.emails ?? '').split(/[\s,;]+/)).map((e) => String(e).trim()).filter(Boolean);
      const invalid = emails.filter((e) => !EMAIL.test(e));
      if (!emails.length) return fail(422, 'Enter at least one email');
      if (invalid.length) return { status: 422, body: { error: 'Some emails are not valid', invalid }, ms: 18 };
      return ok({ invited: emails.length, emails, role: body.role ?? 'member' }, 160);
    }
    case 'GET /api/team/invites': {
      const invites = table(rows, 'invites', api.file);
      if (isAnswer(invites)) return invites;
      return ok(invites.filter((i) => i.team_id === team?.id && i.status === 'pending'));
    }
    case 'GET /api/billing/invoices': {
      const invoices = table(rows, 'invoices', api.file);
      if (isAnswer(invoices)) return invoices;
      const subs = (rows.subscriptions ?? []).filter((s) => s.team_id === team?.id).map((s) => s.id);
      return ok(invoices.filter((i) => subs.includes(i.subscription_id as string)));
    }
    case 'POST /api/auth/sign-in': {
      const user = (rows.users ?? []).find((u) => u.email === String(body.email ?? '').trim());
      if (!user || !body.password) return fail(401, 'Email or password is not right');
      return ok({ user }, 210);
    }
    case 'GET /api/onboarding': {
      const steps = table(rows, 'onboarding_steps', api.file);
      if (isAnswer(steps)) return steps;
      const done = steps.filter((s) => s.team_id === team?.id && s.done_at);
      return ok(['invite', 'project', 'billing', 'profile'].map((step) => ({ step, done: done.some((d) => d.step === step) })));
    }
    case 'POST /api/onboarding/complete': {
      const steps = table(rows, 'onboarding_steps', api.file);
      if (isAnswer(steps)) return steps;
      return ok({ step: body.step ?? null, done: true }, 90);
    }
    case 'GET /api/usage': {
      if (team && !('storage_used' in team) && 'storage_used' in (spec.data.tables.teams?.columns ?? {})) return crash('column teams.storage_used does not exist', `at getUsage (${api.file}:12:18)`);
      const seats = (rows.team_members ?? []).filter((m) => m.team_id === team?.id).length;
      return ok({ seats: { used: seats, limit: Number(team?.seats_limit ?? 5) }, storage: { used: Number(team?.storage_used ?? 0) || 38, limit: 100, unit: 'GB' }, apiCalls: { used: 61200, limit: 100000 } });
    }
    default:
      return ok({ ok: true });
  }
}
