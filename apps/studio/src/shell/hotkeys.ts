/**
 * The shell's keyboard shortcuts: Cmd S opens Save; Cmd Z and Shift Cmd Z undo and redo the
 * unsaved changes of the workspace you are in. Cmd K belongs to the spotlight.
 */
import { getState } from '@/store';
import { useHotkey } from '@/ui';
import { shell } from './api';
import { dialogOpen } from './dialogs/state';
import * as flows from './flows';
import { resolveWorkspace } from './here';
import { currentRoute } from './router';

/** Where the address points right now, read outside React. */
function whereNow(): { projectId: string; wsId: string; ticketKey?: string } | undefined {
  const route = currentRoute();
  const p = route.project ? getState().projects[route.project] : undefined;
  if (!p || !route.w || route.mode === 'overview') return undefined;
  return { projectId: p.id, ...resolveWorkspace(p, route.w) };
}
const typing = (target: EventTarget | null): boolean => target instanceof HTMLElement && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable);

export function useShellHotkeys(): void {
  useHotkey('mod+s', () => {
    const where = whereNow();
    if (where && !dialogOpen()) shell.save(where);
  });
  // In a text field Cmd Z belongs to the field, and under a dialog there is nothing to undo.
  const step = (dir: 'undo' | 'redo') => (event: KeyboardEvent) => {
    const where = whereNow();
    if (!where || typing(event.target) || dialogOpen()) return;
    event.preventDefault();
    if (dir === 'undo') flows.undo(where);
    else flows.redo(where);
  };
  useHotkey('mod+z', step('undo'), { preventDefault: false });
  useHotkey('shift+mod+z', step('redo'), { preventDefault: false });
}
