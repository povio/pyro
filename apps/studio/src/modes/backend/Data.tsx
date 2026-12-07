/**
 * Database · Data: the rows of one table in the chosen environment. The columns are the ones that
 * database really has (env.schema), which differ from the branch's while a migration is pending.
 * Rows can be changed only where the environment is writable (Local, previews).
 */
import { useEffect, useMemo, useState } from 'react';
import { ArrowDown, ArrowUp, DatabaseZap, Lock, Plus, Sprout, Table2, Trash2, X } from 'lucide-react';
import type { Json, Row } from '@/model/types';
import { migrationsBetween, pendingMigrations, primaryKey } from '@/sim/backend';
import { PREVIEW_EMPTY_TABLES, PRODUCTION_COUNTS } from '@/sim/world/base';
import * as actions from '@/store/actions';
import { Badge, Banner, Button, EmptyState, IconButton, SearchInput, Select, cn, confirm, toast } from '@/ui';
import type { BE } from './be';
import { cellText, envName, pickTable, plural, touchesTable, typedValue } from './lib';
import { MarkBadge } from './parts';

type LoadSample = (projectId: string, envId: string) => { ok: boolean; text?: string } | boolean | void;
/** The store's "Load sample data", when this build has it. */
export const loadSample = (): LoadSample | undefined => {
  const fn = (actions as unknown as Record<string, unknown>).loadSampleData;
  return typeof fn === 'function' ? (fn as LoadSample) : undefined;
};
export function runLoadSample(be: BE, envId: string, name: string): void {
  const fn = loadSample();
  if (!fn) return void toast('Loading sample data is not in this build yet.', { tone: 'warn', description: `From a terminal: robodev db seed --env ${name}` });
  const res = fn(be.here.projectId, envId);
  const ok = typeof res === 'object' && res ? res.ok : res !== false;
  toast(ok ? `Sample data loaded into ${name}.` : ((typeof res === 'object' && res?.text) || 'Sample data could not be loaded.'), { tone: ok ? 'ok' : 'warn' });
}
/** True for a preview that still has none of the app rows a preview starts without. */
export const hasNoAppRows = (env: { kind: string; rows: Record<string, Row[]> }): boolean => {
  const app = PREVIEW_EMPTY_TABLES.filter((t) => env.rows[t]);
  return env.kind === 'preview' && app.length > 0 && app.every((t) => env.rows[t]!.length === 0);
};

