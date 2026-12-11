/**
 * Schemas as steps: what turns one DataSpec into another, as Postgres SQL with plain-word
 * warnings, and what those steps do to the rows of one database.
 * Pure. No Project in here: see ./index.ts for environments.
 */
import { deepEqual } from '@/model/spec';
import type { ColumnSpec, ColumnType, DataSpec, Json, Migration, Row, TableSpec, Time } from '@/model/types';

export type Rows = Record<string, Row[] | undefined>;

const PG: Record<ColumnType, string> = { uuid: 'uuid', text: 'text', integer: 'integer', numeric: 'numeric', boolean: 'boolean', timestamp: 'timestamptz', json: 'jsonb' };

/** Columns whose value is worked out from the rest of the row when they are added. */
const BACKFILLS: Record<string, { sql: string; value: (row: Row) => Json }> = {
  'plans.price_yearly': { sql: 'UPDATE plans SET price_yearly = floor(price_monthly * 0.8) * 12;', value: (row) => Math.floor(Number(row.price_monthly ?? 0) * 0.8) * 12 },
};

/** The column that identifies a row: the one marked `pk`, else `id`, else the first column. */
export function primaryKey(table: TableSpec): string {
  const names = Object.keys(table.columns);
  return names.find((n) => table.columns[n]!.pk) ?? (names.includes('id') ? 'id' : (names[0] ?? 'id'));
}

const isoOf = (at: Time): string => new Date(at).toISOString().replace(/\.\d{3}Z$/, 'Z');
const NUMBER = /^-?\d+(\.\d+)?$/;

/** The value a column's default gives a row. Simple defaults only: numbers, quoted strings, now(), true/false. Anything else is null. */
export function defaultValue(col: ColumnSpec, at: Time): Json {
  const d = col.default?.trim();
  if (!d) return null;
  if (/^(now\(\)|current_timestamp)$/i.test(d)) return isoOf(at);
  if (d === 'true') return true;
  if (d === 'false') return false;
  if (NUMBER.test(d)) return col.type === 'text' ? d : Number(d);
  const quoted = /^'(.*)'$/.exec(d) ?? /^"(.*)"$/.exec(d);
  if (quoted) return quoted[1]!;
  // A bare word on a text column is the word itself: `default: 'pending'`.
  if (col.type === 'text' && /^[\w .-]+$/.test(d)) return d;
  return null;
}

const quote = (s: string): string => `'${s.replace(/'/g, "''")}'`;
function sqlDefault(col: ColumnSpec): string | undefined {
  const d = col.default?.trim();
  if (!d) return undefined;
  if (/^'.*'$/.test(d) || NUMBER.test(d) || /\(.*\)$/.test(d) || d === 'true' || d === 'false' || /^current_/i.test(d)) return d;
  return quote(/^".*"$/.test(d) ? d.slice(1, -1) : d);
}
const refSql = (ref: NonNullable<ColumnSpec['ref']>): string => `REFERENCES ${ref.table}(${ref.column})${ref.onDelete ? ` ON DELETE ${ref.onDelete.toUpperCase()}` : ''}`;
const checkSql = (name: string, values: string[]): string => `CHECK (${name} IN (${values.map(quote).join(', ')}))`;

function columnSql(name: string, c: ColumnSpec, required = !c.nullable): string {
  let s = `${name} ${PG[c.type] ?? c.type}`;
  if (c.pk) s += ' PRIMARY KEY';
  else if (required) s += ' NOT NULL';
  if (c.unique && !c.pk) s += ' UNIQUE';
  const d = sqlDefault(c);
  if (d) s += ` DEFAULT ${d}`;
  if (c.enum?.length) s += ` ${checkSql(name, c.enum)}`;
  if (c.ref) s += ` ${refSql(c.ref)}`;
  return s;
}

/** Type changes that cannot lose anything. Every other change of type is narrowing. */
const WIDENING: Partial<Record<ColumnType, ColumnType[]>> = { integer: ['numeric', 'text'], numeric: ['text'], boolean: ['text'], uuid: ['text'], timestamp: ['text'], json: ['text'] };
const widens = (from: ColumnType, to: ColumnType): boolean => !!WIDENING[from]?.includes(to);

