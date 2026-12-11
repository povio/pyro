/**
 * Making and changing plan items. Pure: every function returns new values.
 * A plan item says what the app will have once it is built (`effects`), so each editor here
 * ends in effects: paths into the app with the values they will hold.
 */
import { routesTouched } from '@/model/actions';
import { deepEqual, pathKey, pathUnder } from '@/model/spec';
import type { ApiSpec, AppSpec, Change, ChangePlan, ColumnSpec, DataSpec, Effect, FeatureId, Json, PlanItem, PlanLayer, RoutePath, RouteSpec, TableSpec, TestPlan } from '@/model/types';
import { BE, FE, FEATURES, TEST_FILE, step } from '@/sim/world/base';
import { describeColumn } from './DataDiagram';
import { effectChanges, newId } from './shared';

const json = (v: unknown): Json => v as Json;
export const slug = (s: string): string => s.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '');

// ───────────────────────────── data ─────────────────────────────

/** Words for one effect under data/tables: the mark, the title and the detail of its plan item. */
function describeDataEffect(now: DataSpec, e: Effect): Pick<PlanItem, 'op' | 'target' | 'title' | 'detail'> {
  const table = String(e.path[2]);
  const column = e.path.length >= 5 ? String(e.path[4]) : undefined;
  const had = column ? now.tables[table]?.columns[column] : now.tables[table];
  const op: PlanItem['op'] = e.value === undefined ? 'remove' : had ? 'change' : 'add';
  if (!column) {
    const cols = Object.keys((e.value as unknown as TableSpec | undefined)?.columns ?? {});
    return { op, target: table, title: `${op === 'add' ? 'Add' : op === 'remove' ? 'Remove' : 'Change'} table ${table}`, detail: cols.join(', ') };
  }
  const name = `${table}.${column}`;
  return { op, target: table, title: op === 'add' ? `Add ${name}` : op === 'remove' ? `Remove ${name}` : `Change ${name}`, detail: e.value === undefined ? 'The column and its values go away' : describeColumn(e.value as unknown as ColumnSpec) };
}

/**
 * The plan's items after a table was edited: `edited` is the table as it should be once built.
 * A table that is new gets one item (the whole table). A table the app already has gets one item
 * per column that is added, changed or removed. Items that are no longer needed go away;
 * items that still apply keep their id and the criteria they serve.
 */
export function withTable(items: readonly PlanItem[], now: DataSpec, table: string, edited: TableSpec): PlanItem[] {
  const root = ['data', 'tables', table];
  const base = now.tables[table];
  const wanted: Effect[] = [];
  if (!base) wanted.push({ path: root, value: json(edited) });
  else {
    for (const [name, col] of Object.entries(edited.columns)) if (!deepEqual(base.columns[name], col)) wanted.push({ path: [...root, 'columns', name], value: json(col) });
    for (const name of Object.keys(base.columns)) if (!edited.columns[name]) wanted.push({ path: [...root, 'columns', name], value: undefined });
  }
  const left = new Map(wanted.map((e) => [pathKey(e.path), e]));
  const out: PlanItem[] = [];
  for (const item of items) {
    if (!item.effects.some((e) => pathUnder(e.path, root))) {
      out.push(item);
      continue;
    }
    const effects: Effect[] = [];
    for (const e of item.effects) {
      if (!pathUnder(e.path, root)) effects.push(e);
      else {
        const next = left.get(pathKey(e.path));
        if (next) effects.push(next);
        left.delete(pathKey(e.path));
      }
    }
    if (!effects.length) continue;
    const only = effects.length === 1 && pathUnder(effects[0]!.path, root) ? effects[0]! : undefined;
    if (!only) out.push({ ...item, effects });
    else {
      const said = describeDataEffect(now, only);
      out.push({ ...item, effects, op: said.op, target: said.target, detail: said.detail, title: said.op === item.op ? item.title : said.title });
    }
  }
  for (const e of left.values()) out.push({ id: newId('data'), layer: 'data', ...describeDataEffect(now, e), effects: [e] });
  return out;
}

/** Tables the plan's data items touch. */
export function plannedTables(plan: ChangePlan | undefined): string[] {
  const out = new Set<string>();
  for (const item of plan?.items ?? []) for (const e of item.effects) if (e.path[0] === 'data' && e.path[1] === 'tables' && e.path[2] !== undefined) out.add(String(e.path[2]));
  return [...out];
}

// ───────────────────────────── screens, routes, APIs, tests ─────────────────────────────

