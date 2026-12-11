/**
 * The thin second row of the top bar. It is there only when there is something to say about
 * where you are: read-only, not started, someone else's branch, parked, main moved, a teammate
 * pushed, a conflict, merged. Each message has its one action.
 */
import { useMemo } from 'react';
import type { ReactNode } from 'react';
import { ArrowDownToLine, Cloud, GitMerge, Lock, Pause, RefreshCw, TriangleAlert, Users } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { conflictsWithBase, incomingCommits } from '@/model/git';
import { AGENTS } from '@/model/types';
import { baseWorkspace, mainThread, runsFor } from '@/model/workspace';
import { useSummary } from '@/store';
import { Button, cn } from '@/ui';
import { shell } from './api';
import * as flows from './flows';
import type { Here } from './here';
import { go } from './router';
import { authorWords, conflictWords, firstName, plural, possessive } from './words';

type StripTone = 'neutral' | 'info' | 'warn' | 'ok';
interface Item {
  id: string;
  tone: StripTone;
  icon: LucideIcon;
  text: ReactNode;
  action?: { label: string; primary?: boolean; run: () => void };
}
const RANK: Record<StripTone, number> = { neutral: 0, ok: 1, info: 2, warn: 3 };
const BOX: Record<StripTone, string> = { neutral: 'bg-panel-2 border-line', ok: 'bg-ok-soft border-ok-line', info: 'bg-blue-soft border-blue-line', warn: 'bg-warn-soft border-warn-line' };
const INK: Record<StripTone, string> = { neutral: 'text-muted', ok: 'text-ok-ink', info: 'text-blue-ink', warn: 'text-warn-ink' };

export function SyncStrip({ here }: { here: Here }) {
  const { project, ctx, me, projectId, wsId, ticketKey } = here;
  const ws = ctx.workspace;
  const sum = useSummary(projectId, wsId);
  const items = useMemo<Item[]>(() => {
    const out: Item[] = [];
    const main = project.baseBranch;
    const where = { projectId, wsId, ticketKey };
    if (ws.status === 'merged') {
      return [{ id: 'merged', tone: 'ok', icon: GitMerge, text: <><b className="font-semibold">Merged into {main}.</b> This workspace is closed{ws.pr !== undefined ? `; its work is on ${main} as #${ws.pr}` : ''}.</>, action: { label: `Open ${main}`, run: () => go({ w: baseWorkspace(project).id }) } }];
    }
    if (ws.kind === 'base') {
      if (ctx.ticket && !ctx.editable.ok && ctx.editable.reason === 'not-started') {
        const key = ctx.ticket.key;
        out.push({ id: 'not-started', tone: 'info', icon: Lock, text: <><b className="font-semibold">{key} has not been started.</b> You are looking at {main}, which is read-only.</>, action: { label: 'Start work', primary: true, run: () => shell.startWork(projectId, key) } });
      } else out.push({ id: 'base', tone: 'neutral', icon: Lock, text: <><b className="font-semibold text-ink">{main} is read-only.</b> Your first change starts a branch.</> });
      return out;
    }
    const runs = runsFor(ws, me);
    if (runs === 'preview') {
      out.push({ id: 'preview', tone: 'info', icon: Users, text: <>You are looking at <b className="font-semibold">{possessive(firstName(project, ws.owner))} branch</b> as GitHub has it. Nothing is checked out on this machine.</>, action: { label: 'Open locally', run: () => void flows.openLocally(where) } });
    } else if (runs === 'cloud') {
      const thread = mainThread(project, ws, me);
      const busy = thread && ['working', 'question', 'plan-review'].includes(thread.status);
      const agent = AGENTS[thread?.agent ?? 'robodev'].label;
      out.push({ id: 'cloud', tone: 'info', icon: Cloud, text: busy ? <>A <b className="font-semibold">{agent}</b> is working on this branch in the cloud.</> : <>A <b className="font-semibold">{agent}</b> built this branch in the cloud. Nothing is checked out on this machine.</>, action: { label: 'Open locally', run: () => void flows.openLocally(where) } });
    } else if (ws.status === 'parked') {
      out.push({ id: 'parked', tone: 'warn', icon: Pause, text: <><b className="font-semibold">Parked.</b> The branch is kept; its worktree, running app and local database are freed. Screens are shown with sample data.</>, action: { label: 'Resume', run: () => void flows.resume(where) } });
    }
    if (runs !== 'local') return out;
    const incoming = incomingCommits(project, ws.branch);
    if (incoming.length) {
      const who = [...new Set(incoming.map((c) => authorWords(project, c.author, me).split(' ')[0]!))].join(' and ');
      out.push({ id: 'incoming', tone: 'info', icon: ArrowDownToLine, text: <><b className="font-semibold">{who} pushed {plural(incoming.length, 'commit')}.</b> {incoming.at(-1)!.message.split('\n')[0]}</>, action: { label: 'Pull', run: () => shell.pull(where) } });
    }
    if (sum?.behind) {
      const conflicts = conflictsWithBase(project, ws.id);
      if (conflicts.length) out.push({ id: 'conflict', tone: 'warn', icon: TriangleAlert, text: <><b className="font-semibold">Conflicts with {main}.</b> {conflictWords(conflicts[0]!, main)}{conflicts.length > 1 ? ` And ${conflicts.length - 1} more.` : ''}</>, action: { label: `Update from ${main}`, run: () => shell.updateFromMain(where) } });
      else out.push({ id: 'behind', tone: 'info', icon: RefreshCw, text: <><b className="font-semibold">{main} has {plural(sum.behind, 'new commit')}.</b> Nothing here changes until you take {sum.behind === 1 ? 'it' : 'them'} in.</>, action: { label: `Update from ${main}`, run: () => shell.updateFromMain(where) } });
    }
    return out;
  }, [project, ws, ctx.ticket, ctx.editable, me, projectId, wsId, ticketKey, sum?.behind]);

  if (!items.length) return null;
  const tone = items.reduce<StripTone>((t, i) => (RANK[i.tone] > RANK[t] ? i.tone : t), 'neutral');
  return (
    <div role="status" aria-label="About this workspace" className={cn('flex h-[30px] shrink-0 items-center gap-4 overflow-hidden border-b px-3 text-xs text-ink', BOX[tone])}>
      {items.map((item, i) => (
        <div key={item.id} className={cn('flex min-w-0 items-center gap-2', i === items.length - 1 ? 'shrink' : 'shrink-0')}>
          <item.icon className={cn('size-3.5 shrink-0', INK[item.tone === 'neutral' ? tone : item.tone])} aria-hidden />
          <span className={cn('min-w-0 truncate', item.tone === 'neutral' && 'text-muted')}>{item.text}</span>
          {item.action && (
            <Button size="sm" variant={item.action.primary ? 'primary' : 'default'} onClick={item.action.run} className="h-[22px]">
              {item.action.label}
            </Button>
          )}
        </div>
      ))}
    </div>
  );
}
