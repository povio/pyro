/**
 * Database · Schema: the tables of this branch (robodev/database.ts), marked against base at the
 * fork point, and editable. Every edit is a change on the branch through useEdit(); right after it
 * the view says what it means: the migration, its warnings, and what the table reaches.
 */
import { useMemo, useState } from 'react';
import { ArrowRight, KeyRound, Pencil, Plus, Rows3, Table2, Trash2, Undo2 } from 'lucide-react';
import { setAt } from '@/model/spec';
import type { ColumnSpec, ColumnType, Context, DataSpec, Environment, Json, Migration } from '@/model/types';
import { migrationsBetween, primaryKey, schemaChecks, tableImpact } from '@/sim/backend';
import { fileText } from '@/sim/files';
import { DB_FILE, PRODUCTION_COUNTS } from '@/sim/world/base';
import { shell, useEdit } from '@/shell/api';
import { A } from '@/shell/router';
import { Badge, Banner, Button, CodeBlock, Dialog, EmptyState, Field, IconButton, Input, Select, Switch, cn, confirm, toast } from '@/ui';
import type { BE } from './be';
import { COLUMN_TYPES, appliedIn, branchMigrations, columnChange, envName, neighbours, pickTable, plural, schemaDiff, short, touchesTable } from './lib';
import type { ColumnDiff, TableDiff } from './lib';
import { Block, Disclosure, MarkBadge, Method, MigrationBody, Mono } from './parts';

const NAME = /^[a-z][a-z0-9_]*$/;
/** What Studio will do when the workspace cannot be edited, said before the edit is made. */
function editNote(ctx: Context): string | undefined {
  const e = ctx.editable;
  if (e.ok) return undefined;
  switch (e.offer) {
    case 'start-branch': return `${ctx.project.baseBranch} is read-only. Studio will ask to start a branch and carry this change over.`;
    case 'start-work': return 'Work on this ticket has not started. Studio will ask to start it and carry this change over.';
    case 'open-locally': return 'You see this branch as GitHub has it. Studio will ask to open it locally first.';
    case 'resume': return 'This workspace is parked. Studio will ask to resume it first.';
    default: return 'This work is finished. It cannot be changed here.';
  }
}

