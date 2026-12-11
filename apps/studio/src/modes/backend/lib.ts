/**
 * Backend mode: the pure helpers. Two things vary independently here and every helper keeps them
 * apart: the branch (its schema and handlers are the workspace's spec) and the environment (its own
 * rows, applied schema, logs and deploys).
 */
import { base, branchCommits, chain, isAncestor, specAt } from '@/model/git';
import { deepEqual } from '@/model/spec';
import type { ApiId, ApiSpec, AppSpec, ColumnSpec, ColumnType, Commit, CommitId, Context, DataSpec, EnvKind, Environment, Json, Migration, PersonId, Project, Row, TableSpec, Time, Workspace } from '@/model/types';
import { runsFor } from '@/model/workspace';
import { migrationsBetween } from '@/sim/backend';
import type { Tone } from '@/ui';

export type Section = 'database' | 'apis' | 'environments' | 'logs' | 'settings' | 'backups';
export const SECTIONS: Section[] = ['database', 'apis', 'environments', 'logs', 'settings', 'backups'];
export type DbView = 'schema' | 'data' | 'migrations';
export const DB_VIEWS: DbView[] = ['schema', 'data', 'migrations'];
export const COLUMN_TYPES: ColumnType[] = ['uuid', 'text', 'integer', 'numeric', 'boolean', 'timestamp', 'json'];

// ───────────────────────────── environments ─────────────────────────────

/** The environments that exist for one workspace: its own Local (when checked out), its pull request's preview, staging, production. */
export function envsOf(p: Project, ws: Workspace, me: PersonId): Environment[] {
  const out: Environment[] = [];
  const local = runsFor(ws, me) === 'local' ? p.envs[`local:${ws.id}`] : undefined;
  if (local) out.push(local);
  const pr = ws.pr !== undefined ? p.prs[ws.pr] : undefined;
  const preview = ws.pr !== undefined ? p.envs[pr?.preview ?? `preview:${ws.pr}`] : undefined;
  if (preview) out.push(preview);
  for (const id of ['staging', 'production']) if (p.envs[id]) out.push(p.envs[id]!);
  return out;
}
/** The environment the address names (by id, or by kind: `env=preview`), else the workspace's default. */
export function pickEnv(envs: Environment[], param: string | undefined, fallback: Environment | undefined): Environment | undefined {
  return envs.find((e) => e.id === param) ?? envs.find((e) => e.kind === param) ?? (fallback && envs.find((e) => e.id === fallback.id)) ?? envs[0];
}

export const ENV_TONE: Record<EnvKind, Tone> = { local: 'ok', preview: 'violet', staging: 'warn', production: 'bad' };
export const envName = (env: Environment): string => (env.kind === 'preview' ? `Preview ${env.name}` : env.name);
/** A few words that say whose database this is. */
export function envAbout(p: Project, env: Environment): string {
  switch (env.kind) {
    case 'local': return "this workspace's database";
    case 'preview': return `the preview of pull request #${env.pr}`;
    case 'staging': return `the same from every workspace, runs ${p.baseBranch}`;
    default: return 'the same from every workspace, live';
  }
}
/** The Robodev CLI's name for an environment, as its `--env` flag. Local needs none. */
export const envFlag = (env: Environment): string => (env.kind === 'local' ? '' : ` --env ${env.kind === 'preview' ? env.name : env.kind}`);
/** The Robodev CLI commands that do what the environment's card does. */
export function envCli(env: Environment): string[] {
  switch (env.kind) {
    case 'local': return ['robodev dev', 'robodev db migrate'];
    case 'preview': return [`robodev env url ${env.name}`, `robodev deploy --env ${env.name}`, `robodev db seed --env ${env.name}`];
    case 'staging': return ['robodev deploy --env staging', 'robodev env url staging'];
    default: return ['robodev deploy --env production', 'robodev env url production'];
  }
}

/**
 * The commit an environment runs. Local is not deployed: it runs the workspace's worktree, so it is at the head of
 * the branch as this machine has it (main's Local moves with every merge). The others run what was deployed.
 */
export function envCommit(p: Project, env: Environment): CommitId {
  return env.kind === 'local' ? (p.branches[env.branch]?.head ?? env.commit) : env.commit;
}

/** The app an environment runs: Local runs the workspace's code as it is now, the others the commit that is deployed. */
export function envSpec(p: Project, env: Environment, ctx: Context): AppSpec {
  return env.kind === 'local' && env.workspace === ctx.workspace.id ? ctx.spec : specAt(p, env.commit);
}

