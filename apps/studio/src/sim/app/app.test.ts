import { describe, expect, test } from 'bun:test';
import { setAt } from '@/model/spec';
import { VIEWPORTS } from '@/model/types';
import type { AppSpec, Json, Viewport } from '@/model/types';
import { CONTRACT_NODES, FIXTURE_ROWS, MAIN_SPEC, ROOT_SPEC, YEARLY_PRICES } from '@/sim/world/base';
import { dispatch, initialMoment, isPending, layers, linksOf, settle, statesFor } from './core';
import { byRole, fieldOf, findAll, nameOf, regionOf, textOf } from './el';
import type { El } from './el';
import { devWorld, previewRows, starterSpec } from './fixtures';
import { CONTRACT_NODE_IDS, EXTRA_NODES, NODE_IDS, nodeMeta, nodeProps } from './nodes';
import { render } from './screens';
import type { App, Rows } from './screens';

const VPS = Object.keys(VIEWPORTS) as Viewport[];
const app = (spec: AppSpec = MAIN_SPEC, rows: Rows = FIXTURE_ROWS, viewport: Viewport = 'desktop'): App => ({ spec, rows, viewport });
const open = (a: App, route: string, state?: string) => render(a, initialMoment(a, route, state));
const nodesIn = (tree: El) => findAll(tree, (x) => !!x.node).map((x) => x.node as string);
const yearlyRows: Rows = { ...FIXTURE_ROWS, plans: FIXTURE_ROWS.plans.map((p) => ({ ...p, price_yearly: YEARLY_PRICES[String(p.id)] })) };
const button = (tree: El, name: string) => byRole(tree, 'button', name)[0];

describe('screens', () => {
  const all = devWorld(['annualBilling', 'yearlySavingLine', 'bulkInvites', 'pendingInvites', 'onboardingChecklist', 'usagePage', 'checkoutSpinner', 'denseCards']);
  const worlds: [string, AppSpec, Rows][] = [['main', MAIN_SPEC, FIXTURE_ROWS], ['root', ROOT_SPEC, FIXTURE_ROWS], ['all features', all.spec, all.rows], ['preview data', all.spec, previewRows(all.rows)], ['starter', starterSpec(), FIXTURE_ROWS], ['no database', MAIN_SPEC, {}]];
  test('every route renders at every size, in every state offered for it', () => {
    let frames = 0;
    for (const [, spec, rows] of worlds) for (const route of [...Object.keys(spec.routes), '/nowhere']) for (const state of statesFor(spec, route)) for (const vp of VPS) {
      const a = app(spec, rows, vp);
      const tree = open(a, route, state);
      expect(tree.tag).toBe('div');
      expect(layers(a, initialMoment(a, route, state)).length).toBeGreaterThan(0);
      frames++;
    }
    expect(frames).toBeGreaterThan(150);
  });
  test('a route the spec does not have is "Page not found"; one without a screen is a placeholder', () => {
    expect(textOf(open(app(), '/usage'))).toContain('Page not found');
    expect(textOf(open(app(devWorld(['usagePage']).spec, devWorld(['usagePage']).rows), '/usage'))).toContain('4 of 10 seats');
    const extra = setAt(MAIN_SPEC, ['routes', '/reports'], { title: 'Reports', file: 'x', auth: 'signed-in', nav: true });
    expect(byRole(open(app(extra), '/reports'), 'heading', 'Reports')).toHaveLength(1);
    expect(byRole(open(app(extra), '/dashboard'), 'link', 'Reports')).toHaveLength(1);
  });
  test('the header: nav from the routes, Sign in when signed out, the avatar when signed in', () => {
    const out = open(app(), '/pricing');
    expect(byRole(out, 'link').map(nameOf)).toEqual(['Acme', 'Pricing']);
    expect(button(out, 'Sign in')).toBeDefined();
    const inn = open(app(), '/pricing', 'signed-in');
    expect(byRole(inn, 'link').map(nameOf)).toEqual(['Acme', 'Pricing', 'Dashboard', 'Team', 'Billing']);
    expect(button(inn, 'Sign in')).toBeUndefined();
    expect(byRole(inn, 'img', 'Urban L.')).toHaveLength(1);
    // The login screen has one "Sign in" button: the form's.
    expect(byRole(open(app(), '/login'), 'button', 'Sign in')).toHaveLength(1);
  });
  test('tokens are CSS variables on the frame root', () => {
    const tree = open(app(setAt(MAIN_SPEC, ['tokens', '--color-primary'], '#ff0000')), '/pricing');
    expect(tree.style?.['--color-primary']).toBe('#ff0000');
    expect(tree.style?.['--radius-lg']).toBe('14px');
    expect(open(app(ROOT_SPEC), '/pricing').style?.['--radius-lg']).toBe('12px');
  });
});

