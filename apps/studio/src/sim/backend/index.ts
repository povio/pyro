/**
 * The simulated backend: environments, their databases, migrations, logs.
 * Pure functions over Project: each returns a new Project and never mutates.
 * See model.md, "Backend follows the workspace too".
 *
 * Conventions: `env.logs` and `env.deploys` are oldest first (the newest entry is the last one).
 * `env.rows[table] === undefined` means the table does not exist in that database.
 */
import { base, chain, specAt, workspaceSpec, nowSpec } from '@/model/git';
import { runsFor } from '@/model/workspace';
import type { ApiId, AppSpec, Author, ColumnSpec, CommitId, DataSpec, Deploy, EnvId, Environment, Json, LogEntry, Migration, PersonId, Project, RoutePath, Row, TableSpec, TestPlanId, TicketKey, Time, Workspace, WorkspaceId } from '@/model/types';
import { DATA, FIXTURE_ROWS, PREVIEW_EMPTY_TABLES } from '@/sim/world/base';
import { answerApi, DECLINED_CARD } from './api';
import type { ApiAnswer, ApiRequest } from './api';
import { defaultValue, migrateRows, planMigrations, primaryKey } from './migrations';
import type { Rows } from './migrations';

export { answerApi, DECLINED_CARD } from './api';
export type { ApiAnswer, ApiRequest } from './api';
export { primaryKey, migrateRows, defaultValue } from './migrations';

/** The commit production runs in the demo world (release v1.8.0), when the project has it. */
export const PRODUCTION_COMMIT: CommitId = '4e1f9a2';
const CI: Author = { kind: 'ci' };
const MIN = 60_000;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;

const linked = (p: Project): boolean => !!p.backend?.linked;
const putEnv = (p: Project, env: Environment): Project => ({ ...p, envs: { ...p.envs, [env.id]: env } });
const short = (c: CommitId | null | undefined): string => (c ? c.slice(0, 7) : 'the first commit');

/** Fixture rows for any schema: the fixtures of main, migrated to that schema (new tables empty, new columns filled). */
export function fixtureRows(schema: DataSpec, at: Time = 0): Record<string, Row[]> {
  return migrateRows(FIXTURE_ROWS, DATA, schema, at);
}

// ───────────────────────────── logs ─────────────────────────────

const nextSeq = (logs: LogEntry[]): number => Number(/(\d+)$/.exec(logs[logs.length - 1]?.id ?? '')?.[1] ?? 0) + 1;
function addLog(env: Environment, entry: Omit<LogEntry, 'id'>): Environment {
  return { ...env, logs: [...env.logs, { id: `${env.id}#${nextSeq(env.logs)}`, ...entry }] };
}

/** One log line for one answered API call. */
function callEntry(api: ApiId, answer: ApiAnswer, route: RoutePath | undefined, at: Time, ms = answer.ms): Omit<LogEntry, 'id'> {
  const space = api.indexOf(' ');
  const body = answer.body;
  const said = body && typeof body === 'object' && !Array.isArray(body) && typeof body.error === 'string' ? body.error : undefined;
  const message = answer.status >= 500 ? (answer.error?.message ?? said ?? 'Internal server error') : answer.status >= 400 ? (said ?? 'Request refused') : Array.isArray(body) ? (body.length ? `${body.length} ${body.length === 1 ? 'row' : 'rows'}` : 'No rows') : 'OK';
  return {
    at,
    level: answer.status >= 500 ? 'error' : answer.status >= 400 ? 'warn' : 'info',
    method: api.slice(0, space),
    path: api.slice(space + 1),
    status: answer.status,
    ms,
    message,
    ...(route ? { route } : {}),
    ...(answer.status >= 500 && answer.error ? { stack: answer.error.stack } : {}),
  };
}

