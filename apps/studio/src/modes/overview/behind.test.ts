/**
 * "Behind main" is one list: the news of a merge into main (the teammate toast), the switcher's marks
 * (each workspace's summary) and Overview's tile name the same branches (W7 consistency pass).
 */
import { beforeEach, expect, test } from 'bun:test';
import { behindBase } from '@/model/workspace';
import { teammateNews } from '@/shell/compat';
import { getState, resetDemo, summariesFor, waitingFor } from '@/store';
import * as act from '@/store/actions';
import { buildFacts } from './facts';

const P = 'acme-web';

beforeEach(() => {
  resetDemo();
  act.setAgentSpeed('fast');
});

test('after Maya signs off ACME-149, the toast, the switcher and Overview name the same five branches behind main', () => {
  const me = getState().me;
  const before = getState().projects[P]!;
  expect(act.teammate(P, 'maya-signs-off-149')).toEqual({ ok: true });
  const after = getState().projects[P]!;
  const five = ['ACME-142', 'ACME-151', 'ACME-155', 'ACME-160', 'ACME-163'];

  // Yours, Ana's (ACME-160, as GitHub has it) and the cloud agent's (ACME-163).
  expect(behindBase(after, me).map((w) => w.ticket)).toEqual(five);
  // The switcher marks each workspace from its summary.
  const marked = summariesFor(after, me).filter((s) => s.kind !== 'base' && (s.status === 'active' || s.status === 'parked') && s.behind > 0).map((s) => s.ticket).sort();
  expect(marked).toEqual(five);
  // The toast.
  const news = teammateNews('maya-signs-off-149', before, after, me)!;
  expect(news.text).toBe('Maya signed off ACME-149: #131 is merged into main');
  expect(news.description).toBe('ACME-142, ACME-151, ACME-155, ACME-160 and ACME-163 are behind main now.');
  // Overview's tile and the board.
  const facts = buildFacts(after, me, waitingFor(after, me));
  const tile = facts.tiles.find((t) => t.id === 'behind')!;
  expect(tile).toMatchObject({ value: 5, hint: 'ACME-142 +4' });
  expect(tile.detail).toBe('ACME-142 is 1 behind, ACME-151 is 1 behind, ACME-155 is 1 behind, ACME-160 is 1 behind and ACME-163 is 1 behind');
  expect(facts.tickets.filter((t) => t.space?.live && t.space.sum.behind > 0).map((t) => t.ticket.key).sort()).toEqual(five);
});