describe('pricing', () => {
  test('three plan cards from the database, Pro marked', () => {
    const tree = open(app(), '/pricing');
    expect(byRole(tree, 'region').map(nameOf)).toEqual(['Starter', 'Pro', 'Team']);
    const pro = regionOf(tree, 'Pro')!;
    expect(textOf(pro)).toContain('Most popular');
    expect(textOf(pro)).toContain('$29');
    expect(byRole(tree, 'switch')).toHaveLength(0);
    const cheaper: Rows = { ...FIXTURE_ROWS, plans: FIXTURE_ROWS.plans.map((p) => (p.id === 'pro' ? { ...p, price_monthly: 19 } : p)) };
    expect(textOf(regionOf(open(app(MAIN_SPEC, cheaper), '/pricing'), 'Pro')!)).toContain('$19');
  });
  test('signed in: Pro is the current plan and its button is disabled', () => {
    const pro = regionOf(open(app(), '/pricing', 'signed-in'), 'Pro')!;
    expect(button(pro, 'Current plan')?.disabled).toBe(true);
    expect(button(regionOf(open(app(), '/pricing'), 'Pro')!, 'Upgrade to Pro')?.disabled).toBeUndefined();
  });
  test('no plan rows: a 500 without handlesEmpty, the empty state with it', () => {
    const empty: Rows = { ...FIXTURE_ROWS, plans: [] };
    const broken = open(app(MAIN_SPEC, empty), '/pricing');
    expect(textOf(broken)).toContain('Something went wrong');
    expect(button(broken, 'Try again')).toBeDefined();
    const handled = open(app(setAt(MAIN_SPEC, ['api', 'GET /api/plans', 'flags', 'handlesEmpty'], true), empty), '/pricing');
    expect(textOf(handled)).toContain('No plans available');
    expect(byRole(handled, 'link', 'Contact sales')).toHaveLength(1);
    expect(textOf(open(app(), '/pricing', 'no-plans'))).toContain('No plans available');
    expect(textOf(open(app(), '/pricing', 'server-error'))).toContain('Something went wrong');
    // A database without the table at all is a 500 too.
    expect(textOf(open(app(MAIN_SPEC, {}), '/pricing'))).toContain('Something went wrong');
  });
  test('annual billing: yearly first, the choice travels to checkout', () => {
    const a = app(setAt(MAIN_SPEC, ['features', 'annualBilling'], true), yearlyRows);
    let m = initialMoment(a, '/pricing');
    let tree = render(a, m);
    expect(byRole(tree, 'switch').map((s) => [nameOf(s), s.checked])).toEqual([['Monthly', false], ['Yearly', true]]);
    expect(textOf(regionOf(tree, 'Pro')!)).toContain('$23');
    expect(textOf(regionOf(tree, 'Pro')!)).toContain('billed yearly');
    expect(textOf(regionOf(tree, 'Team')!)).toContain('$47');
    expect(textOf(tree)).not.toContain('Save $72 a year');
    m = dispatch(a, m, { click: byRole(tree, 'switch', 'Monthly')[0] });
    tree = render(a, m);
    expect(textOf(regionOf(tree, 'Pro')!)).toContain('$29');
    expect(textOf(regionOf(tree, 'Pro')!)).not.toContain('$23');
    expect(textOf(regionOf(tree, 'Pro')!)).toContain('billed monthly');
    m = dispatch(a, m, { click: button(regionOf(tree, 'Pro')!, 'Upgrade to Pro') });
    expect(m.route).toBe('/checkout');
    expect(textOf(render(a, m))).toContain('Pro plan · monthly');
    expect(button(render(a, m), 'Pay $29')).toBeDefined();
    // Yearly, and the Team plan.
    m = initialMoment(a, '/pricing');
    m = dispatch(a, m, { click: button(regionOf(render(a, m), 'Team')!, 'Talk to sales') });
    expect(textOf(render(a, m))).toContain('Team plan · yearly');
    expect(textOf(render(a, m))).toContain('$564 / year');
    expect(button(render(a, m), 'Pay $564')).toBeDefined();
  });
  test('the saving line and dense cards are their own features', () => {
    const saving = app(devWorld(['annualBilling', 'yearlySavingLine']).spec, yearlyRows);
    expect(textOf(regionOf(open(saving, '/pricing'), 'Pro')!)).toContain('Save $72 a year');
    expect(textOf(regionOf(open(saving, '/pricing'), 'Team')!)).toContain('Save $144 a year');
    expect(textOf(regionOf(open(saving, '/pricing'), 'Starter')!)).not.toContain('Save');
    const grid = (spec: AppSpec, vp: Viewport) => findAll(open(app(spec, FIXTURE_ROWS, vp), '/pricing'), (x) => x.node === 'pricing.grid')[0].cls ?? '';
    const dense = setAt(MAIN_SPEC, ['features', 'denseCards'], true);
    expect(grid(MAIN_SPEC, 'phone')).toContain('grid-cols-1');
    expect(grid(dense, 'phone')).toContain('grid-cols-2');
    expect(grid(MAIN_SPEC, 'tablet')).toContain('grid-cols-2');
    expect(grid(MAIN_SPEC, 'desktop')).toContain('grid-cols-3');
  });
});

