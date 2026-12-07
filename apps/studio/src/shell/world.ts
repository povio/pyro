/**
 * What an <AppFrame> needs to draw the app for the current workspace: a spec and one database's rows.
 *
 *   built    this workspace, unsaved changes included, against its own environment
 *   now      base at the point this branch last met it
 *   planned  now with the change plan applied
 *
 * A local workspace is drawn against its real local database, so a migration that has not been
 * applied shows as the error it would be. Planned, and branches that have no environment of their
 * own, are drawn against a copy of the nearest database migrated in memory. A parked workspace is
 * such a branch: parking freed its local database, so it is drawn with sample data until it is resumed.
 */
import { useMemo } from 'react';
import { planOf, plannedSpec } from '@/model/plan';
import { baseWorkspace, runsFor } from '@/model/workspace';
import type { AppSpec, Context, Environment, PersonId, Project, Row } from '@/model/types';
import { envFor } from '@/sim/backend';
import { migrateRows } from '@/sim/backend/migrations';
import { useHere } from './here';

export type Which = 'built' | 'now' | 'planned';
export type Rows = Record<string, Row[] | undefined>;
export interface World {
  spec: AppSpec;
  rows: Rows;
  /** The environment the rows come from. Undefined when the project has no backend. */
  env?: Environment;
  /** True when the rows were migrated in memory to fit the spec ("shown with sample data"). */
  borrowed: boolean;
}

const NO_ROWS: Rows = {};
const cache = new WeakMap<Context, Partial<Record<Which, World>>>();

export function worldOf(p: Project, ctx: Context, me: PersonId, which: Which = 'built'): World {
  const hit = cache.get(ctx)?.[which];
  if (hit) return hit;
  // Parked: nothing of this workspace is running here. Its pull request's preview (when it has one) starts
  // without app rows, so it is no stand-in either: the sample data of staging is, or of base's local database.
  const parked = ctx.workspace.status === 'parked' && runsFor(ctx.workspace, me) === 'local';
  const env = parked ? (p.envs.staging ?? p.envs[`local:${baseWorkspace(p).id}`] ?? envFor(p, ctx.workspace, me)) : envFor(p, ctx.workspace, me);
  const ownEnv = !parked && !!env && (env.workspace === ctx.workspace.id || (env.pr !== undefined && env.pr === ctx.workspace.pr));
  const spec = which === 'built' ? ctx.spec : which === 'now' ? ctx.now : plannedSpec(ctx.now, planOf(ctx.spec, ctx.ticket?.key));
  let rows: Rows = env?.rows ?? NO_ROWS;
  let borrowed = false;
  const real = which === 'built' && ownEnv && (runsFor(ctx.workspace, me) === 'local' || env?.kind === 'preview');
  if (env && !real && which !== 'now') {
    rows = migrateRows(env.rows, env.schema, spec.data, env.createdAt);
    borrowed = true;
  }
  const world: World = { spec, rows, env, borrowed };
  cache.set(ctx, { ...cache.get(ctx), [which]: world });
  return world;
}

/** The app of the current workspace, ready for <AppFrame spec rows ...>. Stable until something changes. */
export function useWorld(which: Which = 'built'): World {
  const { project, ctx, me } = useHere();
  return useMemo(() => worldOf(project, ctx, me, which), [project, ctx, me, which]);
}