/** Appends a log line for an API call that was answered by this environment. The stack is kept on a crash. */
export function logCall(project: Project, envId: EnvId, apiId: ApiId, answer: ApiAnswer, route: RoutePath | undefined, at: Time): Project {
  const env = project.envs[envId];
  if (!env) return project;
  const entry = callEntry(apiId, answer, route, at);
  // The same endpoint failing the same way as entries filed under a ticket that is still open is that known error again.
  const known = (entry.status ?? 0) >= 400 ? env.logs.findLast((l) => !!l.ticket && l.method === entry.method && l.path === entry.path && l.status === entry.status)?.ticket : undefined;
  const card = known ? project.tickets?.[known] : undefined;
  const open = !!card && project.board?.columns.find((c) => c.id === card.column)?.statusGroup !== 'done';
  return putEnv(project, addLog(env, open ? { ...entry, ticket: known } : entry));
}

/** Marks the crashes (5xx) of one API in an environment's log as filed under a ticket. */
export function linkLogsToTicket(project: Project, envId: EnvId, apiId: ApiId, ticket: TicketKey): Project {
  const env = project.envs[envId];
  if (!env) return project;
  const logs = env.logs.map((l) => (`${l.method} ${l.path}` === apiId && (l.status ?? 0) >= 500 && !l.ticket ? { ...l, ticket } : l));
  return putEnv(project, { ...env, logs });
}

/** True for log entries that are the same trouble: the same endpoint answering with the same status. A line that is not a call is only itself. */
export const sameTrouble = (a: LogEntry, b: LogEntry): boolean => a.id === b.id || (!!a.method && a.method === b.method && a.path === b.path && a.status === b.status);

/**
 * Files one log entry under a ticket, and with it the other entries of the same endpoint and status in
 * that environment. The project comes back unchanged when the entry is not there or all of them are filed there already.
 */
export function linkLogToTicket(project: Project, envId: EnvId, logId: string, ticket: TicketKey): Project {
  const env = project.envs?.[envId];
  const entry = env?.logs.find((l) => l.id === logId);
  if (!env || !entry) return project;
  if (env.logs.every((l) => !sameTrouble(entry, l) || l.ticket === ticket)) return project;
  return putEnv(project, { ...env, logs: env.logs.map((l) => (sameTrouble(entry, l) && l.ticket !== ticket ? { ...l, ticket } : l)) });
}

interface Visit {
  /** Who is signed in. null = nobody. */
  as: PersonId | null;
  route: RoutePath;
  /** What they do after the screen has loaded. */
  act?: { api: ApiId; body: Record<string, Json> }[];
}
/**
 * Requests an environment received, made by really asking the backend: each visit loads the
 * screen (every GET the screen uses), then does its actions. Screens and APIs the spec does not
 * have are skipped, so a branch's log shows that branch's endpoints.
 */
function traffic(env: Environment, spec: AppSpec, visits: Visit[], start: Time, gap: number): Environment {
  let out = env;
  let n = 0;
  visits.forEach((visit, v) => {
    if (!spec.routes?.[visit.route]) return;
    let at = start + v * gap;
    const call = (api: ApiId, req: ApiRequest) => {
      const answer = answerApi(spec, out.rows as Rows, api, req);
      n++;
      at += 90 + ((n * 53) % 140);
      // The handler's time, with the spread a real log has.
      const ms = Math.max(3, Math.round(answer.ms * (0.78 + ((n * 37) % 45) / 100)));
      out = addLog(out, callEntry(api, answer, visit.route, at, ms));
    };
    for (const [id, api] of Object.entries(spec.api ?? {})) if (api.method === 'GET' && api.usedBy?.includes(visit.route)) call(id, { as: visit.as });
    for (const a of visit.act ?? []) if (spec.api?.[a.api]) call(a.api, { as: visit.as, body: a.body });
  });
  return out;
}

