import { describe, expect, test } from 'bun:test';
import { addWorking, commitOn, push, specAt, workspaceSpec } from '@/model/git';
import { getAt, setAt } from '@/model/spec';
import { startWorkspace } from '@/model/workspace';
import type { AppSpec, Author, Change, DataSpec, Json, Path, Project, TableSpec, Workspace } from '@/model/types';
import { describeChange } from '@/sim/files';
import { DATA, FIXTURE_ROWS, MAIN_SPEC } from '@/sim/world/base';
import { addRow, answerApi, applyMigrations, baseEnvs, createLocalEnv, createPreviewEnv, deleteRow, deployEnv, envFor, linkLogsToTicket, logCall, migrationsBetween, pendingMigrations, primaryKey, removeEnv, schemaChecks, setRow, tableImpact } from './index';

const ME = 'u-urban';
const me: Author = { kind: 'person', id: ME };
const NOW = Date.UTC(2026, 11, 4, 9, 0, 0);
const DAY = 24 * 60 * 60 * 1000;
let n = 0;
/** A change as the store would make it: described from the spec it is applied to. */
const change = (spec: AppSpec, path: Path, after: Json | undefined): Change => {
  const before = getAt(spec, path);
  return { id: `c${++n}`, path, before, after, ...describeChange(spec, path, before, after), by: me, at: NOW };
};

const INVITES: TableSpec = {
  columns: {
    id: { type: 'uuid', pk: true },
    team_id: { type: 'uuid', ref: { table: 'teams', column: 'id', onDelete: 'cascade' } },
    email: { type: 'text' },
    role: { type: 'text', enum: ['admin', 'member'] },
    status: { type: 'text', enum: ['pending', 'accepted', 'revoked'], default: 'pending' },
    invited_by: { type: 'uuid', ref: { table: 'users', column: 'id' } },
    created_at: { type: 'timestamp', default: 'now()' },
  },
};
const INVITES_API = { method: 'GET', path: '/api/team/invites', file: 'apps/robodev-be/src/api/team/invites.ts', summary: 'Pending invites of the team', auth: 'user', reads: ['invites'], writes: [], usedBy: ['/settings/team'] };

/** Main with one commit, Robodev linked, no environments yet. */
function project(linked = true): Project {
  const main: Workspace = { id: 'main', kind: 'base', title: 'main', branch: 'main', owner: ME, cloud: false, checkedOutBy: [ME], status: 'active', working: [], redo: [], threads: [], comments: [], createdAt: 0 };
  let p = {
    id: 'acme-web', name: 'Acme web', repo: 'povio/acme-web', baseBranch: 'main', rootSpec: MAIN_SPEC, commits: {}, tickets: {}, prs: {}, envs: {}, threads: {}, runs: {}, people: [], board: null, activity: [],
    branches: { main: { name: 'main', head: null as never, forkPoint: null as never, remoteHead: null } },
    workspaces: { main },
    backend: { linked, name: 'acme-web', secrets: [], signIn: [], backups: [] },
    next: { pr: 128, ticket: 170, port: 5201 },
  } as unknown as Project;
  p = commitOn(p, 'main', { id: '9a37cff', message: 'Bump Povio UI to 6.0', author: me, at: NOW - 5 * DAY, changes: [] }).project;
  return { ...p, branches: { ...p.branches, main: { ...p.branches.main!, remoteHead: '9a37cff', forkPoint: '9a37cff' } } };
}
/** A workspace whose branch has one commit with the given edits. */
function branch(p: Project, id: string, edits: [Path, Json | undefined][]): Project {
  const started = startWorkspace(p, { kind: 'scratch', title: id, owner: ME, at: NOW, id });
  let spec = specAt(started.project, started.project.branches.main!.head);
  const changes = edits.map(([path, after]) => {
    const c = change(spec, path, after);
    spec = setAt(spec, path, after);
    return c;
  });
  return commitOn(started.project, started.workspace.branch, { message: `Work on ${id}`, author: me, at: NOW, changes }).project;
}
const withInvites = (p: Project, id: string): Project => branch(p, id, [[['data', 'tables', 'invites'], INVITES as unknown as Json], [['api', 'GET /api/team/invites'], INVITES_API as unknown as Json]]);
const askInvites = (p: Project, id: string) => answerApi(workspaceSpec(p, p.workspaces[id]!), p.envs[`local:${id}`]!.rows, 'GET /api/team/invites', { as: ME });

