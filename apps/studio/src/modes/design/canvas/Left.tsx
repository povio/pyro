/**
 * The left pane: the pages of this branch, and for the selected screen its
 * element tree (it follows the state of the frame you picked) together with its states.
 */
import { useMemo, useState } from 'react';
import { Copy, Ellipsis, EyeOff, File, Image as ImageIcon, LayoutGrid, List, Menu as MenuIcon, Pencil, Plus, RectangleHorizontal, Square, Tag as TagIcon, TextCursorInput, Trash2, Type } from 'lucide-react';
import { VIEWPORTS } from '@/model/types';
import type { AppSpec, CanvasPage, NodeId, ScreenFrame, StateDef, StateId, Viewport } from '@/model/types';
import { findAll, initialMoment, nameOf, nodeMeta, render, statesFor } from '@/sim/app';
import type { LayerNode, NodeKind } from '@/sim/app';
import type { Rows } from '@/shell/world';
import { Button, Checkbox, ColorField, DEFAULT_SWATCHES, Dialog, Field, IconButton, Input, Menu, ScrollArea, SectionTitle, Segmented, Select, Tree, cn } from '@/ui';
import type { IconLike, TreeNode } from '@/ui';

const KIND_ICON: Record<NodeKind, IconLike> = { text: Type, button: RectangleHorizontal, card: Square, grid: LayoutGrid, badge: TagIcon, input: TextCursorInput, section: Square, image: ImageIcon, list: List, nav: MenuIcon };

export interface LeftProps {
  spec: AppSpec;
  pages: CanvasPage[];
  pageId: string | undefined;
  onPage(id: string): void;
  onAddPage(): void;
  onRenamePage(id: string, name: string): void;
  onDuplicatePage(id: string): void;
  onRemovePage(id: string): void;
  screen: ScreenFrame | undefined;
  cell: { state: StateId; viewport: Viewport } | undefined;
  tree: LayerNode[];
  node: NodeId | undefined;
  onNode(id: NodeId): void;
  onHover(id: NodeId | null): void;
  onStates(states: StateId[]): void;
  onNewState(): void;
}