const GOOD_CARD = '4242 4242 4242 4242';
const STAGING_VISITS: Visit[] = [
  { as: null, route: '/login', act: [{ api: 'POST /api/auth/sign-in', body: { email: 'jon@acme.tset', password: 'correct-horse' } }, { api: 'POST /api/auth/sign-in', body: { email: 'jon@acme.test', password: 'correct-horse' } }] },
  { as: 'u-jon', route: '/dashboard' },
  { as: 'u-jon', route: '/pricing' },
  { as: 'u-jon', route: '/checkout', act: [{ api: 'POST /api/checkout', body: { plan: 'pro', card: DECLINED_CARD } }, { api: 'POST /api/checkout', body: { plan: 'pro', card: GOOD_CARD } }] },
  { as: 'u-jon', route: '/settings/billing' },
  { as: 'u-maya', route: '/settings/team', act: [{ api: 'POST /api/team/invite', body: { email: 'new@acme' } }, { api: 'POST /api/team/invite', body: { email: 'new@acme.test' } }] },
  { as: null, route: '/pricing' },
  { as: 'u-ana', route: '/dashboard' },
  { as: 'u-ana', route: '/settings/team' },
];
const PRODUCTION_VISITS: Visit[] = [
  { as: null, route: '/pricing' },
  { as: null, route: '/login', act: [{ api: 'POST /api/auth/sign-in', body: { email: 'lee@globex.test', password: 'correct-horse' } }] },
  { as: 'u-lee', route: '/dashboard' },
  { as: 'u-lee', route: '/settings/team' },
  { as: 'u-lee', route: '/pricing' },
  { as: 'u-lee', route: '/checkout', act: [{ api: 'POST /api/checkout', body: { plan: 'pro', card: GOOD_CARD } }] },
  { as: 'u-lee', route: '/settings/billing' },
  { as: null, route: '/pricing' },
  { as: 'u-urban', route: '/dashboard' },
  { as: 'u-urban', route: '/settings/billing' },
  { as: 'u-sam', route: '/dashboard' },
];
/** The first requests a preview receives: the deploy check opens the public screen, then the author signs in and looks around. */
const previewVisits = (who: PersonId, email: string): Visit[] => [
  { as: null, route: '/pricing' },
  { as: null, route: '/login', act: [{ api: 'POST /api/auth/sign-in', body: { email, password: 'correct-horse' } }] },
  { as: who, route: '/dashboard' },
  { as: who, route: '/pricing' },
  { as: who, route: '/settings/team' },
  { as: who, route: '/usage' },
  { as: who, route: '/checkout' },
];

// ───────────────────────────── environments ─────────────────────────────

/** The last few commits up to `head` as deploys: the newest is live, the others were replaced. */
function deployHistory(project: Project, envId: EnvId, head: CommitId, at: Time, age: number): Deploy[] {
  const commits = chain(project, head).slice(-4);
  const deploys: Deploy[] = commits.map((c, i) => ({ id: `${envId}-deploy-${i + 1}`, commit: c.id, at: Math.min(c.at + 4 * MIN, at - age - (commits.length - 1 - i) * MIN), by: CI, status: i === commits.length - 1 ? 'live' : 'replaced' }));
  if (!deploys.length) deploys.push({ id: `${envId}-deploy-1`, commit: head, at: at - age, by: CI, status: 'live' });
  // A lone release still has a history: the try that failed, and the one before it.
  if (deploys.length === 1) {
    const live = deploys[0]!;
    return [
      { id: `${envId}-deploy-1`, commit: live.commit, at: live.at - 6 * DAY, by: CI, status: 'replaced' },
      { id: `${envId}-deploy-2`, commit: live.commit, at: live.at - 9 * MIN, by: CI, status: 'failed' },
      { ...live, id: `${envId}-deploy-3` },
    ];
  }
  return deploys;
}