describe('a local database follows its workspace', () => {
  test('a branch that adds a table has one pending migration, and the API fails until it is applied', () => {
    let p = createLocalEnv(withInvites(project(), 'acme-151'), 'acme-151', NOW);
    const env = p.envs['local:acme-151']!;
    expect(env).toMatchObject({ kind: 'local', name: 'Local', url: 'http://localhost:5201', writable: true, workspace: 'acme-151' });
    expect(env.schema.tables.invites).toBeUndefined();
    expect(env.rows.invites).toBeUndefined();
    expect(env.rows.plans).toHaveLength(3);
    const pending = pendingMigrations(p, env.id, ME);
    expect(pending.map((m) => m.title)).toEqual(['Add table invites']);
    expect(pending[0]!.sql[0]).toBe('CREATE TABLE invites (');
    expect(pending[0]!.sql).toContain("  status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'accepted', 'revoked')),");
    expect(pending[0]!.destructive).toBe(false);

    const failing = askInvites(p, 'acme-151');
    expect(failing.status).toBe(500);
    expect(failing.error!.message).toBe('relation "invites" does not exist');

    p = applyMigrations(p, env.id, ME, NOW + 1000);
    expect(pendingMigrations(p, env.id, ME)).toHaveLength(0);
    expect(p.envs[env.id]!.rows.invites).toEqual([]);
    expect(askInvites(p, 'acme-151')).toMatchObject({ status: 200, body: [] });
    expect(p.envs[env.id]!.logs.at(-1)!.message).toBe('Applied 1 migration: Add table invites');
  });

  test('applying on one workspace does not change another', () => {
    let p = withInvites(withInvites(project(), 'a'), 'b');
    p = baseEnvs(createLocalEnv(createLocalEnv(p, 'a', NOW), 'b', NOW), NOW);
    const before = p.envs['local:b']!;
    p = applyMigrations(p, 'local:a', ME, NOW);
    expect(p.envs['local:a']!.rows.invites).toEqual([]);
    expect(p.envs['local:b']).toBe(before);
    expect(pendingMigrations(p, 'local:b', ME)).toHaveLength(1);
    expect(askInvites(p, 'b').status).toBe(500);
    expect(p.envs.staging!.schema.tables.invites).toBeUndefined();
  });

  test('unsaved schema edits are pending too', () => {
    let p = applyMigrations(createLocalEnv(withInvites(project(), 'acme-151'), 'acme-151', NOW), 'local:acme-151', ME, NOW);
    const spec = workspaceSpec(p, p.workspaces['acme-151']!);
    p = addWorking(p, 'acme-151', change(spec, ['data', 'tables', 'invites', 'columns', 'expires_at'], { type: 'timestamp' }));
    const pending = pendingMigrations(p, 'local:acme-151', ME);
    expect(pending.map((m) => m.title)).toEqual(['Add column expires_at to invites']);
    expect(pending[0]!.sql).toEqual(['ALTER TABLE invites ADD COLUMN expires_at timestamptz NOT NULL;']);
    expect(pending[0]!.warnings[0]).toContain('required but has no default');
  });

  test('creating twice, or without a backend, changes nothing', () => {
    const p = createLocalEnv(withInvites(project(), 'a'), 'a', NOW);
    expect(createLocalEnv(p, 'a', NOW + 5)).toBe(p);
    const bare = withInvites(project(false), 'a');
    expect(createLocalEnv(bare, 'a', NOW)).toBe(bare);
    expect(baseEnvs(bare, NOW)).toBe(bare);
    expect(envFor(bare, bare.workspaces.a!, ME)).toBeUndefined();
  });
});