export interface DeployPlan {
  /** The commit a deploy would put there. */
  commit: CommitId;
  upToDate: boolean;
  /** What it brings: the commits since the one that is deployed, oldest first. */
  commits: Commit[];
  migrations: Migration[];
  /** Where the commit comes from, in words: "the head of main". */
  from: string;
  /** The same in a word or two, for a chip: "main". */
  source: string;
}
/** What pressing Deploy would do. The same choice of commit as the store's `deploy`. */
export function deployPlan(p: Project, env: Environment): DeployPlan {
  const b = p.branches[env.branch];
  const head = base(p).head;
  const commit = env.kind === 'staging' ? head : env.kind === 'production' ? (p.envs.staging?.commit ?? head) : (b?.remoteHead ?? b?.head ?? env.commit);
  const from = env.kind === 'staging' ? `the head of ${p.baseBranch}` : env.kind === 'production' ? 'what staging runs' : `what GitHub has of ${env.branch}`;
  const commits = commit === env.commit ? [] : isAncestor(p, env.commit, commit) ? chain(p, commit, env.commit) : branchCommits(p, env.branch);
  const source = env.kind === 'staging' ? p.baseBranch : env.kind === 'production' ? 'staging' : 'the branch';
  return { commit, upToDate: commit === env.commit, commits, migrations: migrationsBetween(env.schema, specAt(p, commit).data), from, source };
}

// ───────────────────────────── schema ─────────────────────────────

export type Mark = 'new' | 'changed' | 'removed';
export interface ColumnDiff {
  name: string;
  col: ColumnSpec;
  mark?: Mark;
  /** The column as base has it, when this branch changed it. */
  was?: ColumnSpec;
}
export interface TableDiff {
  name: string;
  table: TableSpec;
  mark?: Mark;
  columns: ColumnDiff[];
}
/** This branch's tables with what it adds, changes and removes against base at the fork point. Removed tables come last. */
export function schemaDiff(now: DataSpec, cur: DataSpec): TableDiff[] {
  const was = now?.tables ?? {};
  const is = cur?.tables ?? {};
  const out: TableDiff[] = [];
  for (const [name, table] of Object.entries(is)) {
    const old = was[name];
    const columns: ColumnDiff[] = Object.entries(table?.columns ?? {}).map(([c, col]) => {
      const before = old?.columns?.[c];
      if (old && !before) return { name: c, col, mark: 'new' as const };
      if (before && !deepEqual(before, col)) return { name: c, col, mark: 'changed' as const, was: before };
      return { name: c, col };
    });
    if (old) for (const [c, col] of Object.entries(old.columns ?? {})) if (!table?.columns?.[c]) columns.push({ name: c, col, mark: 'removed' });
    out.push({ name, table, columns, ...(!old ? { mark: 'new' as const } : columns.some((c) => c.mark) ? { mark: 'changed' as const } : {}) });
  }
  for (const [name, table] of Object.entries(was)) {
    if (!is[name]) out.push({ name, table, mark: 'removed', columns: Object.entries(table.columns ?? {}).map(([c, col]) => ({ name: c, col, mark: 'removed' as const })) });
  }
  return out;
}

/**
 * The table a view opens on: the one the address names, else the first this branch adds or
 * changes, else the first. Schema and Data share it, so switching between them keeps the table.
 */
export function pickTable(names: string[], param: string | undefined, now: DataSpec, cur: DataSpec): string | undefined {
  if (param && names.includes(param)) return param;
  return names.find((t) => cur.tables[t] && (!now.tables[t] || !deepEqual(now.tables[t], cur.tables[t]))) ?? names[0];
}

/** What changed in a column, in a few words: "now optional, default now()". */
export function columnChange(was: ColumnSpec, now: ColumnSpec): string {
  const out: string[] = [];
  if (was.type !== now.type) out.push(`type ${was.type} → ${now.type}`);
  if (!!was.nullable !== !!now.nullable) out.push(now.nullable ? 'now optional' : 'now required');
  if ((was.default ?? '') !== (now.default ?? '')) out.push(now.default ? `default ${now.default}` : 'no default');
  if (!!was.unique !== !!now.unique) out.push(now.unique ? 'now unique' : 'no longer unique');
  if (!deepEqual(was.enum ?? [], now.enum ?? [])) out.push(now.enum?.length ? `allows ${now.enum.join(', ')}` : 'any value');
  if (!deepEqual(was.ref ?? null, now.ref ?? null)) out.push(now.ref ? `points to ${now.ref.table}.${now.ref.column}` : 'no reference');
  return out.join(', ') || 'changed';
}