describe('checkout', () => {
  test('pays and lands on the confirmation', () => {
    const a = app();
    let m = initialMoment(a, '/checkout');
    expect(textOf(render(a, m))).toContain('Pro plan · monthly');
    expect(textOf(render(a, m))).toContain('$29 / month');
    m = dispatch(a, m, { fill: { label: 'Card number', value: '4242 4242 4242 4242' } });
    expect(fieldOf(render(a, m), 'Card number')?.value).toBe('4242 4242 4242 4242');
    m = dispatch(a, m, { click: button(render(a, m), 'Pay $29') });
    expect(m.route).toBe('/checkout/success');
    expect(textOf(render(a, m))).toContain('Payment complete');
    expect(textOf(render(a, m))).toContain('Pro plan · monthly');
    expect(textOf(render(a, m))).toContain('$29 paid');
    m = dispatch(a, m, { click: button(render(a, m), 'Go to dashboard') });
    expect(m.route).toBe('/dashboard');
  });
  test('a declined card shows the alert and stays', () => {
    const a = app();
    let m = initialMoment(a, '/checkout', 'card-declined');
    expect(fieldOf(render(a, m), 'Card number')?.value).toBe('4000 0000 0000 0002');
    m = dispatch(a, m, { click: button(render(a, m), 'Pay $29') });
    expect(m.route).toBe('/checkout');
    expect(byRole(render(a, m), 'alert', 'Your card was declined')).toHaveLength(1);
    // The backend declines that card without a mock too.
    let plain = dispatch(a, initialMoment(a, '/checkout'), { fill: { label: 'Card number', value: '4000 0000 0000 0002' } });
    plain = dispatch(a, plain, { click: button(render(a, plain), 'Pay $29') });
    expect(byRole(render(a, plain), 'alert', 'Your card was declined')).toHaveLength(1);
  });
  test('the spinner: Pay is busy and disabled until the next event', () => {
    const a = app(setAt(MAIN_SPEC, ['features', 'checkoutSpinner'], true));
    let m = initialMoment(a, '/checkout');
    m = dispatch(a, m, { click: button(render(a, m), 'Pay $29') });
    expect(m.route).toBe('/checkout');
    expect(isPending(m)).toBe(true);
    const busy = button(render(a, m), 'Pay $29');
    expect(busy.disabled).toBe(true);
    expect(JSON.stringify(busy)).toContain('loader-circle');
    expect(dispatch(a, m, { click: busy }).route).toBe('/checkout/success');
    expect(settle(a, m).route).toBe('/checkout/success');
    expect(isPending(settle(a, m))).toBe(false);
  });
  test('yearly is charged when the branch has the interval column', () => {
    const { spec, rows } = devWorld(['annualBilling']);
    const a = app(spec, rows);
    let m = initialMoment(a, '/pricing');
    m = dispatch(a, m, { click: button(regionOf(render(a, m), 'Pro')!, 'Upgrade to Pro') });
    m = dispatch(a, m, { click: button(render(a, m), 'Pay $276') });
    expect(m.route).toBe('/checkout/success');
    expect(textOf(render(a, m))).toContain('Pro plan · yearly');
    expect(textOf(render(a, m))).toContain('$276 paid');
  });
});

