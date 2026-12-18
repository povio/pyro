/**
 * The unsaved changes of a workspace, grouped by layer, each with a checkbox. Shared by the
 * Save dialog and the save step of Share.
 */
import { useMemo, useState } from 'react';
import { AppWindow, Database, FlaskConical, Frame, ListChecks, Palette, Plug, Presentation, ToggleLeft } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { draftMessage } from '@/model/actions';
import type { Change, ChangeLayer, PersonId } from '@/model/types';
import { Checkbox, cn } from '@/ui';
import { LAYER_GROUPS, editorWords } from '../words';

export const LAYER_ICON: Record<ChangeLayer, LucideIcon> = { screen: AppWindow, route: AppWindow, tokens: Palette, data: Database, api: Plug, test: FlaskConical, state: ToggleLeft, canvas: Frame, demo: Presentation, plan: ListChecks };

export interface Picker {
  picked: Change[];
  /** The ids to save, or undefined when every change is picked. */
  ids: string[] | undefined;
  off: Set<string>;
  toggle: (ids: string[], on: boolean) => void;
  message: string;
  setMessage: (text: string) => void;
}
/** Which changes are ticked, and the message: written for you from the ticked ones until you edit it. */
export function usePicker(working: Change[]): Picker {
  const [off, setOff] = useState<Set<string>>(() => new Set());
  const [typed, setTyped] = useState<string | null>(null);
  const picked = useMemo(() => working.filter((c) => !off.has(c.id)), [working, off]);
  const toggle = (ids: string[], on: boolean) => {
    const next = new Set(off);
    for (const id of ids) on ? next.delete(id) : next.add(id);
    setOff(next);
  };
  return { picked, ids: picked.length === working.length ? undefined : picked.map((c) => c.id), off, toggle, message: typed ?? (picked.length ? draftMessage(picked) : ''), setMessage: setTyped };
}

export function ChangePicker({ working, picker, me, className }: { working: Change[]; picker: Picker; me: PersonId; className?: string }) {
  const groups = LAYER_GROUPS.map((g) => ({ ...g, changes: working.filter((c) => g.layers.includes(c.layer)) })).filter((g) => g.changes.length);
  return (
    <div className={cn('flex flex-col overflow-hidden rounded-md border border-line', className)}>
      {groups.map((g, gi) => {
        const ids = g.changes.map((c) => c.id);
        const on = ids.filter((id) => !picker.off.has(id)).length;
        const Icon = LAYER_ICON[g.layers[0]!];
        return (
          <section key={g.label} aria-label={g.label} className={cn(gi > 0 && 'border-t border-line')}>
            <div className="flex h-7 items-center gap-2 bg-panel-2 px-2.5">
              <Checkbox checked={on === ids.length ? true : on === 0 ? false : 'mixed'} onChange={(v) => picker.toggle(ids, v)} aria-label={`All ${g.label.toLowerCase()} changes`} />
              <Icon className="size-3.5 shrink-0 text-muted" aria-hidden />
              <span className="text-xs font-semibold text-ink">{g.label}</span>
              <span className="text-xs text-muted tnum">{g.changes.length}</span>
            </div>
            <ul className="flex flex-col py-1">
              {g.changes.map((c) => (
                <li key={c.id} className="flex min-h-7 items-center gap-2 px-2.5 py-0.5">
                  <Checkbox checked={!picker.off.has(c.id)} onChange={(v) => picker.toggle([c.id], v)} label={c.title} className="min-w-0 flex-1" />
                  <span className="shrink-0 text-xs text-muted">{editorWords(c.by, me)}</span>
                </li>
              ))}
            </ul>
          </section>
        );
      })}
    </div>
  );
}