const plural = (n: number, one: string, many = one + 's'): string => `${n} ${n === 1 ? one : many}`;

/** A reference that points nowhere in the schema it will live in. */
function refWarning(schema: DataSpec, table: string, name: string, c: ColumnSpec): string[] {
  if (!c.ref) return [];
  const target = schema.tables[c.ref.table];
  if (!target) return [`${table}.${name} points to table ${c.ref.table}, which does not exist.`];
  if (!target.columns[c.ref.column]) return [`${table}.${name} points to ${c.ref.table}.${c.ref.column}, which does not exist.`];
  return [];
}

/** Tables in an order where a table comes after the tables it points to (among `names`). */
function byReference(schema: DataSpec, names: string[]): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  const visit = (name: string) => {
    if (seen.has(name)) return;
    seen.add(name);
    for (const c of Object.values(schema.tables[name]?.columns ?? {})) if (c.ref && c.ref.table !== name && names.includes(c.ref.table)) visit(c.ref.table);
    out.push(name);
  };
  names.forEach(visit);
  return out;
}

function changeColumn(table: string, name: string, was: ColumnSpec, now: ColumnSpec, after: DataSpec, rows: Row[] | undefined): Migration | undefined {
  const sql: string[] = [];
  const warnings: string[] = [];
  const what: string[] = [];
  let destructive = false;
  const alter = `ALTER TABLE ${table}`;
  const known = rows !== undefined;

  if (was.type !== now.type) {
    what.push(`type ${was.type} → ${now.type}`);
    sql.push(`${alter} ALTER COLUMN ${name} TYPE ${PG[now.type]} USING ${name}::${PG[now.type]};`);
    if (widens(was.type, now.type)) warnings.push(`Changing ${table}.${name} from ${was.type} to ${now.type} rewrites the table and locks it while it runs.`);
    else {
      destructive = true;
      warnings.push(`Changing ${table}.${name} from ${was.type} to ${now.type} can lose data: values that do not fit make the migration fail.`);
    }
  }
  if (!!was.nullable !== !!now.nullable && !now.pk) {
    what.push(now.nullable ? 'now optional' : 'now required');
    sql.push(`${alter} ALTER COLUMN ${name} ${now.nullable ? 'DROP' : 'SET'} NOT NULL;`);
    if (!now.nullable) {
      const empty = rows?.filter((r) => r[name] == null).length ?? 0;
      if (!known) warnings.push(`Making ${table}.${name} required fails if any row has it empty.`);
      else if (empty) warnings.push(`Making ${table}.${name} required will fail: ${plural(empty, 'row has', 'rows have')} it empty.`);
    }
  }
  if ((was.default ?? '') !== (now.default ?? '')) {
    const d = sqlDefault(now);
    what.push(d ? `default ${now.default}` : 'no default');
    sql.push(`${alter} ALTER COLUMN ${name} ${d ? `SET DEFAULT ${d}` : 'DROP DEFAULT'};`);
  }
  if (!deepEqual(was.enum ?? [], now.enum ?? [])) {
    what.push(now.enum?.length ? `allowed values ${now.enum.join(', ')}` : 'any value allowed');
    if (was.enum?.length) sql.push(`${alter} DROP CONSTRAINT ${table}_${name}_check;`);
    if (now.enum?.length) sql.push(`${alter} ADD CONSTRAINT ${table}_${name}_check ${checkSql(name, now.enum)};`);
    const gone = now.enum?.length ? (was.enum ?? []).filter((v) => !now.enum!.includes(v)) : [];
    const using = gone.length ? (rows?.filter((r) => gone.includes(String(r[name]))).length ?? 0) : 0;
    if (gone.length && !known) warnings.push(`${table}.${name} no longer allows ${gone.join(', ')}: rows that still use ${gone.length === 1 ? 'it' : 'them'} make the migration fail.`);
    else if (using) warnings.push(`${table}.${name} no longer allows ${gone.join(', ')}, but ${plural(using, 'row still uses', 'rows still use')} ${gone.length === 1 ? 'it' : 'them'}.`);
    if (!was.enum?.length && now.enum?.length && !known) warnings.push(`${table}.${name} now only allows ${now.enum.join(', ')}: rows with another value make the migration fail.`);
  }
  if (!deepEqual(was.ref ?? null, now.ref ?? null)) {
    what.push(now.ref ? `points to ${now.ref.table}.${now.ref.column}` : `no longer points to ${was.ref!.table}.${was.ref!.column}`);
    if (was.ref) sql.push(`${alter} DROP CONSTRAINT ${table}_${name}_fkey;`);
    if (now.ref) sql.push(`${alter} ADD CONSTRAINT ${table}_${name}_fkey FOREIGN KEY (${name}) ${refSql(now.ref)};`);
    warnings.push(...refWarning(after, table, name, now));
  }
  if (!!was.unique !== !!now.unique && !now.pk) {
    what.push(now.unique ? 'unique' : 'no longer unique');
    sql.push(now.unique ? `${alter} ADD CONSTRAINT ${table}_${name}_key UNIQUE (${name});` : `${alter} DROP CONSTRAINT ${table}_${name}_key;`);
    if (now.unique) {
      const values = (rows ?? []).map((r) => JSON.stringify(r[name]));
      if (!known) warnings.push(`Making ${table}.${name} unique fails if two rows share a value.`);
      else if (new Set(values).size !== values.length) warnings.push(`Making ${table}.${name} unique will fail: some rows share a value.`);
    }
  }
  if (!!was.pk !== !!now.pk) {
    what.push(now.pk ? 'primary key' : 'no longer the primary key');
    sql.push(now.pk ? `${alter} ADD PRIMARY KEY (${name});` : `${alter} DROP CONSTRAINT ${table}_pkey;`);
    warnings.push(`Changing the primary key of ${table} rewrites the table and locks it while it runs.`);
  }
  if ((was.note ?? '') !== (now.note ?? '')) {
    what.push('note');
    sql.push(`COMMENT ON COLUMN ${table}.${name} IS ${now.note ? quote(now.note) : 'NULL'};`);
  }
  if (!sql.length) return undefined;
  return { id: `change-column-${table}-${name}`, title: `Change column ${name} of ${table} (${what.join(', ')})`, sql, warnings, destructive };
}