describe('sign in, team, dashboard', () => {
  test('sign in goes to the dashboard; a wrong email shows the error of the API', () => {
    const a = app();
    let m = initialMoment(a, '/login');
    m = dispatch(a, m, { fill: { label: 'Email', value: 'nobody@acme.test' } });
    m = dispatch(a, m, { fill: { label: 'Password', value: 'x' } });
    m = dispatch(a, m, { click: button(render(a, m), 'Sign in') });
    expect(m.route).toBe('/login');
    expect(byRole(render(a, m), 'alert', 'Email or password is not right')).toHaveLength(1);
    m = dispatch(a, m, { fill: { label: 'Email', value: 'ana@acme.test' } });
    expect(byRole(render(a, m), 'alert')).toHaveLength(0);
    m = dispatch(a, m, { click: button(render(a, m), 'Sign in') });
    expect(m.route).toBe('/dashboard');
    expect(m.vars.user).toBe('u-ana');
    expect(byRole(render(a, m), 'img', 'Ana Lopez').length).toBeGreaterThan(0);
    expect(m.vars.password).toBeUndefined();
  });
  test('team: members from the database, one invite at a time on main', () => {
    const a = app();
    let m = initialMoment(a, '/settings/team');
    expect(textOf(render(a, m))).toContain('4 of 10 seats used');
    expect(textOf(render(a, m))).toContain('maya@acme.test');
    expect(textOf(render(a, m))).not.toContain('Pending invites');
    expect(textOf(open(a, '/settings/team', 'empty-team'))).toContain('1 of 10 seats used');
    m = dispatch(a, m, { fill: { label: 'Email', value: 'not-an-email' } });
    m = dispatch(a, m, { click: button(render(a, m), 'Send invite') });
    expect(byRole(render(a, m), 'alert', 'Enter a valid email')).toHaveLength(1);
    m = dispatch(a, m, { fill: { label: 'Email', value: 'new@acme.test' } });
    m = dispatch(a, m, { click: button(render(a, m), 'Send invite') });
    expect(textOf(render(a, m))).toContain('Invite sent to new@acme.test');
  });
  test('bulk invites: several emails, a role, and invalid ones listed before anything is sent', () => {
    const { spec, rows } = devWorld(['bulkInvites']);
    const a = app(spec, rows);
    let m = initialMoment(a, '/settings/team');
    expect(fieldOf(render(a, m), 'Email')).toBeUndefined();
    expect(button(render(a, m), 'Send invite')).toBeDefined();
    expect(byRole(render(a, m), 'radio').map((r) => [nameOf(r), r.checked])).toEqual([['Member', true], ['Admin', false]]);
    m = dispatch(a, m, { fill: { label: 'Emails', value: 'new@acme.test, sam@acme.test\nbad@' } });
    expect(button(render(a, m), 'Send 3 invites')).toBeDefined();
    m = dispatch(a, m, { click: byRole(render(a, m), 'radio', 'Admin')[0] });
    expect(m.vars.role).toBe('admin');
    m = dispatch(a, m, { click: button(render(a, m), 'Send 3 invites') });
    expect(m.vars.sent).toBeUndefined();
    expect(nameOf(byRole(render(a, m), 'alert')[0])).toContain('bad@');
    m = dispatch(a, m, { fill: { label: 'Emails', value: 'new@acme.test, sam@acme.test' } });
    m = dispatch(a, m, { click: button(render(a, m), 'Send 2 invites') });
    expect(textOf(render(a, m))).toContain('2 invites sent');
    expect(textOf(render(a, m))).toContain('Invite sent to new@acme.test');
    m = dispatch(a, m, { fill: { label: 'Emails', value: 'one@acme.test' } });
    expect(button(render(a, m), 'Send 1 invite')).toBeDefined();
  });
  test('pending invites: listed, resent, revoked; the section says so when its request fails', () => {
    const { spec, rows } = devWorld(['pendingInvites']);
    const a = app(spec, rows);
    let m = initialMoment(a, '/settings/team');
    const pending = () => regionOf(render(a, m), 'Pending invites')!;
    expect(byRole(pending(), 'region').map(nameOf)).toEqual(['Pending invites', 'sam@acme.test', 'lee@acme.test']);
    m = dispatch(a, m, { click: button(regionOf(pending(), 'sam@acme.test')!, 'Resend') });
    expect(textOf(regionOf(pending(), 'sam@acme.test')!)).toContain('Invite sent again');
    m = dispatch(a, m, { click: button(regionOf(pending(), 'lee@acme.test')!, 'Revoke') });
    expect(byRole(pending(), 'region').map(nameOf)).toEqual(['Pending invites', 'sam@acme.test']);
    // The migration has not run in this database: only that section fails.
    const noTable = open(app(spec, FIXTURE_ROWS), '/settings/team');
    expect(textOf(regionOf(noTable, 'Pending invites')!)).toContain('Something went wrong');
    expect(textOf(regionOf(noTable, 'Members')!)).toContain('maya@acme.test');
  });
  test('dashboard: welcome, three stats, activity, links; the checklist with its feature', () => {
    const tree = open(app(), '/dashboard');
    expect(textOf(tree)).toContain('Welcome back');
    expect(findAll(tree, (x) => !!x.node?.startsWith('dashboard.stat.'))).toHaveLength(3);
    expect(textOf(tree)).not.toContain('Get started');
    expect(textOf(open(app(), '/dashboard', 'server-error'))).toContain('Something went wrong');
    const { spec, rows } = devWorld(['onboardingChecklist']);
    const a = app(spec, rows);
    let m = initialMoment(a, '/dashboard');
    const card = () => regionOf(render(a, m), 'Get started')!;
    expect(textOf(card())).toContain('2 of 4 done');
    expect(byRole(card(), 'checkbox').map((x) => [nameOf(x), x.checked])).toEqual([['Invite a teammate', true], ['Create a project', true], ['Add billing details', false], ['Complete your profile', false]]);
    m = dispatch(a, m, { click: byRole(card(), 'checkbox', 'Add billing details')[0] });
    expect(textOf(card())).toContain('3 of 4 done');
    expect(textOf(regionOf(open(app(spec, FIXTURE_ROWS), '/dashboard'), 'Get started')!)).toContain('Something went wrong');
  });
  test('billing: the plan and the invoices of the team', () => {
    const tree = open(app(), '/settings/billing');
    expect(textOf(regionOf(tree, 'Current plan')!)).toContain('$29 / month');
    expect(textOf(regionOf(tree, 'Invoices')!)).toContain('INV-1042');
    expect(textOf(regionOf(tree, 'Invoices')!)).toContain('Dec 1, 2026');
    expect(textOf(regionOf(tree, 'Invoices')!)).toContain('Refunded');
    expect(textOf(regionOf(open(app(MAIN_SPEC, previewRows()), '/settings/billing'), 'Invoices')!)).toContain('No invoices yet');
  });
});