/** Adds staging and production (they track base and are read-only from Studio). Environments that exist are kept. */
export function baseEnvs(project: Project, at: Time): Project {
  if (!linked(project)) return project;
  const b = base(project);
  if (!b) return project;
  let out = project;
  if (!out.envs?.staging) {
    const spec = specAt(project, b.head);
    const deploys = deployHistory(project, 'staging', b.head, at, 3 * HOUR);
    let env: Environment = {
      id: 'staging', kind: 'staging', name: 'Staging', url: `https://staging.${project.id}.robodev.dev`, branch: project.baseBranch, commit: b.head, writable: false, status: 'running',
      schema: spec.data, rows: fixtureRows(spec.data, at), logs: [], deploys, createdAt: deploys[0]!.at,
    };
    env = addLog(env, { at: deploys[deploys.length - 1]!.at, level: 'info', message: `Deployed ${short(b.head)} from ${project.baseBranch}` });
    out = putEnv(out, traffic(env, spec, STAGING_VISITS, at - 150 * MIN, 16 * MIN));
  }
  if (!out.envs?.production) {
    const commit = project.commits[PRODUCTION_COMMIT] ? PRODUCTION_COMMIT : b.head;
    const spec = specAt(project, commit);
    const deploys = deployHistory(project, 'production', commit, at, 2 * DAY);
    let env: Environment = {
      id: 'production', kind: 'production', name: 'Production', url: `https://${project.id}.robodev.dev`, branch: project.baseBranch, commit, writable: false, status: 'running',
      // A small readable sample. Callers show PRODUCTION_COUNTS as the totals.
      schema: spec.data, rows: fixtureRows(spec.data, at), logs: [], deploys, createdAt: deploys[0]!.at,
    };
    env = addLog(env, { at: deploys[deploys.length - 1]!.at, level: 'info', message: `Deployed ${short(commit)} from ${project.baseBranch}` });
    out = putEnv(out, traffic(env, spec, PRODUCTION_VISITS, at - 100 * MIN, 9 * MIN));
  }
  return out;
}

/**
 * A local workspace gets its own database: base's schema at the branch's fork point, fixture rows.
 * So a branch that adds a table has a pending migration until it is applied. Id `local:<workspace>`.
 * Base is checked out on your machine too, so it gets one like any other (`local:main`: main's schema,
 * fixture rows); when work is signed off into base, that database gets the merged migrations.
 * Nothing happens when the project has no backend or the environment exists.
 */
export function createLocalEnv(project: Project, workspace: WorkspaceId, at: Time): Project {
  const ws = project.workspaces[workspace];
  const id: EnvId = `local:${workspace}`;
  if (!linked(project) || !ws || project.envs?.[id]) return project;
  const b = project.branches[ws.branch];
  const schema = nowSpec(project, ws).data;
  const from = b && ws.branch !== project.baseBranch ? b.forkPoint : base(project)?.head;
  const env: Environment = {
    id, kind: 'local', name: 'Local', url: `http://localhost:${ws.devPort ?? project.next?.port ?? 5173}`, workspace, branch: ws.branch, commit: b?.head ?? base(project)?.head, writable: true, status: 'running',
    schema, rows: fixtureRows(schema, at), logs: [], deploys: [], createdAt: at,
  };
  return putEnv(project, addLog(env, { at, level: 'info', message: `Local database created from ${project.baseBranch} at ${short(from)}, with sample data` }));
}

/**
 * A pull request gets a preview: the branch's pushed head deployed, its migrations applied,
 * tables and sign-in users copied from staging, no app rows. Id `preview:<pr>`. Sets `pr.preview`.
 */
export function createPreviewEnv(project: Project, pr: number, at: Time): Project {
  const pull = project.prs?.[pr];
  const id: EnvId = `preview:${pr}`;
  if (!linked(project) || !pull) return project;
  const withLink = (p: Project): Project => (p.prs[pr]!.preview === id ? p : { ...p, prs: { ...p.prs, [pr]: { ...p.prs[pr]!, preview: id } } });
  if (project.envs?.[id]) return withLink(project);
  const b = project.branches[pull.branch];
  const commit = b?.remoteHead ?? b?.head ?? base(project).head;
  const spec = specAt(project, commit);
  const staging = project.envs?.staging;
  const copied = staging ? migrateRows(staging.rows, staging.schema, spec.data, at) : fixtureRows(spec.data, at);
  // Sign-in users come along; app rows do not.
  const rows = Object.fromEntries(Object.entries(copied).map(([table, r]) => [table, PREVIEW_EMPTY_TABLES.includes(table) || !(table in FIXTURE_ROWS) ? [] : r]));
  const ws = Object.values(project.workspaces).find((w) => w.pr === pr) ?? Object.values(project.workspaces).find((w) => w.branch === pull.branch);
  const migrations = planMigrations(staging?.schema ?? specAt(project, base(project).head).data, spec.data);
  let env: Environment = {
    id, kind: 'preview', name: `pr-${pr}`, url: `https://pr-${pr}.${project.id}.robodev.dev`, ...(ws ? { workspace: ws.id } : {}), pr, branch: pull.branch, commit, writable: true, status: 'running',
    schema: spec.data, rows, logs: [], deploys: [{ id: `${id}-deploy-1`, commit, at, by: CI, status: 'live' }], createdAt: at, expiresAt: at + 7 * DAY,
  };
  env = addLog(env, { at, level: 'info', message: `Preview created for pull request #${pr}: tables and sign-in users copied from staging, no app rows` });
  if (migrations.length) env = addLog(env, { at: at + 400, level: 'info', message: appliedLine(migrations) });
  env = addLog(env, { at: at + 900, level: 'info', message: `Deployed ${short(commit)} from ${pull.branch}` });
  const author = rows.users?.find((u) => u.id === pull.author) ?? rows.users?.[0];
  if (author) env = traffic(env, spec, previewVisits(String(author.id), String(author.email)), at + 3_000, 1_400);
  return withLink(putEnv(project, env));
}

