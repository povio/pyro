/**
 * Everything the shell draws over the modes: the shared dialogs, the changes drawer and Cmd K.
 * Mounting it installs the real dialogs behind `shell.*` and `useEdit` (see api.ts), the
 * shell's hotkeys, and the theme.
 */
import { useEffect } from 'react';
import { setShellHandlers } from './api';
import { ChangesDrawer } from './ChangesDrawer';
import { useThemeAttribute } from './compat';
import { ConflictDialog } from './dialogs/ConflictDialog';
import { SaveDialog } from './dialogs/SaveDialog';
import { ShareDialog } from './dialogs/ShareDialog';
import { SignOffDialog } from './dialogs/SignOffDialog';
import { AttachDialog, NewBranchDialog, ParkDialog, SendBackDialog } from './dialogs/SmallDialogs';
import { StartWorkDialog } from './dialogs/StartWorkDialog';
import { openDrawer, useDialog, useDrawer } from './dialogs/state';
import { UnlockDialog } from './dialogs/UnlockDialog';
import * as flows from './flows';
import { useShellHotkeys } from './hotkeys';
import { useRememberPlace } from './place';
import { useSelectionGuard } from './selection';
import { Spotlight, openSpotlight } from './spotlight';

export function Overlays() {
  const dialog = useDialog();
  const drawer = useDrawer();
  useEffect(
    () =>
      setShellHandlers({
        unlock: flows.unlock,
        save: flows.save,
        share: flows.share,
        signOff: flows.signOff,
        updateFromMain: (where) => void flows.updateFromMain(where),
        pull: (where) => void flows.pull(where),
        startWork: flows.startWork,
        park: flows.park,
        openChanges: (where) => openDrawer(where, 'unsaved'),
        openSpotlight,
      }),
    [],
  );
  useShellHotkeys();
  useThemeAttribute();
  useRememberPlace();
  useSelectionGuard();
  // A key per dialog instance: each one opens with fresh fields.
  const key = dialog ? `${dialog.kind}:${'where' in dialog ? dialog.where.wsId : dialog.projectId}:${'ticketKey' in dialog ? dialog.ticketKey : ''}` : '';
  return (
    <>
      <Spotlight />
      {drawer && <ChangesDrawer where={drawer.where} tab={drawer.tab} />}
      {dialog?.kind === 'save' && <SaveDialog key={key} where={dialog.where} />}
      {dialog?.kind === 'share' && <ShareDialog key={key} where={dialog.where} />}
      {dialog?.kind === 'sign-off' && <SignOffDialog key={key} where={dialog.where} />}
      {dialog?.kind === 'conflicts' && <ConflictDialog key={key} where={dialog.where} source={dialog.source} conflicts={dialog.conflicts} />}
      {dialog?.kind === 'start-work' && <StartWorkDialog key={key} projectId={dialog.projectId} ticketKey={dialog.ticketKey} agent={dialog.agent} carry={dialog.carry} stay={!!dialog.done} />}
      {dialog?.kind === 'unlock' && <UnlockDialog key={key} where={dialog.where} editable={dialog.editable} carry={dialog.carry} opts={dialog.opts} done={dialog.done} />}
      {dialog?.kind === 'new-branch' && <NewBranchDialog key={key} projectId={dialog.projectId} />}
      {dialog?.kind === 'attach' && <AttachDialog key={key} where={dialog.where} />}
      {dialog?.kind === 'send-back' && <SendBackDialog key={key} where={dialog.where} review={dialog.review} />}
      {dialog?.kind === 'park' && <ParkDialog key={key} where={dialog.where} />}
    </>
  );
}