export function DataView({ be }: { be: BE }) {
  const { here, env } = be;
  const { ctx, route, project, projectId, me } = here;
  const branchTables = Object.keys(ctx.spec.data.tables);
  const names = useMemo(() => [...new Set([...branchTables, ...Object.keys(env.schema.tables)])], [ctx.spec.data, env.schema]); // eslint-disable-line react-hooks/exhaustive-deps
  const table = pickTable(names, route.params.table, ctx.now.data, ctx.spec.data) ?? '';
  const inDb = env.schema.tables[table];
  const rows = env.rows[table];
  const pending = useMemo(() => pendingMigrations(project, env.id, me), [project, env.id, me]);
  const lacking = useMemo(() => migrationsBetween(env.schema, ctx.spec.data), [env.schema, ctx.spec.data]);
  const lackingHere = lacking.filter((m) => touchesTable(m, table));
  const name = envName(env);

  const [filter, setFilter] = useState('');
  const [filterCol, setFilterCol] = useState('*');
  const [sort, setSort] = useState<{ col: string; dir: 1 | -1 } | null>(null);
  const [editing, setEditing] = useState<{ pk: string; col: string; text: string } | null>(null);
  const [adding, setAdding] = useState<Record<string, string> | null>(null);
  const [refusal, setRefusal] = useState<string | null>(null);
  // A different table or database: nothing of the last one carries over.
  useEffect(() => {
    setFilter('');
    setFilterCol('*');
    setSort(null);
    setEditing(null);
    setAdding(null);
    setRefusal(null);
  }, [table, env.id]);

  const columns = Object.keys(inDb?.columns ?? {});
  const pk = inDb ? primaryKey(inDb) : 'id';
  const shown = useMemo(() => {
    let list = rows ?? [];
    const q = filter.trim().toLowerCase();
    if (q) list = list.filter((r) => (filterCol === '*' ? columns : [filterCol]).some((c) => cellText(r[c]).toLowerCase().includes(q)));
    if (sort) {
      list = [...list].sort((a, b) => {
        const x = a[sort.col];
        const y = b[sort.col];
        const cmp = typeof x === 'number' && typeof y === 'number' ? x - y : cellText(x).localeCompare(cellText(y), 'en', { numeric: true });
        return cmp * sort.dir;
      });
    }
    return list;
  }, [rows, filter, filterCol, sort, table]); // eslint-disable-line react-hooks/exhaustive-deps

  const apply = () => {
    const res = actions.applyMigrations(projectId, env.id);
    toast(res.ok ? (res.applied ? `Applied ${plural(res.applied, 'migration')} to ${name}.` : `${name} is already up to date.`) : res.text, { tone: res.ok ? 'ok' : 'warn' });
  };
  const say = (res: { ok: true } | { ok: false; text: string }, done: string): boolean => {
    setRefusal(res.ok ? null : res.text);
    if (res.ok) toast(done, { tone: 'ok', duration: 1800 });
    return res.ok;
  };
  const commitCell = () => {
    if (!editing) return;
    const row = rows?.find((r) => String(r[pk]) === editing.pk);
    if (!row || cellText(row[editing.col]) === editing.text) return setEditing(null);
    const typed = typedValue(editing.text, inDb?.columns[editing.col]);
    if ('error' in typed) return setRefusal(typed.error);
    if (say(actions.setRow(projectId, env.id, table, row[pk] as Json, { [editing.col]: typed.value }), `Saved ${editing.col} in ${name}.`)) setEditing(null);
  };
  const addRow = () => {
    if (!adding) return;
    const row: Row = {};
    for (const [c, text] of Object.entries(adding)) {
      if (text === '') continue;
      const typed = typedValue(text, inDb?.columns[c]);
      if ('error' in typed) return setRefusal(`${c}: ${typed.error}`);
      row[c] = typed.value;
    }
    if (say(actions.addRow(projectId, env.id, table, row), `Row added to ${table} in ${name}.`)) setAdding(null);
  };
  const deleteRow = async (row: Row) => {
    const followers = Object.entries(env.schema.tables).flatMap(([t, s]) => Object.entries(s.columns).filter(([, c]) => c.ref?.table === table && c.ref.onDelete === 'cascade').map(() => t));
    const ok = await confirm({
      title: `Delete this row from ${table}?`,
      body: <>The row <span className="font-mono text-xs text-ink">{cellText(row[pk])}</span> is deleted from {name} only.{followers.length ? ` Rows in ${[...new Set(followers)].join(', ')} that point to it are deleted with it.` : ''}</>,
      confirmLabel: 'Delete row',
      tone: 'danger',
    });
    if (ok) say(actions.deleteRow(projectId, env.id, table, row[pk] as Json), `Row deleted from ${table} in ${name}.`);
  };

  const total = env.kind === 'production' ? PRODUCTION_COUNTS[table] : undefined;
  const count = (t: string): string => {
    const r = env.rows[t];
    if (!r) return 'not here';
    const all = env.kind === 'production' ? PRODUCTION_COUNTS[t] : undefined;
    return (all ?? r.length).toLocaleString('en-US');
  };

  return (
    <div className="flex min-h-0 flex-1">
      <aside aria-label="Tables" className="flex w-[228px] shrink-0 flex-col border-r border-line bg-panel">
        <div className="flex h-9 shrink-0 items-center gap-2 border-b border-line px-3">
          <span className="text-xs font-semibold text-ink">Tables</span>
          <span className="min-w-0 truncate text-xs text-muted">rows in {name}</span>
        </div>
        <div className="min-h-0 flex-1 overflow-auto p-1.5 scroll-thin">
          {names.map((t) => {
            const on = t === table;
            const here_ = !!env.rows[t];
            const gone = !ctx.spec.data.tables[t];
            return (
              <button key={t} type="button" aria-current={on ? 'true' : undefined} onClick={() => be.nav('database', { view: 'data', table: t })} className={cn('flex h-7 w-full items-center gap-2 rounded-sm px-2 text-left focus-ring-inset', on ? 'bg-blue-soft' : 'hover:bg-hover')}>
                <Table2 className={cn('size-3.5 shrink-0', on ? 'text-blue-ink' : 'text-muted')} aria-hidden />
                <span className={cn('min-w-0 flex-1 truncate font-mono text-xs', here_ ? 'text-ink' : 'text-muted')}>{t}</span>
                <span className={cn('shrink-0 text-2xs tnum', here_ ? 'text-muted' : 'text-warn-ink')} title={gone ? 'This branch removes this table; this database still has it' : undefined}>{count(t)}</span>
              </button>
            );
          })}
        </div>
        <div className="border-t border-line p-2 text-2xs text-muted">
          {env.kind === 'production' ? 'Production shows a few sample rows. The numbers are its real totals.' : env.writable ? `Changes here touch ${name} only.` : `${name} is read-only from Studio.`}
        </div>
      </aside>

      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <div className="flex flex-col gap-2 px-4 pt-3 empty:hidden">
          {hasNoAppRows(env) && (
            <Banner tone="warn" title="This preview has no app rows yet." action={<Button size="sm" variant="primary" icon={Sprout} onClick={() => runLoadSample(be, env.id, name)}>Load sample data</Button>}>
              A preview copies the tables and the sign-in users from staging, not the app rows. Screens that expect plans or teams fail until it has some.
            </Banner>
          )}
          {inDb && lackingHere.length > 0 && (
            <Banner tone="warn" title={`${name} does not have this branch's latest ${table} yet.`} action={env.writable && pending.length > 0 ? <Button size="sm" variant="primary" icon={DatabaseZap} onClick={apply}>Apply the migration</Button> : undefined}>
              Not applied here: {lackingHere.map((m) => m.title).join(' · ')}. {env.writable ? (pending.length ? '' : 'The preview follows what is saved on the branch: save to bring it there.') : 'It gets here when this branch is merged and deployed.'}
            </Banner>
          )}
          {refusal && <Banner tone="bad" title="Not saved." onDismiss={() => setRefusal(null)}>{refusal}</Banner>}
        </div>

        {!inDb || !rows ? (
          <div className="grid min-h-0 flex-1 place-items-center">
            <EmptyState
              icon={Table2}
              title="This table is not in this database yet."
              text={env.writable && pending.length ? `${table} is in this branch's schema, but ${name} has not had the migration. Apply the migration to create it there.` : env.writable ? `${table} is in this branch's schema as you have it now. ${name} follows what is saved on the branch: save to bring it there.` : `${table} is in this branch's schema. ${name} gets it when the branch is merged and deployed.`}
              action={env.writable && pending.length ? <Button variant="primary" icon={DatabaseZap} onClick={apply}>Apply the migration</Button> : <Button onClick={() => be.nav('database', { view: 'migrations' })}>See the migrations</Button>}
            />
          </div>
        ) : (
          <>
            <div className="flex h-11 shrink-0 items-center gap-2 px-4">
              <h2 className="font-mono text-sm font-semibold text-ink">{table}</h2>
              {!ctx.now.data.tables[table] && ctx.spec.data.tables[table] && <MarkBadge mark="new" />}
              <span className="min-w-0 truncate text-xs text-muted" aria-live="polite">
                {total != null ? `showing ${shown.length.toLocaleString('en-US')} of ${total.toLocaleString('en-US')} rows` : shown.length === rows.length ? plural(rows.length, 'row') : `${shown.length} of ${plural(rows.length, 'row')}`} in {name}
              </span>
              <span className="flex-1" />
              <Select aria-label="Filter column" size="sm" value={filterCol} onChange={setFilterCol} className="w-[130px]" options={[{ value: '*', label: 'Any column' }, ...columns.map((c) => ({ value: c, label: c }))]} />
              <SearchInput size="sm" value={filter} onValueChange={setFilter} placeholder="Filter rows" className="w-[170px]" />
              {env.writable ? <Button size="sm" icon={Plus} disabled={!!adding} onClick={() => { setRefusal(null); setAdding({}); }}>Add row</Button> : <Badge icon={Lock} title={`Rows of ${name} cannot be changed from Studio`}>read-only: rows cannot be changed here</Badge>}
            </div>
            <div className="mx-4 mb-4 min-h-0 flex-1 overflow-auto rounded-md border border-line bg-panel scroll-thin">
              <table aria-label={`Rows of ${table} in ${name}`} className="w-full border-separate border-spacing-0 text-sm">
                <thead>
                  <tr>
                    {columns.map((c) => (
                      <th key={c} scope="col" aria-sort={sort?.col === c ? (sort.dir === 1 ? 'ascending' : 'descending') : undefined} className="sticky top-0 z-[1] h-7 whitespace-nowrap border-b border-line bg-panel-2 px-0 text-left text-xs font-medium text-muted">
                        <button type="button" onClick={() => setSort(sort?.col === c ? (sort.dir === 1 ? { col: c, dir: -1 } : null) : { col: c, dir: 1 })} className="flex h-7 w-full items-center gap-1 px-2.5 font-mono text-2xs hover:text-ink" title={`Sort by ${c}`}>
                          <span>{c}</span>
                          <span className="font-sans text-[10px] text-faint">{inDb.columns[c]!.type}</span>
                          {sort?.col === c && (sort.dir === 1 ? <ArrowUp className="size-3" aria-hidden /> : <ArrowDown className="size-3" aria-hidden />)}
                        </button>
                      </th>
                    ))}
                    {env.writable && <th scope="col" className="sticky top-0 z-[1] h-7 w-[88px] border-b border-line bg-panel-2" />}
                  </tr>
                </thead>
                <tbody>
                  {adding && (
                    <tr className="bg-blue-soft">
                      {columns.map((c, i) => {
                        const col = inDb.columns[c]!;
                        const hint = col.enum?.length ? col.enum.join(' | ') : col.default ? `default ${col.default}` : col.pk && col.type === 'uuid' ? 'made for you' : col.nullable ? 'optional' : col.type;
                        return (
                          <td key={c} className="h-8 border-b border-line px-1">
                            <input aria-label={`New row: ${c}`} autoFocus={i === 0} value={adding[c] ?? ''} placeholder={hint} spellCheck={false} autoComplete="off" onChange={(e) => setAdding({ ...adding, [c]: e.target.value })} onKeyDown={(e) => { if (e.key === 'Enter') addRow(); if (e.key === 'Escape') setAdding(null); }} className="h-6 w-full min-w-[84px] rounded-xs border border-line bg-field px-1.5 font-mono text-xs text-ink outline-none placeholder:text-faint focus:border-blue" />
                          </td>
                        );
                      })}
                      <td className="h-8 whitespace-nowrap border-b border-line px-1.5 text-right">
                        <span className="inline-flex items-center gap-0.5">
                          <Button size="sm" variant="primary" onClick={addRow}>Add</Button>
                          <IconButton label="Cancel the new row" icon={X} size="sm" tooltip={false} onClick={() => { setAdding(null); setRefusal(null); }} />
                        </span>
                      </td>
                    </tr>
                  )}
                  {shown.map((row) => {
                    const id = String(row[pk]);
                    return (
                      <tr key={id} className="group hover:bg-hover">
                        {columns.map((c) => {
                          const value = row[c];
                          const isEditing = editing?.pk === id && editing.col === c;
                          const canEdit = env.writable && c !== pk;
                          return (
                            <td key={c} className={cn('h-7 max-w-[260px] border-b border-line p-0 font-mono text-xs', c === pk ? 'text-muted' : 'text-ink')}>
                              {isEditing ? (
                                <input aria-label={`${c} of ${id}`} autoFocus value={editing.text} spellCheck={false} autoComplete="off" onChange={(e) => setEditing({ ...editing, text: e.target.value })} onBlur={commitCell} onKeyDown={(e) => { if (e.key === 'Enter') commitCell(); if (e.key === 'Escape') { setEditing(null); setRefusal(null); } }} className="h-7 w-full min-w-[84px] border border-blue bg-field px-2 font-mono text-xs text-ink outline-none" />
                              ) : canEdit ? (
                                <button type="button" aria-label={`Edit ${c} of ${id}`} title={cellText(value) || 'empty'} onClick={() => { setRefusal(null); setEditing({ pk: id, col: c, text: cellText(value) }); }} className="block h-7 w-full truncate px-2.5 text-left hover:bg-press">
                                  {value == null ? <span className="text-faint">empty</span> : cellText(value)}
                                </button>
                              ) : (
                                <span className="block truncate px-2.5" title={cellText(value)}>{value == null ? <span className="text-faint">empty</span> : cellText(value)}</span>
                              )}
                            </td>
                          );
                        })}
                        {env.writable && (
                          <td className="h-7 border-b border-line px-1.5 text-right">
                            <IconButton label={`Delete row ${id}`} icon={Trash2} size="sm" tooltip={false} onClick={() => deleteRow(row)} className="opacity-60 group-hover:opacity-100" />
                          </td>
                        )}
                      </tr>
                    );
                  })}
                  {shown.length === 0 && !adding && (
                    <tr>
                      <td colSpan={columns.length + (env.writable ? 1 : 0)} className="px-3 py-8 text-center text-sm text-muted">
                        {rows.length ? 'No row matches the filter.' : `${table} has no rows in ${name}.`}
                      </td>
                    </tr>
                  )}
                </tbody>
              </table>
            </div>
          </>
        )}
      </div>
    </div>
  );
}