export function removeEnv(project: Project, envId: EnvId): Project {
  if (!project.envs?.[envId]) return project;
  const { [envId]: _gone, ...envs } = project.envs;
  const prs = Object.fromEntries(Object.entries(project.prs ?? {}).map(([n, pr]) => [n, pr.preview === envId ? { ...pr, preview: undefined } : pr]));
  return { ...project, envs, prs };
}

/**
 * The environment a workspace shows by default: its local one when you have it checked out (main included:
 * `local:main`), else its preview, else staging. Tests and Backend start on it.
 */
export function envFor(project: Project, workspace: Workspace, me: PersonId): Environment | undefined {
  if (!linked(project)) return undefined;
  const local = runsFor(workspace, me) === 'local' ? project.envs[`local:${workspace.id}`] : undefined;
  if (local) return local;
  const pr = workspace.pr !== undefined ? project.prs[workspace.pr] : undefined;
  const preview = project.envs[pr?.preview ?? `preview:${workspace.pr}`];
  return preview ?? project.envs.staging;
}

// ───────────────────────────── migrations ─────────────────────────────

/** The steps that turn one schema into another, with SQL and warnings. */
export function migrationsBetween(before: DataSpec, after: DataSpec): Migration[] {
  return planMigrations(before, after);
}

/**
 * Plain-word warnings about a schema change, for planning: the same rules as the migration warnings,
 * usable before anything is built. With `rows` they say what will happen in that database.
 */
export function schemaChecks(before: DataSpec, after: DataSpec, rows?: Record<string, Row[] | undefined>): string[] {
  return [...new Set(planMigrations(before, after, rows).flatMap((m) => m.warnings))];
}

/** The schema an environment should have, and the commit that says so. */
function target(project: Project, env: Environment): DataSpec {
  switch (env.kind) {
    case 'local': {
      // Local always runs the workspace's current code, unsaved changes included.
      const ws = env.workspace ? project.workspaces[env.workspace] : undefined;
      return ws && project.branches[ws.branch] ? workspaceSpec(project, ws).data : env.schema;
    }
    case 'preview': {
      const b = project.branches[(env.pr !== undefined ? project.prs[env.pr]?.branch : undefined) ?? env.branch];
      return b ? specAt(project, b.remoteHead ?? b.head).data : env.schema;
    }
    case 'staging':
      return specAt(project, base(project).head).data;
    default:
      return specAt(project, env.commit).data;
  }
}

/** What this environment's database still lacks compared with the schema of the branch it runs. */
export function pendingMigrations(project: Project, envId: EnvId, _me: PersonId): Migration[] {
  const env = project.envs?.[envId];
  return env ? migrationsBetween(env.schema, target(project, env)) : [];
}