export function Left(p: LeftProps) {
  const [renaming, setRenaming] = useState<string | null>(null);
  const [collapsed, setCollapsed] = useState<string[]>([]);
  const { nodes, ids, has } = useMemo(() => {
    const all: string[] = [];
    const found = new Set<string>();
    const map = (l: LayerNode): TreeNode => {
      found.add(l.id);
      if (l.children.length) all.push(l.id);
      return { id: l.id, label: <span className={cn(l.hidden && 'text-faint')}>{l.label}</span>, text: l.label, icon: KIND_ICON[l.kind], trailing: l.hidden ? <EyeOff className="size-3 text-faint" aria-label="Hidden" /> : undefined, children: l.children.map(map) };
    };
    return { nodes: p.tree.map(map), ids: all, has: found };
  }, [p.tree]);
  const stateIds = p.screen ? statesFor(p.spec, p.screen.route) : [];
  const title = p.screen ? (p.spec.routes[p.screen.route]?.title ?? p.screen.route) : '';

  return (
    <aside className="flex w-60 shrink-0 flex-col border-r border-line bg-panel" aria-label="Pages and layers">
      <div className="shrink-0 border-b border-line px-2 pb-2 pt-1.5">
        <SectionTitle className="px-1" actions={<IconButton size="sm" label="Add page" icon={Plus} onClick={p.onAddPage} />}>Pages</SectionTitle>
        <div className="flex max-h-44 flex-col overflow-auto scroll-thin" role="list" aria-label="Pages">
          {p.pages.map((pg) => (
            <div key={pg.id} role="listitem" className={cn('group flex h-7 shrink-0 items-center gap-1.5 rounded-sm pl-2 pr-0.5', pg.id === p.pageId ? 'bg-blue-soft' : 'hover:bg-hover')}>
              <File className={cn('size-3.5 shrink-0', pg.id === p.pageId ? 'text-blue-ink' : 'text-muted')} aria-hidden />
              {renaming === pg.id ? (
                <input
                  autoFocus
                  aria-label="Page name"
                  defaultValue={pg.name}
                  onFocus={(e) => e.target.select()}
                  onBlur={(e) => {
                    setRenaming(null);
                    const name = e.target.value.trim();
                    if (name && name !== pg.name) p.onRenamePage(pg.id, name);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') (e.target as HTMLInputElement).blur();
                    if (e.key === 'Escape') setRenaming(null);
                  }}
                  className="h-5 min-w-0 flex-1 rounded-xs border border-blue bg-field px-1 text-sm outline-none"
                />
              ) : (
                <button type="button" aria-current={pg.id === p.pageId ? 'page' : undefined} onClick={() => p.onPage(pg.id)} onDoubleClick={() => setRenaming(pg.id)} className="min-w-0 flex-1 truncate text-left text-sm">
                  {pg.name}
                </button>
              )}
              <span className="shrink-0 text-2xs text-faint tnum group-hover:hidden">{pg.frames.length}</span>
              <Menu
                placement="bottom-end"
                aria-label={`Page ${pg.name}`}
                items={[
                  { label: 'Rename', icon: Pencil, onSelect: () => setRenaming(pg.id) },
                  { label: 'Duplicate', icon: Copy, onSelect: () => p.onDuplicatePage(pg.id) },
                  { type: 'separator' },
                  { label: 'Delete', icon: Trash2, danger: true, disabled: p.pages.length < 2, onSelect: () => p.onRemovePage(pg.id) },
                ]}
                trigger={<IconButton size="sm" label={`Page options: ${pg.name}`} icon={Ellipsis} tooltip={false} className="hidden group-hover:inline-flex data-[open]:inline-flex" />}
              />
            </div>
          ))}
        </div>
      </div>

      <ScrollArea className="min-h-0 flex-1">
        {!p.screen ? (
          <p className="px-3 py-3 text-xs text-muted">Select a screen to see its layers and states.</p>
        ) : (
          <>
            <div className="px-2 pt-2">
              <SectionTitle className="px-1" meta={p.cell ? `${p.spec.studio.states[p.cell.state]?.name ?? p.cell.state} · ${VIEWPORTS[p.cell.viewport].label}` : undefined}>Layers · {title}</SectionTitle>
              <Tree aria-label="Layers" nodes={nodes} selected={p.node ?? null} onSelect={(id) => p.onNode(id)} onHover={p.onHover} expanded={ids.filter((id) => !collapsed.includes(id))} onExpandedChange={(open) => setCollapsed(ids.filter((id) => !open.includes(id)))} />
              {p.node && !has.has(p.node) && (
                <div className="mt-1 flex h-7 items-center gap-1.5 rounded-sm bg-panel-2 px-2 text-xs text-muted">
                  <EyeOff className="size-3.5 shrink-0" aria-hidden />
                  <span className="truncate">{nodeMeta(p.node).label} is not in this state</span>
                </div>
              )}
            </div>
            <div className="mt-3 border-t border-line px-2 pb-3 pt-2">
              <SectionTitle className="px-1" actions={<IconButton size="sm" label="New state" icon={Plus} onClick={p.onNewState} />}>States · {title}</SectionTitle>
              <div className="flex flex-col" role="list" aria-label="States">
                {stateIds.map((id) => {
                  const st = p.spec.studio.states[id];
                  const shown = p.screen!.states.includes(id);
                  return (
                    <div key={id} role="listitem" title={st?.description} className="flex min-h-7 items-center gap-2 rounded-sm px-2 hover:bg-hover">
                      <span className="size-2 shrink-0 rounded-full" style={{ background: st?.color ?? DEFAULT_SWATCHES[2] }} />
                      <span className="min-w-0 flex-1 truncate text-sm">{st?.name ?? id}</span>
                      <Checkbox aria-label={`Show ${st?.name ?? id} on the canvas`} checked={shown} disabled={shown && p.screen!.states.length === 1} onChange={(on) => p.onStates(on ? [...p.screen!.states, id] : p.screen!.states.filter((x) => x !== id))} />
                    </div>
                  );
                })}
              </div>
            </div>
          </>
        )}
      </ScrollArea>
    </aside>
  );
}