export function SchemaView({ be }: { be: BE }) {
  const { here, local } = be;
  const { ctx, route, project, me } = here;
  const edit = useEdit();
  const ws = ctx.workspace;
  const tables = useMemo(() => schemaDiff(ctx.now.data, ctx.spec.data), [ctx.now.data, ctx.spec.data]);
  const selectedName = pickTable(tables.map((t) => t.name), route.params.table, ctx.now.data, ctx.spec.data);
  const selected = tables.find((t) => t.name === selectedName);
  const branchMigs = useMemo(() => branchMigrations(project, ctx, me), [project, ctx, me]);
  const lackingLocal = useMemo(() => (local ? migrationsBetween(local.schema, ctx.spec.data) : []), [local, ctx.spec.data]);
  const unsaved = ws.working.filter((c) => c.path[0] === 'data');
  const [dialog, setDialog] = useState<{ kind: 'column'; table: string; column?: string } | { kind: 'table' } | null>(null);
  const pick = (table: string) => be.nav('database', { view: 'schema', table });
  const forkPoint = project.branches[ws.branch]?.forkPoint;

  const removeColumn = async (t: TableDiff, c: ColumnDiff) => {
    const next = setAt(ctx.spec.data, ['tables', t.name, 'columns', c.name], undefined);
    const steps = migrationsBetween(ctx.spec.data, next);
    // What could happen in any database, not only in Local: staging and production have rows Local does not.
    const warnings = schemaChecks(ctx.spec.data, next);
    const ok = await confirm({
      title: `Remove ${t.name}.${c.name}?`,
      tone: 'danger',
      confirmLabel: 'Remove column',
      body: (
        <div className="flex flex-col gap-2">
          <p>This is a change on <Mono className="text-ink">{ws.branch}</Mono>. Nothing happens to any database until the migration is applied there.</p>
          {warnings.map((w) => <p key={w} className="text-bad-ink">{w}</p>)}
          {steps.length > 0 && <CodeBlock code={steps.flatMap((m) => m.sql).join('\n')} copy={false} />}
          {editNote(ctx) && <p>{editNote(ctx)}</p>}
        </div>
      ),
    });
    if (ok && (await edit({ path: ['data', 'tables', t.name, 'columns', c.name], value: undefined }, { label: `Remove ${c.name} from ${t.name}` }))) toast(`Removed ${t.name}.${c.name} on this branch. Unsaved.`, { tone: 'ok' });
  };
  const putBack = async (t: TableDiff, c: ColumnDiff) => {
    if (await edit({ path: ['data', 'tables', t.name, 'columns', c.name], value: c.col as unknown as Json }, { label: `Keep ${c.name} in ${t.name}` })) toast(`${t.name}.${c.name} is back.`, { tone: 'ok' });
  };

  /** Removing a table is the one edit that loses data everywhere it is applied: say what goes with it before anything changes. */
  const removeTable = async (t: TableDiff) => {
    const next = setAt(ctx.spec.data, ['tables', t.name], undefined);
    const steps = migrationsBetween(ctx.spec.data, next);
    const warnings = schemaChecks(ctx.spec.data, next);
    const impact = tableImpact(ctx.spec, t.name);
    const isNew = t.mark === 'new';
    const holds = be.envs.filter((e) => e.rows[t.name]).map((e) => ({ name: envName(e), rows: e.kind === 'production' ? (PRODUCTION_COUNTS[t.name] ?? e.rows[t.name]!.length) : e.rows[t.name]!.length }));
    const line = 'flex items-baseline gap-2';
    const label = 'w-[72px] shrink-0 text-xs text-muted';
    const ok = await confirm({
      title: `Remove the table ${t.name}?`,
      tone: 'danger',
      confirmLabel: 'Remove table',
      body: (
        <div className="flex flex-col gap-2.5">
          <p>
            This is a change on <Mono className="text-ink">{ws.branch}</Mono>. {isNew ? `${t.name} is new on this branch, so its "Add table" migration goes away with it.` : 'It becomes a destructive migration: where it is applied, the table and every row in it are deleted, and that cannot be undone.'}
          </p>
          {warnings.length > 0 && (
            <div className="flex flex-col gap-1 rounded-sm border border-bad-line bg-bad-soft px-2 py-1.5 text-xs text-bad-ink">
              {warnings.map((w) => <span key={w}>{w}</span>)}
            </div>
          )}
          <div className="flex flex-col gap-1 text-sm">
            <span className="text-xs font-semibold text-ink">What goes with it</span>
            <div className={line}><span className={label}>Rows</span><span className="min-w-0 flex-1">{holds.length ? holds.map((h) => `${plural(h.rows, 'row')} in ${h.name}`).join(' · ') : 'No database has this table yet.'}</span></div>
            <div className={line}><span className={label}>APIs</span><span className="min-w-0 flex-1">{impact.apis.length ? <>{impact.apis.map((id) => <Mono key={id} className="mr-2 inline-block text-ink">{id}</Mono>)}<span className="text-muted">{impact.apis.length === 1 ? 'reads or writes it and will fail.' : 'read or write it and will fail.'}</span></> : <span className="text-muted">No endpoint uses it.</span>}</span></div>
            <div className={line}><span className={label}>Screens</span><span className="min-w-0 flex-1">{impact.routes.length ? impact.routes.map((r) => ctx.spec.routes[r]?.title ?? r).join(', ') : <span className="text-muted">none</span>}</span></div>
            <div className={line}><span className={label}>Tests</span><span className="min-w-0 flex-1">{impact.tests.length ? impact.tests.map((id) => ctx.spec.tests[id]?.title ?? id).join(', ') : <span className="text-muted">none</span>}</span></div>
          </div>
          {steps.length > 0 && <CodeBlock code={steps.flatMap((m) => m.sql).join('\n')} copy={false} />}
          <p className="text-xs text-muted">Nothing happens to any database until the migration is applied there. {editNote(ctx) ?? 'It stays unsaved until you save, and you can put the table back.'}</p>
        </div>
      ),
    });
    if (!ok) return;
    if (await edit({ path: ['data', 'tables', t.name], value: undefined }, { label: `Remove table ${t.name}` })) toast(`Removed the table ${t.name} on this branch. Unsaved.`, { tone: 'ok' });
  };
  const putTableBack = async (t: TableDiff) => {
    if (await edit({ path: ['data', 'tables', t.name], value: t.table as unknown as Json }, { label: `Keep table ${t.name}` })) toast(`${t.name} is back.`, { tone: 'ok' });
  };

  if (!selected) {
    return (
      <div className="grid min-h-0 flex-1 place-items-center">
        <EmptyState icon={Table2} title="No tables yet" text={`${DB_FILE} on this branch defines no tables.`} action={<Button variant="primary" icon={Plus} onClick={() => setDialog({ kind: 'table' })}>Add table</Button>} />
        {dialog?.kind === 'table' && <TableDialog be={be} onClose={() => setDialog(null)} onDone={pick} />}
      </div>
    );
  }
  const mine = branchMigs.filter((m) => touchesTable(m, selected.name));
  const localChecks = local && lackingLocal.length ? schemaChecks(local.schema, ctx.spec.data, local.rows) : [];

  return (
    <div className="flex min-h-0 flex-1">
      <aside aria-label="Tables" className="flex w-[228px] shrink-0 flex-col border-r border-line bg-panel">
        <div className="flex h-9 shrink-0 items-center gap-2 border-b border-line pl-3 pr-1.5">
          <span className="text-xs font-semibold text-ink">Tables</span>
          <span className="text-xs text-muted">{tables.filter((t) => t.mark !== 'removed').length}</span>
          <span className="flex-1" />
          <IconButton label="Add table" icon={Plus} size="sm" onClick={() => setDialog({ kind: 'table' })} />
        </div>
        <div className="min-h-0 flex-1 overflow-auto p-1.5 scroll-thin">
          {tables.map((t) => (
            <button key={t.name} type="button" aria-current={t.name === selected.name ? 'true' : undefined} onClick={() => pick(t.name)} className={cn('flex h-7 w-full items-center gap-2 rounded-sm px-2 text-left focus-ring-inset', t.name === selected.name ? 'bg-blue-soft' : 'hover:bg-hover')}>
              <Table2 className={cn('size-3.5 shrink-0', t.name === selected.name ? 'text-blue-ink' : 'text-muted')} aria-hidden />
              <span className={cn('min-w-0 flex-1 truncate font-mono text-xs text-ink', t.mark === 'removed' && 'text-muted line-through')}>{t.name}</span>
              {t.mark ? <MarkBadge mark={t.mark} /> : <span className="text-2xs text-faint tnum">{t.columns.length}</span>}
            </button>
          ))}
        </div>
        <div className="border-t border-line p-2 text-2xs text-muted">
          {ws.kind === 'base' ? `The schema of ${project.baseBranch}: what staging runs.` : `Marks compare this branch with ${project.baseBranch} at ${short(forkPoint)}.`}
        </div>
      </aside>

      <div className="min-h-0 min-w-0 flex-1 overflow-auto scroll-thin">
        <div className="flex max-w-[1040px] flex-col gap-3 p-4">
          {unsaved.length > 0 && (
            <Banner
              tone="info"
              title={`${plural(unsaved.length, 'unsaved schema change')} on ${ws.branch}.`}
              action={<><Button size="sm" onClick={() => be.nav('database', { view: 'migrations' })}>See the migration</Button><Button size="sm" variant="primary" onClick={() => shell.save(here)}>Save</Button></>}
            >
              {unsaved.map((c) => c.title).join(' · ')}. It is only in this workspace until you save.
            </Banner>
          )}

          <div className="flex items-center gap-2">
            <Table2 className="size-4 shrink-0 text-muted" aria-hidden />
            <h2 className={cn('font-mono text-base font-semibold text-ink', selected.mark === 'removed' && 'line-through')}>{selected.name}</h2>
            <MarkBadge mark={selected.mark} />
            <span className="min-w-0 truncate text-xs text-muted">
              {plural(selected.columns.filter((c) => c.mark !== 'removed').length, 'column')}
              {selected.mark === 'new' ? ` · added on this branch, ${project.baseBranch} does not have it` : selected.mark === 'removed' ? ' · removed on this branch' : ''}
            </span>
            <span className="flex-1" />
            <Button size="sm" icon={Rows3} onClick={() => be.nav('database', { view: 'data', table: selected.name })}>Browse data</Button>
            {selected.mark !== 'removed' && <Button size="sm" icon={Plus} onClick={() => setDialog({ kind: 'column', table: selected.name })}>Add column</Button>}
            {selected.mark === 'removed' ? (
              <Button size="sm" icon={Undo2} onClick={() => putTableBack(selected)}>Put the table back</Button>
            ) : (
              <Button size="sm" variant="ghost" icon={Trash2} aria-label={`Remove the table ${selected.name}`} className="text-bad-ink" onClick={() => removeTable(selected)}>Remove table</Button>
            )}
          </div>

          <Block flush>
            <table aria-label={`Columns of ${selected.name}`} className="w-full border-separate border-spacing-0 text-sm">
              <thead>
                <tr>
                  {['Column', 'Type', 'Required', 'Default', 'Unique', 'References', ''].map((h, i) => (
                    <th key={i} scope="col" className={cn('h-7 whitespace-nowrap border-b border-line bg-panel-2 px-2.5 text-left text-xs font-medium text-muted', i === 0 && 'rounded-tl-md', i === 6 && 'w-[68px] rounded-tr-md')}>{h}</th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {selected.columns.map((c, i) => {
                  const gone = c.mark === 'removed';
                  const last = i === selected.columns.length - 1;
                  const cell = cn('h-8 px-2.5', !last && 'border-b border-line', gone && 'text-faint');
                  return (
                    <tr key={c.name} className={cn(c.mark === 'new' && 'bg-ok-soft/50', c.mark === 'changed' && 'bg-blue-soft/50')}>
                      <td className={cell}>
                        <span className="flex items-center gap-1.5">
                          <span className={cn('font-mono text-xs font-medium', gone ? 'line-through' : 'text-ink')}>{c.name}</span>
                          {c.col.pk && <Badge tone="warn" icon={KeyRound} title="Primary key">key</Badge>}
                          <MarkBadge mark={c.mark} />
                          {c.was && <span className="truncate text-2xs text-blue-ink">{columnChange(c.was, c.col)}</span>}
                        </span>
                      </td>
                      <td className={cn(cell, 'font-mono text-xs')}>{c.col.type}{c.col.enum?.length ? <span className="text-muted"> {c.col.enum.join(' | ')}</span> : null}</td>
                      <td className={cn(cell, 'text-xs')}>{c.col.pk || !c.col.nullable ? <span className={gone ? undefined : 'text-ink'}>required</span> : <Badge>optional</Badge>}</td>
                      <td className={cn(cell, 'font-mono text-xs')}>{c.col.default ?? <span className="text-faint">none</span>}</td>
                      <td className={cn(cell, 'text-xs')}>{c.col.unique || c.col.pk ? <Badge tone="violet">unique</Badge> : <span className="text-faint">no</span>}</td>
                      <td className={cn(cell, 'text-xs')}>
                        {c.col.ref ? (
                          <button type="button" onClick={() => pick(c.col.ref!.table)} className="inline-flex items-center gap-1 rounded-xs font-mono text-xs text-blue-ink hover:underline">
                            <ArrowRight className="size-3" aria-hidden />{c.col.ref.table}.{c.col.ref.column}
                            {c.col.ref.onDelete && <span className="font-sans text-2xs text-muted">on delete {c.col.ref.onDelete}</span>}
                          </button>
                        ) : <span className="text-faint">none</span>}
                      </td>
                      <td className={cn(cell, 'text-right')}>
                        {selected.mark === 'removed' ? null : gone ? (
                          <IconButton label={`Put ${c.name} back`} icon={Undo2} size="sm" onClick={() => putBack(selected, c)} />
                        ) : (
                          <span className="inline-flex items-center">
                            <IconButton label={`Change ${c.name}`} icon={Pencil} size="sm" onClick={() => setDialog({ kind: 'column', table: selected.name, column: c.name })} />
                            <IconButton label={`Remove ${c.name}`} icon={Trash2} size="sm" disabled={!!c.col.pk} onClick={() => removeColumn(selected, c)} />
                          </span>
                        )}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </Block>

          <div className="grid grid-cols-2 gap-3">
            <Block title="Relations" meta="this table and its neighbours">
              <Relations data={ctx.spec.data} table={selected.name} tables={tables} onPick={pick} />
            </Block>
            <Block title="What this table reaches" meta="on this branch">
              <Impact be={be} table={selected.name} />
            </Block>
          </div>

          <Block
            title="What this branch changes here"
            meta={mine.length ? `${plural(mine.length, 'migration')} for ${selected.name}` : undefined}
            actions={branchMigs.length > 0 ? <Button size="sm" variant="ghost" onClick={() => be.nav('database', { view: 'migrations' })}>All {plural(branchMigs.length, 'migration')} of this branch</Button> : undefined}
          >
            {mine.length === 0 ? (
              <p className="text-sm text-muted">{ws.kind === 'base' ? `This is ${project.baseBranch}. A change to the schema starts a branch, and its migration shows here.` : `This branch does not change ${selected.name}. Add, change or remove a column and the migration it creates shows here.`}</p>
            ) : (
              <div className="flex flex-col gap-3">
                {mine.map((m, i) => <MigrationCard key={`${i}:${m.id}`} m={m} local={local} lacking={lackingLocal} steps={branchMigs} />)}
                {localChecks.length > 0 && (
                  <div className="flex flex-col gap-1 text-xs">
                    <span className="font-medium text-ink">When applied to Local, with the rows that are there now</span>
                    {localChecks.map((w) => <span key={w} className="text-warn-ink">{w}</span>)}
                  </div>
                )}
              </div>
            )}
          </Block>

          <Disclosure title={`View ${DB_FILE}`} meta="as this branch has it">
            <CodeBlock title={DB_FILE} code={fileText(ctx.spec, DB_FILE).join('\n')} lineNumbers maxHeight={380} />
          </Disclosure>
        </div>
      </div>

      {dialog?.kind === 'column' && <ColumnDialog be={be} table={dialog.table} column={dialog.column} onClose={() => setDialog(null)} />}
      {dialog?.kind === 'table' && <TableDialog be={be} onClose={() => setDialog(null)} onDone={pick} />}
    </div>
  );
}

function MigrationCard({ m, local, lacking, steps }: { m: Migration; local?: Environment; lacking: Migration[]; steps: Migration[] }) {
  const state = local ? appliedIn(m, lacking, steps) : undefined;
  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-center gap-2">
        <span className="text-sm font-medium text-ink">{m.title}</span>
        {m.destructive && <Badge tone="bad">loses data</Badge>}
        <span className="flex-1" />
        {state && <Badge tone={state === 'applied' ? 'ok' : 'warn'} dot>{state === 'applied' ? 'Applied on Local' : state === 'partly' ? 'Partly applied on Local' : 'Not applied on Local'}</Badge>}
      </div>
      <MigrationBody m={m} />
    </div>
  );
}

/** A small picture: the tables that point here, this table, the tables it points to. */
function Relations({ data, table, tables, onPick }: { data: DataSpec; table: string; tables: TableDiff[]; onPick: (t: string) => void }) {
  const n = useMemo(() => (data.tables[table] ? neighbours(data, table) : { in: [], out: [] }), [data, table]);
  if (!n.in.length && !n.out.length) return <p className="text-sm text-muted">No other table points to {table}, and it points to none.</p>;
  // Every box is H tall and rows are ROW apart, so a line's ends are known without measuring anything.
  const H = 38;
  const ROW = 44;
  const GAP = 40;
  const height = Math.max(n.in.length, n.out.length, 1) * ROW - (ROW - H);
  const mid = height / 2;
  const y = (i: number, count: number) => (height - (count * ROW - (ROW - H))) / 2 + i * ROW + H / 2;
  const curve = (from: number, to: number) => `M 0 ${from} C ${GAP / 2} ${from}, ${GAP / 2} ${to}, ${GAP} ${to}`;
  const box = 'flex w-full min-w-0 flex-col justify-center rounded-sm border px-2 text-left';
  const side = (list: { table: string; column: string }[], points: 'in' | 'out') => (
    <div className="flex min-w-0 max-w-[190px] flex-1 basis-0 flex-col justify-center" style={{ gap: ROW - H }}>
      {list.map((r) => (
        <button key={`${r.table}.${r.column}`} type="button" onClick={() => onPick(r.table)} style={{ height: H }} title={points === 'in' ? `${r.table}.${r.column} points to ${table}` : `${table}.${r.column} points to ${r.table}`} className={cn(box, 'border-line bg-panel-2 hover:border-line-strong')}>
          <span className="flex items-center gap-1.5">
            <span className="min-w-0 truncate font-mono text-2xs font-medium text-ink">{r.table}</span>
            {tables.find((d) => d.name === r.table)?.mark === 'new' && <span className="size-1.5 shrink-0 rounded-full bg-ok" role="img" aria-label="new on this branch" />}
          </span>
          <span className="truncate font-mono text-[10px] leading-[13px] text-muted">{points === 'in' ? r.column : `from ${r.column}`}</span>
        </button>
      ))}
    </div>
  );
  const lines = (list: unknown[], points: 'in' | 'out') => (
    <svg width={GAP} height={height} className="shrink-0" aria-hidden>
      {list.map((_, i) => <path key={i} d={points === 'in' ? curve(y(i, list.length), mid) : curve(mid, y(i, list.length))} fill="none" className="stroke-line-strong" strokeWidth={1.25} />)}
    </svg>
  );
  return (
    <div>
      <div className="flex items-stretch" style={{ height }}>
        {n.in.length > 0 && <>{side(n.in, 'in')}{lines(n.in, 'in')}</>}
        <div className="flex min-w-0 max-w-[190px] flex-1 basis-0 items-center">
          <div style={{ height: H }} className={cn(box, 'border-blue bg-blue-soft')}>
            <span className="truncate font-mono text-2xs font-semibold text-ink">{table}</span>
            <span className="truncate text-[10px] leading-[13px] text-muted">this table</span>
          </div>
        </div>
        {n.out.length > 0 && <>{lines(n.out, 'out')}{side(n.out, 'out')}</>}
      </div>
      <p className="mt-2.5 text-2xs text-muted">
        {n.in.length > 0 && <>Left: tables that point to {table}, with the column that does. </>}
        {n.out.length > 0 && <>Right: tables {table} points to, with its column that does.</>}
      </p>
    </div>
  );
}

/** What a table reaches: APIs, the screens that call them, the tests that visit those screens. */
function Impact({ be, table }: { be: BE; table: string }) {
  const { ctx } = be.here;
  const impact = useMemo(() => tableImpact(ctx.spec, table), [ctx.spec, table]);
  if (!impact.apis.length) return <p className="text-sm text-muted">No endpoint reads or writes {table} yet, so no screen or test depends on it.</p>;
  const row = 'flex items-start gap-2';
  const label = 'w-[52px] shrink-0 pt-0.5 text-xs text-muted';
  const chip = 'inline-flex h-[22px] max-w-full items-center gap-1.5 rounded-sm border border-line bg-panel-2 px-1.5 text-xs text-ink hover:border-line-strong';
  return (
    <div className="flex flex-col gap-2">
      <div className={row}>
        <span className={label}>APIs</span>
        <div className="flex min-w-0 flex-1 flex-wrap gap-1">
          {impact.apis.map((id) => <A key={id} to={be.to('apis', { api: id })} className={chip}><Method method={ctx.spec.api[id]?.method} /><span className="truncate font-mono text-2xs">{ctx.spec.api[id]?.path}</span></A>)}
        </div>
      </div>
      <div className={row}>
        <span className={label}>Screens</span>
        <div className="flex min-w-0 flex-1 flex-wrap gap-1">
          {impact.routes.length ? impact.routes.map((r) => <A key={r} to={{ mode: 'design', params: { screen: r } }} className={chip}><span className="font-mono text-2xs">{r}</span><span className="truncate text-muted">{ctx.spec.routes[r]?.title}</span></A>) : <span className="text-xs text-faint">none</span>}
        </div>
      </div>
      <div className={row}>
        <span className={label}>Tests</span>
        <div className="flex min-w-0 flex-1 flex-wrap gap-1">
          {impact.tests.length ? impact.tests.map((t) => <A key={t} to={{ mode: 'test', params: { plan: t } }} className={chip}><span className="truncate">{ctx.spec.tests[t]?.title ?? t}</span></A>) : <span className="text-xs text-faint">none</span>}
        </div>
      </div>
    </div>
  );
}

/** What an edit will do, said before it is made: the statement and the warnings. */
function Preview({ be, table, next }: { be: BE; table: string; next: DataSpec | undefined }) {
  const { ctx } = be.here;
  if (!next) return null;
  const steps = migrationsBetween(ctx.spec.data, next);
  // The warnings say what could happen in any database: the same migration runs on staging and production later.
  const warnings = schemaChecks(ctx.spec.data, next);
  const isNewHere = !ctx.now.data.tables[table] && !!ctx.spec.data.tables[table];
  return (
    <div className="flex flex-col gap-1.5 rounded-sm border border-line bg-panel-2 p-2">
      <span className="text-xs font-medium text-ink">What this does</span>
      {steps.length === 0 ? <span className="text-xs text-muted">Nothing changes yet.</span> : <CodeBlock code={steps.flatMap((m) => m.sql).join('\n')} copy={false} className="bg-panel" />}
      {warnings.map((w) => <span key={w} className="text-xs text-warn-ink">{w}</span>)}
      {steps.length > 0 && (
        <span className="text-2xs text-muted">
          A change on {ctx.workspace.branch}. {isNewHere ? `${table} is new on this branch, so this becomes part of its "Add table ${table}" migration. ` : ''}No database changes until the migration is applied there.
        </span>
      )}
    </div>
  );
}

function ColumnDialog({ be, table, column, onClose }: { be: BE; table: string; column?: string; onClose: () => void }) {
  const { ctx } = be.here;
  const edit = useEdit();
  const spec = ctx.spec.data;
  const existing = column ? spec.tables[table]?.columns[column] : undefined;
  const [name, setName] = useState(column ?? '');
  const [type, setType] = useState<ColumnType>(existing?.type ?? 'text');
  const [required, setRequired] = useState(existing ? !existing.nullable : true);
  const [def, setDef] = useState(existing?.default ?? '');
  const [unique, setUnique] = useState(!!existing?.unique);
  const [allowed, setAllowed] = useState((existing?.enum ?? []).join(', '));
  const [refTable, setRefTable] = useState(existing?.ref?.table ?? '');
  const [onDelete, setOnDelete] = useState<string>(existing?.ref?.onDelete ?? 'none');
  const [busy, setBusy] = useState(false);

  const clean = name.trim();
  const problem = !clean ? undefined : !NAME.test(clean) ? 'Use lower-case letters, digits and underscores, starting with a letter.' : !column && spec.tables[table]?.columns[clean] ? `${table} already has a column ${clean}.` : undefined;
  const values = allowed.split(',').map((v) => v.trim()).filter(Boolean);
  const refTarget = refTable ? spec.tables[refTable] : undefined;
  const value: ColumnSpec = {
    type,
    ...(existing?.pk ? { pk: true } : {}),
    ...(required || existing?.pk ? {} : { nullable: true }),
    ...(def.trim() ? { default: def.trim() } : {}),
    ...(unique ? { unique: true } : {}),
    ...(values.length && type === 'text' ? { enum: values } : {}),
    ...(refTable && refTarget ? { ref: { table: refTable, column: existing?.ref?.table === refTable ? existing.ref.column : primaryKey(refTarget), ...(onDelete !== 'none' ? { onDelete: onDelete as 'cascade' | 'set null' | 'restrict' } : {}) } } : {}),
    ...(existing?.note ? { note: existing.note } : {}),
  };
  const valid = !!clean && !problem;
  const next = valid ? setAt(spec, ['tables', table, 'columns', clean], value as unknown as Json) : undefined;
  const note = editNote(ctx);
  const submit = async () => {
    if (!valid) return;
    setBusy(true);
    const done = await edit({ path: ['data', 'tables', table, 'columns', clean], value: value as unknown as Json }, { label: `${column ? 'Change' : 'Add'} ${clean} ${column ? 'of' : 'to'} ${table}` });
    setBusy(false);
    if (done) {
      toast(column ? `Changed ${table}.${clean} on this branch. Unsaved.` : `Added ${table}.${clean} on this branch. Unsaved.`, { tone: 'ok' });
      onClose();
    }
  };

  return (
    <Dialog
      open
      onClose={onClose}
      title={column ? <>Change <Mono className="text-sm">{table}.{column}</Mono></> : <>Add a column to <Mono className="text-sm">{table}</Mono></>}
      description={`A change to robodev/database.ts on ${ctx.workspace.branch}.`}
      footerStart={note}
      footer={<><Button variant="ghost" onClick={onClose}>Cancel</Button><Button variant="primary" disabled={!valid} loading={busy} onClick={submit}>{column ? 'Change column' : 'Add column'}</Button></>}
    >
      <div className="flex flex-col gap-3">
        <div className="grid grid-cols-2 gap-3">
          <Field label="Name" error={problem}>
            <Input mono value={name} onValueChange={setName} disabled={!!column} placeholder="expires_at" data-autofocus="" onKeyDown={(e) => e.key === 'Enter' && submit()} />
          </Field>
          <Field label="Type">
            <Select value={type} onChange={(v) => setType(v as ColumnType)} options={COLUMN_TYPES.map((t) => ({ value: t, label: t }))} />
          </Field>
        </div>
        <div className="grid grid-cols-2 gap-3">
          <Field label="Default" hint="For example now(), 0 or pending. Empty for none.">
            <Input mono value={def} onValueChange={setDef} placeholder="none" />
          </Field>
          <Field label="Allowed values" hint="Text columns only. Separate with commas.">
            <Input mono value={allowed} onValueChange={setAllowed} placeholder="any" disabled={type !== 'text'} />
          </Field>
        </div>
        <div className="flex items-center gap-6">
          <Switch checked={required || !!existing?.pk} onChange={setRequired} disabled={!!existing?.pk} label="Required" />
          <Switch checked={unique} onChange={setUnique} label="Unique" />
        </div>
        <div className="grid grid-cols-2 gap-3">
          <Field label="References">
            <Select value={refTable || 'none'} onChange={(v) => setRefTable(v === 'none' ? '' : v)} options={[{ value: 'none', label: 'No reference' }, ...Object.keys(spec.tables).map((t) => ({ value: t, label: `${t}.${primaryKey(spec.tables[t]!)}` }))]} />
          </Field>
          <Field label="When the row it points to is deleted">
            <Select value={onDelete} onChange={setOnDelete} disabled={!refTable} options={[{ value: 'none', label: 'Refuse the delete' }, { value: 'cascade', label: 'Delete this row too (cascade)' }, { value: 'set null', label: 'Empty this column (set null)' }, ...(onDelete === 'restrict' ? [{ value: 'restrict', label: 'Refuse the delete (restrict)' }] : [])]} />
          </Field>
        </div>
        <Preview be={be} table={table} next={next} />
      </div>
    </Dialog>
  );
}

function TableDialog({ be, onClose, onDone }: { be: BE; onClose: () => void; onDone: (table: string) => void }) {
  const { ctx } = be.here;
  const edit = useEdit();
  const [name, setName] = useState('');
  const [starter, setStarter] = useState(true);
  const [busy, setBusy] = useState(false);
  const clean = name.trim();
  const problem = !clean ? undefined : !NAME.test(clean) ? 'Use lower-case letters, digits and underscores, starting with a letter.' : ctx.spec.data.tables[clean] ? `There is already a table ${clean}.` : undefined;
  const valid = !!clean && !problem;
  const value = { columns: { id: { type: 'uuid', pk: true }, ...(starter ? { created_at: { type: 'timestamp', default: 'now()' } } : {}) } };
  const next = valid ? setAt(ctx.spec.data, ['tables', clean], value as unknown as Json) : undefined;
  const submit = async () => {
    if (!valid) return;
    setBusy(true);
    const done = await edit({ path: ['data', 'tables', clean], value: value as unknown as Json }, { label: `Add table ${clean}` });
    setBusy(false);
    if (done) {
      toast(`Added table ${clean} on this branch. Unsaved.`, { tone: 'ok' });
      onClose();
      // On a branch that was just started for this edit, the address has already moved there.
      window.setTimeout(() => onDone(clean), 0);
    }
  };
  return (
    <Dialog
      open
      onClose={onClose}
      size="sm"
      title="Add a table"
      description={`A change to robodev/database.ts on ${ctx.workspace.branch}.`}
      footerStart={editNote(ctx)}
      footer={<><Button variant="ghost" onClick={onClose}>Cancel</Button><Button variant="primary" disabled={!valid} loading={busy} onClick={submit}>Add table</Button></>}
    >
      <div className="flex flex-col gap-3">
        <Field label="Name" error={problem}>
          <Input mono value={name} onValueChange={setName} placeholder="audit_events" data-autofocus="" onKeyDown={(e) => e.key === 'Enter' && submit()} />
        </Field>
        <Switch checked={starter} onChange={setStarter} label="Start with created_at (the id column is always there)" />
        <Preview be={be} table={clean} next={next} />
      </div>
    </Dialog>
  );
}
