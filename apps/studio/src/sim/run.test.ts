import { describe, expect, test } from 'bun:test';
import { setAt } from '@/model/spec';
import type { AppSpec, TestPlan } from '@/model/types';
import { textOf } from '@/sim/app/el';
import { devWorld } from '@/sim/app/fixtures';
import { render } from '@/sim/app/screens';
import type { Rows } from '@/sim/app/screens';
import { FIXTURE_ROWS, MAIN_SPEC, ROOT_SPEC, step, TESTS, TEST_FILE, YEARLY_PRICES } from '@/sim/world/base';
import { explainFailure, plansTouching, routesOf, runPlan } from './run';

const run = (spec: AppSpec, plan: TestPlan, rows: Rows = FIXTURE_ROWS) => runPlan(spec, plan, { viewport: 'desktop', rows });
const plan = (id: string, title: string, steps: TestPlan['steps']): TestPlan => ({ id, title, file: TEST_FILE(id), steps });

describe('main', () => {
  test('6 plans: 5 pass, upgrade-to-pro fails at step 3 with the new name', () => {
    const results = Object.values(MAIN_SPEC.tests).map((p) => run(MAIN_SPEC, p));
    expect(results).toHaveLength(6);
    expect(results.filter((r) => r.status === 'pass').map((r) => r.plan).sort()).toEqual(['checkout-declined', 'invite-teammate', 'pricing-empty', 'pricing-three-plans', 'sign-in']);
    const failed = results.find((r) => r.status === 'fail')!;
    expect(failed.plan).toBe('upgrade-to-pro');
    expect(failed.failedAt).toBe(2);
    expect(failed.steps.map((s) => s.status)).toEqual(['pass', 'pass', 'fail', 'skipped', 'skipped', 'skipped', 'skipped', 'skipped']);
    expect(failed.steps[2].found).toBe('Upgrade to Pro');
    expect(failed.steps[2].message).toBe('No button named "Upgrade" in the Pro card.');
    expect(failed.steps[2].moment.route).toBe('/pricing');
    expect(failed.steps[3].moment).toEqual(failed.steps[2].moment);
  });
  test('the same at every screen size', () => {
    for (const viewport of ['phone', 'tablet', 'desktop'] as const) {
      const results = Object.values(MAIN_SPEC.tests).map((p) => runPlan(MAIN_SPEC, p, { viewport, rows: FIXTURE_ROWS }));
      expect(results.filter((r) => r.status === 'fail').map((r) => [r.plan, r.failedAt])).toEqual([['upgrade-to-pro', 2]]);
    }
  });
  test('on the first commit the button is still "Upgrade" and the plan passes', () => {
    const r = run(ROOT_SPEC, ROOT_SPEC.tests['upgrade-to-pro']);
    expect(r.status).toBe('pass');
    expect(r.failedAt).toBeUndefined();
    expect(r.steps.at(-1)?.moment.route).toBe('/checkout/success');
    expect(Object.keys(ROOT_SPEC.tests)).toHaveLength(5);
    expect(Object.values(ROOT_SPEC.tests).every((p) => run(ROOT_SPEC, p).status === 'pass')).toBe(true);
  });
  test('a run is deterministic, and every step keeps a moment the frame can be redrawn from', () => {
    const a = run(MAIN_SPEC, TESTS['sign-in']);
    expect(run(MAIN_SPEC, TESTS['sign-in'])).toEqual(a);
    expect(a.ms).toBe(a.steps.reduce((n, s) => n + s.ms, 0));
    expect(a.steps.every((s) => s.ms > 0)).toBe(true);
    expect(a.steps.map((s) => s.moment.route)).toEqual(['/login', '/login', '/login', '/dashboard', '/dashboard', '/dashboard']);
    expect(a.steps[1].moment.vars.email).toBe('urban@acme.test');
    expect(textOf(render({ spec: MAIN_SPEC, rows: FIXTURE_ROWS, viewport: 'desktop' }, a.steps[5].moment))).toContain('Welcome back');
    const declined = run(MAIN_SPEC, TESTS['checkout-declined']);
    expect(textOf(render({ spec: MAIN_SPEC, rows: FIXTURE_ROWS, viewport: 'phone' }, declined.steps[1].moment))).toContain('Your card was declined');
  });
  test('explainFailure says what was there and offers the fixed step', () => {
    const p = MAIN_SPEC.tests['upgrade-to-pro'];
    const why = explainFailure(MAIN_SPEC, p, run(MAIN_SPEC, p));
    expect(why.summary).toBe('No button named "Upgrade" in the Pro card. There is one named "Upgrade to Pro".');
    expect(why.suggestion).toEqual({ kind: 'update-step', step: 2, action: { kind: 'click', role: 'button', name: 'Upgrade to Pro', within: 'Pro' }, text: 'Click Upgrade to Pro on the Pro card' });
    // Applying the suggestion fixes the plan on main.
    const fixed = setAt(p, ['steps', 2], step(why.suggestion!.text, why.suggestion!.action) as never);
    expect(run(MAIN_SPEC, fixed).status).toBe('pass');
    expect(explainFailure(MAIN_SPEC, fixed, run(MAIN_SPEC, fixed))).toEqual({ summary: 'Every step passed.' });
  });
});