export const FEATURE_LIST = Object.entries(FEATURES as Record<FeatureId, { adds: string; ticket: string }>).map(([id, f]) => ({ id, adds: f.adds, ticket: f.ticket }));
/** Features that are not on yet in `spec` and show on `route`. */
export function featuresFor(spec: AppSpec, route: RoutePath): { id: FeatureId; adds: string }[] {
  return FEATURE_LIST.filter((f) => spec.features[f.id] !== true && routesTouched(spec, effectChanges(spec, [{ path: ['features', f.id], value: true }])).includes(route));
}

export function screenItem(route: RoutePath, feature: { id: FeatureId; adds: string } | undefined, title: string, detail: string): PlanItem {
  return {
    id: newId('screen'), layer: 'screen', op: 'change', target: route, title: title.trim() || feature?.adds || `Change ${route}`,
    ...(detail.trim() ? { detail: detail.trim() } : {}),
    effects: feature ? [{ path: ['features', feature.id], value: true }] : [],
  };
}

export function routeItem(path: RoutePath, title: string, auth: RouteSpec['auth'], nav: boolean): PlanItem {
  const clean = '/' + path.trim().replace(/^\/+/, '').replace(/\s+/g, '-').toLowerCase();
  const spec: RouteSpec = { title: title.trim() || clean, file: `${FE}routes${clean}.tsx`, auth, ...(nav ? { nav: true } : {}) };
  return { id: newId('route'), layer: 'route', op: 'add', target: clean, title: `Add the ${spec.title} page`, effects: [{ path: ['routes', clean], value: json(spec) }] };
}

export interface ApiInput {
  method: ApiSpec['method'];
  path: string;
  summary: string;
  auth: ApiSpec['auth'];
  reads: string[];
  writes: string[];
  usedBy: RoutePath[];
}
export function apiItem(now: AppSpec, input: ApiInput): PlanItem {
  const path = '/' + input.path.trim().replace(/^\/+/, '');
  const id = `${input.method} ${path}`;
  const was = now.api[id];
  const summary = input.summary.trim() || `${input.method} ${path}`;
  if (!was) {
    const spec: ApiSpec = { method: input.method, path, file: `${BE}${slug(path.replace(/^\/api\//, '')) || 'handler'}.ts`, summary, auth: input.auth, reads: input.reads, writes: input.writes, usedBy: input.usedBy };
    return { id: newId('api'), layer: 'api', op: 'add', target: id, title: `${id}: ${summary}`, effects: [{ path: ['api', id], value: json(spec) }] };
  }
  // An endpoint the app already has: only what differs is planned, field by field.
  const next: Partial<ApiSpec> = { summary, auth: input.auth, reads: input.reads, writes: input.writes, usedBy: input.usedBy };
  const effects: Effect[] = (Object.keys(next) as (keyof ApiSpec)[]).filter((k) => !deepEqual(was[k], next[k])).map((k) => ({ path: ['api', id, k], value: json(next[k]) }));
  return { id: newId('api'), layer: 'api', op: 'change', target: id, title: `${id}: ${summary}`, effects };
}

export function testItem(title: string, route: RoutePath, routeTitle: string): PlanItem {
  const name = title.trim() || `${routeTitle} works`;
  const id = slug(name).slice(0, 40) || 'new-test';
  const plan: TestPlan = { id, title: name, file: TEST_FILE(id), steps: [step(`Open the ${routeTitle} page`, { kind: 'goto', route })] };
  return { id: newId('test'), layer: 'test', op: 'add', target: id, title: `Test: ${name}`, detail: `Visits ${route}`, effects: [{ path: ['tests', id], value: json(plan) }] };
}

export const freeItem = (layer: PlanLayer, title: string, detail: string, target = ''): PlanItem => ({ id: newId(layer), layer, op: 'add', target, title: title.trim(), ...(detail.trim() ? { detail: detail.trim() } : {}), effects: [] });

/** A plan item that says exactly what a change of the branch did: "Add to the plan". */
export function itemFromChange(spec: AppSpec, c: Change): PlanItem {
  const [head, id] = c.path as [string, string | undefined];
  let layer: PlanLayer = 'screen';
  let target = id ?? '';
  if (head === 'data') {
    layer = 'data';
    target = String(c.path[2] ?? '');
  } else if (head === 'api') layer = 'api';
  else if (head === 'routes') layer = 'route';
  else if (head === 'tests') layer = 'test';
  else target = routesTouched(spec, [c])[0] ?? target;
  const op: PlanItem['op'] = head === 'features' || head === 'nodes' || head === 'tokens' ? 'change' : c.before === undefined ? 'add' : c.after === undefined ? 'remove' : 'change';
  return { id: newId(layer), layer, op, target, title: c.title.replace(/^Turn on: /, ''), effects: [{ path: c.path, value: c.after }] };
}
