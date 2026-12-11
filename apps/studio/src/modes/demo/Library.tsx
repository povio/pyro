/**
 * The demo library: every demo on this branch, by folder, with search, a status filter and a sort.
 * The whole Demos view while no demo is open. Folder, status, search and sort are in the address.
 */
import { useLayoutEffect, useMemo, useState } from 'react';
import { ChevronRight, Ellipsis, FileCode2, Folder, FolderOpen, Footprints, Plus, Presentation, SearchX, Undo2 } from 'lucide-react';
import { VIEWPORTS } from '@/model/types';
import type { Demo } from '@/model/types';
import { useHere } from '@/shell/here';
import { A, currentRoute, setParams, useRoute } from '@/shell/router';
import { useWorld } from '@/shell/world';
import { DEMO_FILE } from '@/sim/world/base';
import { Badge, Button, EmptyState, IconButton, ListRow, Menu, SearchInput, SectionTitle, Select, SplitPane, Tooltip } from '@/ui';
import { setUi, useUi } from '@/store';
import { StatusMenu, DemoDialogs, demoMenu, useDemoActions } from './edits';
import type { DemoDialog } from './edits';
import { Still, useAppSpec } from './frame';
import { STATUSES, foldersOf, screenTitle, screensOf, speakingSeconds, stateOf, demoChange, viewportOf, walkDemo } from './model';

type Sort = 'name' | 'folder' | 'status' | 'steps' | 'changed';
const SORTS: { value: Sort; label: string }[] = [
  { value: 'name', label: 'Name' },
  { value: 'folder', label: 'Folder' },
  { value: 'status', label: 'Status' },
  { value: 'steps', label: 'Most steps' },
  { value: 'changed', label: 'Changed here first' },
];
const STATUS_ORDER: Record<Demo['status'], number> = { draft: 0, ready: 1, published: 2 };

const FILTERS = ['folder', 'status', 'q', 'sort'] as const;
type Filters = Partial<Record<(typeof FILTERS)[number], string>>;
const NO_FILTERS: Filters = {};
const filtersIn = (params: Record<string, string>): Filters => Object.fromEntries(FILTERS.filter((k) => params[k]).map((k) => [k, params[k]]));