describe('annual billing (ACME-142)', () => {
  const spec = setAt(MAIN_SPEC, ['features', 'annualBilling'], true);
  const rows = { ...FIXTURE_ROWS, plans: FIXTURE_ROWS.plans.map((p) => ({ ...p, price_yearly: YEARLY_PRICES[String(p.id)] })) };
  const yearly = plan('yearly-billing', 'Pricing shows yearly prices first', [
    step('Open the pricing page', { kind: 'goto', route: '/pricing' }),
    step('See Pro at $23 per month', { kind: 'expectText', text: '$23', within: 'Pro' }),
    step('See that it is billed yearly', { kind: 'expectText', text: 'billed yearly', within: 'Pro' }),
    step('Switch to Monthly', { kind: 'click', role: 'switch', name: 'Monthly' }),
    step('See Pro at $29 per month', { kind: 'expectText', text: '$29', within: 'Pro' }),
  ]);
  const checkoutYearly = plan('checkout-yearly', 'Checkout charges the yearly price', [
    step('Open the pricing page', { kind: 'goto', route: '/pricing' }),
    step('Click Upgrade to Pro on the Pro card', { kind: 'click', role: 'button', name: 'Upgrade to Pro', within: 'Pro' }),
    step('Land on checkout', { kind: 'expectUrl', route: '/checkout' }),
    step('See the yearly Pro plan', { kind: 'expectText', text: 'Pro plan · yearly' }),
    step('See the yearly amount on the button', { kind: 'expectVisible', role: 'button', name: 'Pay $276' }),
  ]);
  test('the two plans of the ticket pass on the branch', () => {
    expect(run(spec, yearly, rows).status).toBe('pass');
    expect(run(spec, checkoutYearly, rows).status).toBe('pass');
    expect(run(spec, yearly, rows).steps[4].moment.vars.interval).toBe('month');
  });
  test('and fail on main, in plain words', () => {
    const a = run(MAIN_SPEC, yearly);
    expect([a.failedAt, a.steps[1].message, a.steps[1].found]).toEqual([1, 'The text "$23" is not in the Pro card.', '$29']);
    const b = run(MAIN_SPEC, checkoutYearly);
    expect([b.failedAt, b.steps[3].found]).toEqual([3, 'Pro plan · monthly']);
  });
  test('main\'s plans on the branch: the Upgrade plan still stops at the renamed button, the rest pass', () => {
    const results = Object.values(spec.tests).map((p) => run(spec, p, rows));
    expect(results.filter((r) => r.status === 'fail').map((r) => [r.plan, r.failedAt, r.steps[r.failedAt!].found])).toEqual([['upgrade-to-pro', 2, 'Upgrade to Pro']]);
  });
  test('with the button name fixed, the Upgrade plan stops at the Pay button: yearly is $276', () => {
    const fixed = setAt(spec.tests['upgrade-to-pro'], ['steps', 2], step('Click Upgrade to Pro on the Pro card', { kind: 'click', role: 'button', name: 'Upgrade to Pro', within: 'Pro' }) as never);
    const r = run(spec, fixed, rows);
    expect([r.failedAt, r.steps[6].message, r.steps[6].found]).toEqual([6, 'No button named "Pay $29" on this screen.', 'Pay $276']);
  });
});

describe('other branches', () => {
  test('bulk invites: the invite plan of main no longer finds its field', () => {
    const { spec, rows } = devWorld(['bulkInvites']);
    const r = run(spec, spec.tests['invite-teammate'], rows);
    expect([r.status, r.failedAt, r.steps[1].message, r.steps[1].found]).toEqual(['fail', 1, 'No field labelled "Email" on this screen.', 'Emails']);
    const why = explainFailure(spec, spec.tests['invite-teammate'], r);
    expect(why.summary).toBe('No field labelled "Email" on this screen. There is one labelled "Emails".');
    expect(why.suggestion?.action).toEqual({ kind: 'fill', label: 'Emails', value: 'new@acme.test' });
    const updated = plan('invite-teammate', 'Invite teammates', [
      step('Open the team page', { kind: 'goto', route: '/settings/team' }),
      step('Enter two emails', { kind: 'fill', label: 'Emails', value: 'new@acme.test, sam@acme.test' }),
      step('Click Send 2 invites', { kind: 'click', role: 'button', name: 'Send 2 invites' }),
      step('See the confirmation', { kind: 'expectText', text: 'Invite sent to new@acme.test' }),
    ]);
    expect(run(spec, updated, rows).status).toBe('pass');
  });
  test('the spinner: the click leaves Pay busy, the next expectation waits for the payment', () => {
    const spec = setAt(MAIN_SPEC, ['features', 'checkoutSpinner'], true);
    const p = plan('checkout-spinner', 'Pay shows a spinner', [
      step('Open checkout', { kind: 'goto', route: '/checkout' }),
      step('Pay', { kind: 'click', role: 'button', name: 'Pay $29' }),
      step('Still on checkout while the card is checked', { kind: 'expectUrl', route: '/checkout' }),
      step('Land on the confirmation', { kind: 'expectUrl', route: '/checkout/success' }),
    ]);
    const r = run(spec, p);
    expect(r.status).toBe('pass');
    expect(r.steps[1].moment.vars.paying).toBe(true);
    expect(r.steps[2].moment.vars.paying).toBe(true);
    expect(r.steps[3].moment.route).toBe('/checkout/success');
    const again = plan('pay-twice', 'Pay twice', [p.steps[0], p.steps[1], step('Pay again', { kind: 'click', role: 'button', name: 'Pay $29' })]);
    expect(run(spec, again).steps[2].message).toBe('No button named "Pay $29" on this screen.');
  });
  test('a preview without plan rows: the pricing plans fail on the server error', () => {
    const r = run(MAIN_SPEC, TESTS['pricing-three-plans'], { ...FIXTURE_ROWS, plans: [] });
    expect([r.failedAt, r.steps[1].message]).toEqual([1, 'No heading named "Starter" on this screen.']);
    expect(textOf(render({ spec: MAIN_SPEC, rows: { ...FIXTURE_ROWS, plans: [] }, viewport: 'desktop' }, r.steps[1].moment))).toContain('Something went wrong');
  });
});