/** The tables next to one table: the ones it points to and the ones that point to it, with the column that does. */
export function neighbours(data: DataSpec, table: string): { out: { table: string; column: string }[]; in: { table: string; column: string }[] } {
  const res = { out: [] as { table: string; column: string }[], in: [] as { table: string; column: string }[] };
  for (const [c, col] of Object.entries(data.tables[table]?.columns ?? {})) if (col.ref && col.ref.table !== table) res.out.push({ table: col.ref.table, column: c });
  for (const [name, t] of Object.entries(data.tables)) {
    if (name === table) continue;
    for (const [c, col] of Object.entries(t?.columns ?? {})) if (col.ref?.table === table) res.in.push({ table: name, column: c });
  }
  return res;
}

// ───────────────────────────── migrations ─────────────────────────────

interface Subject {
  table: string;
  column?: string;
}
/** What a migration is about, read from its id (`add-table-invites`, `add-column-invites-expires_at`). */
function subjectOf(m: Migration): Subject | undefined {
  const t = /^(?:add|remove)-table-(.+)$/.exec(m.id);
  if (t) return { table: t[1]! };
  const c = /^(?:add|change|remove)-column-([^-]+)-(.+)$/.exec(m.id);
  return c ? { table: c[1]!, column: c[2]! } : undefined;
}
/** True when the migration is about this table. */
export const touchesTable = (m: Migration, table: string): boolean => subjectOf(m)?.table === table;

/**
 * The branch's migrations, in the order they were made: each saved commit that changed the schema gives its own
 * steps, and the unsaved schema changes one more set. So a column added to a table this branch created is a
 * migration of its own, which is what Apply runs on a database that has the table already.
 * `ctx.spec` is the app as this workspace shows it: your worktree with its unsaved changes, else the branch as GitHub has it.
 */
export function branchMigrations(p: Project, ctx: Context, me: PersonId): Migration[] {
  const ws = ctx.workspace;
  const b = p.branches[ws.branch];
  const whole = migrationsBetween(ctx.now.data, ctx.spec.data);
  if (!b || ws.kind === 'base' || !whole.length) return whole;
  const local = runsFor(ws, me) === 'local';
  const head = local ? b.head : (b.remoteHead ?? b.head);
  const steps: Migration[] = [];
  let before = ctx.now.data;
  // Oldest first.
  for (const c of chain(p, head, b.forkPoint)) {
    const after = specAt(p, c.id).data;
    if (after !== before) steps.push(...migrationsBetween(before, after));
    before = after;
  }
  steps.push(...migrationsBetween(before, ctx.spec.data));
  // Steps that undo each other leave nothing to apply; then the branch's net change is what there is to say.
  return steps.length ? steps : whole;
}

export type Applied = 'applied' | 'partly' | 'pending';
/**
 * Whether one of the branch's migrations is in a database. `lacking` is what that database still
 * lacks against the branch's schema (`migrationsBetween(env.schema, branch schema)`); `steps` are the
 * branch's migrations (`branchMigrations`): a later change listed as a step of its own is said there.
 * `partly`: the table is there, a later change to it on this branch is not, and that change is not a step of its own.
 */
export function appliedIn(m: Migration, lacking: Migration[], steps: Migration[] = []): Applied {
  if (lacking.some((l) => l.id === m.id)) return 'pending';
  const s = subjectOf(m);
  if (!s) return 'applied';
  const same = lacking.map(subjectOf).filter((l): l is Subject => !!l && l.table === s.table);
  if (same.some((l) => !l.column || (s.column && l.column === s.column))) return 'pending';
  const later = lacking.filter((l) => !steps.some((x) => x.id === l.id) && subjectOf(l)?.table === s.table);
  return !s.column && later.length ? 'partly' : 'applied';
}
/** When an environment's log says a migration ran there. */
export function appliedAt(env: Environment, m: Migration): Time | undefined {
  for (let i = env.logs.length - 1; i >= 0; i--) {
    const l = env.logs[i]!;
    if (!l.method && l.message.startsWith('Applied ') && l.message.includes(m.title)) return l.at;
  }
  return undefined;
}