describe('yearly prices', () => {
  const yearly = (p: Project) => branch(p, 'acme-142', [[['data', 'tables', 'plans', 'columns', 'price_yearly'], { type: 'integer' }]]);
  test('the migration backfills price_yearly from the monthly price', () => {
    let p = createLocalEnv(yearly(project()), 'acme-142', NOW);
    const pending = pendingMigrations(p, 'local:acme-142', ME);
    expect(pending).toHaveLength(1);
    expect(pending[0]!.sql).toEqual(['ALTER TABLE plans ADD COLUMN price_yearly integer;', 'UPDATE plans SET price_yearly = floor(price_monthly * 0.8) * 12;', 'ALTER TABLE plans ALTER COLUMN price_yearly SET NOT NULL;']);
    expect(pending[0]!.warnings).toEqual([]);
    p = applyMigrations(p, 'local:acme-142', ME, NOW);
    expect(p.envs['local:acme-142']!.rows.plans!.map((r) => [r.id, r.price_yearly])).toEqual([['starter', 0], ['pro', 276], ['team', 564]]);
  });

  test('a preview has the tables and the users but no app rows, and its log shows the 500', () => {
    let p = baseEnvs(yearly(project()), NOW);
    const name = p.workspaces['acme-142']!.branch;
    const pushed = push(p, name);
    if (!pushed.ok) throw new Error('push');
    p = { ...pushed.project, prs: { 128: { number: 128, branch: name, title: 'Annual billing toggle on pricing', body: '', author: ME, state: 'open', checks: [], reviews: [], createdAt: NOW } } };
    p = { ...p, workspaces: { ...p.workspaces, 'acme-142': { ...p.workspaces['acme-142']!, pr: 128 } } };
    p = createPreviewEnv(p, 128, NOW);
    const env = p.envs['preview:128']!;
    expect(env).toMatchObject({ kind: 'preview', name: 'pr-128', url: 'https://pr-128.acme-web.robodev.dev', writable: true, pr: 128, branch: name, commit: p.branches[name]!.remoteHead, expiresAt: NOW + 7 * DAY, workspace: 'acme-142' });
    expect(p.prs[128]!.preview).toBe('preview:128');
    // Its migrations are applied on creation.
    expect(env.schema.tables.plans!.columns.price_yearly).toEqual({ type: 'integer' });
    expect(pendingMigrations(p, env.id, ME)).toHaveLength(0);
    expect(env.rows.plans).toEqual([]);
    expect(env.rows.teams).toEqual([]);
    expect(env.rows.invoices).toEqual([]);
    expect(env.rows.users).toHaveLength(6);
    const crash = env.logs.find((l) => l.method === 'GET' && l.path === '/api/plans')!;
    expect(crash).toMatchObject({ status: 500, level: 'error', route: '/pricing', message: "Cannot read properties of undefined (reading 'price_monthly')" });
    expect(crash.stack![0]).toContain('apps/robodev-be/src/api/plans/list.ts:14:28');
    expect(env.logs.some((l) => l.path === '/api/auth/sign-in' && l.status === 200)).toBe(true);
    // The fix on the branch makes the same call answer with an empty list.
    const fixed = setAt(specAt(p, env.commit), ['api', 'GET /api/plans', 'flags', 'handlesEmpty'], true);
    expect(answerApi(fixed, env.rows, 'GET /api/plans')).toMatchObject({ status: 200, body: [] });

    expect(envFor(p, p.workspaces['acme-142']!, ME)!.id).toBe('preview:128');
    expect(envFor(createLocalEnv(p, 'acme-142', NOW), p.workspaces['acme-142']!, ME)!.id).toBe('local:acme-142');
    expect(envFor(p, p.workspaces['acme-142']!, 'u-maya')!.id).toBe('preview:128');
    expect(envFor(p, p.workspaces.main!, ME)!.id).toBe('staging');
    const tagged = linkLogsToTicket(p, env.id, 'GET /api/plans', 'ACME-169');
    expect(tagged.envs[env.id]!.logs.filter((l) => l.ticket === 'ACME-169').length).toBeGreaterThan(0);
    const gone = removeEnv(p, env.id);
    expect(gone.envs[env.id]).toBeUndefined();
    expect(gone.prs[128]!.preview).toBeUndefined();
  });
});

