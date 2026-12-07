/**
 * The small forms that add and change plan items. Each ends in one edit of the plan file.
 */
import { useEffect, useMemo, useState } from 'react';
import { ChevronDown, Plus, Trash2 } from 'lucide-react';
import type { ApiSpec, ColumnSpec, ColumnType, PlanItem, PlanLayer, RoutePath, RouteSpec, TableSpec } from '@/model/types';
import { Banner, Button, Checkbox, Dialog, Field, IconButton, Input, Menu, Segmented, Select, Textarea } from '@/ui';
import { apiItem, featuresFor, freeItem, routeItem, screenItem, testItem, withTable } from './planEdit';
import { layerOf, newId, usePlanEdit, usePlanView } from './shared';

const TYPES: ColumnType[] = ['uuid', 'text', 'integer', 'numeric', 'boolean', 'timestamp', 'json'];
const TYPE_HINT: Record<ColumnType, string> = { uuid: 'an id', text: 'words', integer: 'whole number', numeric: 'number', boolean: 'yes or no', timestamp: 'date and time', json: 'structured' };
const NAME = /^[a-z_][a-z0-9_]*$/;
type OnDelete = NonNullable<NonNullable<ColumnSpec['ref']>['onDelete']> | 'none';

/** One button that opens a list to tick several things. */
function PickMany({ label, options, value, onChange }: { label: string; options: string[]; value: string[]; onChange: (next: string[]) => void }) {
  return (
    <Menu
      aria-label={label}
      minWidth={200}
      trigger={
        <Button size="sm" iconRight={ChevronDown} className="max-w-full justify-between" block>
          <span className="min-w-0 truncate font-mono text-xs">{value.length ? value.join(', ') : 'None'}</span>
        </Button>
      }
      items={options.map((o) => ({ label: o, checked: value.includes(o), keepOpen: true, onSelect: () => onChange(value.includes(o) ? value.filter((v) => v !== o) : [...value, o]) }))}
    />
  );
}

// ───────────────────────────── a table ─────────────────────────────

interface ColRow {
  key: string;
  name: string;
  spec: ColumnSpec;
}
const NEW_TABLE: Record<string, ColumnSpec> = { id: { type: 'uuid', pk: true }, created_at: { type: 'timestamp', default: 'now()' } };

/**
 * Add a table, or edit the columns of one: add a column, change it, remove it.
 * `table` undefined = a new table. What you see is the table as planned; Save turns the
 * difference to the app of today into plan items.
 */