describe('editable elements', () => {
  test('the catalogue agrees with the world', () => {
    expect([...CONTRACT_NODE_IDS].sort()).toEqual(Object.keys(CONTRACT_NODES).sort());
    for (const [id, props] of Object.entries(CONTRACT_NODES)) {
      expect(id in EXTRA_NODES).toBe(false);
      for (const [key, value] of Object.entries(props)) expect([id, key, nodeProps({ nodes: {} }, id)[key]]).toEqual([id, key, value]);
    }
    for (const id of Object.keys(EXTRA_NODES)) expect(MAIN_SPEC.nodes[id]).toEqual(EXTRA_NODES[id]);
    expect(nodeMeta('pricing.card.pro.cta')).toMatchObject({ label: 'Pro button', kind: 'button', route: '/pricing' });
    expect(nodeMeta('pricing.card.enterprise').kind).toBe('card');
  });
  const worldFor = (id: string): { a: App; route: string; state?: string } => {
    const meta = nodeMeta(id);
    const route = meta.route === '*' ? (meta.example ?? '/dashboard') : meta.route;
    const features = [meta.feature, route === '/usage' ? 'usagePage' : undefined].filter((f): f is string => !!f);
    const { spec, rows } = route === '/' ? { spec: starterSpec(), rows: FIXTURE_ROWS } : devWorld(features);
    return { a: app(spec, rows), route, state: meta.state };
  };
  test('every contract node is in the tree of its screen', () => {
    for (const id of CONTRACT_NODE_IDS) for (const vp of VPS) {
      const { a, route, state } = worldFor(id);
      expect([id, nodesIn(open({ ...a, viewport: vp }, route, state)).includes(id)]).toEqual([id, true]);
    }
  });
  test('every node is on its screen, and every field of it changes the render', () => {
    expect(NODE_IDS.length).toBeGreaterThan(70);
    for (const id of NODE_IDS) {
      const { a, route, state } = worldFor(id);
      const before = open(a, route, state);
      expect([id, nodesIn(before).includes(id)]).toEqual([id, true]);
      const meta = nodeMeta(id);
      expect(meta.fields.length).toBeGreaterThan(0);
      for (const f of meta.fields) {
        const cur = nodeProps(a.spec, id)[f.key];
        const next: Json =
          f.type === 'boolean' ? cur !== true
          : f.type === 'number' ? (Number(cur ?? 0) + (f.step ?? 1) <= (f.max ?? Infinity) ? Number(cur ?? 0) + (f.step ?? 1) : Number(cur ?? 0) - (f.step ?? 1))
          : f.type === 'text' ? `${String(cur ?? '')} edited`
          : (f.options ?? []).find((o) => o !== cur) ?? 'x';
        const after = open({ ...a, spec: setAt(a.spec, ['nodes', id, f.key], next) }, route, state);
        expect([id, f.key, JSON.stringify(after) !== JSON.stringify(before)]).toEqual([id, f.key, true]);
      }
    }
  });
  test('text, padding, gap, radius, variant, hidden and highlighted do what they say', () => {
    const edit = (path: string[], value: Json) => open(app(setAt(MAIN_SPEC, ['nodes', ...path], value)), '/pricing');
    const at = (tree: El, id: string) => findAll(tree, (x) => x.node === id)[0];
    expect(nameOf(at(edit(['pricing.title', 'text'], 'Plans'), 'pricing.title'))).toBe('Plans');
    const pro = at(edit(['pricing.card.pro', 'padding'], 16), 'pricing.card.pro');
    expect(pro.style).toMatchObject({ padding: 16, borderColor: 'var(--color-primary)' });
    // No radius of its own: the corners are the theme's --radius-lg (the class), until the node sets one.
    expect(pro.style?.borderRadius).toBeUndefined();
    expect(pro.cls).toContain('rounded-lg');
    expect(at(edit(['pricing.card.pro', 'radius'], 6), 'pricing.card.pro').style?.borderRadius).toBe(6);
    expect(at(edit(['pricing.card.pro', 'highlighted'], false), 'pricing.card.pro').style?.borderColor).toBeUndefined();
    expect(at(edit(['pricing.card.team', 'radius'], 0), 'pricing.card.team').style?.borderRadius).toBe(0);
    expect(at(edit(['pricing.grid', 'gap'], 16), 'pricing.grid').style?.gap).toBe(16);
    expect(at(edit(['pricing.card.pro.cta', 'variant'], 'outline'), 'pricing.card.pro.cta').cls).not.toContain('bg-(--color-primary)');
    expect(at(open(app(), '/pricing'), 'pricing.card.pro.cta').cls).toContain('bg-(--color-primary)');
    const hidden = edit(['pricing.card.pro.badge', 'hidden'], true);
    expect(textOf(hidden)).not.toContain('Most popular');
    const a = app(setAt(MAIN_SPEC, ['nodes', 'pricing.card.pro.badge', 'hidden'], true));
    const flat = (ls: ReturnType<typeof layers>): ReturnType<typeof layers> => ls.flatMap((l) => [l, ...flat(l.children)]);
    const all = flat(layers(a, initialMoment(a, '/pricing')));
    expect(all.find((l) => l.id === 'pricing.card.pro.badge')).toMatchObject({ label: 'Pro badge', kind: 'badge', hidden: true });
    expect(all.find((l) => l.id === 'pricing.card.pro')?.children.map((l) => l.id)).toEqual(['pricing.card.pro.badge', 'pricing.card.pro.cta']);
    expect(all.find((l) => l.id === 'pricing.grid')?.children.map((l) => l.id)).toEqual(['pricing.card.starter', 'pricing.card.pro', 'pricing.card.team']);
  });
});