describe('staging and production', () => {
  test('track main, are read-only and have believable history', () => {
    const p = baseEnvs(project(), NOW);
    const { staging, production } = p.envs;
    expect(staging).toMatchObject({ kind: 'staging', url: 'https://staging.acme-web.robodev.dev', commit: '9a37cff', writable: false });
    expect(production).toMatchObject({ kind: 'production', url: 'https://acme-web.robodev.dev', commit: '9a37cff', writable: false });
    expect(staging!.rows).toEqual(FIXTURE_ROWS);
    for (const env of [staging!, production!]) {
      const calls = env.logs.filter((l) => l.status !== undefined);
      expect(calls.length).toBeGreaterThanOrEqual(15);
      expect(calls.length).toBeLessThanOrEqual(25);
      expect(calls.every((l) => l.at < NOW && l.ms! > 0 && l.route)).toBe(true);
      expect(env.deploys.length).toBeGreaterThanOrEqual(2);
      expect(env.deploys.filter((d) => d.status === 'live')).toHaveLength(1);
      expect(env.deploys.at(-1)!.status).toBe('live');
    }
    expect(staging!.logs.filter((l) => l.status! >= 400 && l.status! < 500).map((l) => l.status).sort()).toEqual([401, 402, 422]);
    expect(production!.logs.every((l) => (l.status ?? 200) < 400)).toBe(true);
    expect(baseEnvs(p, NOW + 1)).toBe(p);
  });

  test('production runs the released commit when the project has it', () => {
    let p = project();
    p = { ...p, commits: { ...p.commits, '4e1f9a2': { id: '4e1f9a2', parent: null, message: 'Empty state when no plans are available (#121)', author: me, at: NOW - 9 * DAY, changes: [] }, '9a37cff': { ...p.commits['9a37cff']!, parent: '4e1f9a2' } } };
    p = baseEnvs(p, NOW);
    expect(p.envs.production!.commit).toBe('4e1f9a2');
    expect(p.envs.staging!.commit).toBe('9a37cff');
    expect(p.envs.staging!.deploys.map((d) => d.commit)).toEqual(['4e1f9a2', '9a37cff']);
  });

  test('are migrated by a deploy, never by hand', () => {
    let p = baseEnvs(project(), NOW);
    p = commitOn(p, 'main', { id: 'b0b0b0b', message: 'Invites (#130)', author: me, at: NOW, changes: [change(specAt(p, '9a37cff'), ['data', 'tables', 'invites'], INVITES as unknown as Json)] }).project;
    expect(pendingMigrations(p, 'staging', ME).map((m) => m.title)).toEqual(['Add table invites']);
    expect(pendingMigrations(p, 'production', ME)).toEqual([]);
    expect(applyMigrations(p, 'staging', ME, NOW)).toBe(p);
    expect(setRow(p, 'staging', 'plans', 'pro', { price_monthly: 1 })).toEqual({ ok: false, error: 'Staging is read-only: its rows cannot be changed from Studio.' });
    const deployed = deployEnv(p, 'staging', 'b0b0b0b', { kind: 'ci' }, NOW + 60_000);
    const staging = deployed.envs.staging!;
    expect(staging.commit).toBe('b0b0b0b');
    expect(staging.rows.invites).toEqual([]);
    expect(staging.deploys.at(-1)).toMatchObject({ commit: 'b0b0b0b', status: 'live' });
    expect(staging.deploys.at(-2)!.status).toBe('replaced');
    expect(staging.logs.slice(-2).map((l) => l.message)).toEqual(['Deployed b0b0b0b: Invites (#130)', 'Applied 1 migration: Add table invites']);
    expect(pendingMigrations(deployed, 'staging', ME)).toEqual([]);
  });
});

