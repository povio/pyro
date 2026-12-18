/**
 * Changing demos. Every change is an edit at a path under ['studio', 'demos', ...] made through
 * the shell's guarded edit, so a workspace that cannot be edited offers the way to make it
 * editable (on main: start a branch) and carries the edit over.
 */
import { useCallback, useEffect, useMemo, useState } from 'react';
import { ChevronDown, Copy, FolderInput, FolderPlus, Pencil, Play, Trash2 } from 'lucide-react';
import type { ChangeInput, Demo } from '@/model/types';
import { useEdit } from '@/shell/api';
import { useHere } from '@/shell/here';
import { currentRoute, go } from '@/shell/router';
import { Badge, Button, Combobox, Dialog, Field, Input, Menu, confirm, toast } from '@/ui';
import type { MenuItem } from '@/ui';
import { STATUSES, asJson, demoPath, foldersOf, newDemoId, newStepId, statusOf } from './model';

/**
 * An edit that keeps you where you are. When it had to start a branch first, the shell moves you
 * to the new workspace; this brings back the demo and the step you were on, there.
 */
export function useGuardedEdit(): (input: ChangeInput | ChangeInput[], label?: string) => Promise<boolean> {
  const edit = useEdit();
  return useCallback(
    async (input, label) => {
      const before = currentRoute();
      const ok = await edit(input, label ? { label } : undefined);
      const after = currentRoute();
      if (ok && after.w !== before.w && after.project === before.project && after.mode === before.mode) go({ sub: before.sub, params: before.params }, { replace: true });
      return ok;
    },
    [edit],
  );
}

export type DemoDialog = { kind: 'new'; folder?: string } | { kind: 'rename'; id: string } | { kind: 'move'; id: string } | null;

export interface DemoActions {
  create(name: string, folder: string): Promise<void>;
  duplicate(demo: Demo): Promise<void>;
  remove(demo: Demo): Promise<void>;
  rename(demo: Demo, name: string): Promise<boolean>;
  setStatus(demo: Demo, status: Demo['status']): Promise<boolean>;
  moveTo(demo: Demo, folder: string): Promise<boolean>;
  /** Brings back a demo that was removed on this branch, as main has it. */
  restore(demo: Demo): Promise<void>;
}
export function useDemoActions(): DemoActions {
  const { ctx } = useHere();
  const edit = useGuardedEdit();
  const demos = ctx.spec.studio.demos;
  const before = ctx.now.studio.demos;
  const base = ctx.project.baseBranch;
  return useMemo<DemoActions>(
    () => ({
      async create(name, folder) {
        const id = newDemoId(demos, name, before);
        const demo: Demo = { id, name: name.trim(), folder: folder.trim() || 'Demos', status: 'draft', overlay: 'none', steps: [] };
        if (await edit({ path: demoPath(id), value: asJson(demo) }, `${demo.name} demo`)) go({ mode: 'demo', sub: [id], params: {} });
      },
      async duplicate(demo) {
        const name = `${demo.name} copy`;
        const id = newDemoId(demos, name, before);
        const steps = demo.steps.reduce<Demo['steps']>((all, s) => [...all, { ...s, id: newStepId(all) }], []);
        const copy: Demo = { ...demo, id, name, status: 'draft', steps };
        if (await edit({ path: demoPath(id), value: asJson(copy) }, `${name} demo`)) toast(`Duplicated as "${name}".`, { tone: 'ok', action: { label: 'Open', onClick: () => go({ mode: 'demo', sub: [id], params: {} }) } });
      },
      async remove(demo) {
        const ok = await confirm({ title: `Delete the demo "${demo.name}"?`, body: `Its file is removed from this branch when you save. ${demo.steps.length === 1 ? 'It has 1 step.' : `It has ${demo.steps.length} steps.`}`, confirmLabel: 'Delete demo', tone: 'danger' });
        if (!ok) return;
        if (await edit({ path: demoPath(demo.id), value: undefined }, `Remove ${demo.name} demo`)) {
          if (currentRoute().mode === 'demo' && currentRoute().sub[0] === demo.id) go({ sub: [], params: {} });
          toast(`Deleted "${demo.name}".`);
        }
      },
      rename: (demo, name) => (name.trim() && name.trim() !== demo.name ? edit({ path: demoPath(demo.id, 'name'), value: name.trim() }, `${name.trim()} demo`) : Promise.resolve(false)),
      setStatus: (demo, status) => (status === demo.status ? Promise.resolve(false) : edit({ path: demoPath(demo.id, 'status'), value: status }, `${demo.name} demo`)),
      moveTo: (demo, folder) => (folder.trim() && folder.trim() !== demo.folder ? edit({ path: demoPath(demo.id, 'folder'), value: folder.trim() }, `${demo.name} demo`) : Promise.resolve(false)),
      async restore(demo) {
        if (await edit({ path: demoPath(demo.id), value: asJson(demo), title: `Restore the demo "${demo.name}" from ${base}` }, `${demo.name} demo`)) toast(`Restored "${demo.name}" from ${base}.`, { tone: 'ok', action: { label: 'Open', onClick: () => go({ mode: 'demo', sub: [demo.id], params: {} }) } });
      },
    }),
    [demos, before, edit, base],
  );
}

