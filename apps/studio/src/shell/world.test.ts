/**
 * What the modes draw for a workspace: its spec and one database's rows. A parked workspace has no local
 * database (parking freed it), so it is drawn with sample data instead of every screen failing.
 */
import { beforeEach, describe, expect, test } from 'bun:test';
import { initialMoment, render, textOf } from '@/sim/app';
import { contextFor, getState, resetDemo } from '@/store';
import * as act from '@/store/actions';
import { worldOf } from './world';
import type { Which } from './world';

const P = 'acme-web';
const world = (ws: string, which: Which = 'built') => {
  const s = getState();
  const p = s.projects[P]!;
  return worldOf(p, contextFor(p, s.me, ws), s.me, which);
};
const screen = (ws: string, route: string, which: Which = 'built'): string => {
  const w = world(ws, which);
  const app = { spec: w.spec, rows: w.rows as never, viewport: 'desktop' as const };
  return textOf(render(app, initialMoment(app, route)));
};

beforeEach(() => {
  resetDemo();
  act.setAgentSpeed('fast');
});

describe('the world of a parked workspace', () => {
  test('active: a local workspace is drawn against its own database', () => {
    expect(world('acme-151')).toMatchObject({ borrowed: false, env: { id: 'local:acme-151' } });
    expect(screen('acme-151', '/pricing')).toContain('$29');
  });

  test('parked: no screen says "Something went wrong"; it is drawn with sample data migrated to the branch', () => {
    for (const ws of ['acme-151', 'acme-142', 'acme-155']) {
      expect(act.park(P, ws)).toMatchObject({ ok: true });
      expect(getState().projects[P]!.envs[`local:${ws}`]).toBeUndefined();
      const w = world(ws);
      expect(w.borrowed).toBe(true);
      expect(w.env?.id).toBe('staging');
      for (const which of ['built', 'now', 'planned'] as const) {
        for (const route of Object.keys(world(ws, which).spec.routes)) expect(`${ws} ${which} ${route}: ${screen(ws, route, which)}`).not.toContain('Something went wrong');
      }
    }
    // The branch's own tables are there (empty), and its new columns are filled: ACME-151 has invites, ACME-142 yearly prices.
    expect(world('acme-151').rows.invites).toEqual([]);
    expect(screen('acme-151', '/settings/team')).toContain('Send invites');
    expect(screen('acme-142', '/pricing')).toContain('$23');
    expect(screen('acme-142', '/pricing')).toContain('billed yearly');
    // ACME-142 has a preview (pr-128) with no plan rows: a parked workspace is not drawn against that either.
    expect(getState().projects[P]!.envs['preview:128']!.rows.plans).toEqual([]);
  });

  test('resumed: it has its own database again', () => {
    act.park(P, 'acme-151');
    expect(act.resume(P, 'acme-151')).toBe(true);
    expect(world('acme-151')).toMatchObject({ borrowed: false, env: { id: 'local:acme-151' } });
  });
});