describe('migrations', () => {
  const edit = (f: (tables: Record<string, TableSpec>) => void): DataSpec => {
    const next: DataSpec = JSON.parse(JSON.stringify(DATA));
    f(next.tables);
    return next;
  };
  test('drops are destructive, warn about data loss and come last', () => {
    const after = edit((t) => {
      delete t.invoices;
      delete t.teams!.columns.seats_limit;
      t.audit = { columns: { id: { type: 'uuid', pk: true }, actor: { type: 'uuid', ref: { table: 'users', column: 'id' } } } };
    });
    const steps = migrationsBetween(DATA, after);
    expect(steps.map((m) => m.title)).toEqual(['Add table audit', 'Remove column seats_limit from teams', 'Remove table invoices']);
    expect(steps.map((m) => m.destructive)).toEqual([false, true, true]);
    expect(steps[1]!.sql).toEqual(['ALTER TABLE teams DROP COLUMN seats_limit;']);
    expect(steps[1]!.warnings[0]).toContain('cannot be undone');
    expect(steps[2]!.sql).toEqual(['DROP TABLE invoices;']);
    expect(steps[2]!.warnings[0]).toContain('deletes all of its rows');
    expect(migrationsBetween(DATA, DATA)).toEqual([]);
  });
  test('risky additions and changes are called out in plain words', () => {
    const after = edit((t) => {
      t.teams!.columns.slug = { type: 'text', unique: true };
      t.teams!.columns.owner_id = { type: 'uuid', nullable: true, ref: { table: 'owners', column: 'id' } };
      t.invoices!.columns.amount = { type: 'text' };
      t.plans!.columns.name = { type: 'integer' };
      t.subscriptions!.columns.status = { type: 'text', enum: ['active', 'canceled'] };
    });
    const by = Object.fromEntries(migrationsBetween(DATA, after).map((m) => [m.title, m]));
    expect(by['Add column slug to teams']!.warnings.join(' ')).toContain('required but has no default');
    expect(by['Add column slug to teams']!.warnings.join(' ')).toContain('must be unique');
    expect(by['Add column owner_id to teams']!.warnings).toEqual(['teams.owner_id points to table owners, which does not exist.']);
    expect(by['Change column amount of invoices (type integer → text)']).toMatchObject({ destructive: false, sql: ['ALTER TABLE invoices ALTER COLUMN amount TYPE text USING amount::text;'] });
    expect(by['Change column amount of invoices (type integer → text)']!.warnings).toHaveLength(1);
    expect(by['Change column name of plans (type text → integer)']!.destructive).toBe(true);
    expect(by['Change column status of subscriptions (allowed values active, canceled)']!.warnings[0]).toContain('no longer allows past_due');
    // With the rows of a database the checks say what will happen there.
    const checks = schemaChecks(DATA, after, FIXTURE_ROWS);
    expect(checks).toContain('slug is required but has no default, and teams already has 2 rows: the migration will fail. Give it a default or allow it to be empty.');
    expect(checks.some((w) => w.includes('past_due'))).toBe(false);
    expect(schemaChecks(DATA, after).length).toBeGreaterThan(checks.length - 1);
  });
  test('a new table comes before the table and the column that point to it', () => {
    const after = edit((t) => {
      t.seats = { columns: { id: { type: 'uuid', pk: true }, org_id: { type: 'uuid', ref: { table: 'orgs', column: 'id' } } } };
      t.orgs = { columns: { id: { type: 'uuid', pk: true } } };
      t.teams!.columns.org_id = { type: 'uuid', nullable: true, ref: { table: 'orgs', column: 'id' } };
    });
    expect(migrationsBetween(DATA, after).map((m) => m.title)).toEqual(['Add table orgs', 'Add table seats', 'Add column org_id to teams']);
    expect(migrationsBetween(after, DATA).map((m) => m.title)).toEqual(['Remove column org_id from teams', 'Remove table seats', 'Remove table orgs']);
  });
});

