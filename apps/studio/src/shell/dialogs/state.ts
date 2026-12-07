/**
 * Which shared dialog is open. The shell's handlers are plain functions called from any mode,
 * so the open dialog lives outside React, in one small store that <Overlays> renders from.
 */
import { useStore } from 'zustand';
import { createStore } from 'zustand/vanilla';
import type { AgentKind, ChangeInput, Conflict, Editable, ProjectId, TicketKey } from '@/model/types';
import { toast } from '@/ui';
import type { EditOptions, Where } from '../api';

export type ChangesTab = 'unsaved' | 'branch' | 'files';

export type DialogState =
  | { kind: 'save'; where: Where }
  | { kind: 'share'; where: Where }
  | { kind: 'sign-off'; where: Where }
  | { kind: 'conflicts'; where: Where; source: 'main' | 'pull'; conflicts: Conflict[] }
  | { kind: 'start-work'; projectId: ProjectId; ticketKey: TicketKey; agent?: AgentKind | null; carry?: ChangeInput[]; done?: (ok: boolean) => void }
  | { kind: 'unlock'; where: Where; editable: Editable; carry: ChangeInput[]; opts: EditOptions; done: (ok: boolean) => void }
  | { kind: 'new-branch'; projectId: ProjectId }
  | { kind: 'attach'; where: Where }
  | { kind: 'send-back'; where: Where; review: boolean }
  | { kind: 'park'; where: Where };

interface OverlayState {
  dialog: DialogState | null;
  drawer: { where: Where; tab: ChangesTab } | null;
}
const overlay = createStore<OverlayState>(() => ({ dialog: null, drawer: null }));

const settle = (d: DialogState | null, ok: boolean): void => {
  if (d && 'done' in d) d.done?.(ok);
};
/** Opens a dialog. One at a time: a dialog that was waiting for an answer gets "no". */
export function openDialog(next: DialogState): void {
  // What the toasts said belongs to the step before: a dialog starts with none up.
  toast.dismiss();
  const prev = overlay.getState().dialog;
  overlay.setState({ dialog: next });
  // A dialog that hands its question on (Start a branch → Start work) passes its `done` along.
  if (prev && !('done' in next && 'done' in prev && next.done === prev.done)) settle(prev, false);
}
/** Closes the open dialog. `ok` answers whoever was waiting for it. */
export function closeDialog(ok = false): void {
  const prev = overlay.getState().dialog;
  if (!prev) return;
  overlay.setState({ dialog: null });
  settle(prev, ok);
}
export const openDrawer = (where: Where, tab: ChangesTab = 'unsaved'): void => overlay.setState({ drawer: { where, tab } });
export const setDrawerTab = (tab: ChangesTab): void => {
  const d = overlay.getState().drawer;
  if (d && d.tab !== tab) overlay.setState({ drawer: { ...d, tab } });
};
export const closeDrawer = (): void => overlay.setState({ drawer: null });
export const dialogOpen = (): boolean => overlay.getState().dialog !== null;

export const useDialog = (): DialogState | null => useStore(overlay, (s) => s.dialog);
export const useDrawer = (): OverlayState['drawer'] => useStore(overlay, (s) => s.drawer);
