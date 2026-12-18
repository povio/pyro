/**
 * One row: what this workspace is doing, the single most useful next action as the primary
 * button, what should stay in sight beside it, and the rest in a menu. Always derived from state
 * (see actions.ts).
 */
import { useEffect, useMemo, useRef, useState } from 'react';
import { Ellipsis } from 'lucide-react';
import { useHere } from '@/shell/here';
import { useSummary, useThread } from '@/store';
import { Button, IconButton, Input, Menu, StatusDot } from '@/ui';
import type { MenuItem } from '@/ui';
import { buildActions } from './actions';
import type { BuildAction } from './actions';
import { agentLabel, plural, stateLine } from './lib';

export function ActionBar() {
  const here = useHere();
  const { projectId, project, wsId, ctx, ticketKey } = here;
  const summary = useSummary(projectId, wsId);
  const thread = useThread(projectId, wsId);
  const set = useMemo(() => buildActions(here, summary, thread), [here, summary, thread]);
  const [asking, setAsking] = useState<BuildAction | null>(null);
  const [note, setNote] = useState('');
  const field = useRef<HTMLInputElement>(null);
  // A note that was being written belongs to the workspace it was started in.
  useEffect(() => {
    setAsking(null);
    setNote('');
  }, [wsId, ticketKey]);
  useEffect(() => {
    if (asking) field.current?.focus();
  }, [asking]);

  const ws = ctx.workspace;
  const start = (a: BuildAction) => {
    if (a.note) {
      setNote('');
      setAsking(a);
    } else a.run();
  };
  const send = () => {
    if (!asking || !note.trim()) return;
    asking.run(note.trim());
    setAsking(null);
    setNote('');
  };

  if (asking) {
    return (
      <div data-docked="" className="flex h-11 shrink-0 items-center gap-2 border-t border-line bg-panel px-3">
        <Input ref={field} aria-label={asking.label} value={note} onValueChange={setNote} placeholder={asking.note!.placeholder} className="flex-1" onKeyDown={(e) => { if (e.key === 'Enter') send(); if (e.key === 'Escape') setAsking(null); }} />
        <Button variant="primary" disabled={!note.trim()} onClick={send}>{asking.label}</Button>
        <Button variant="ghost" onClick={() => setAsking(null)}>Cancel</Button>
      </div>
    );
  }

  // What is true right now, in one line.
  let status: { text: string; tone: Parameters<typeof StatusDot>[0]['tone']; pulse?: boolean };
  const facts: string[] = [];
  if (ws.kind === 'base') status = ticketKey ? { text: 'Not started', tone: 'neutral' } : { text: `${project.baseBranch} is read-only`, tone: 'neutral' };
  else if (summary) {
    status = stateLine(project, summary);
    if (thread?.status === 'working') {
      const work = [...thread.messages].reverse().find((m) => m.kind === 'work' && m.status === 'running');
      const step = work?.kind === 'work' ? work.steps.find((s) => s.status === 'running')?.text : undefined;
      status = { text: `${agentLabel(thread.agent)} is working${step ? `: ${step}` : ''}`, tone: 'blue', pulse: true };
    }
    if (summary.pr?.state === 'open') {
      const checks = summary.pr.checks === 'pass' ? 'pass' : summary.pr.checks === 'fail' ? 'fail' : 'running';
      // "Checks running" in the status already says what the checks do.
      facts.push(status.text === 'Checks running' ? `Pull request #${summary.pr.number}` : `Pull request #${summary.pr.number}: checks ${checks}`);
    }
    if (summary.unsaved && !status.text.includes('unsaved')) facts.push(`${summary.unsaved} unsaved`);
    if (summary.behind) facts.push(`${plural(summary.behind, 'commit')} behind ${project.baseBranch}`);
    if (summary.incoming && !status.text.includes('incoming')) facts.push(`${summary.incoming} incoming`);
  } else status = { text: '', tone: 'neutral' };

  const { primary, shown, more } = set;
  const items: MenuItem[] = more.map((a) => ({ id: a.id, label: a.label, icon: a.icon, onSelect: () => start(a) }));
  if (!status.text && !set.all.length) return null;
  const line = [status.text, ...facts].filter(Boolean).join(' · ');
  return (
    <div data-docked="" className="flex min-h-11 shrink-0 items-center gap-3 border-t border-line bg-panel px-3 py-1" role="group" aria-label="Next actions">
      {/* The status and its facts wrap onto a second line rather than lose the end: the whole line is the tooltip too. */}
      <div className="flex min-w-0 flex-1 items-start gap-2.5">
        <StatusDot tone={status.tone} pulse={status.pulse} className="h-[18px]" />
        <p className="line-clamp-2 min-w-0 flex-1 text-sm leading-[18px]" title={line}>
          <span className="text-ink">{status.text}</span>
          {/* Each fact stays whole: a second line starts between two facts, never inside one. */}
          {facts.map((f, i) => (
            <span key={f} className="text-xs text-muted">{status.text || i ? ' · ' : ''}<span className="whitespace-nowrap">{f}</span></span>
          ))}
        </p>
      </div>
      {more.length > 0 && <Menu aria-label="More actions" placement="top-end" items={items} trigger={<IconButton label="More actions" icon={Ellipsis} />} />}
      {shown.map((a) => <Button key={a.id} icon={a.icon} onClick={() => start(a)}>{a.label}</Button>)}
      {primary && <Button variant="primary" icon={primary.icon} onClick={() => start(primary)}>{primary.label}</Button>}
    </div>
  );
}
