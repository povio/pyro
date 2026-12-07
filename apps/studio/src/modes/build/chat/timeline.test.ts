/**
 * Build's chat and action bar, through the store: the lines the chat adds for what is not a message
 * (your own Share, an update from main), and what the bar offers while a pull request waits.
 */
import { beforeEach, describe, expect, test } from 'bun:test';
import type { Thread } from '@/model/types';
import { tick } from '@/store/agent';
import * as act from '@/store/actions';
import { contextFor, getState, resetDemo, summaryFor } from '@/store';
import type { Here } from '@/shell/here';
import { buildActions } from '../actions';
import { stateLine } from '../lib';
import { timeline } from './timeline';

const P = 'acme-web';
const proj = () => getState().projects[P]!;
const me = () => getState().me;
const threadOf = (ws: string): Thread => Object.values(proj().threads).find((t) => t.workspace === ws)!;
const playOut = (ws: string) => {
  for (let i = 0; i < 30 && threadOf(ws).status === 'working'; i++) tick(Date.now() + i * 10_000);
};
/** The thin lines of the chat, the thread's own notes and the ones the timeline adds. */
const lines = (ws: string): string[] =>
  timeline(proj(), proj().workspaces[ws]!, threadOf(ws)).flatMap((e) => (e.kind === 'note' ? [e.text] : e.kind === 'message' && e.message.kind === 'note' ? [e.message.text] : []));
const here = (wsId: string): Here => {
  const p = proj();
  const ws = p.workspaces[wsId]!;
  return { projectId: P, project: p, wsId, ticketKey: ws.ticket, ctx: contextFor(p, me(), wsId), me: me(), mode: 'build', route: { project: P, w: wsId, mode: 'build', sub: [], params: {} } };
};
const bar = (wsId: string) => {
  const s = summaryFor(proj(), me(), wsId)!;
  const set = buildActions(here(wsId), s, threadOf(wsId));
  return { status: stateLine(proj(), s).text, primary: set.primary?.label, shown: set.shown.map((a) => a.label), more: set.more.map((a) => a.label) };
};

beforeEach(() => {
  resetDemo();
  act.setAgentSpeed('fast');
});

describe('the chat tells what is not a message', () => {
  test('your own Share opens the pull request with the same line an agent posts', () => {
    playOut('acme-151');
    const res = act.share(P, 'acme-151', { reviewers: ['u-ana'] });
    expect(res.ok).toBe(true);
    const n = proj().workspaces['acme-151']!.pr!;
    expect(lines('acme-151')).toContain(`Pull request #${n} opened`);
  });

  test('a pull request the agent opened is not told twice', () => {
    expect(lines('acme-142').filter((l) => l.includes('#128'))).toEqual(['Pull request #128 opened']);
  });

  test('Update from main leaves a line with what came in', () => {
    expect(act.teammate(P, 'maya-signs-off-149')).toEqual({ ok: true });
    expect(act.updateFromMain(P, 'acme-142').ok).toBe(true);
    expect(lines('acme-142')).toContain('Brought in 1 commit from main');
  });
});

describe('Sign off waits for the checks and the review', () => {
  test('right after Share with a reviewer: the bar waits for the review, Sign off stays in sight', () => {
    playOut('acme-151');
    act.runTests(P, 'acme-151', { plans: 'related' });
    expect(act.share(P, 'acme-151', { reviewers: ['u-ana'] }).ok).toBe(true);
    const b = bar('acme-151');
    expect(b.status).toBe("Waiting for Ana's review");
    expect(b.primary).toBeUndefined();
    expect(b.shown).toEqual(['Sign off']);
    expect(b.more).toContain('Send back');
  });

  test('an agent\'s pull request: checks running first, then Sign off is the next step', () => {
    const q = threadOf('acme-155').messages.find((m) => m.kind === 'question')!;
    expect(act.answerQuestion(P, 'acme-155', q.id, 'test').ok).toBe(true);
    // At live speed and in small steps, to stop as soon as the agent is done: CI finishes a few seconds after the pull request opens.
    act.setAgentSpeed('live');
    let now = Date.now();
    for (let i = 0; i < 200 && (proj().workspaces['acme-155']!.pr === undefined || threadOf('acme-155').status === 'working'); i++) tick((now += 250));
    expect(proj().prs[proj().workspaces['acme-155']!.pr!]!.checks.some((c) => c.status === 'pending')).toBe(true);
    const before = bar('acme-155');
    expect(before.status).toBe('Checks running');
    expect(before.primary).toBeUndefined();
    expect(before.shown).toEqual(['Sign off']);
    expect(act.teammate(P, 'ci-finishes')).toEqual({ ok: true });
    const after = bar('acme-155');
    expect(after.status).toBe('Ready to sign off');
    expect(after.primary).toBe('Sign off');
  });

  test('ACME-142 (approved, checks done) signs off; after an update its stale tests stay in sight', () => {
    expect(bar('acme-142').primary).toBe('Sign off');
    act.teammate(P, 'maya-signs-off-149');
    act.updateFromMain(P, 'acme-142');
    // The pull request's checks run again on the updated branch: Sign off waits, the tests are the next step.
    const during = bar('acme-142');
    expect(during.status).toBe('Checks running');
    expect(during.primary).toBe('Run related tests');
    expect(during.shown).toEqual(['Sign off']);
  });
});
