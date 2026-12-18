/** Save: the unsaved changes by layer, a message written for you, and the branch it goes to. */
import { useEffect } from 'react';
import { GitBranch } from 'lucide-react';
import { incomingCommits } from '@/model/git';
import type { Project, Workspace } from '@/model/types';
import { useMe, useProject } from '@/store';
import * as actions from '@/store/actions';
import { Button, Dialog, Field, Kbd, Pill, Textarea, toast, useHotkey } from '@/ui';
import type { Where } from '../api';
import { pull } from '../flows';
import { plural } from '../words';
import { ChangePicker, usePicker } from './ChangePicker';
import { closeDialog } from './state';

/** Saves the ticked changes and says where they went. Returns true when a commit was made. */
export function saveNow(where: Where, project: Project, ws: Workspace, message: string, ids: string[] | undefined, quiet = false): boolean {
  const res = actions.save(where.projectId, where.wsId, message, ids);
  if (!res.ok) return void toast(res.text, { tone: 'warn' }), false;
  if (quiet) return true;
  const first = res.message.split('\n')[0]!;
  const waiting = incomingCommits(project, ws.branch).length > 0;
  const note = (res as { text?: string }).text;
  if (res.pushed) toast(`Saved to ${ws.branch} and pushed`, { tone: 'ok', description: ws.pr !== undefined ? `${first}. #${ws.pr} updates and its checks run again.` : first });
  else if (waiting) toast(`Saved to ${ws.branch}`, { tone: 'warn', description: note ?? 'Not pushed yet: a teammate pushed to this branch. Pull first.', action: { label: 'Pull', onClick: () => pull(where) } });
  else toast(`Saved to ${ws.branch}`, { tone: 'ok', description: note ?? first });
  return true;
}

export function SaveDialog({ where }: { where: Where }) {
  const project = useProject(where.projectId);
  const ws = project?.workspaces[where.wsId];
  const empty = !ws?.working.length;
  // Nothing left to save (saved or discarded from somewhere else): the dialog has no job.
  useEffect(() => {
    if (empty) closeDialog();
  }, [empty]);
  if (!project || !ws || empty) return null;
  return <SaveBody where={where} project={project} ws={ws} />;
}

function SaveBody({ where, project, ws }: { where: Where; project: Project; ws: Workspace }) {
  const me = useMe();
  const picker = usePicker(ws.working);
  const n = picker.picked.length;
  const save = () => {
    if (!n) return;
    if (saveNow(where, project, ws, picker.message, picker.ids)) closeDialog(true);
  };
  useHotkey('mod+enter', save);
  return (
    <Dialog
      open
      onClose={() => closeDialog()}
      title="Save changes"
      description={n === ws.working.length ? `${plural(n, 'unsaved change')} in this workspace` : `${n} of ${plural(ws.working.length, 'unsaved change')} picked`}
      footer={
        <>
          <Button variant="ghost" onClick={() => closeDialog()}>Cancel</Button>
          <Button variant="primary" disabled={!n} onClick={save}>
            Save
            <Kbd keys="mod+enter" className="opacity-80" />
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3">
        <ChangePicker working={ws.working} picker={picker} me={me} />
        <Field label="Message" hint="Written for you from the picked changes. Edit it if you like.">
          <Textarea autoGrow minRows={2} maxRows={7} value={picker.message} onValueChange={picker.setMessage} data-autofocus="" />
        </Field>
        {/* One sentence that wraps like text, the branch pill inside it: nothing of it is cut. */}
        <p className="text-xs leading-6 text-muted">
          Saves to <Pill icon={GitBranch} mono className="mx-0.5 align-middle">{ws.branch}</Pill> and pushes it to GitHub{ws.pr !== undefined ? `, where #${ws.pr} follows` : ''}.
        </p>
      </div>
    </Dialog>
  );
}