describe('steps', () => {
  const one = (...steps: TestPlan['steps']) => run(MAIN_SPEC, plan('t', 'T', steps));
  test('a disabled button cannot be clicked; hidden and absent elements are not found', () => {
    const r = one(step('Open', { kind: 'goto', route: '/pricing', state: 'signed-in' }), step('Click', { kind: 'click', role: 'button', name: 'Current plan', within: 'Pro' }));
    expect(r.steps[1].message).toBe('The button "Current plan" is disabled, so it cannot be clicked.');
    const hidden = setAt(MAIN_SPEC, ['nodes', 'pricing.card.pro.cta', 'hidden'], true);
    const h = run(hidden, plan('t', 'T', [step('Open', { kind: 'goto', route: '/pricing' }), step('Click', { kind: 'click', role: 'button', name: 'Upgrade to Pro', within: 'Pro' })]));
    expect([h.failedAt, h.steps[1].found]).toEqual([1, undefined]);
    const badge = setAt(MAIN_SPEC, ['nodes', 'pricing.card.pro.badge', 'hidden'], true);
    expect(run(badge, TESTS['pricing-three-plans']).failedAt).toBe(4);
  });
  test('names match exactly and case-sensitively; text is a substring', () => {
    expect(one(step('Open', { kind: 'goto', route: '/pricing' }), step('See', { kind: 'expectVisible', role: 'heading', name: 'pro' })).failedAt).toBe(1);
    expect(one(step('Open', { kind: 'goto', route: '/pricing' }), step('See', { kind: 'expectVisible', role: 'heading', name: ' Pro ' })).status).toBe('pass');
    expect(one(step('Open', { kind: 'goto', route: '/pricing' }), step('See', { kind: 'expectText', text: 'Most pop' }), step('Not', { kind: 'expectNoText', text: 'Most popular', within: 'Team' })).status).toBe('pass');
    expect(one(step('Open', { kind: 'goto', route: '/pricing' }), step('Not', { kind: 'expectNoText', text: 'Most popular' })).steps[1].message).toBe('The text "Most popular" is on this screen, and it should not be.');
  });
  test('messages for the wrong address, a missing section, a missing screen, and no screen at all', () => {
    expect(one(step('Open', { kind: 'goto', route: '/pricing' }), step('Url', { kind: 'expectUrl', route: '/checkout' })).steps[1]).toMatchObject({ message: 'Expected the address /checkout, but the app is on /pricing.', found: '/pricing' });
    expect(one(step('Open', { kind: 'goto', route: '/pricing' }), step('See', { kind: 'expectText', text: '$99', within: 'Enterprise' })).steps[1].message).toBe('There is no section named "Enterprise" on this screen.');
    expect(one(step('Open', { kind: 'goto', route: '/usage' })).steps[0]).toMatchObject({ status: 'fail', message: 'There is no screen at /usage in this version of the app.' });
    expect(run(ROOT_SPEC, TESTS['pricing-empty']).steps[0].message).toBe('There is no state named "no-plans" in this version of the app.');
    expect(one(step('Click', { kind: 'click', role: 'button', name: 'Sign in' })).steps[0]).toMatchObject({ status: 'fail', message: 'No screen is open yet. Start with a step that opens one.', moment: { route: 'about:blank' } });
    expect(one().status).toBe('pass');
  });
  test('routesOf and plansTouching', () => {
    expect(routesOf(TESTS['upgrade-to-pro'])).toEqual(['/pricing', '/checkout', '/checkout/success']);
    expect(plansTouching(MAIN_SPEC, ['/checkout']).sort()).toEqual(['checkout-declined', 'upgrade-to-pro']);
  });
});