const appliedLine = (migrations: Migration[]): string => `Applied ${migrations.length} ${migrations.length === 1 ? 'migration' : 'migrations'}: ${migrations.map((m) => m.title).join(' · ')}`;
function migrated(env: Environment, schema: DataSpec, at: Time): Environment {
  const migrations = migrationsBetween(env.schema, schema);
  if (!migrations.length) return env;
  return addLog({ ...env, schema, rows: migrateRows(env.rows, env.schema, schema, at) }, { at, level: migrations.some((m) => m.destructive) ? 'warn' : 'info', message: appliedLine(migrations) });
}

/**
 * Runs the pending migrations on one environment: its schema and its rows change, nothing else does.
 * Refused (the project comes back unchanged) on a read-only environment: staging and production
 * are migrated by a deploy, see deployEnv.
 */
export function applyMigrations(project: Project, envId: EnvId, _me: PersonId, at: Time): Project {
  const env = project.envs?.[envId];
  if (!env || !env.writable) return project;
  const next = migrated(env, target(project, env), at);
  return next === env ? project : putEnv(project, next);
}

/** A new deploy of `commit`: the previous live one is replaced and the commit's migrations are applied. Works on read-only environments too. */
export function deployEnv(project: Project, envId: EnvId, commit: CommitId, by: Author, at: Time): Project {
  const env = project.envs?.[envId];
  if (!env) return project;
  const n = Number(/(\d+)$/.exec(env.deploys[env.deploys.length - 1]?.id ?? '')?.[1] ?? 0) + 1;
  const deploys: Deploy[] = [...env.deploys.map((d) => (d.status === 'live' || d.status === 'building' ? { ...d, status: 'replaced' as const } : d)), { id: `${envId}-deploy-${n}`, commit, at, by, status: 'live' }];
  const message = project.commits[commit]?.message;
  let next = addLog({ ...env, commit, status: 'running', deploys }, { at, level: 'info', message: `Deployed ${short(commit)}${message ? `: ${message}` : ''}` });
  next = migrated(next, specAt(project, commit).data, at);
  return putEnv(project, next);
}

// ───────────────────────────── rows ─────────────────────────────

export type RowResult = { ok: true; project: Project } | { ok: false; error: string };
const refuse = (error: string): RowResult => ({ ok: false, error });

function openTable(project: Project, envId: EnvId, table: string): { env: Environment; spec: TableSpec; rows: Row[]; pk: string } | string {
  const env = project.envs?.[envId];
  if (!env) return 'This environment does not exist.';
  if (!env.writable) return `${env.name} is read-only: its rows cannot be changed from Studio.`;
  const spec = env.schema.tables[table];
  const rows = env.rows[table];
  if (!spec || !rows) return `Table ${table} does not exist in this database yet. Apply the pending migrations first.`;
  return { env, spec, rows, pk: primaryKey(spec) };
}

/** Checks one value against its column. Text typed into a grid is read as the column's type where it can be. */
function fit(name: string, col: ColumnSpec, value: Json): { value: Json } | { error: string } {
  if (value === null || value === '') {
    if (value === '' && col.type === 'text' && !col.enum) return col.nullable || !col.pk ? { value } : { error: `${name} is required.` };
    return col.nullable ? { value: null } : { error: `${name} is required.` };
  }
  let v: Json = value;
  switch (col.type) {
    case 'integer': case 'numeric': {
      const n = typeof v === 'string' && v.trim() !== '' ? Number(v) : v;
      if (typeof n !== 'number' || !Number.isFinite(n)) return { error: `${name} must be a number.` };
      if (col.type === 'integer' && !Number.isInteger(n)) return { error: `${name} must be a whole number.` };
      v = n;
      break;
    }
    case 'boolean':
      if (v === 'true' || v === 'false') v = v === 'true';
      if (typeof v !== 'boolean') return { error: `${name} must be true or false.` };
      break;
    case 'timestamp':
      if (typeof v !== 'string' || Number.isNaN(Date.parse(v))) return { error: `${name} must be a date and time.` };
      break;
    case 'uuid': case 'text':
      if (typeof v !== 'string') return { error: `${name} must be text.` };
      break;
    default:
      break;
  }
  if (col.enum?.length && !col.enum.includes(String(v))) return { error: `${name} must be one of ${col.enum.join(', ')}.` };
  return { value: v };
}

