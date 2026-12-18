/**
 * The mock agent player: the clock that lets scripted turns, test runs and pull request checks
 * happen over time. The playing itself is pure (sim/world/play.ts, model/actions.ts); this file
 * only decides when.
 *
 * Speed: `live` plays each step for as long as the script says (about 1.2 s unless it says more), `fast`
 * plays a whole turn per tick, `paused` holds the agents (test runs and checks still finish). Nothing is
 * caught up for the time the app was closed: a thread that was due long ago plays one step on the first
 * tick, like any other. A held turn (the demo's seeded agents) waits at `live` until its project is
 * opened (store action `touchProject`), and plays from then.
 */
import { advanceRun, finishChecks } from '@/model/actions';
import type { Project, Time } from '@/model/types';
import { isPlaying, playBeat, playTurn } from '@/sim/world/play';
import { store } from './index';

/** How often the clock looks. */
export const TICK_MS = 300;
/** How long a pull request's checks take when the demo plays live. */
export const CHECKS_MS = 4000;
/** How long one test plan takes when the demo plays live. */
export const PLAN_MS = 450;

// When the clock first saw something that is waiting. Kept in memory only, so a reload starts the wait again.
const since = new Map<string, Time>();

function tickProject(p0: Project, now: Time, speed: 'live' | 'fast' | 'paused'): Project {
  let p = p0;
  if (speed !== 'paused') {
    for (const id of Object.keys(p.threads)) {
      const t = p.threads[id]!;
      if (!isPlaying(t)) continue;
      if (speed === 'fast') p = playTurn(p, id, now);
      else if (!t.cursor || (!t.cursor.held && now >= t.cursor.due)) p = playBeat(p, id, now);
    }
  }
  for (const id of Object.keys(p.runs)) {
    const r = p.runs[id]!;
    if (r.status !== 'running') continue;
    const key = `run:${p.id}:${id}`;
    if (speed === 'fast') p = advanceRun(p, id, now, Number.POSITIVE_INFINITY);
    else if (now - (since.get(key) ?? 0) >= PLAN_MS) {
      since.set(key, now);
      p = advanceRun(p, id, now, 1);
    }
    if (p.runs[id]!.status !== 'running') since.delete(key);
  }
  for (const pr of Object.values(p.prs)) {
    if (pr.state !== 'open' || !pr.checks.some((c) => c.status === 'pending')) continue;
    const key = `checks:${p.id}:${pr.number}`;
    if (!since.has(key)) since.set(key, now);
    if (speed !== 'fast' && now - since.get(key)! < CHECKS_MS) continue;
    since.delete(key);
    // CI tests what GitHub has, then the checks get their outcome.
    p = finishChecks(p, pr.number, now);
  }
  return p;
}

/** Advances everything that is due. Returns true when something changed. */
export function tick(now: Time = Date.now()): boolean {
  const s = store.getState();
  let projects = s.projects;
  for (const [id, p] of Object.entries(s.projects)) {
    const next = tickProject(p, now, s.demo.agentSpeed);
    if (next !== p) projects = { ...projects, [id]: next };
  }
  if (projects === s.projects) return false;
  store.setState({ projects });
  return true;
}

let timer: ReturnType<typeof setInterval> | undefined;
/** Starts the clock. Calling it again does nothing. Returns a function that stops it. */
export function startClock(): () => void {
  if (!timer) timer = setInterval(() => tick(), TICK_MS);
  return stopClock;
}
export function stopClock(): void {
  if (timer) clearInterval(timer);
  timer = undefined;
}
