/**
 * Now · Planned · Built.
 * Now is base at the point the branch last met it. Planned is Now with the plan applied.
 * Built is the workspace. Drift is where Planned and Built differ.
 */
import { applyChanges, deepEqual, getAt, pathsOverlap } from './spec';
import type { AppSpec, Change, ChangeLayer, ChangePlan, Drift, PlanItem, PlanItemStatus, TicketKey } from './types';

export const planOf = (spec: AppSpec, ticket: TicketKey | undefined): ChangePlan | undefined => (ticket ? spec.studio.plans[ticket] : undefined);

/** The app as it will be once every item of the plan is built. */
export function plannedSpec(now: AppSpec, plan: ChangePlan | undefined): AppSpec {
  if (!plan) return now;
  return applyChanges(now, plan.items.flatMap((i) => i.effects.map((e) => ({ path: e.path, after: e.value }))));
}

/** How far one plan item is built in `built`. */
export function itemStatus(item: PlanItem, built: AppSpec): PlanItemStatus {
  if (!item.effects.length) return item.done ? 'manual-done' : 'manual-open';
  const hits = item.effects.filter((e) => deepEqual(getAt(built, e.path), e.value)).length;
  return hits === item.effects.length ? 'built' : hits > 0 ? 'partly' : 'not-built';
}

/** Layers that are the app itself. Studio's own files (plans, canvas, states, demos) are never drift. */
const APP_LAYERS: ChangeLayer[] = ['screen', 'tokens', 'data', 'api', 'route'];

/**
 * @param changes every change the workspace makes against Now (see workspaceChanges)
 */
export function drift(plan: ChangePlan | undefined, built: AppSpec, changes: Change[]): Drift {
  if (!plan) return { missing: [], extra: [] };
  const planned = plan.items.flatMap((i) => i.effects);
  const missing = plan.items.filter((i) => {
    const s = itemStatus(i, built);
    return s === 'not-built' || s === 'partly' || s === 'manual-open';
  });
  const extra = changes.filter((c) => APP_LAYERS.includes(c.layer) && !planned.some((e) => pathsOverlap(e.path, c.path)));
  return { missing, extra };
}

export function planProgress(plan: ChangePlan | undefined, built: AppSpec): { done: number; total: number } {
  if (!plan) return { done: 0, total: 0 };
  const done = plan.items.filter((i) => ['built', 'manual-done'].includes(itemStatus(i, built))).length;
  return { done, total: plan.items.length };
}