/** Checks a whole row as it would be stored: values, unique columns, references. `self` is the row's own index when it exists. */
function checkRow(env: Environment, table: string, spec: TableSpec, row: Row, rows: Row[], self: number, changed: string[]): string | undefined {
  for (const name of changed) {
    const col = spec.columns[name]!;
    const value = row[name];
    if (value == null) continue;
    if ((col.pk || col.unique) && rows.some((r, i) => i !== self && r[name] === value)) return `A row with ${name} ${JSON.stringify(value)} already exists in ${table}.`;
    if (col.ref) {
      const there = env.rows[col.ref.table];
      if (there && !there.some((r) => r[col.ref!.column] === value)) return `${name} points to ${col.ref.table} ${JSON.stringify(value)}, which does not exist.`;
    }
  }
  return undefined;
}

const putRows = (project: Project, env: Environment, rows: Record<string, Row[]>): RowResult => ({ ok: true, project: putEnv(project, { ...env, rows: { ...env.rows, ...rows } }) });
const samePk = (a: Json | undefined, b: Json): boolean => a !== undefined && String(a) === String(b);

/** Changes columns of one row. Refused on a read-only environment or when a value does not fit the schema. */
export function setRow(project: Project, envId: EnvId, table: string, pk: Json, patch: Row): RowResult {
  const t = openTable(project, envId, table);
  if (typeof t === 'string') return refuse(t);
  const index = t.rows.findIndex((r) => samePk(r[t.pk], pk));
  if (index < 0) return refuse(`No row with ${t.pk} ${JSON.stringify(pk)} in ${table}.`);
  const next: Row = { ...t.rows[index]! };
  for (const [name, value] of Object.entries(patch)) {
    const col = t.spec.columns[name];
    if (!col) return refuse(`Column ${name} does not exist in ${table}.`);
    const res = fit(name, col, value);
    if ('error' in res) return refuse(res.error);
    next[name] = res.value;
  }
  const problem = checkRow(t.env, table, t.spec, next, t.rows, index, Object.keys(patch));
  if (problem) return refuse(problem);
  return putRows(project, t.env, { [table]: t.rows.map((r, i) => (i === index ? next : r)) });
}

const randomId = (): string => 'xxxxxxxx-xxxx-4xxx-8xxx-xxxxxxxxxxxx'.replace(/x/g, () => Math.floor(Math.random() * 16).toString(16));

/** Adds a row. Columns left out get their default; a missing uuid key is generated. Refused when a required column is missing. */
export function addRow(project: Project, envId: EnvId, table: string, row: Row, at: Time = Date.now()): RowResult {
  const t = openTable(project, envId, table);
  if (typeof t === 'string') return refuse(t);
  const unknown = Object.keys(row).find((name) => !t.spec.columns[name]);
  if (unknown) return refuse(`Column ${unknown} does not exist in ${table}.`);
  const next: Row = {};
  for (const [name, col] of Object.entries(t.spec.columns)) {
    let value: Json | undefined = row[name];
    if (value === undefined) value = defaultValue(col, at) ?? (col.pk && col.type === 'uuid' ? randomId() : null);
    const res = fit(name, col, value);
    if ('error' in res) return refuse(res.error);
    next[name] = res.value;
  }
  const problem = checkRow(t.env, table, t.spec, next, t.rows, -1, Object.keys(next));
  if (problem) return refuse(problem);
  return putRows(project, t.env, { [table]: [...t.rows, next] });
}