/**
 * The steps from `before` to `after`. With `rows` (the rows of the database the steps will run on)
 * the warnings say what will happen there; without, they say what could.
 */
export function planMigrations(before: DataSpec, after: DataSpec, rows?: Rows): Migration[] {
  // Tolerates half-written schemas (a table without columns yet): planning must never throw.
  const whole = (data: DataSpec): Record<string, TableSpec> => Object.fromEntries(Object.entries(data?.tables ?? {}).map(([name, t]) => [name, { ...t, columns: t?.columns ?? {} }]));
  const was = whole(before);
  const now = whole(after);
  after = { ...after, tables: now };
  before = { ...before, tables: was };
  const creates: Migration[] = [];
  const adds: Migration[] = [];
  const changes: Migration[] = [];
  const dropColumns: Migration[] = [];
  const dropTables: Migration[] = [];

  for (const table of byReference(after, Object.keys(now).filter((t) => !was[t]))) {
    const cols = Object.entries(now[table]!.columns);
    creates.push({
      id: `add-table-${table}`,
      title: `Add table ${table}`,
      sql: [`CREATE TABLE ${table} (`, ...cols.map(([name, c], i) => `  ${columnSql(name, c)}${i < cols.length - 1 ? ',' : ''}`), ');'],
      warnings: cols.flatMap(([name, c]) => refWarning(after, table, name, c)),
      destructive: false,
    });
  }

  for (const table of Object.keys(now).filter((t) => was[t])) {
    const count = rows ? (rows[table]?.length ?? 0) : undefined;
    for (const [name, c] of Object.entries(now[table]!.columns)) {
      const old = was[table]!.columns[name];
      if (old) {
        const m = deepEqual(old, c) ? undefined : changeColumn(table, name, old, c, after, rows ? (rows[table] ?? []) : undefined);
        if (m) changes.push(m);
        continue;
      }
      const backfill = BACKFILLS[`${table}.${name}`];
      const required = !c.nullable && !c.pk;
      const warnings = refWarning(after, table, name, c);
      const sql: string[] = [];
      if (backfill) {
        sql.push(`ALTER TABLE ${table} ADD COLUMN ${columnSql(name, c, false)};`, backfill.sql);
        if (required) sql.push(`ALTER TABLE ${table} ALTER COLUMN ${name} SET NOT NULL;`);
      } else {
        sql.push(`ALTER TABLE ${table} ADD COLUMN ${columnSql(name, c)};`);
        if (required && !sqlDefault(c)) {
          if (count === undefined) warnings.push(`${name} is required but has no default: adding it fails if ${table} already has rows. Give it a default or allow it to be empty.`);
          else if (count > 0) warnings.push(`${name} is required but has no default, and ${table} already has ${plural(count, 'row')}: the migration will fail. Give it a default or allow it to be empty.`);
        }
      }
      if (c.unique && !backfill) {
        if (count === undefined) warnings.push(`${name} must be unique, but every existing row of ${table} gets the same value: this fails if the table has more than one row.`);
        else if (count > 1) warnings.push(`${name} must be unique, but all ${plural(count, 'row')} of ${table} would get the same value: the migration will fail.`);
      }
      adds.push({ id: `add-column-${table}-${name}`, title: `Add column ${name} to ${table}`, sql, warnings, destructive: false });
    }
    for (const name of Object.keys(was[table]!.columns)) {
      if (now[table]!.columns[name]) continue;
      const warnings = count === 0 ? [] : [`Removing ${table}.${name} deletes its values${count ? ` in ${plural(count, 'row')}` : ' in every row'}. This cannot be undone.`];
      dropColumns.push({ id: `remove-column-${table}-${name}`, title: `Remove column ${name} from ${table}`, sql: [`ALTER TABLE ${table} DROP COLUMN ${name};`], warnings, destructive: true });
    }
  }

  // A table that points to another one is dropped first.
  for (const table of byReference(before, Object.keys(was).filter((t) => !now[t])).reverse()) {
    const count = rows ? (rows[table]?.length ?? 0) : undefined;
    const warnings = count === 0 ? [] : [`Removing table ${table} deletes ${count ? plural(count, 'row') : 'all of its rows'}. This cannot be undone.`];
    for (const [other, t] of Object.entries(now)) for (const [name, c] of Object.entries(t.columns)) if (c.ref?.table === table) warnings.push(`${other}.${name} still points to ${table}.`);
    dropTables.push({ id: `remove-table-${table}`, title: `Remove table ${table}`, sql: [`DROP TABLE ${table};`], warnings, destructive: true });
  }

  return [...creates, ...adds, ...changes, ...dropColumns, ...dropTables];
}