describe('links', () => {
  test('linksOf has the flow of WORLD.md, without the header navigation', () => {
    const links = linksOf(MAIN_SPEC);
    const has = (from: string, to: string, node?: string) => links.some((l) => l.from === from && l.to === to && (node === undefined || l.node === node));
    expect(has('/login', '/dashboard', 'login.submit')).toBe(true);
    expect(has('/pricing', '/checkout', 'pricing.card.pro.cta')).toBe(true);
    expect(has('/pricing', '/checkout', 'pricing.card.team.cta')).toBe(true);
    expect(has('/checkout', '/checkout/success', 'checkout.pay')).toBe(true);
    expect(has('/checkout/success', '/dashboard', 'checkout.success.cta')).toBe(true);
    expect(has('/dashboard', '/settings/team')).toBe(true);
    expect(has('/dashboard', '/settings/billing')).toBe(true);
    expect(has('/dashboard', '/pricing')).toBe(true);
    expect(has('/settings/billing', '/pricing', 'billing.change')).toBe(true);
    expect(links.find((l) => l.node === 'pricing.card.pro.cta')?.label).toBe('Upgrade to Pro');
    expect(links.find((l) => l.node === 'billing.change')?.label).toBe('Change plan');
    expect(has('/settings/team', '/dashboard')).toBe(false);
    expect(linksOf(MAIN_SPEC, { nav: true }).some((l) => l.from === '/settings/team' && l.to === '/dashboard')).toBe(true);
    expect(links.every((l) => l.from !== l.to && l.to in MAIN_SPEC.routes)).toBe(true);
  });
});