/** Deletes a row. Rows that point to it follow their column's rule: deleted with it (cascade), emptied (set null), or the delete is refused. */
export function deleteRow(project: Project, envId: EnvId, table: string, pk: Json): RowResult {
  const t = openTable(project, envId, table);
  if (typeof t === 'string') return refuse(t);
  if (!t.rows.some((r) => samePk(r[t.pk], pk))) return refuse(`No row with ${t.pk} ${JSON.stringify(pk)} in ${table}.`);
  const rows: Record<string, Row[]> = { [table]: t.rows };
  const all = (name: string): Row[] => rows[name] ?? t.env.rows[name] ?? [];
  const remove = (from: string, gone: Row[]): string | undefined => {
    rows[from] = all(from).filter((r) => !gone.includes(r));
    for (const [other, spec] of Object.entries(t.env.schema.tables)) {
      for (const [name, col] of Object.entries(spec.columns)) {
        if (col.ref?.table !== from) continue;
        const keys = gone.map((g) => g[col.ref!.column]);
        const pointing = all(other).filter((r) => r[name] != null && keys.includes(r[name]!));
        if (!pointing.length) continue;
        if (col.ref.onDelete === 'cascade') {
          const problem = remove(other, pointing);
          if (problem) return problem;
        } else if (col.ref.onDelete === 'set null') rows[other] = all(other).map((r) => (pointing.includes(r) ? { ...r, [name]: null } : r));
        else return `${pointing.length} ${pointing.length === 1 ? 'row' : 'rows'} in ${other} still ${pointing.length === 1 ? 'points' : 'point'} to this row (${name}). Delete or change ${pointing.length === 1 ? 'it' : 'them'} first.`;
      }
    }
    return undefined;
  };
  const problem = remove(table, t.rows.filter((r) => samePk(r[t.pk], pk)));
  if (problem) return refuse(problem);
  return putRows(project, t.env, rows);
}

/** True when the tables the sample data fills all have rows: a preview before "Load sample data" has none in `plans`, `teams`... */
export function hasSampleData(env: Environment | undefined): boolean {
  if (!env) return false;
  const sample = fixtureRows(env.schema, env.createdAt);
  return Object.entries(sample).every(([table, rows]) => !rows.length || (env.rows[table]?.length ?? 0) > 0);
}

/**
 * "Load sample data": fills an environment's database with the fixture rows, fitted to the schema it
 * has now (a column the fixtures do not know gets its backfill or its default; a table they do not know
 * stays as it is). Rows that are already there are kept: a fixture row is added when no row has its key.
 * Refused on a read-only environment (staging and production).
 */
export function loadSampleData(project: Project, envId: EnvId, at: Time): RowResult {
  const env = project.envs?.[envId];
  if (!env) return refuse('This environment does not exist.');
  if (!env.writable) return refuse(`${env.name} is read-only: its rows cannot be changed from Studio.`);
  const sample = fixtureRows(env.schema, at);
  const rows: Record<string, Row[]> = {};
  const added: string[] = [];
  for (const [table, spec] of Object.entries(env.schema.tables)) {
    const have = env.rows[table] ?? [];
    const pk = primaryKey(spec);
    const fresh = (sample[table] ?? []).filter((r) => !have.some((h) => samePk(h[pk], r[pk] ?? null)));
    if (!fresh.length) continue;
    rows[table] = [...have, ...fresh];
    added.push(`${table} ${fresh.length}`);
  }
  if (!added.length) return { ok: true, project };
  return { ok: true, project: putEnv(project, addLog({ ...env, rows: { ...env.rows, ...rows } }, { at, level: 'info', message: `Loaded sample data: ${added.join(', ')}` })) };
}

// ───────────────────────────── impact ─────────────────────────────

/** What a table reaches: the APIs that read or write it, the screens that use those APIs, the tests that visit those screens (drafts left out). */
export function tableImpact(spec: AppSpec, table: string): { apis: ApiId[]; routes: RoutePath[]; tests: TestPlanId[] } {
  const apis = Object.entries(spec.api ?? {}).filter(([, a]) => a.reads?.includes(table) || a.writes?.includes(table)).map(([id]) => id);
  const routes = [...new Set(apis.flatMap((id) => spec.api[id]!.usedBy ?? []))];
  const tests = Object.values(spec.tests ?? {})
    .filter((t) => !t.draft && (t.steps ?? []).some((s) => (s?.do?.kind === 'goto' || s?.do?.kind === 'expectUrl') && routes.includes(s.do.route)))
    .map((t) => t.id);
  return { apis, routes, tests };
}