export function Library() {
  const { ctx, projectId } = useHere();
  const route = useRoute();
  // The filters are in the address, and remembered: coming back from a demo (or from another mode) finds them as they were left.
  const uiKey = `demo.filters.${projectId}`;
  const remembered = useUi<Filters>(uiKey, NO_FILTERS);
  useLayoutEffect(() => {
    const here = filtersIn(route.params);
    if (Object.keys(here).length) setUi(uiKey, here);
    else if (Object.keys(remembered).length) setParams(remembered);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const setFilter = (patch: Filters) => {
    setParams(patch);
    const next = filtersIn(currentRoute().params);
    setUi(uiKey, Object.keys(next).length ? next : undefined);
  };
  const clearFilters = () => setFilter({ folder: undefined, status: undefined, q: undefined });
  const world = useWorld('built');
  const spec = useAppSpec(world.spec);
  const actions = useDemoActions();
  const [dialog, setDialog] = useState<DemoDialog>(null);
  const left = useUi('demo.library', 232);

  const demos = useMemo(() => Object.values(ctx.spec.studio.demos), [ctx.spec.studio.demos]);
  const folders = useMemo(() => foldersOf(demos), [demos]);
  const folder = route.params.folder && folders.includes(route.params.folder) ? route.params.folder : '';
  const status = STATUSES.find((s) => s.value === route.params.status)?.value ?? '';
  const sort = SORTS.find((s) => s.value === route.params.sort)?.value ?? 'name';
  const q = route.params.q ?? '';

  const changed = useMemo(() => Object.fromEntries(demos.map((t) => [t.id, demoChange(ctx, t.id)])), [demos, ctx]);
  const removed = useMemo(() => Object.values(ctx.now.studio.demos).filter((t) => !ctx.spec.studio.demos[t.id]), [ctx.now.studio.demos, ctx.spec.studio.demos]);

  const shown = useMemo(() => {
    const words = q.toLowerCase().split(/\s+/).filter(Boolean);
    const hay = (t: Demo) => [t.name, t.folder, t.description ?? '', ...t.steps.flatMap((s) => [s.title, s.narration, screenTitle(ctx.spec, s.route)])].join(' ').toLowerCase();
    const list = demos.filter((t) => (!folder || t.folder === folder) && (!status || t.status === status) && (!words.length || words.every((w) => hay(t).includes(w))));
    const by: Record<Sort, (a: Demo, b: Demo) => number> = {
      name: (a, b) => a.name.localeCompare(b.name),
      folder: (a, b) => a.folder.localeCompare(b.folder) || a.name.localeCompare(b.name),
      status: (a, b) => STATUS_ORDER[b.status] - STATUS_ORDER[a.status] || a.name.localeCompare(b.name),
      steps: (a, b) => b.steps.length - a.steps.length || a.name.localeCompare(b.name),
      changed: (a, b) => Number(!!changed[b.id]) - Number(!!changed[a.id]) || a.name.localeCompare(b.name),
    };
    return [...list].sort(by[sort]);
  }, [demos, folder, status, q, sort, changed, ctx.spec]);

  const countIn = (f: string) => demos.filter((t) => (!f || t.folder === f) && (!status || t.status === status)).length;
  const countOf = (s: string) => demos.filter((t) => (!folder || t.folder === folder) && (!s || t.status === s)).length;
  const filtered = !!(folder || status || q);

  return (
    <>
      <SplitPane className="min-h-0 flex-1" size={left} onResize={(n) => setUi('demo.library', n)} defaultSize={232} min={200} max={340} label="Resize the folders pane">
        <aside className="flex min-h-0 flex-col bg-panel" aria-label="Demo folders">
          <div className="min-h-0 flex-1 overflow-auto scroll-thin p-2">
            <SectionTitle className="px-2 pb-1">Folders</SectionTitle>
            <ListRow dense icon={Presentation} title="All demos" trailing={countIn('')} selected={!folder} onClick={() => setFilter({ folder: undefined })} aria-label={`All demos, ${countIn('')}`} />
            {folders.map((f) => (
              <ListRow key={f} dense icon={folder === f ? FolderOpen : Folder} title={f} trailing={countIn(f)} selected={folder === f} onClick={() => setFilter({ folder: f })} aria-label={`Folder ${f}, ${countIn(f)}`} />
            ))}
            <SectionTitle className="px-2 pb-1 pt-4">Status</SectionTitle>
            <ListRow dense title="Any status" trailing={countOf('')} selected={!status} onClick={() => setFilter({ status: undefined })} aria-label={`Any status, ${countOf('')}`} />
            {STATUSES.map((s) => (
              <ListRow key={s.value} dense title={<Badge tone={s.tone} dot>{s.label}</Badge>} trailing={countOf(s.value)} selected={status === s.value} onClick={() => setFilter({ status: s.value })} aria-label={`Status ${s.label}, ${countOf(s.value)}`} />
            ))}
          </div>
          <p className="shrink-0 border-t border-line px-4 py-3 text-xs text-muted">
            Demos are files in <span className="font-mono text-2xs">.pyro-studio/demos/</span> on <span className="font-mono text-2xs">{ctx.workspace.branch}</span>. They change with the branch.
          </p>
        </aside>

        <section className="flex min-h-0 flex-col bg-bg" aria-label="Demos">
          <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line bg-panel px-3">
            <h2 className="mr-1 flex items-baseline gap-2 truncate text-base font-semibold">
              {folder || 'All demos'}
              <span className="text-xs font-normal text-muted">{shown.length === demos.length ? `${demos.length}` : `${shown.length} of ${demos.length}`}</span>
            </h2>
            <span className="flex-1" />
            <SearchInput className="w-60" value={q} onValueChange={(v) => setFilter({ q: v || undefined })} placeholder="Search demos" />
            <Select variant="ghost" aria-label="Sort demos" value={sort} onChange={(v) => setFilter({ sort: v === 'name' ? undefined : v })} options={SORTS.map((s) => ({ value: s.value, label: `Sort: ${s.label}` }))} />
            <Button variant="primary" icon={Plus} onClick={() => setDialog({ kind: 'new', folder: folder || undefined })}>New demo</Button>
          </div>

          <div className="min-h-0 flex-1 overflow-auto scroll-thin">
            {shown.length === 0 && !(demos.length === 0 && removed.length > 0) ? (
              demos.length === 0 ? (
                <EmptyState className="h-full" icon={Footprints} title="No demos on this branch" text="A demo walks someone through the app step by step, with narration. It can be played live or exported as a video." action={<Button variant="primary" icon={Plus} onClick={() => setDialog({ kind: 'new' })}>New demo</Button>} />
              ) : (
                <EmptyState className="h-full" icon={SearchX} title="No demo matches" text="Try another folder, status or search." action={<Button onClick={clearFilters}>Show all demos</Button>} />
              )
            ) : (
              <ul className="mx-auto flex max-w-[1180px] flex-col gap-2 p-4" aria-label="Demos">
                {shown.map((demo) => (
                  <DemoRow key={demo.id} demo={demo} change={changed[demo.id]} spec={spec} rows={world.rows} actions={actions} menu={demoMenu(demo, demos, actions, setDialog)} />
                ))}
                {filtered && shown.length < demos.length && (
                  <li className="px-1 pt-1 text-xs text-muted">
                    {demos.length - shown.length} more {demos.length - shown.length === 1 ? 'demo is' : 'demos are'} hidden by the filters.{' '}
                    <button type="button" className="text-blue-ink hover:underline" onClick={clearFilters}>Show all</button>
                  </li>
                )}
                {removed.length > 0 && (
                  <li className="mt-1 rounded-md border border-dashed border-line-strong px-3 py-2.5" aria-label="Removed on this branch">
                    <div className="text-xs font-medium text-muted">Removed on this branch. {ctx.project.baseBranch} still has {removed.length === 1 ? 'it' : 'them'}.</div>
                    {removed.map((t) => (
                      <div key={t.id} className="mt-1.5 flex items-center gap-2" data-removed-demo={t.id}>
                        <Footprints className="size-3.5 shrink-0 text-faint" aria-hidden />
                        <span className="min-w-0 flex-1 truncate text-sm">
                          <span className="font-medium text-ink">{t.name}</span>
                          <span className="text-muted"> · {t.folder} · {t.steps.length === 1 ? '1 step' : `${t.steps.length} steps`}</span>
                        </span>
                        <Button size="sm" icon={Undo2} aria-label={`Restore ${t.name} from ${ctx.project.baseBranch}`} onClick={() => void actions.restore(t)}>Restore from {ctx.project.baseBranch}</Button>
                      </div>
                    ))}
                  </li>
                )}
              </ul>
            )}
          </div>
        </section>
      </SplitPane>
      <DemoDialogs dialog={dialog} onClose={() => setDialog(null)} demos={demos} actions={actions} />
    </>
  );
}

function DemoRow({ demo, change, spec, rows, actions, menu }: { demo: Demo; change: 'new' | 'changed' | null; spec: ReturnType<typeof useAppSpec>; rows: ReturnType<typeof useWorld>['rows']; actions: ReturnType<typeof useDemoActions>; menu: ReturnType<typeof demoMenu> }) {
  const first = demo.steps[0];
  const start = useMemo(() => (first ? walkDemo(spec, rows, [first])[0].start : undefined), [spec, rows, first]);
  const screens = screensOf(demo);
  const seconds = demo.steps.reduce((n, s) => n + speakingSeconds(s.narration), 0);
  const sizes = [...new Set(demo.steps.map((s) => viewportOf(s)))].filter((v) => v !== 'desktop');
  return (
    <li className="group relative flex items-center gap-3 rounded-md border border-line bg-panel p-2.5 pr-2 hover:border-line-strong">
      {first && start ? (
        <Still spec={spec} rows={rows} route={first.route} state={stateOf(first)} viewport={viewportOf(first)} moment={start} width={112} height={70} />
      ) : (
        <div aria-hidden className="flex h-[70px] w-28 shrink-0 items-center justify-center rounded-xs border border-dashed border-line-strong text-faint"><Footprints className="size-4" /></div>
      )}
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <div className="flex min-w-0 items-center gap-2">
          {/* The link covers the row, so the whole row opens the demo. */}
          <A to={{ sub: [demo.id], params: {} }} className="truncate text-base font-semibold text-ink after:absolute after:inset-0 after:rounded-md hover:underline focus-visible:outline-none focus-visible:after:outline-2 focus-visible:after:outline-blue">
            {demo.name}
          </A>
          {change && (
            <Tooltip content={change === 'new' ? 'This demo is new on this branch.' : 'This demo differs here from the one this branch started from.'}>
              <span className="relative z-10"><Badge tone="warn">{change === 'new' ? 'New here' : 'Changed here'}</Badge></span>
            </Tooltip>
          )}
        </div>
        <div className="flex min-w-0 items-center gap-1.5 text-xs text-muted">
          <Folder className="size-3 shrink-0" aria-hidden />
          <span className="truncate">{demo.folder}</span>
          <span aria-hidden className="text-faint">·</span>
          <span className="shrink-0">{demo.steps.length === 1 ? '1 step' : `${demo.steps.length} steps`}</span>
          {seconds > 0 && (
            <>
              <span aria-hidden className="text-faint">·</span>
              <span className="shrink-0">{seconds} s of narration</span>
            </>
          )}
          {sizes.map((v) => <span key={v} className="shrink-0 rounded-xs border border-line px-1 text-2xs">{VIEWPORTS[v].label}</span>)}
        </div>
        <div className="flex min-w-0 items-center gap-1 text-xs text-muted" aria-label={`Screens: ${screens.map((r) => screenTitle(spec, r)).join(', ')}`}>
          {screens.length === 0 && <span className="text-faint">No steps yet</span>}
          {screens.map((r, i) => (
            <span key={r} className="flex min-w-0 items-center gap-1">
              {i > 0 && <ChevronRight className="size-3 shrink-0 text-faint" aria-hidden />}
              <span className={r in spec.routes ? 'truncate' : 'truncate text-bad-ink'}>{screenTitle(spec, r)}</span>
            </span>
          ))}
        </div>
      </div>
      <span className="hidden min-w-0 max-w-64 shrink items-center gap-1 truncate font-mono text-2xs text-faint xl:flex" title={DEMO_FILE(demo.id)}>
        <FileCode2 className="size-3 shrink-0" aria-hidden />
        <span className="truncate">{DEMO_FILE(demo.id)}</span>
      </span>
      <div className="relative z-10 flex shrink-0 items-center gap-1.5">
        <StatusMenu demo={demo} actions={actions} />
        <Menu aria-label={`Actions for ${demo.name}`} placement="bottom-end" trigger={<IconButton label={`Actions for ${demo.name}`} icon={Ellipsis} variant="ghost" tooltip={false} />} items={menu} />
      </div>
    </li>
  );
}