describe('theme, checkout interval, sent invites (fix round)', () => {
  const SCREENS = ['/pricing', '/checkout', '/settings/team', '/dashboard'];
  test('a card takes its corners from the theme; its radius is a field that starts empty', () => {
    for (const id of NODE_IDS) {
      if (nodeMeta(id).kind !== 'card') continue;
      expect([id, 'radius' in nodeProps(MAIN_SPEC, id)]).toEqual([id, false]);
      expect(nodeMeta(id).fields.find((f) => f.key === 'radius')).toMatchObject({ type: 'number', unit: 'px', empty: 'From the theme' });
    }
    expect(nodeMeta('pricing.card.pro').fields.map((f) => f.key)).toEqual(['padding', 'radius', 'highlighted', 'hidden']);
    expect(nodeMeta('pricing.card.pro.cta').fields.some((f) => f.key === 'radius')).toBe(false);
    expect(Object.values(MAIN_SPEC.nodes).some((props) => 'radius' in props)).toBe(false);
    // Every card of the four main screens is drawn with the theme's radius (a class), not one of its own.
    for (const route of SCREENS) {
      const cards = findAll(open(app(), route), (x) => !!x.node && nodeMeta(x.node).kind === 'card');
      expect(cards.length).toBeGreaterThan(1);
      for (const c of cards) expect([c.node, /\brounded-lg\b/.test(c.cls ?? ''), c.style?.borderRadius]).toEqual([c.node, true, undefined]);
    }
    // One card can still be given its own, and be handed back to the theme.
    const own = setAt(MAIN_SPEC, ['nodes', 'pricing.card.team', 'radius'], 4);
    const team = (spec: AppSpec) => findAll(open(app(spec), '/pricing'), (x) => x.node === 'pricing.card.team')[0];
    expect(team(own).style?.borderRadius).toBe(4);
    expect(team(setAt(own, ['nodes', 'pricing.card.team', 'radius'], undefined)).style?.borderRadius).toBeUndefined();
  });
  test('--radius-lg, --color-primary, --text-base and --size-control each reach every screen', () => {
    for (const route of SCREENS) {
      const tree = open(app(), route);
      const all = JSON.stringify(tree);
      // The values are on the frame root; the elements below only ever name the variables.
      for (const token of ['--radius-lg', '--color-primary', '--text-base', '--size-control']) expect([route, token, tree.style?.[token]]).toEqual([route, token, MAIN_SPEC.tokens[token]]);
      expect([route, all.includes('rounded-lg'), all.includes('(--color-primary)'), all.includes('var(--size-control)')]).toEqual([route, true, true, true]);
      expect(all).not.toMatch(/"borderRadius":\d/);
    }
    // The type scale and its line heights are worked out from --text-base, and are main's pixels at main's 15px.
    const root = open(app(), '/pricing').style!;
    expect(root.fontSize).toBe('var(--text-base)');
    expect(root['--text-sm']).toBe('calc(var(--text-base) * 0.8667)');
    expect(root['--text-sm--line-height']).toBe('calc(var(--text-base) * 18 / 15)');
    expect(root['--text-base--line-height']).toBe('calc(var(--text-base) * 20 / 15)');
  });
  test('checkout opened directly starts on Yearly where annual billing is on, as pricing does', () => {
    const { spec, rows } = devWorld(['annualBilling']);
    const a = app(spec, rows);
    const m = initialMoment(a, '/checkout');
    expect(m.vars.interval).toBeUndefined();
    expect(textOf(render(a, m))).toContain('Pro plan · yearly');
    expect(textOf(render(a, m))).toContain('$276 / year');
    expect(button(render(a, m), 'Pay $276')).toBeDefined();
    expect(button(render(a, m), 'Pay $29')).toBeUndefined();
    // Paying from there charges the year.
    const paid = dispatch(a, m, { click: button(render(a, m), 'Pay $276') });
    expect(paid.route).toBe('/checkout/success');
    expect(textOf(render(a, paid))).toContain('$276 paid');
    // Without the feature checkout is monthly, so the two stills differ (Now and Planned in Compare).
    expect(textOf(open(app(), '/checkout'))).toContain('Pro plan · monthly');
    expect(button(open(app(), '/checkout'), 'Pay $29')).toBeDefined();
    // The declined-card state is a monthly Pro order on every branch.
    const declined = initialMoment(a, '/checkout', 'card-declined');
    expect(declined.vars).toMatchObject({ plan: 'pro', interval: 'month', card: '4000 0000 0000 0002' });
    expect(button(render(a, declined), 'Pay $29')).toBeDefined();
  });
  test('invites sent from the form are waiting in Pending invites until the screen is left', () => {
    const { spec, rows } = devWorld(['bulkInvites', 'pendingInvites']);
    const a = app(spec, rows);
    let m = initialMoment(a, '/settings/team');
    const pending = () => regionOf(render(a, m), 'Pending invites')!;
    const names = () => byRole(pending(), 'region').map(nameOf).slice(1);
    const send = (emails: string) => {
      m = dispatch(a, m, { fill: { label: 'Emails', value: emails } });
      m = dispatch(a, m, { click: byRole(render(a, m), 'button').find((b) => nameOf(b).startsWith('Send '))! });
    };
    expect(names()).toEqual(['sam@acme.test', 'lee@acme.test']);
    m = dispatch(a, m, { click: byRole(render(a, m), 'radio', 'Admin')[0] });
    send('new@acme.test, zoe@acme.test, sam@acme.test');
    expect(textOf(render(a, m))).toContain('3 invites sent');
    expect(m.vars.invited).toEqual([{ email: 'new@acme.test', role: 'admin' }, { email: 'zoe@acme.test', role: 'admin' }, { email: 'sam@acme.test', role: 'admin' }]);
    // sam@ was waiting already: listed once.
    expect(names()).toEqual(['sam@acme.test', 'lee@acme.test', 'new@acme.test', 'zoe@acme.test']);
    expect(textOf(pending())).toContain('4 waiting');
    expect(textOf(regionOf(pending(), 'new@acme.test')!)).toContain('Admin · invited just now');
    expect(textOf(regionOf(pending(), 'sam@acme.test')!)).toContain('Member · invited Nov 28');
    // A second send adds to them; a refused one adds nothing.
    send('kim@acme.test');
    send('bad@');
    expect(names()).toEqual(['sam@acme.test', 'lee@acme.test', 'new@acme.test', 'zoe@acme.test', 'kim@acme.test']);
    // Resend and Revoke work on them as on the others.
    m = dispatch(a, m, { click: button(regionOf(pending(), 'kim@acme.test')!, 'Resend') });
    expect(textOf(regionOf(pending(), 'kim@acme.test')!)).toContain('Invite sent again');
    m = dispatch(a, m, { click: button(regionOf(pending(), 'zoe@acme.test')!, 'Revoke') });
    expect(names()).toEqual(['sam@acme.test', 'lee@acme.test', 'new@acme.test', 'kim@acme.test']);
    // They live in the moment: a still drawn from it shows them, and leaving the screen forgets them.
    expect(JSON.parse(JSON.stringify(m)).vars.invited).toHaveLength(4);
    m = dispatch(a, dispatch(a, m, { goto: '/dashboard' }), { goto: '/settings/team' });
    expect(names()).toEqual(['sam@acme.test', 'lee@acme.test']);
    // Without the pending list the invites are still sent, and nothing else changes on the screen.
    const bulk = devWorld(['bulkInvites']);
    const b = app(bulk.spec, bulk.rows);
    let n = dispatch(b, initialMoment(b, '/settings/team'), { fill: { label: 'Emails', value: 'new@acme.test' } });
    n = dispatch(b, n, { click: button(render(b, n), 'Send 1 invite') });
    expect(textOf(render(b, n))).toContain('Invite sent to new@acme.test');
    expect(textOf(render(b, n))).not.toContain('Pending invites');
  });
});