/** The status of a demo as a badge that opens the three choices. */
export function StatusMenu({ demo, actions }: { demo: Demo; actions: DemoActions }) {
  const status = statusOf(demo.status);
  return (
    <Menu
      aria-label={`Status of ${demo.name}`}
      minWidth={150}
      trigger={
        <button type="button" aria-label={`Status of ${demo.name}: ${status.label}`} className="inline-flex shrink-0 items-center rounded-full focus-visible:outline-2">
          <Badge tone={status.tone} dot>
            {status.label}
            <ChevronDown className="-mr-0.5 size-3 opacity-70" aria-hidden />
          </Badge>
        </button>
      }
      items={STATUSES.map((s) => ({ label: s.label, checked: s.value === demo.status, onSelect: () => void actions.setStatus(demo, s.value) }))}
    />
  );
}

/** What can be done with one demo, for its menu in the library and in the editor. */
export function demoMenu(demo: Demo, demos: Demo[], actions: DemoActions, open: (d: DemoDialog) => void, opts: { inEditor?: boolean } = {}): MenuItem[] {
  const folders = foldersOf(demos);
  return [
    ...(opts.inEditor ? [] : ([{ label: 'Open', onSelect: () => go({ mode: 'demo', sub: [demo.id], params: {} }) }, { label: 'Play', icon: Play, disabled: !demo.steps.length, onSelect: () => go({ mode: 'demo', sub: [demo.id], params: { play: '1' } }) }] satisfies MenuItem[])),
    { label: 'Rename', icon: Pencil, onSelect: () => open({ kind: 'rename', id: demo.id }) },
    { label: 'Duplicate', icon: Copy, onSelect: () => void actions.duplicate(demo) },
    { type: 'separator' },
    { type: 'section', label: 'Move to folder' },
    ...folders.map((f): MenuItem => ({ id: `folder:${f}`, label: f, icon: FolderInput, checked: f === demo.folder, onSelect: () => void actions.moveTo(demo, f) })),
    { label: 'New folder', icon: FolderPlus, onSelect: () => open({ kind: 'move', id: demo.id }) },
    { type: 'separator' },
    { label: 'Delete', icon: Trash2, danger: true, onSelect: () => void actions.remove(demo) },
  ];
}

/** The small dialogs that need a typed name: a new demo, a new name, a new folder. */
export function DemoDialogs({ dialog, onClose, demos, actions }: { dialog: DemoDialog; onClose: () => void; demos: Demo[]; actions: DemoActions }) {
  const demo = dialog && dialog.kind !== 'new' ? demos.find((t) => t.id === dialog.id) : undefined;
  const folders = foldersOf(demos);
  const [name, setName] = useState('');
  const [folder, setFolder] = useState('');
  useEffect(() => {
    if (!dialog) return;
    setName(dialog.kind === 'rename' ? (demo?.name ?? '') : '');
    setFolder(dialog.kind === 'new' ? (dialog.folder ?? folders[0] ?? '') : '');
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [dialog]);
  if (!dialog) return null;

  const submit = () => {
    const d = dialog;
    onClose();
    if (d.kind === 'new') void actions.create(name, folder);
    else if (demo && d.kind === 'rename') void actions.rename(demo, name);
    else if (demo && d.kind === 'move') void actions.moveTo(demo, name);
  };
  const title = dialog.kind === 'new' ? 'New demo' : dialog.kind === 'rename' ? 'Rename demo' : 'Move to a new folder';
  const label = dialog.kind === 'move' ? 'Folder name' : 'Name';
  const taken = dialog.kind === 'move' && folders.includes(name.trim());
  const valid = !!name.trim() && (dialog.kind !== 'new' || !!folder.trim());
  return (
    <Dialog
      open
      onClose={onClose}
      size="sm"
      title={title}
      description={dialog.kind === 'new' ? 'A demo is a file on this branch. Add its steps next.' : demo ? `"${demo.name}"` : undefined}
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>Cancel</Button>
          <Button variant="primary" disabled={!valid} onClick={submit}>{dialog.kind === 'new' ? 'Create demo' : dialog.kind === 'rename' ? 'Rename' : 'Move'}</Button>
        </>
      }
    >
      <form
        className="flex flex-col gap-3"
        onSubmit={(e) => {
          e.preventDefault();
          if (valid) submit();
        }}
      >
        <Field label={label} hint={taken ? 'This folder exists. The demo moves into it.' : undefined}>
          <Input data-autofocus="" value={name} onValueChange={setName} onFocus={(e) => e.currentTarget.select()} placeholder={dialog.kind === 'move' ? 'Sales demos' : 'Switch to yearly billing'} />
        </Field>
        {dialog.kind === 'new' && (
          <Field label="Folder" hint="Pick a folder, or type a new name.">
            <FolderField value={folder} onChange={setFolder} folders={folders} />
          </Field>
        )}
      </form>
    </Dialog>
  );
}

/** A folder: one of the existing ones, or a new name typed in. */
function FolderField({ value, onChange, folders }: { value: string; onChange: (v: string) => void; folders: string[] }) {
  const [typing, setTyping] = useState(!folders.length);
  if (typing) return <Input value={value} onValueChange={onChange} placeholder="Folder name" aria-label="Folder name" />;
  return (
    <div className="flex items-center gap-2">
      <Combobox className="min-w-0 flex-1" aria-label="Folder" value={value} onChange={onChange} options={folders.map((f) => ({ value: f, label: f }))} placeholder="Folder" />
      <Button
        icon={FolderPlus}
        onClick={() => {
          onChange('');
          setTyping(true);
        }}
      >
        New folder
      </Button>
    </div>
  );
}
