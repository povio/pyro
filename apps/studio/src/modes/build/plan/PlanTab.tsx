/**
 * Build · Plan: the change plan of the ticket in focus, layer by layer, with what it means for
 * the database (model, checks, migration, impact) and for the screens, before anything is built.
 */
import { useMemo, useState } from 'react';
import { ArrowRight, Bot, Check, ChevronDown, ChevronRight, ClipboardList, FileJson, Pencil, Plus, Table2, Trash2, TriangleAlert, UserCheck } from 'lucide-react';
import { authorName } from '@/model/actions';
import { itemStatus, plannedSpec, planProgress } from '@/model/plan';
import type { ApiSpec, ChangePlan, ColumnSpec, PlanItem, PlanLayer, TableSpec } from '@/model/types';
import { A, go, setParams, useRoute } from '@/shell/router';
import { migrationsBetween, schemaChecks, tableImpact } from '@/sim/backend';
import { PLAN_FILE } from '@/sim/world/base';
import { getState } from '@/store';
import * as actions from '@/store/actions';
import { Avatar, Badge, Banner, Button, Checkbox, CodeBlock, Dialog, EmptyState, IconButton, Menu, Progress, Segmented, Textarea, Tooltip, cn, toast } from '@/ui';
import { DataDiagram, describeColumn } from './DataDiagram';
import type { Show } from './DataDiagram';
import { AddItemDialog, EditItemDialog, TableDialog } from './editors';
import { plannedTables } from './planEdit';
import { LAYERS, OpMark, Section, StatusMark, Still, StillGap, allRoutes, approvePlanHere, askAgent, firstName, personName, plural, screenDiffers, useEditGate, usePlanEdit, usePlanView, useWidth } from './shared';
import type { PlanView } from './shared';

const day = (t: number): string => new Date(t).toLocaleDateString('en-US', { month: 'short', day: 'numeric' });
const linkCls = 'rounded-xs text-blue-ink underline-offset-2 hover:underline';

export function ScreenLink({ route, children }: { route: string; children?: React.ReactNode }) {
  return <A to={{ mode: 'design', sub: [], params: { screen: route } }} className={cn(linkCls, 'font-mono text-xs')} title="Open in Design">{children ?? route}</A>;
}
export function TestLink({ id, title }: { id: string; title?: string }) {
  return <A to={{ mode: 'test', sub: [], params: { plan: id } }} className={cn(linkCls, 'text-xs')} title="Open in Test">{title ?? id}</A>;
}
export function ApiLink({ id }: { id: string }) {
  return <A to={{ mode: 'backend', sub: ['apis'], params: { api: id } }} className={cn(linkCls, 'font-mono text-xs')} title="Open in Backend">{id}</A>;
}

// ───────────────────────────── no plan ─────────────────────────────