describe('rows', () => {
  const local = () => createLocalEnv(withInvites(baseEnvs(project(), NOW), 'a'), 'a', NOW);
  const rows = (p: Project, table: string) => p.envs['local:a']!.rows[table]!;
  test('edits are checked against the schema of that database', () => {
    const p = local();
    expect(primaryKey(DATA.tables.plans!)).toBe('id');
    const ok = setRow(p, 'local:a', 'teams', 't-acme', { seats_limit: '12', name: 'Acme Inc' });
    if (!ok.ok) throw new Error(ok.error);
    expect(rows(ok.project, 'teams')[0]).toMatchObject({ id: 't-acme', seats_limit: 12, name: 'Acme Inc' });
    expect(rows(p, 'teams')[0]!.seats_limit).toBe(10);
    expect(ok.project.envs.staging).toBe(p.envs.staging);

    const no = (r: ReturnType<typeof setRow>) => (r.ok ? 'ok' : r.error);
    expect(no(setRow(p, 'local:a', 'teams', 't-acme', { colour: 'red' }))).toBe('Column colour does not exist in teams.');
    expect(no(setRow(p, 'local:a', 'teams', 't-acme', { seats_limit: 'many' }))).toBe('seats_limit must be a number.');
    expect(no(setRow(p, 'local:a', 'teams', 't-acme', { seats_limit: 2.5 }))).toBe('seats_limit must be a whole number.');
    expect(no(setRow(p, 'local:a', 'team_members', 'tm-1', { role: 'owner' }))).toBe('role must be one of admin, member.');
    expect(no(setRow(p, 'local:a', 'teams', 't-acme', { plan_id: 'enterprise' }))).toBe('plan_id points to plans "enterprise", which does not exist.');
    expect(no(setRow(p, 'local:a', 'users', 'u-ana', { email: 'urban@acme.test' }))).toBe('A row with email "urban@acme.test" already exists in users.');
    expect(no(setRow(p, 'local:a', 'teams', 't-nope', { name: 'x' }))).toBe('No row with id "t-nope" in teams.');
    expect(no(setRow(p, 'local:a', 'invites', 'i-1', { email: 'x@y.z' }))).toBe('Table invites does not exist in this database yet. Apply the pending migrations first.');
    expect(no(addRow(p, 'production', 'plans', { id: 'x' }))).toBe('Production is read-only: its rows cannot be changed from Studio.');
  });
  test('new rows get defaults and need their required columns', () => {
    let p = applyMigrations(local(), 'local:a', ME, NOW);
    const missing = addRow(p, 'local:a', 'invites', { team_id: 't-acme', role: 'member', invited_by: ME }, NOW);
    expect(missing).toEqual({ ok: false, error: 'email is required.' });
    const added = addRow(p, 'local:a', 'invites', { team_id: 't-acme', email: 'new@acme.test', role: 'member', invited_by: ME }, NOW);
    if (!added.ok) throw new Error(added.error);
    p = added.project;
    expect(rows(p, 'invites')[0]).toMatchObject({ team_id: 't-acme', email: 'new@acme.test', status: 'pending', created_at: '2026-12-04T09:00:00Z' });
    expect(typeof rows(p, 'invites')[0]!.id).toBe('string');
    expect(answerApi(workspaceSpec(p, p.workspaces.a!), p.envs['local:a']!.rows, 'GET /api/team/invites', { as: ME }).body).toHaveLength(1);
    expect(addRow(p, 'local:a', 'plans', { id: 'pro', name: 'Pro 2', price_monthly: 1, features: [], sort: 9 })).toEqual({ ok: false, error: 'A row with id "pro" already exists in plans.' });
  });
  test('deleting follows the references', () => {
    const p = applyMigrations(local(), 'local:a', ME, NOW);
    expect(deleteRow(p, 'local:a', 'plans', 'pro')).toEqual({ ok: false, error: '1 row in teams still points to this row (plan_id). Delete or change it first.' });
    const gone = deleteRow(p, 'local:a', 'teams', 't-globex');
    if (!gone.ok) throw new Error(gone.error);
    expect(rows(gone.project, 'teams').map((t) => t.id)).toEqual(['t-acme']);
    // team_members and subscriptions go with their team (cascade).
    expect(rows(gone.project, 'team_members')).toHaveLength(4);
    expect(rows(gone.project, 'subscriptions').map((s) => s.id)).toEqual(['s-acme']);
    expect(rows(p, 'team_members')).toHaveLength(6);
  });
});

describe('logs and impact', () => {
  test('a logged call keeps its status, time and stack', () => {
    let p = createLocalEnv(withInvites(project(), 'a'), 'a', NOW);
    const before = p.envs['local:a']!.logs.length;
    p = logCall(p, 'local:a', 'GET /api/team/invites', askInvites(p, 'a'), '/settings/team', NOW + 5);
    p = logCall(p, 'local:a', 'GET /api/plans', answerApi(MAIN_SPEC, p.envs['local:a']!.rows, 'GET /api/plans'), undefined, NOW + 6);
    const [crash, fine] = p.envs['local:a']!.logs.slice(before);
    expect(crash).toMatchObject({ level: 'error', method: 'GET', path: '/api/team/invites', status: 500, ms: 31, route: '/settings/team', message: 'relation "invites" does not exist', at: NOW + 5 });
    expect(crash!.stack).toHaveLength(2);
    expect(fine).toMatchObject({ level: 'info', status: 200, message: '3 rows' });
    expect(fine!.stack).toBeUndefined();
    expect(fine!.route).toBeUndefined();
    expect(new Set(p.envs['local:a']!.logs.map((l) => l.id)).size).toBe(p.envs['local:a']!.logs.length);
  });
  test('a table reaches APIs, screens and tests', () => {
    expect(tableImpact(MAIN_SPEC, 'plans')).toEqual({
      apis: ['GET /api/plans', 'POST /api/checkout'],
      routes: ['/pricing', '/checkout', '/settings/billing'],
      tests: ['upgrade-to-pro', 'pricing-three-plans', 'pricing-empty', 'checkout-declined'],
    });
    expect(tableImpact(MAIN_SPEC, 'nope')).toEqual({ apis: [], routes: [], tests: [] });
  });
});
