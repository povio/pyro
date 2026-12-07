/**
 * The projects home (`#/`): your projects with the live facts of their workspaces, and the way
 * to add one. It looks at everything, so it is outside any project and any workspace.
 */
import { useMemo, useRef, useState } from 'react';
import { Ellipsis, FolderPlus, FolderSearch, Pencil, Plus, Trash } from 'lucide-react';
import type { Project } from '@/model/types';
import { useSpotlightSource } from '@/shell/api';
import { DemoMenu } from '@/shell/DemoMenu';
import { SpotlightButton } from '@/shell/SpotlightButton';
import { setUi, useStudio, useUi } from '@/store';
import * as actions from '@/store/actions';
import { Button, EmptyState, IconButton, Kbd, Logo, Menu, SearchInput, SectionTitle, Select, confirm, toast, useHotkey } from '@/ui';
import { AccountStrip } from './Accounts';
import { AddProject } from './AddProject';
import { NameDialog } from './NameDialog';
import type { NameRequest } from './NameDialog';
import { ProjectCard } from './ProjectCard';

type Sort = 'opened' | 'name';
const SORT_KEY = 'home.sort';

export default function HomeMode() {
  const projects = useStudio((s) => s.projects);
  const order = useStudio((s) => s.projectOrder);
  const groups = useStudio((s) => s.groups);
  const sort = useUi<Sort>(SORT_KEY, 'opened');
  const [query, setQuery] = useState('');
  const [adding, setAdding] = useState<{ group?: string } | null>(null);
  const [naming, setNaming] = useState<NameRequest | null>(null);
  const search = useRef<HTMLDivElement | null>(null);
  // One "now" per visit, so "Opened 2 days ago" does not tick while you look at it.
  const [now] = useState(() => Date.now());

  useHotkey('/', () => search.current?.querySelector('input')?.focus());
  useSpotlightSource('home', () => [
    { id: 'home:add', group: 'Actions', title: 'Add project', hint: 'Folder, GitHub or Robodev', icon: <Plus className="size-3.5" aria-hidden />, keywords: 'new clone open create repository', run: () => setAdding({}) },
    { id: 'home:group', group: 'Actions', title: 'New group', hint: 'A place to file projects under', icon: <FolderPlus className="size-3.5" aria-hidden />, keywords: 'folder', run: () => newGroup() },
  ], [groups]);

  const all = useMemo(() => order.map((id) => projects[id]).filter((p): p is Project => !!p), [order, projects]);
  const shown = useMemo(() => {
    const q = query.trim().toLowerCase();
    const list = q ? all.filter((p) => `${p.name} ${p.repo} ${p.stack.join(' ')} ${p.group ?? ''}`.toLowerCase().includes(q)) : all;
    return [...list].sort((a, b) => (sort === 'name' ? a.name.localeCompare(b.name) : b.openedAt - a.openedAt));
  }, [all, query, sort]);
  const ungrouped = shown.filter((p) => !p.group || !groups.includes(p.group));
  const searching = !!query.trim();

  // ── groups
  const groupTaken = (name: string, except?: string) => (groups.some((g) => g.toLowerCase() === name.toLowerCase() && g !== except) ? `There is already a group called ${name}.` : undefined);
  function newGroup(then?: (name: string) => void): void {
    setNaming({
      title: 'New group', label: 'Name', initial: '', confirmLabel: 'Add group', placeholder: 'Client work', check: (name) => groupTaken(name),
      onSubmit: (name) => {
        if (!actions.addGroup(name)) return;
        if (then) then(name);
        else toast(`Added the group ${name}.`, { tone: 'ok' });
      },
    });
  }
  const renameGroup = (group: string) =>
    setNaming({
      title: 'Rename group', label: 'Name', initial: group, confirmLabel: 'Rename', check: (name) => groupTaken(name, group),
      onSubmit: (name) => { if (actions.renameGroup(group, name)) toast(`Renamed ${group} to ${name}.`, { tone: 'ok' }); },
    });
  const removeGroup = async (group: string) => {
    const count = all.filter((p) => p.group === group).length;
    if (!(await confirm({ title: `Remove the group ${group}?`, body: count ? `Its ${count === 1 ? 'project stays' : `${count} projects stay`} in Studio, without a group.` : 'It has no projects.', confirmLabel: 'Remove group', tone: 'danger' }))) return;
    if (actions.removeGroup(group)) toast(`Removed the group ${group}.`);
  };

  // ── projects
  const rename = (p: Project) =>
    setNaming({
      title: 'Rename project', label: 'Name', initial: p.name, confirmLabel: 'Rename',
      check: (name) => (all.some((x) => x.id !== p.id && x.name.toLowerCase() === name.toLowerCase()) ? `There is already a project called ${name}.` : undefined),
      onSubmit: (name) => { if (actions.renameProject(p.id, name)) toast(`Renamed ${p.name} to ${name}.`, { tone: 'ok' }); },
    });
  const move = (p: Project, group: string | undefined) => {
    if ((p.group ?? undefined) === group) return;
    if (actions.setProjectGroup(p.id, group)) toast(group ? `Moved ${p.name} to ${group}.` : `${p.name} is no longer in a group.`, { tone: 'ok' });
  };
  const remove = async (p: Project) => {
    const unsaved = Object.values(p.workspaces).reduce((n, w) => n + w.working.length, 0);
    const ok = await confirm({
      title: `Remove ${p.name} from Studio?`,
      body: (
        <>
          Its folder <span className="font-mono text-xs">{p.folder}</span> and its repository stay as they are, and you can add it again.
          {unsaved > 0 && <span className="mt-1.5 block text-bad-ink">{unsaved} unsaved {unsaved === 1 ? 'change' : 'changes'} in Studio will be lost.</span>}
        </>
      ),
      confirmLabel: 'Remove project',
      tone: 'danger',
    });
    if (ok && actions.removeProject(p.id)) toast(`Removed ${p.name} from Studio.`);
  };

  const card = (p: Project) => (
    <ProjectCard key={p.id} project={p} groups={groups} now={now} onRename={rename} onMove={move} onNewGroup={(x) => newGroup((name) => move(x, name))} onRemove={remove} />
  );
  const grid = 'grid grid-cols-[repeat(auto-fill,minmax(318px,1fr))] gap-3.5';

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {/* The one bar of the projects home. It sits where the project top bar sits, so the logo and the avatar do not move when a project opens. */}
      <header className="flex h-11 shrink-0 items-center gap-1.5 border-b border-line bg-panel pl-3 pr-2.5">
        <Logo size={22} wordmark />
        <div ref={search} className="ml-3 w-72 min-w-40 shrink">
          <SearchInput value={query} onValueChange={setQuery} placeholder="Search projects" hint={<Kbd>/</Kbd>} />
        </div>
        <span className="min-w-0 flex-1" />
        <AccountStrip />
        <Button variant="primary" icon={Plus} onClick={() => setAdding({})} className="mx-1.5">Add project</Button>
        <SpotlightButton />
        <DemoMenu />
      </header>

      <main className="min-h-0 flex-1 overflow-auto scroll-thin">
        <div className="mx-auto flex max-w-[1200px] flex-col gap-6 px-6 pb-12 pt-6">
          {all.length === 0 ? (
            <EmptyState
              className="mt-16"
              icon={FolderSearch}
              title="No projects yet"
              text="A project is an app's repository, opened in Studio. Open a folder, clone from GitHub or pick a Robodev project."
              action={<Button variant="primary" icon={Plus} onClick={() => setAdding({})}>Add project</Button>}
            />
          ) : (
            <>
              <div className="flex items-center gap-2">
                <h1 className="text-xl font-semibold tracking-tight text-ink">Projects</h1>
                <span className="text-sm text-muted tnum">{searching ? `${shown.length} of ${all.length}` : all.length}</span>
                <span className="flex-1" />
                <Select<Sort>
                  size="sm"
                  variant="ghost"
                  aria-label="Sort projects"
                  value={sort}
                  onChange={(v) => setUi(SORT_KEY, v)}
                  options={[{ value: 'opened', label: 'Last opened first' }, { value: 'name', label: 'By name' }]}
                  placement="bottom-end"
                />
                <Button size="sm" icon={FolderPlus} onClick={() => newGroup()}>New group</Button>
              </div>

              {searching && shown.length === 0 && (
                <EmptyState
                  icon={FolderSearch}
                  title={`No project matches "${query.trim()}"`}
                  text="Search looks at names, repositories, stacks and groups."
                  action={<Button onClick={() => setQuery('')}>Clear search</Button>}
                />
              )}

              {ungrouped.length > 0 && (
                <section aria-label="Projects without a group" className="flex flex-col gap-2.5">
                  {groups.length > 0 && <SectionTitle level={2} meta={ungrouped.length}>No group</SectionTitle>}
                  <div className={grid}>{ungrouped.map(card)}</div>
                </section>
              )}

              {groups.map((group) => {
                const list = shown.filter((p) => p.group === group);
                if (searching && !list.length) return null;
                return (
                  <section key={group} aria-label={group} className="flex flex-col gap-2.5">
                    <SectionTitle
                      level={2}
                      meta={list.length}
                      actions={
                        <>
                          <IconButton label={`Add a project to ${group}`} icon={Plus} size="sm" onClick={() => setAdding({ group })} />
                          <Menu
                            placement="bottom-end"
                            aria-label={`${group} group menu`}
                            trigger={<IconButton label={`More for the group ${group}`} icon={Ellipsis} size="sm" tooltip={false} />}
                            items={[
                              { label: 'Rename group', icon: Pencil, onSelect: () => renameGroup(group) },
                              { label: 'Remove group', icon: Trash, danger: true, onSelect: () => void removeGroup(group) },
                            ]}
                          />
                        </>
                      }
                    >
                      {group}
                    </SectionTitle>
                    {list.length ? (
                      <div className={grid}>{list.map(card)}</div>
                    ) : (
                      <div className="rounded-md border border-dashed border-line-strong px-4 py-5 text-center text-sm text-muted">
                        No projects in {group} yet. Move one here from its menu, or add a new one.
                      </div>
                    )}
                  </section>
                );
              })}
            </>
          )}
        </div>
      </main>

      {adding && <AddProject onClose={() => setAdding(null)} defaultGroup={adding.group} />}
      <NameDialog request={naming} onClose={() => setNaming(null)} />
    </div>
  );
}