export function TableDialog({ table, onClose }: { table: string | undefined; onClose: () => void }) {
  const { plan, now, planned } = usePlanView();
  const { saveItems } = usePlanEdit();
  const existing = table ? planned.spec.data.tables[table] : undefined;
  const inApp = !!(table && now.spec.data.tables[table]);
  const [name, setName] = useState(table ?? '');
  const [rows, setRows] = useState<ColRow[]>(() => Object.entries(existing?.columns ?? NEW_TABLE).map(([n, spec]) => ({ key: newId('col'), name: n, spec })));
  useEffect(() => {
    setName(table ?? '');
    setRows(Object.entries(existing?.columns ?? NEW_TABLE).map(([n, spec]) => ({ key: newId('col'), name: n, spec })));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [table]);

  const tables = planned.spec.data.tables;
  const targets = useMemo(() => {
    const out: { value: string; label: string }[] = [{ value: '', label: 'Nothing' }];
    for (const [t, spec] of Object.entries(tables)) for (const [c, col] of Object.entries(spec.columns)) if (col.pk || col.unique) out.push({ value: `${t}.${c}`, label: `${t}.${c}` });
    return out;
  }, [tables]);

  const set = (key: string, patch: Partial<ColRow>) => setRows((rs) => rs.map((r) => (r.key === key ? { ...r, ...patch } : r)));
  const setSpec = (key: string, patch: Partial<ColumnSpec>) =>
    setRows((rs) => rs.map((r) => {
      if (r.key !== key) return r;
      const spec: ColumnSpec = { ...r.spec, ...patch };
      // Empty values are left out, so an untouched column stays equal to what the app has.
      for (const k of Object.keys(spec) as (keyof ColumnSpec)[]) if (spec[k] === undefined || spec[k] === false || spec[k] === '') delete spec[k];
      return { ...r, spec };
    }));

  const names = rows.map((r) => r.name.trim());
  const tableName = name.trim();
  const problem =
    !table && !NAME.test(tableName) ? 'Give the table a name in small letters, like onboarding_steps.'
    : !table && tables[tableName] ? `There is already a table ${tableName}. Open it to change its columns.`
    : !rows.length ? 'A table needs at least one column.'
    : names.some((n) => !NAME.test(n)) ? 'Column names use small letters, digits and underscores.'
    : new Set(names).size !== names.length ? 'Two columns have the same name.'
    : undefined;

  const save = async () => {
    if (problem) return;
    const edited: TableSpec = { ...(existing ?? {}), columns: Object.fromEntries(rows.map((r) => [r.name.trim(), r.spec])) };
    const ok = await saveItems(withTable(plan?.items ?? [], now.spec.data, tableName, edited));
    if (ok) onClose();
  };

  return (
    <Dialog
      open
      onClose={onClose}
      size="lg"
      title={table ? `Table ${table}` : 'Add a table'}
      description={table ? (inApp ? 'The app has this table today. What you add, change or remove here becomes plan items.' : 'This table is new in the plan.') : 'A new table for this plan. It exists in the app once the plan is built.'}
      footerStart={problem ? <span className="text-xs text-warn-ink">{problem}</span> : undefined}
      footer={<><Button variant="ghost" onClick={onClose}>Cancel</Button><Button variant="primary" disabled={!!problem} onClick={save}>{table ? 'Save to the plan' : 'Add to the plan'}</Button></>}
    >
      <div className="flex flex-col gap-3">
        {!table && (
          <Field label="Table name">
            <Input mono value={name} onValueChange={setName} placeholder="onboarding_steps" data-autofocus />
          </Field>
        )}
        <div className="flex flex-col gap-2">
          <div className="text-xs font-medium text-muted">Columns</div>
          {rows.map((r) => {
            const ref = r.spec.ref ? `${r.spec.ref.table}.${r.spec.ref.column}` : '';
            const label = r.name || 'new column';
            return (
              <div key={r.key} className="rounded-md border border-line bg-panel-2 p-2" role="group" aria-label={`Column ${label}`}>
                <div className="flex flex-wrap items-center gap-2">
                  <Input size="sm" mono className="w-40" value={r.name} onValueChange={(v) => set(r.key, { name: v })} placeholder="column_name" aria-label={`Name of column ${label}`} />
                  <Select size="sm" className="w-32" aria-label={`Type of ${label}`} value={r.spec.type} onChange={(type) => setSpec(r.key, { type })} options={TYPES.map((t) => ({ value: t, label: t, hint: TYPE_HINT[t] }))} />
                  <Checkbox checked={!!r.spec.nullable} onChange={(v) => setSpec(r.key, { nullable: v })} label="May be empty" aria-label={`${label} may be empty`} />
                  <Checkbox checked={!!r.spec.unique} onChange={(v) => setSpec(r.key, { unique: v })} label="Unique" aria-label={`${label} is unique`} />
                  {r.spec.pk && <span className="text-xs text-muted">Key</span>}
                  <span className="flex-1" />
                  <IconButton size="sm" variant="ghost" icon={Trash2} label={`Remove column ${label}`} onClick={() => setRows((rs) => rs.filter((x) => x.key !== r.key))} />
                </div>
                <div className="mt-2 flex flex-wrap items-center gap-2 text-xs text-muted">
                  <span>Default</span>
                  <Input size="sm" mono className="w-28" value={r.spec.default ?? ''} onValueChange={(v) => setSpec(r.key, { default: v })} placeholder="none" aria-label={`Default of ${label}`} />
                  <span className="ml-2">Points to</span>
                  <Select
                    size="sm"
                    className="w-44"
                    aria-label={`${label} points to`}
                    value={ref}
                    onChange={(v) => {
                      const [t, c] = v.split('.') as [string, string | undefined];
                      setSpec(r.key, { ref: v && c ? { table: t, column: c, ...(r.spec.ref?.onDelete ? { onDelete: r.spec.ref.onDelete } : {}) } : undefined });
                    }}
                    options={targets}
                  />
                  {r.spec.ref && (
                    <>
                      <span>When that row is deleted</span>
                      <Select<OnDelete>
                        size="sm"
                        className="w-40"
                        aria-label={`When the row ${label} points to is deleted`}
                        value={r.spec.ref.onDelete ?? 'none'}
                        onChange={(v) => {
                          const { onDelete: _old, ...rest } = r.spec.ref!;
                          setSpec(r.key, { ref: v === 'none' ? rest : { ...rest, onDelete: v } });
                        }}
                        options={[{ value: 'none', label: 'Do nothing' }, { value: 'cascade', label: 'Delete this too' }, { value: 'set null', label: 'Empty this value' }, { value: 'restrict', label: 'Refuse the delete' }]}
                      />
                    </>
                  )}
                </div>
              </div>
            );
          })}
          <div>
            <Button size="sm" icon={Plus} onClick={() => setRows((rs) => [...rs, { key: newId('col'), name: '', spec: { type: 'text' } }])}>Add a column</Button>
          </div>
        </div>
        {inApp && <Banner tone="info">Removing a column that the app has today deletes its values when the migration runs. The checks on the Plan tab say so before anyone builds it.</Banner>}
      </div>
    </Dialog>
  );
}

// ───────────────────────────── other layers ─────────────────────────────

const METHODS: ApiSpec['method'][] = ['GET', 'POST', 'PATCH', 'DELETE'];

/** Add an item to a layer of the plan. Data goes through TableDialog. */
export function AddItemDialog({ layer, onClose }: { layer: Exclude<PlanLayer, 'data'>; onClose: () => void }) {
  const { plan, now, planned } = usePlanView();
  const { saveItems } = usePlanEdit();
  const spec = planned.spec;
  const routes = Object.keys(spec.routes);
  const [title, setTitle] = useState('');
  const [detail, setDetail] = useState('');
  const [route, setRoute] = useState<RoutePath>(routes.includes('/dashboard') ? '/dashboard' : (routes[0] ?? '/'));
  const [feature, setFeature] = useState('');
  // API
  const [method, setMethod] = useState<ApiSpec['method']>('GET');
  const [path, setPath] = useState('/api/');
  const [auth, setAuth] = useState<ApiSpec['auth']>('user');
  const [reads, setReads] = useState<string[]>([]);
  const [writes, setWrites] = useState<string[]>([]);
  const [usedBy, setUsedBy] = useState<RoutePath[]>([]);
  // Route
  const [pageAuth, setPageAuth] = useState<RouteSpec['auth']>('signed-in');
  const [nav, setNav] = useState(true);

  const features = useMemo(() => (layer === 'screen' ? featuresFor(spec, route) : []), [layer, spec, route]);
  const picked = features.find((f) => f.id === feature);
  const tables = Object.keys(spec.data.tables);
  const apiId = `${method} /${path.trim().replace(/^\/+/, '')}`;
  const known = layer === 'api' ? now.spec.api[apiId] : undefined;
  // Picking an endpoint the app has starts from what it is today.
  useEffect(() => {
    if (!known) return;
    setTitle(known.summary);
    setAuth(known.auth);
    setReads(known.reads);
    setWrites(known.writes);
    setUsedBy(known.usedBy);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [known?.path, known?.method]);

  const item: PlanItem | undefined =
    layer === 'screen' ? (picked || title.trim() ? screenItem(route, picked, title, detail) : undefined)
    : layer === 'api' ? (path.trim().length > 5 ? apiItem(now.spec, { method, path, summary: title, auth, reads, writes, usedBy }) : undefined)
    : layer === 'route' ? (path.trim().length > 1 && path !== '/api/' ? routeItem(path, title, pageAuth, nav) : undefined)
    : layer === 'test' ? (title.trim() ? testItem(title, route, spec.routes[route]?.title ?? route) : undefined)
    : title.trim() ? freeItem(layer, title, detail) : undefined;
  const pointless = layer === 'api' && !!known && item?.effects.length === 0;

  const save = async () => {
    if (!item || pointless) return;
    if (await saveItems([...(plan?.items ?? []), item])) onClose();
  };
  const routeOptions = routes.map((r) => ({ value: r, label: spec.routes[r]!.title, hint: r }));

  return (
    <Dialog
      open
      onClose={onClose}
      title={`Add ${/^[aeiou]/i.test(layerOf(layer).one) ? 'an' : 'a'} ${layerOf(layer).one}`}
      footerStart={pointless ? <span className="text-xs text-muted">Nothing differs from the endpoint of today yet.</span> : undefined}
      footer={<><Button variant="ghost" onClick={onClose}>Cancel</Button><Button variant="primary" disabled={!item || pointless} onClick={save}>Add to the plan</Button></>}
    >
      <div className="flex flex-col gap-3">
        {layer === 'screen' && (
          <>
            <Field label="Screen"><Select value={route} onChange={(r) => { setRoute(r); setFeature(''); }} options={routeOptions} aria-label="Screen" /></Field>
            <Field label="What changes" hint={picked ? 'The picture of this screen in Planned shows it.' : 'Pick something the app can already do, or describe the change in your own words below.'}>
              <Select value={feature} onChange={setFeature} aria-label="What changes" options={[{ value: '', label: 'Something else: I will describe it' }, ...features.map((f) => ({ value: f.id, label: f.adds }))]} />
            </Field>
            <Field label={picked ? 'Title (optional)' : 'Title'}><Input value={title} onValueChange={setTitle} placeholder={picked?.adds ?? 'What people will see'} /></Field>
            <Field label="Detail (optional)"><Textarea value={detail} onValueChange={setDetail} minRows={2} autoGrow /></Field>
          </>
        )}
        {layer === 'api' && (
          <>
            <div className="flex items-end gap-2">
              <Field label="Method"><Segmented size="sm" value={method} onChange={setMethod} options={METHODS.map((m) => ({ value: m, label: m }))} aria-label="Method" /></Field>
              <Field label="Path" className="min-w-0 flex-1"><Input mono value={path} onValueChange={setPath} placeholder="/api/onboarding" aria-label="Path" /></Field>
            </div>
            {known && <Banner tone="info">The app has {apiId} today. This item plans a change to it.</Banner>}
            <Field label="What it does"><Input value={title} onValueChange={setTitle} placeholder="Onboarding steps of the team" /></Field>
            <Field label="Who may call it">
              <Select value={auth} onChange={setAuth} aria-label="Who may call it" options={[{ value: 'public', label: 'Anyone' }, { value: 'user', label: 'Signed-in people' }, { value: 'admin', label: 'Team admins' }]} />
            </Field>
            <div className="grid grid-cols-2 gap-2">
              <Field label="Reads tables"><PickMany label="Reads tables" options={tables} value={reads} onChange={setReads} /></Field>
              <Field label="Writes tables"><PickMany label="Writes tables" options={tables} value={writes} onChange={setWrites} /></Field>
            </div>
            <Field label="Used by screens"><PickMany label="Used by screens" options={routes} value={usedBy} onChange={setUsedBy} /></Field>
          </>
        )}
        {layer === 'route' && (
          <>
            <Field label="Address"><Input mono value={path === '/api/' ? '' : path} onValueChange={setPath} placeholder="/usage" aria-label="Address" /></Field>
            <Field label="Page title"><Input value={title} onValueChange={setTitle} placeholder="Usage" /></Field>
            <Field label="Who can open it">
              <Segmented size="sm" value={pageAuth} onChange={setPageAuth} aria-label="Who can open it" options={[{ value: 'signed-in', label: 'Signed-in people' }, { value: 'public', label: 'Everyone' }]} />
            </Field>
            <Checkbox checked={nav} onChange={setNav} label="Show it in the navigation" />
          </>
        )}
        {layer === 'test' && (
          <>
            <Field label="What it checks"><Input value={title} onValueChange={setTitle} placeholder="New teams see the checklist" /></Field>
            <Field label="Screen it visits"><Select value={route} onChange={setRoute} options={routeOptions} aria-label="Screen it visits" /></Field>
          </>
        )}
        {layer === 'flow' && (
          <>
            <Field label="Flow"><Input value={title} onValueChange={setTitle} placeholder="A new admin finishes the four steps" /></Field>
            <Field label="Steps, in your own words"><Textarea value={detail} onValueChange={setDetail} minRows={3} autoGrow /></Field>
          </>
        )}
      </div>
    </Dialog>
  );
}

/** Edit the words of an item, and which acceptance criteria it serves. */
export function EditItemDialog({ item, onClose }: { item: PlanItem; onClose: () => void }) {
  const { plan, ticket } = usePlanView();
  const { saveItems } = usePlanEdit();
  const [title, setTitle] = useState(item.title);
  const [detail, setDetail] = useState(item.detail ?? '');
  const [criteria, setCriteria] = useState<number[]>(item.criteria ?? []);
  const save = async () => {
    if (!plan || !title.trim()) return;
    const { detail: _d, criteria: _c, ...rest } = item;
    const next: PlanItem = { ...rest, title: title.trim(), ...(detail.trim() ? { detail: detail.trim() } : {}), ...(criteria.length ? { criteria: [...criteria].sort((a, b) => a - b) } : {}) };
    if (await saveItems(plan.items.map((i) => (i.id === item.id ? next : i)))) onClose();
  };
  return (
    <Dialog open onClose={onClose} title="Edit the plan item" footer={<><Button variant="ghost" onClick={onClose}>Cancel</Button><Button variant="primary" disabled={!title.trim()} onClick={save}>Save to the plan</Button></>}>
      <div className="flex flex-col gap-3">
        <Field label="Title"><Input value={title} onValueChange={setTitle} data-autofocus /></Field>
        <Field label="Detail"><Textarea value={detail} onValueChange={setDetail} minRows={2} autoGrow /></Field>
        {!!ticket?.brief.criteria.length && (
          <div className="flex flex-col gap-1.5">
            <div className="text-xs font-medium text-muted">Acceptance criteria it serves</div>
            {ticket.brief.criteria.map((c, i) => (
              <Checkbox key={i} checked={criteria.includes(i)} onChange={(on) => setCriteria((cs) => (on ? [...cs, i] : cs.filter((x) => x !== i)))} label={`${i + 1}. ${c}`} />
            ))}
          </div>
        )}
      </div>
    </Dialog>
  );
}
