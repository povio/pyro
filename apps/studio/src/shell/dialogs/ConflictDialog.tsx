/** A conflict is one plain question about one value: keep mine, or take the other side's. */
import { useState } from 'react';
import { GitBranch } from 'lucide-react';
import type { Conflict } from '@/model/types';
import { useProject } from '@/store';
import { conflictKey } from '@/store/actions';
import { Button, Dialog, Pill, Segmented } from '@/ui';
import type { Where } from '../api';
import { pull, updateFromMain } from '../flows';
import { baseName, conflictWords, plural } from '../words';
import { closeDialog } from './state';

type Side = 'mine' | 'theirs';

export function ConflictDialog({ where, source, conflicts }: { where: Where; source: 'main' | 'pull'; conflicts: Conflict[] }) {
  const project = useProject(where.projectId);
  // Your own decision is the newer one, so it is what is proposed. You confirm, or flip a row.
  const [choice, setChoice] = useState<Record<string, Side>>(() => Object.fromEntries(conflicts.map((c) => [conflictKey(c), 'mine' as Side])));
  if (!project) return null;
  const base = project.baseBranch;
  // It can be opened from anywhere (Overview's waiting list, a ticket drawer): it says which workspace it is about.
  const ws = project.workspaces[where.wsId];
  const ticket = ws?.ticket ? project.tickets[ws.ticket] : undefined;
  const theirs = source === 'main' ? base : 'The pushed change';
  const takeLabel = source === 'main' ? `Take ${base}'s` : 'Take theirs';

  const apply = () => {
    closeDialog(true);
    if (source === 'main') updateFromMain(where, choice);
    else pull(where, choice);
  };

  return (
    <Dialog
      open
      size="lg"
      onClose={() => closeDialog()}
      title={source === 'main' ? `Conflicts with ${base}` : 'Conflicts with what was pushed'}
      description={
        ws && (
          <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
            {ticket && <span className="font-mono text-xs text-ink">{ticket.key}</span>}
            <span className="text-ink">{ticket?.title ?? ws.title}</span>
            <Pill icon={GitBranch} mono>{ws.branch}</Pill>
          </span>
        )
      }
      footerStart="Keep mine is proposed: it is your more recent decision."
      footer={
        <>
          <Button variant="ghost" onClick={() => closeDialog()}>Cancel</Button>
          <Button variant="primary" onClick={apply}>Apply</Button>
        </>
      }
    >
      <p className="mb-3 text-sm text-muted">
        Nothing has changed yet. {plural(conflicts.length, 'value')} {conflicts.length === 1 ? 'was' : 'were'} changed on both sides: choose which to keep. Everything else comes in without questions.
      </p>
      <ul aria-label="Conflicts" className="flex flex-col overflow-hidden rounded-md border border-line">
        {conflicts.map((c, i) => {
          const key = conflictKey(c);
          return (
            <li key={key} className={`flex items-center gap-3 px-3 py-2.5 ${i > 0 ? 'border-t border-line' : ''}`}>
              <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                <span className="text-sm text-ink">{conflictWords(c, theirs)}</span>
                {c.file && <span className="truncate font-mono text-2xs text-muted">{baseName(c.file)}</span>}
              </div>
              <Segmented<Side>
                aria-label={`Which to keep: ${c.title}`}
                value={choice[key] ?? 'mine'}
                onChange={(v) => setChoice({ ...choice, [key]: v })}
                options={[{ value: 'mine', label: 'Keep mine' }, { value: 'theirs', label: takeLabel }]}
              />
            </li>
          );
        })}
      </ul>
    </Dialog>
  );
}