function NoPlan({ view }: { view: PlanView }) {
  const { here, ticket, started } = view;
  const { startPlan } = usePlanEdit();
  const draftIt = ticket ? `Draft the change plan for ${ticket.key} "${ticket.title}": the data, API, screens and tests it needs, by layer.` : '';
  // Planning is already work on a branch: the store makes the branch and commits an empty draft, and no agent starts.
  const planFirst = (thenAsk: boolean) => {
    if (!ticket) return;
    const res = actions.startWork(here.projectId, ticket.key, { planOnly: true });
    if (!res.ok) return void toast(res.text, { tone: 'warn' });
    const branch = getState().projects[here.projectId]?.workspaces[res.workspace]?.branch;
    const asked = thenAsk ? actions.sendMessage(here.projectId, res.workspace, draftIt) : undefined;
    go({ w: res.workspace, mode: 'build', sub: [asked?.ok ? 'chat' : 'plan'], params: {} });
    toast(`Started a plan for ${ticket.key}`, { tone: 'ok', description: `${branch ?? 'Its branch'} holds the plan file, an empty draft. Nothing is built until the plan is approved.${asked?.ok ? ' The agent was asked to draft it.' : ''}` });
  };
  if (!ticket) {
    return <EmptyState icon={ClipboardList} title="No ticket in focus" text="A change plan belongs to a ticket: it is a file on the ticket's branch. Open a ticket to read or write its plan." />;
  }
  if (!started) {
    return (
      <EmptyState
        icon={ClipboardList}
        title="No plan yet"
        text={<>Work on {ticket.key} has not started. A plan is a file on the ticket's branch, so starting the plan starts the branch. Nothing is built until the plan is approved.</>}
        action={
          <div className="flex flex-wrap justify-center gap-2">
            <Button variant="primary" icon={Plus} onClick={() => planFirst(false)}>Start a plan</Button>
            <Button icon={Bot} onClick={() => planFirst(true)}>Ask the agent to draft it</Button>
          </div>
        }
      />
    );
  }
  const small = ticket.type === 'bug' || ticket.type === 'error';
  return (
    <EmptyState
      icon={ClipboardList}
      title={small ? 'No plan, and that is fine' : 'No plan yet'}
      text={small
        ? <>{ticket.key} is {ticket.type === 'bug' ? 'a bug' : 'an error'}: it is usually fixed without a plan. The chat and the changes say what was done. Write a plan only if the fix grows into a change of the product.</>
        : <>A plan lists what will change, layer by layer (data, API, screens, tests), so it can be read and approved before anyone builds it. It is a file on this branch.</>}
      action={
        <div className="flex flex-wrap justify-center gap-2">
          <Button variant={small ? 'default' : 'primary'} icon={Plus} onClick={() => void startPlan()}>{small ? 'Start a plan anyway' : 'Start a plan'}</Button>
          {!small && <Button icon={Bot} onClick={() => void askAgent(here, draftIt)}>Ask the agent to draft it</Button>}
        </div>
      }
    />
  );
}

// ───────────────────────────── header ─────────────────────────────

function PlanHeader({ view, plan, room }: { view: PlanView; plan: ChangePlan; room: number }) {
  const { here, ticket, built, author } = view;
  const { project, me, ctx } = here;
  const { setField } = usePlanEdit();
  const [asking, setAsking] = useState(false);
  const [note, setNote] = useState('');
  const progress = planProgress(plan, built.spec);
  const mine = ctx.workspace.owner === me || !!ticket?.assignees.includes(me);
  const reviewer = !!plan.reviewers?.includes(me);
  const canDecide = plan.status === 'draft' && (reviewer || mine) && ctx.workspace.kind !== 'base';
  const others = (plan.reviewers ?? []).filter((id) => id !== me);
  const askWho = others[0] ?? (ticket && ticket.reporter !== me ? ticket.reporter : undefined);
  const canAsk = plan.status === 'draft' && !reviewer && !!askWho;
  const canAskAgain = plan.status === 'changes-requested' && (mine || reviewer);
  const hasButtons = canDecide || canAsk || canAskAgain;
  // Build's middle column is narrow: there the buttons get a row of their own.
  const beside = room >= 860;

  const approve = () => void approvePlanHere(here.projectId, here.wsId);
  const request = () => {
    const ok = actions.requestPlanChanges(here.projectId, here.wsId, note.trim());
    setAsking(false);
    setNote('');
    toast(ok ? 'Asked for changes. Your note is on the plan and on the card.' : 'That did not work here.', { tone: ok ? 'ok' : 'warn' });
  };
  const ask = () => {
    if (!ticket || !askWho) return;
    const ok = actions.addTicketComment(here.projectId, ticket.key, `${personName(project, askWho)}, could you look at the change plan and approve it?`);
    toast(ok ? `Asked ${firstName(project, askWho)} in a comment on ${ticket.key}.` : 'The comment could not be added to the card.', { tone: ok ? 'ok' : 'warn' });
  };

  const status =
    plan.status === 'approved' ? <Badge tone="ok" icon={UserCheck}>Approved by {firstName(project, plan.approvedBy)}{plan.approvedBy === me ? ' (you)' : ''}</Badge>
    : plan.status === 'changes-requested' ? <Badge tone="bad">Changes requested</Badge>
    : <Badge tone="warn">Draft</Badge>;

  return (
    <section className="rounded-md border border-line bg-panel px-3 py-2.5" aria-label="Change plan">
      <div className={cn('flex gap-x-4 gap-y-2.5', beside ? 'items-start' : 'flex-col')}>
        <div className="flex min-w-0 flex-1 flex-col gap-1.5">
          <h2 className="truncate text-base font-semibold leading-5 text-ink">Change plan{ticket ? ` for ${ticket.key}` : ''}</h2>
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
            {status}
            {plan.status === 'approved' && plan.approvedAt && <span className="whitespace-nowrap text-xs text-muted">{day(plan.approvedAt)}</span>}
            <div className="flex min-w-[170px] max-w-[300px] flex-1 items-center gap-2">
              <Progress value={progress.done} max={Math.max(progress.total, 1)} tone={progress.done === progress.total && progress.total > 0 ? 'ok' : 'blue'} label="Plan items built" className="min-w-0 flex-1" />
              <span className="shrink-0 whitespace-nowrap text-xs font-medium text-ink">{progress.done} of {progress.total} built</span>
            </div>
          </div>
          <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-xs text-muted">
            <span className="inline-flex min-w-0 max-w-full items-center gap-1" title={PLAN_FILE(plan.ticket)}><FileJson className="size-3.5 shrink-0" aria-hidden /><span className="min-w-0 truncate font-mono text-2xs">{PLAN_FILE(plan.ticket)}</span></span>
            {author && <span className="whitespace-nowrap">Written by {authorName(project, author)}</span>}
            {plan.status !== 'approved' && !!plan.reviewers?.length && (
              <span className="inline-flex items-center gap-1.5 whitespace-nowrap">
                Asked to approve:
                {plan.reviewers.map((id) => (
                  <span key={id} className="inline-flex items-center gap-1 text-ink"><Avatar size="xs" name={personName(project, id)} color={project.people.find((x) => x.id === id)?.color} />{id === me ? 'you' : personName(project, id)}</span>
                ))}
              </span>
            )}
          </div>
        </div>
        {hasButtons && (
          <div className={cn('flex flex-wrap items-center gap-1.5', beside && 'shrink-0 justify-end')}>
            {canDecide && <Button variant="primary" icon={Check} disabled={!plan.items.length} onClick={approve}>Approve plan</Button>}
            {canDecide && <Button onClick={() => setAsking(true)}>Request changes</Button>}
            {canAsk && <Button variant={canDecide ? 'ghost' : 'default'} onClick={ask}>Ask {firstName(project, askWho)} to approve</Button>}
            {canAskAgain && <Button onClick={() => void setField('status', 'draft')}>Ask for approval again</Button>}
          </div>
        )}
      </div>
      {plan.status === 'changes-requested' && plan.note && <Banner tone="warn" className="mt-2.5" title="Changes requested">{plan.note}</Banner>}
      <Dialog open={asking} onClose={() => setAsking(false)} size="sm" title="Request changes to the plan" description="Your note is saved on the plan and shown to whoever wrote it." footer={<><Button variant="ghost" onClick={() => setAsking(false)}>Cancel</Button><Button variant="primary" disabled={!note.trim()} onClick={request}>Request changes</Button></>}>
        <Textarea value={note} onValueChange={setNote} minRows={3} autoGrow placeholder="What should change before this is built?" aria-label="What should change" data-autofocus />
      </Dialog>
    </section>
  );
}

// ───────────────────────────── items ─────────────────────────────

function ColumnLine({ name, col, was }: { name: string; col: ColumnSpec | undefined; was?: ColumnSpec }) {
  return (
    <li className="flex flex-wrap items-baseline gap-x-2">
      <span className={cn('font-mono text-xs text-ink', !col && 'line-through')}>{name}</span>
      <span className="text-xs text-muted">{col ? describeColumn(col) : 'removed'}</span>
      {was && col && <span className="text-xs text-faint">today: {describeColumn(was)}</span>}
    </li>
  );
}

function ItemDetail({ item, view, room, onEditTable }: { item: PlanItem; view: PlanView; room: number; onEditTable: (table: string) => void }) {
  const { now, planned } = view;
  const pic = Math.max(150, Math.min(300, Math.floor((room - 150) / 2)));
  if (item.layer === 'data' && item.effects.length) {
    return (
      <div className="flex flex-col gap-2">
        {item.effects.map((e, i) => {
          const table = String(e.path[2]);
          const column = e.path.length >= 5 ? String(e.path[4]) : undefined;
          if (!column) {
            const spec = e.value as unknown as TableSpec | undefined;
            return (
              <div key={i}>
                <div className="mb-1 text-xs text-muted">{spec ? <>Table <span className="font-mono text-ink">{table}</span> with {plural(Object.keys(spec.columns).length, 'column')}:</> : <>Table <span className="font-mono text-ink">{table}</span> and all its rows are removed.</>}</div>
                <ul className="flex flex-col gap-0.5">{Object.entries(spec?.columns ?? {}).map(([n, c]) => <ColumnLine key={n} name={n} col={c} />)}</ul>
              </div>
            );
          }
          return <ul key={i}><ColumnLine name={`${table}.${column}`} col={e.value as unknown as ColumnSpec | undefined} was={now.spec.data.tables[table]?.columns[column]} /></ul>;
        })}
        <div><Button size="sm" icon={Table2} onClick={() => onEditTable(item.target)}>Edit the table</Button></div>
      </div>
    );
  }
  if (item.layer === 'api') {
    const after: ApiSpec | undefined = planned.spec.api[item.target];
    const before: ApiSpec | undefined = now.spec.api[item.target];
    if (!after) return <p className="text-xs text-muted">{before ? 'This endpoint is removed.' : item.detail ?? 'Described in words only.'}</p>;
    const rows: [string, React.ReactNode, string | undefined][] = [
      ['What it does', after.summary, before && before.summary !== after.summary ? before.summary : undefined],
      ['Who may call it', after.auth === 'public' ? 'Anyone' : after.auth === 'admin' ? 'Team admins' : 'Signed-in people', before && before.auth !== after.auth ? before.auth : undefined],
      ['Reads', after.reads.length ? <span className="font-mono">{after.reads.join(', ')}</span> : 'nothing', before && before.reads.join() !== after.reads.join() ? before.reads.join(', ') || 'nothing' : undefined],
      ['Writes', after.writes.length ? <span className="font-mono">{after.writes.join(', ')}</span> : 'nothing', before && before.writes.join() !== after.writes.join() ? before.writes.join(', ') || 'nothing' : undefined],
      ['Used by', after.usedBy.length ? <span className="flex flex-wrap gap-x-2">{after.usedBy.map((r) => <ScreenLink key={r} route={r} />)}</span> : 'no screen yet', undefined],
    ];
    return (
      <dl className="grid grid-cols-[110px_1fr] gap-x-3 gap-y-1 text-xs">
        {rows.map(([k, v, was]) => (
          <div key={k} className="contents">
            <dt className="text-muted">{k}</dt>
            <dd className="min-w-0 text-ink">{v}{was !== undefined && <span className="ml-2 text-faint">today: {was}</span>}</dd>
          </div>
        ))}
      </dl>
    );
  }
  if ((item.layer === 'screen' || item.layer === 'route') && item.target.startsWith('/')) {
    const shows = item.effects.length > 0;
    return (
      <div className="flex flex-col gap-2">
        {item.detail && <p className="text-xs text-muted">{item.detail}</p>}
        {shows ? (
          <div className="flex flex-wrap items-center gap-3">
            <figure className="flex flex-col gap-1"><figcaption className="text-2xs font-medium uppercase tracking-wide text-muted">Now</figcaption>{now.spec.routes[item.target] ? <Still world={now} route={item.target} width={pic} label={`${item.target} now`} /> : <StillGap width={pic}>Not in the app today</StillGap>}</figure>
            <ArrowRight className="size-4 shrink-0 text-faint" aria-hidden />
            <figure className="flex flex-col gap-1"><figcaption className="text-2xs font-medium uppercase tracking-wide text-accent-ink">Planned</figcaption><Still world={planned} route={item.target} width={pic} label={`${item.target} planned`} /></figure>
          </div>
        ) : <p className="text-xs text-muted">Described in words only, so there is no picture of it and it is ticked by hand.</p>}
      </div>
    );
  }
  if (item.layer === 'test') {
    const test = planned.spec.tests[item.target];
    if (!test) return <p className="text-xs text-muted">{item.detail ?? 'Described in words only.'}</p>;
    return (
      <div className="flex flex-col gap-1.5 text-xs">
        <ol className="flex list-decimal flex-col gap-0.5 pl-5 text-ink">{test.steps.map((s) => <li key={s.id}>{s.text}</li>)}</ol>
        <div className="text-muted">File <span className="font-mono">{test.file}</span> · <TestLink id={test.id} title="Open in Test" /></div>
      </div>
    );
  }
  return <p className="whitespace-pre-wrap text-xs text-muted">{item.detail || 'Described in words only. Tick it when it is done.'}</p>;
}

function ItemRow({ item, view, room, warnings, open, onToggle, onEdit, onEditTable }: { item: PlanItem; view: PlanView; room: number; warnings: string[]; open: boolean; onToggle: () => void; onEdit: () => void; onEditTable: (t: string) => void }) {
  const { plan, built, ticket } = view;
  const { saveItems } = usePlanEdit();
  const status = itemStatus(item, built.spec);
  const manual = !item.effects.length;
  const items = plan?.items ?? [];
  const Chevron = open ? ChevronDown : ChevronRight;
  // The target is shown on its own line, so a title that starts with it does not say it twice.
  const words = item.target && item.title.startsWith(item.target) ? item.title.slice(item.target.length).replace(/^[:\s]+/, '') || item.title : item.title;
  const remove = async () => {
    if (await saveItems(items.filter((i) => i.id !== item.id))) toast(`Removed "${item.title}" from the plan.`);
  };
  // Two lines, whatever the width: where it is (in mono) with the marks on the right, then the words
  // on one line across the whole row (the whole title is its tooltip, and the name of the button). The button that opens the item lies over the row, under the marks.
  return (
    <li className="border-t border-line first:border-t-0">
      <div className="relative grid grid-cols-[auto_auto_minmax(0,1fr)_auto] items-center gap-x-2 px-3 py-1.5 hover:bg-hover">
        <button type="button" onClick={onToggle} aria-expanded={open} aria-label={`${item.title}: ${open ? 'hide' : 'show'} what it means`} className="absolute inset-0 focus-ring" />
        <Chevron className="size-3.5 shrink-0 text-faint" aria-hidden />
        <OpMark op={item.op} />
        {item.target
          ? <span className="min-w-0 truncate font-mono text-xs text-muted" title={item.target}>{item.target}</span>
          : <span className="line-clamp-2 min-w-0 py-0.5 text-sm leading-[18px] text-ink" title={item.title}>{item.title}</span>}
        <span className="relative flex shrink-0 items-center gap-1">
          <span className="flex items-center gap-1" aria-label="Acceptance criteria it serves">
            {(item.criteria ?? []).map((c) => (
              <Tooltip key={c} content={ticket?.brief.criteria[c] ?? `Criterion ${c + 1}`} delay={150}>
                <span tabIndex={0} aria-label={`Criterion ${c + 1}: ${ticket?.brief.criteria[c] ?? ''}`} className="grid size-[18px] cursor-default place-items-center rounded-full border border-line-strong bg-panel-2 text-2xs font-medium text-muted">{c + 1}</span>
              </Tooltip>
            ))}
          </span>
          {manual
            ? <Checkbox checked={!!item.done} onChange={(done) => void saveItems(items.map((i) => (i.id === item.id ? { ...i, done } : i)))} label={<span className="text-xs text-muted">Done</span>} aria-label={`${item.title} is done`} className="ml-1 shrink-0" />
            : <StatusMark status={status} className="ml-1 shrink-0" />}
          <IconButton size="sm" variant="ghost" icon={Pencil} label={`Edit ${item.title}`} onClick={onEdit} />
          <IconButton size="sm" variant="ghost" icon={Trash2} label={`Remove ${item.title}`} onClick={() => void remove()} />
        </span>
        {item.target && <span className="col-start-3 col-end-5 row-start-2 min-w-0 truncate pb-0.5 text-sm leading-[18px] text-ink" title={item.title}>{words}</span>}
      </div>
      {warnings.map((w) => (
        <div key={w} className="mx-3 mb-1.5 ml-[38px] flex items-start gap-1.5 rounded-sm bg-warn-soft px-2 py-1 text-xs text-warn-ink"><TriangleAlert className="mt-px size-3.5 shrink-0" aria-hidden />{w}</div>
      ))}
      {open && <div className="mx-3 mb-2.5 ml-[38px] rounded-md border border-line bg-panel-2 p-2.5"><ItemDetail item={item} view={view} room={room} onEditTable={onEditTable} /></div>}
    </li>
  );
}

// ───────────────────────────── the tab ─────────────────────────────

export function PlanTab() {
  const view = usePlanView();
  const { ticket, plan, now, planned } = view;
  const params = useRoute().params;
  const [open, setOpen] = useState<Record<string, boolean>>({});
  const [adding, setAdding] = useState<Exclude<PlanLayer, 'data'> | null>(null);
  const [editing, setEditing] = useState<string | null>(null);
  /** undefined = closed, '' = a new table, else the table to edit. */
  const [table, setTable] = useState<string | undefined>(undefined);
  const [box, width] = useWidth<HTMLDivElement>();
  const wide = width >= 900;
  // Every editor of the plan opens through the gate: on a branch you cannot edit, the first try offers the way in.
  const gate = useEditGate();
  const [dataMenu, setDataMenu] = useState(false);
  const editTable = (name: string) => gate(() => setTable(name));

  const data = useMemo(() => {
    if (!plan) return undefined;
    const migrations = migrationsBetween(now.spec.data, planned.spec.data);
    const checks = schemaChecks(now.spec.data, planned.spec.data, now.rows);
    const perItem = new Map<string, string[]>();
    for (const item of plan.items) {
      if (!item.effects.some((e) => e.path[0] === 'data')) continue;
      const alone = plannedSpec(now.spec, { ...plan, items: [item] });
      const w = schemaChecks(now.spec.data, alone.data, now.rows);
      if (w.length) perItem.set(item.id, w);
    }
    const tables = plannedTables(plan).map((t) => ({ table: t, ...tableImpact(planned.spec, t) }));
    const screens = allRoutes(now, planned).filter((r) => planned.spec.routes[r] && screenDiffers(now, planned, r));
    return { migrations, checks, perItem, tables, screens };
  }, [plan, now, planned]);

  if (!ticket || !plan || !data) return <div ref={box} className="flex min-h-0 flex-1 flex-col overflow-y-auto bg-bg"><NoPlan view={view} />{table !== undefined && <TableDialog table={table || undefined} onClose={() => setTable(undefined)} />}</div>;

  const touchesData = data.migrations.length > 0;
  const show: Show = params.show === 'now' || params.show === 'planned' || params.show === 'compare' ? params.show : touchesData ? 'compare' : 'planned';
  const editItem = plan.items.find((i) => i.id === editing);
  const tableNames = Object.keys(planned.spec.data.tables);
  // Desktop and phone stills side by side, the same height, as large as the column allows.
  // (The column's padding, the section's border and padding, the gap between the two and their borders come off first.)
  const quick = Math.max(200, Math.min(448, Math.floor((width - 24 - 26 - 12 - 4 - 4) / 1.288)));
  const onlyNewTables = data.migrations.length > 0 && data.migrations.every((m) => m.id.startsWith('add-table-'));

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-y-auto bg-bg">
      <div ref={box} className="mx-auto flex w-full max-w-[1120px] flex-col gap-3 p-3">
        <PlanHeader view={view} plan={plan} room={width} />

        <Section title="What will change" meta={plan.items.length ? `${plural(plan.items.length, 'item')}, by layer. Open one to see what it means.` : 'The plan is empty. Add what will change, layer by layer.'}>
          {LAYERS.map((layer) => {
            const items = plan.items.filter((i) => i.layer === layer.id);
            const Icon = layer.icon;
            const add = layer.id === 'data' ? (
              <Menu
                aria-label="Add to Data"
                placement="bottom-end"
                open={dataMenu}
                onOpenChange={(next) => (next ? gate(() => setDataMenu(true)) : setDataMenu(false))}
                trigger={<Button size="sm" variant="ghost" icon={Plus} aria-label="Add to Data">Add</Button>}
                items={[{ label: 'A new table', icon: Table2, onSelect: () => setTable('') }, { type: 'section', label: 'A field in a table' }, ...tableNames.map((t) => ({ label: t, onSelect: () => setTable(t) }))]}
              />
            ) : <Button size="sm" variant="ghost" icon={Plus} aria-label={`Add to ${layer.label}`} onClick={() => gate(() => setAdding(layer.id as Exclude<PlanLayer, 'data'>))}>Add</Button>;
            return (
              <div key={layer.id} className="border-t border-line first:border-t-0" role="group" aria-label={layer.label}>
                <div className="flex h-8 items-center gap-2 bg-panel-2 px-3">
                  <Icon className="size-3.5 text-muted" aria-hidden />
                  <span className="text-xs font-semibold text-ink">{layer.label}</span>
                  <span className="text-xs text-faint">{items.length || ''}</span>
                  {!items.length && <span className="text-xs text-faint">{layer.empty}</span>}
                  <span className="flex-1" />
                  {add}
                </div>
                {!!items.length && (
                  <ul>
                    {items.map((item) => (
                      <ItemRow key={item.id} item={item} view={view} room={width} warnings={data.perItem.get(item.id) ?? []} open={!!open[item.id]} onToggle={() => setOpen((o) => ({ ...o, [item.id]: !o[item.id] }))} onEdit={() => gate(() => setEditing(item.id))} onEditTable={editTable} />
                    ))}
                  </ul>
                )}
              </div>
            );
          })}
        </Section>

        <Section
          id="plan-data-model"
          title="Data model"
          meta={touchesData ? 'Click a table to add, change or remove its fields.' : 'This plan does not change the database. Click a table to plan a change.'}
          actions={
            <>
              <Button size="sm" icon={Plus} onClick={() => editTable('')}>Add a table</Button>
              <Segmented size="sm" aria-label="Data model: which version" value={show} onChange={(v: Show) => setParams({ show: v })} options={[{ value: 'now', label: 'Now' }, { value: 'planned', label: 'Planned' }, { value: 'compare', label: 'Compare' }]} />
            </>
          }
        >
          <DataDiagram now={now.spec.data} planned={planned.spec.data} show={show} onTable={editTable} className="h-[440px] rounded-b-md" />
        </Section>

        <div className={cn('grid gap-3', wide ? 'grid-cols-2' : 'grid-cols-1')}>
          <Section title="Checks" meta="What could go wrong when the database changes">
            <div className="flex flex-col gap-1.5 p-3">
              {!data.checks.length && (
                <Banner tone="ok">{!touchesData ? 'Nothing to check: the database stays as it is.' : onlyNewTables ? 'Nothing risky. A new table has no rows to lose.' : 'Nothing risky. Every new field has a value for the rows that already exist.'}</Banner>
              )}
              {data.checks.map((w) => {
                const from = plan.items.find((i) => data.perItem.get(i.id)?.includes(w));
                return <Banner key={w} tone="warn" title={from?.title}>{w}</Banner>;
              })}
            </div>
          </Section>
          <Section title="Impact" meta="What each changed table reaches">
            <div className="flex flex-col p-1">
              {!data.tables.length && <p className="p-2 text-xs text-muted">No table is touched, so no API, screen or test is affected through the data.</p>}
              {data.tables.map((t) => (
                <div key={t.table} className="grid grid-cols-[64px_1fr] gap-x-2 gap-y-1 border-t border-line p-2 text-xs first:border-t-0">
                  <div className="col-span-2 font-mono font-semibold text-ink">{t.table}</div>
                  <div className="text-muted">APIs</div>
                  <div className="flex flex-wrap gap-x-3 gap-y-0.5">{t.apis.length ? t.apis.map((a) => <ApiLink key={a} id={a} />) : <span className="text-faint">none yet</span>}</div>
                  <div className="text-muted">Screens</div>
                  <div className="flex flex-wrap gap-x-3 gap-y-0.5">{t.routes.length ? t.routes.map((r) => <ScreenLink key={r} route={r} />) : <span className="text-faint">none yet</span>}</div>
                  <div className="text-muted">Tests</div>
                  <div className="flex flex-wrap gap-x-3 gap-y-0.5">{t.tests.length ? t.tests.map((id) => <TestLink key={id} id={id} title={planned.spec.tests[id]?.title} />) : <span className="text-faint">none yet</span>}</div>
                </div>
              ))}
            </div>
          </Section>
        </div>

        <Section title="Migration preview" meta={data.migrations.length ? `${plural(data.migrations.length, 'step')} from the database of today to the planned one. Read-only: it runs when the plan is built.` : 'No migration is needed.'}>
          {!!data.migrations.length && (
            <ol className="flex flex-col gap-3 p-3">
              {data.migrations.map((m, i) => (
                <li key={m.id} className="flex flex-col gap-1.5">
                  <div className="flex flex-wrap items-center gap-2 text-sm">
                    <span className="grid size-[18px] place-items-center rounded-full bg-panel-3 text-2xs font-medium text-muted">{i + 1}</span>
                    <span className="font-medium text-ink">{m.title}</span>
                    {m.destructive ? <Badge tone="bad" icon={TriangleAlert}>Deletes data</Badge> : <Badge tone="ok">Keeps all data</Badge>}
                  </div>
                  <CodeBlock code={m.sql.join('\n')} title="SQL" />
                  {m.warnings.map((w) => <div key={w} className="flex items-start gap-1.5 text-xs text-warn-ink"><TriangleAlert className="mt-px size-3.5 shrink-0" aria-hidden />{w}</div>)}
                </li>
              ))}
            </ol>
          )}
        </Section>

        <Section title="Quick screens" meta={data.screens.length ? 'How the app should look once the plan is built, at desktop and phone size.' : 'No screen looks different in this plan yet.'}>
          {!!data.screens.length && (
            <div className="flex flex-col gap-4 p-3">
              {data.screens.map((r) => (
                <div key={r} className="flex flex-col gap-1.5">
                  <div className="flex flex-wrap items-baseline gap-2">
                    <span className="text-sm font-medium text-ink">{planned.spec.routes[r]?.title ?? r}</span>
                    <ScreenLink route={r} />
                    {!now.spec.routes[r] && <Badge tone="ok">New page</Badge>}
                    <span className="text-xs text-muted">{plan.items.filter((i) => (i.layer === 'screen' || i.layer === 'route') && i.target === r).map((i) => i.title).join(' · ')}</span>
                  </div>
                  <div className="flex flex-wrap items-start gap-3">
                    <Still world={planned} route={r} viewport="desktop" width={quick} label={`${r} planned, desktop`} />
                    <Still world={planned} route={r} viewport="phone" width={Math.round(quick * 0.288)} label={`${r} planned, phone`} />
                  </div>
                </div>
              ))}
            </div>
          )}
        </Section>
      </div>

      {table !== undefined && <TableDialog table={table || undefined} onClose={() => setTable(undefined)} />}
      {adding && <AddItemDialog layer={adding} onClose={() => setAdding(null)} />}
      {editItem && <EditItemDialog item={editItem} onClose={() => setEditing(null)} />}
    </div>
  );
}