// ───────────────────────────── APIs ─────────────────────────────

export const AUTH_LABEL: Record<ApiSpec['auth'], string> = { public: 'Anyone', user: 'Signed-in users', admin: 'Team admins' };
export const METHOD_TONE: Record<ApiSpec['method'], Tone> = { GET: 'blue', POST: 'ok', PATCH: 'warn', DELETE: 'bad' };

/** A request body that the endpoint accepts, made from the rows of the environment it will be sent to. */
export function exampleBody(id: ApiId, api: ApiSpec, spec: AppSpec, rows: Record<string, Row[] | undefined>): Record<string, Json> | undefined {
  if (api.method === 'GET') return undefined;
  const user = rows.users?.[0];
  const plans = rows.plans ?? [];
  const paid = plans.find((p) => Number(p.price_monthly) > 0) ?? plans[0];
  const yearly = 'interval' in (spec.data.tables.subscriptions?.columns ?? {});
  if (id.endsWith('/sign-in')) return { email: String(user?.email ?? 'name@example.com'), password: 'correct-horse' };
  if (id.endsWith('/checkout')) return { plan: String(paid?.id ?? 'pro'), card: '4242 4242 4242 4242', ...(yearly ? { interval: 'year' } : {}) };
  if (id.endsWith('/invites')) return { emails: ['new@example.com', 'second@example.com'], role: 'member' };
  if (id.endsWith('/invite')) return { email: 'new@example.com' };
  if (id.endsWith('/onboarding/complete')) return { step: 'invite' };
  return {};
}

/** What this branch changed in an endpoint, in a few words. */
export function apiChange(was: ApiSpec, now: ApiSpec): string {
  const out: string[] = [];
  if (was.summary !== now.summary) out.push('what it returns');
  if (was.auth !== now.auth) out.push('who may call it');
  if (!deepEqual(was.reads, now.reads) || !deepEqual(was.writes, now.writes)) out.push('the tables it uses');
  if (!deepEqual(was.usedBy, now.usedBy)) out.push('the screens that call it');
  if (!deepEqual(was.flags ?? {}, now.flags ?? {})) out.push('how it behaves');
  if (was.file !== now.file) out.push('its file');
  return out.join(', ') || 'its handler';
}

// ───────────────────────────── values and times ─────────────────────────────

export function cellText(v: Json | undefined): string {
  if (v === undefined || v === null) return '';
  return typeof v === 'object' ? JSON.stringify(v) : String(v);
}
/** What was typed into a grid cell, as the value to store. JSON columns take JSON; the rest is read by the backend as the column's type. */
export function typedValue(text: string, col: ColumnSpec | undefined): { value: Json } | { error: string } {
  if (col?.type !== 'json' || text.trim() === '') return { value: text };
  try {
    return { value: JSON.parse(text) as Json };
  } catch {
    return { error: 'This column holds JSON. Write a list like ["a", "b"] or an object like {"a": 1}.' };
  }
}

const two = (n: number): string => String(n).padStart(2, '0');
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
/** 09:12:41 */
export const clock = (at: Time): string => {
  const d = new Date(at);
  return `${two(d.getHours())}:${two(d.getMinutes())}:${two(d.getSeconds())}`;
};
/** "Today 09:12", "Yesterday 16:40", "Dec 2, 09:12" */
export function when(at: Time, now: Time = Date.now()): string {
  const d = new Date(at);
  const day = (t: Time) => {
    const x = new Date(t);
    return new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  };
  const days = Math.round((day(now) - day(at)) / 86_400_000);
  const time = `${two(d.getHours())}:${two(d.getMinutes())}`;
  if (days === 0) return `Today ${time}`;
  if (days === 1) return `Yesterday ${time}`;
  if (days === -1) return `Tomorrow ${time}`;
  return `${MONTHS[d.getMonth()]} ${d.getDate()}, ${time}`;
}
/** The day an entry is from, for grouping a log: "Today", "Yesterday", "Dec 2". */
export function dayOf(at: Time, now: Time = Date.now()): string {
  return when(at, now).replace(/,? \d\d:\d\d$/, '');
}
export const plural = (n: number, one: string, many = one + 's'): string => `${n.toLocaleString('en-US')} ${n === 1 ? one : many}`;
export const short = (c: CommitId | null | undefined): string => (c ? c.slice(0, 7) : '');