const slugOf = (s: string): string => s.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '');

/** "New state": a name, a colour and what it sets. Saved as a file in .pyro-studio/states on the branch. */
export function NewStateDialog({ spec, rows, route, onClose, onCreate }: { spec: AppSpec; rows: Rows; route: string; onClose(): void; onCreate(def: StateDef): void }) {
  const [name, setName] = useState('');
  const [color, setColor] = useState(DEFAULT_SWATCHES[11]);
  const [auth, setAuth] = useState<'screen' | 'signed-in' | 'signed-out'>('screen');
  const [api, setApi] = useState('none');
  const [answer, setAnswer] = useState<'empty' | 'error'>('empty');
  const [field, setField] = useState('none');
  const [value, setValue] = useState('');
  const apis = useMemo(() => Object.entries(spec.api).filter(([, a]) => a.usedBy.includes(route)), [spec.api, route]);
  const fields = useMemo(() => {
    const app = { spec, rows: rows as never, viewport: 'desktop' as const };
    return [...new Set(findAll(render(app, initialMoment(app, route)), (x) => x.field !== undefined).map(nameOf).filter(Boolean))];
  }, [spec, rows, route]);
  const id = slugOf(name);
  const taken = !!id && !!spec.studio.states[id];
  const create = () => {
    const def: StateDef = { id, name: name.trim(), color, routes: [route] };
    if (auth !== 'screen') def.vars = { auth };
    if (api !== 'none') def.mocks = [{ api, status: answer === 'error' ? 500 : 200, body: answer }];
    if (field !== 'none' && value) def.prefill = { [field]: value };
    onCreate(def);
  };
  return (
    <Dialog
      open
      onClose={onClose}
      size="sm"
      title="New state"
      description={`A situation ${spec.routes[route]?.title ?? route} can be in. It is saved on this branch and can be shown as a row.`}
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>Cancel</Button>
          <Button variant="primary" disabled={!id || taken} onClick={create}>Create state</Button>
        </>
      }
    >
      <div className="flex flex-col gap-3">
        <Field label="Name" error={taken ? 'A state with this name exists already.' : undefined}>
          <Input value={name} onValueChange={setName} placeholder="Trial ended" data-autofocus="" />
        </Field>
        <Field label="Colour">
          <ColorField value={color} onChange={setColor} />
        </Field>
        <Field label="Sign-in">
          <Segmented block value={auth} onChange={setAuth} options={[{ value: 'screen', label: 'As the screen' }, { value: 'signed-in', label: 'Signed in' }, { value: 'signed-out', label: 'Signed out' }]} />
        </Field>
        <Field label="A request answers differently">
          <div className="flex gap-2">
            <Select className="min-w-0 flex-1" value={api} onChange={setApi} options={[{ value: 'none', label: 'No request' }, ...apis.map(([k]) => ({ value: k, label: k }))]} />
            <Segmented value={answer} onChange={setAnswer} disabled={api === 'none'} options={[{ value: 'empty', label: 'Empty' }, { value: 'error', label: 'Error' }]} />
          </div>
        </Field>
        <Field label="A pre-filled field">
          <div className="flex gap-2">
            <Select className="min-w-0 flex-1" value={field} onChange={setField} options={[{ value: 'none', label: 'No field' }, ...fields.map((f) => ({ value: f, label: f }))]} />
            <Input className="min-w-0 flex-1" aria-label="Pre-filled value" value={value} onValueChange={setValue} placeholder="Value" disabled={field === 'none'} />
          </div>
        </Field>
      </div>
    </Dialog>
  );
}