function cast(value: Json, to: ColumnType): Json {
  if (value === null) return null;
  switch (to) {
    case 'text': case 'uuid': return typeof value === 'object' ? JSON.stringify(value) : String(value);
    case 'integer': case 'numeric': {
      const n = Number(value);
      return Number.isFinite(n) ? (to === 'integer' ? Math.trunc(n) : n) : null;
    }
    case 'boolean': return value === true || value === 'true' || value === 1;
    default: return value;
  }
}

/**
 * What migrating from `before` to `after` does to the rows of one database: new tables appear empty,
 * new columns get their default (or their backfill), dropped tables and columns disappear.
 */
export function migrateRows(rows: Rows, before: DataSpec, after: DataSpec, at: Time): Record<string, Row[]> {
  const out: Record<string, Row[]> = {};
  for (const [table, raw] of Object.entries(after?.tables ?? {})) {
    const spec: TableSpec = { ...raw, columns: raw?.columns ?? {} };
    const before0 = before?.tables?.[table];
    const old: TableSpec | undefined = before0 ? { ...before0, columns: before0.columns ?? {} } : undefined;
    const src = old ? (rows[table] ?? []) : [];
    if (old && rows[table] && deepEqual(old.columns, spec.columns)) {
      out[table] = rows[table]!;
      continue;
    }
    out[table] = src.map((row) => {
      const next: Row = {};
      for (const [name, c] of Object.entries(spec.columns)) {
        const was = old!.columns[name];
        if (was && name in row) next[name] = was.type === c.type ? row[name]! : cast(row[name]!, c.type);
        else next[name] = BACKFILLS[`${table}.${name}`]?.value({ ...row, ...next }) ?? defaultValue(c, at);
      }
      return next;
    });
  }
  return out;
}
