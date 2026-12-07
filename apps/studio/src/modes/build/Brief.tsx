/**
 * Build → Brief. The ticket's brief from Boards: the problem, user stories, acceptance criteria
 * (each with the test that covers it), what is out of scope, and the card's comments.
 * Text is edited in place; tests are drafted from the criteria.
 */
import { useState } from 'react';
import type { ReactNode } from 'react';
import { FlaskConical, Link2, Pencil, Plus, Send, Ticket as TicketIcon, Trash2 } from 'lucide-react';
import type { Brief as BriefData, Ticket } from '@/model/types';
import { workspaceOfTicket } from '@/model/workspace';
import { unlock } from '@/shell/api';
import { useHere } from '@/shell/here';
import { go } from '@/shell/router';
import * as actions from '@/store/actions';
import { Avatar, Badge, Button, IconButton, Menu, Textarea, cn, toast } from '@/ui';
import { authorLabel, personOf, stamp } from './lib';

/** `updateTicket` is newer than this file: the brief is read-only where the store does not have it yet. */
type UpdateTicket = (projectId: string, key: string, patch: Partial<Pick<Ticket, 'title' | 'summary' | 'brief'>>) => unknown;
const updateTicket = (actions as unknown as { updateTicket?: UpdateTicket }).updateTicket;

/** A line of text that turns into a field when you click it. */
function Editable({ value, onSave, label, placeholder, className, canEdit }: { value: string; onSave: (next: string) => void; label: string; placeholder?: string; className?: string; canEdit: boolean }) {
  const [draft, setDraft] = useState<string | null>(null);
  if (draft === null) {
    if (!canEdit) return <p className={className}>{value}</p>;
    return (
      <button type="button" aria-label={`Edit ${label}`} onClick={() => setDraft(value)} className={cn('group -mx-1.5 flex w-[calc(100%+12px)] items-start gap-2 rounded-sm px-1.5 py-0.5 text-left hover:bg-hover focus-ring', className)}>
        <span className={cn('min-w-0 flex-1', !value && 'text-faint')}>{value || placeholder}</span>
        <Pencil className="mt-1 size-3 shrink-0 text-faint opacity-0 group-hover:opacity-100" aria-hidden />
      </button>
    );
  }
  const done = () => {
    const next = draft.trim();
    if (next !== value) onSave(next);
    setDraft(null);
  };
  return (
    <Textarea
      autoFocus autoGrow minRows={1} aria-label={label} value={draft} onValueChange={setDraft} onBlur={done}
      onKeyDown={(e) => {
        if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); done(); }
        if (e.key === 'Escape') setDraft(null);
      }}
      className={className}
    />
  );
}

function Section({ title, meta, actions: slot, children }: { title: string; meta?: ReactNode; actions?: ReactNode; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex flex-col gap-2">
      <div className="flex min-h-7 items-center gap-2">
        <h3 className="text-2xs font-semibold uppercase tracking-wide text-faint">{title}</h3>
        {meta}
        <span className="flex-1" />
        {slot}
      </div>
      {children}
    </section>
  );
}

function EditableList({ items, onChange, label, addLabel, numbered, canEdit, trailing }: { items: string[]; onChange: (next: string[]) => void; label: string; addLabel: string; numbered?: boolean; canEdit: boolean; trailing?: (index: number) => ReactNode }) {
  return (
    <div className="flex flex-col gap-1">
      {items.map((text, i) => (
        <div key={i} className="group/row flex items-start gap-2 text-base leading-[22px]">
          <span className="w-5 shrink-0 pt-0.5 text-right text-sm text-faint tnum">{numbered ? `${i + 1}.` : '·'}</span>
          <div className="min-w-0 flex-1">
            <Editable canEdit={canEdit} label={`${label} ${i + 1}`} value={text} onSave={(next) => onChange(next ? items.map((x, k) => (k === i ? next : x)) : items.filter((_, k) => k !== i))} className="text-ink" />
          </div>
          {trailing?.(i)}
          {canEdit && <IconButton label={`Remove ${label} ${i + 1}`} icon={Trash2} variant="ghost" size="sm" className="opacity-0 focus-visible:opacity-100 group-hover/row:opacity-100" onClick={() => onChange(items.filter((_, k) => k !== i))} />}
        </div>
      ))}
      {!items.length && <p className="pl-7 text-sm text-faint">None yet.</p>}
      {canEdit && <button type="button" onClick={() => onChange([...items, `New ${label}`])} className="ml-7 flex h-6 items-center gap-1 self-start rounded-xs text-xs text-blue-ink hover:underline focus-ring"><Plus className="size-3" aria-hidden />{addLabel}</button>}
    </div>
  );
}

export function Brief() {
  const here = useHere();
  const { projectId, project, wsId, ctx, me } = here;
  const [comment, setComment] = useState('');
  const ws = ctx.workspace;
  const ticket = ctx.ticket;

  if (!ticket) {
    if (ws.kind === 'scratch') {
      const free = Object.values(project.tickets).filter((t) => !workspaceOfTicket(project, t.key) && project.board?.columns.find((c) => c.id === t.column)?.statusGroup !== 'done');
      const create = () => {
        const r = actions.createTicketFromWorkspace(projectId, wsId);
        toast(r.ok ? `Created ${r.key} from this work.` : r.text, { tone: r.ok ? 'ok' : 'warn' });
      };
      return (
        <div className="mx-auto flex w-full max-w-[720px] flex-col gap-3 px-4 py-5">
          <div className="flex flex-col items-start gap-2 rounded-lg border border-line bg-panel px-4 py-3.5">
            <h2 className="text-base font-semibold">This work has no ticket</h2>
            <p className="text-sm leading-[20px] text-muted">It lives on <span className="font-mono text-xs text-ink">{ws.branch}</span>. A ticket gives it a brief, acceptance criteria and a place on the board. The branch and its commits stay as they are.</p>
            <div className="mt-1 flex flex-wrap gap-2">
              <Button variant="primary" icon={TicketIcon} onClick={create}>Create a ticket</Button>
              <Menu aria-label="Attach to a ticket" trigger={<Button icon={Link2} disabled={!free.length}>Attach to a ticket</Button>} items={free.map((t) => ({ id: t.key, label: `${t.key} ${t.title}`, onSelect: () => { const r = actions.attachTicket(projectId, wsId, t.key); toast(r.ok ? `Attached to ${t.key}.` : r.text, { tone: r.ok ? 'ok' : 'warn' }); } }))} />
            </div>
          </div>
        </div>
      );
    }
    return <div className="mx-auto w-full max-w-[720px] px-4 py-5 text-sm text-muted">{project.baseBranch} has no brief of its own. Pick a ticket from the list to read its brief.</div>;
  }

  const brief = ticket.brief;
  const canEdit = !!updateTicket;
  const patch = (next: Partial<BriefData>) => void updateTicket?.(projectId, ticket.key, { brief: { ...brief, ...next } });
  const tests = Object.values(ctx.spec.tests);
  const covering = (index: number) => tests.find((t) => t.origin?.ticket === ticket.key && t.origin.criterion === index);
  const uncovered = brief.criteria.filter((_, i) => !covering(i)).length;
  const hasWorkspace = ws.kind !== 'base';

  const draft = async () => {
    let res = actions.draftTests(projectId, wsId);
    if (!res.ok) {
      if (!(await unlock(here, res.editable))) return;
      res = actions.draftTests(projectId, wsId);
      if (!res.ok) return;
    }
    if (!res.added.length) return void toast('Every criterion already has a test.');
    toast(`Drafted ${res.added.length} ${res.added.length === 1 ? 'test' : 'tests'} from the criteria`, { tone: 'ok', description: 'They are unsaved drafts on this branch.', action: { label: 'Open drafts in Test', onClick: () => go({ mode: 'test' }) } });
  };
  const addComment = () => {
    if (!comment.trim()) return;
    actions.addTicketComment(projectId, ticket.key, comment.trim());
    setComment('');
  };

  return (
    <div className="min-h-0 flex-1 overflow-y-auto scroll-thin">
      <div className="mx-auto flex w-full max-w-[720px] flex-col gap-6 px-4 py-5">
        <Section title="Problem" meta={<span className="text-2xs text-faint">from Boards{canEdit ? ' · click any text to edit' : ''}</span>}>
          <Editable canEdit={canEdit} label="the problem" value={brief.problem} onSave={(problem) => patch({ problem })} className="text-base leading-[22px] text-ink" />
        </Section>

        <Section title="User stories">
          <EditableList canEdit={canEdit} items={brief.stories} label="story" addLabel="Add a story" onChange={(stories) => patch({ stories })} />
        </Section>

        <Section
          title="Acceptance criteria"
          meta={brief.criteria.length > 0 && <span className="text-2xs text-faint">{brief.criteria.length - uncovered} of {brief.criteria.length} covered by a test</span>}
          actions={hasWorkspace && brief.criteria.length > 0 && <Button size="sm" icon={FlaskConical} disabled={!uncovered} onClick={draft}>Draft tests from criteria</Button>}
        >
          <EditableList
            canEdit={canEdit} numbered items={brief.criteria} label="criterion" addLabel="Add a criterion" onChange={(criteria) => patch({ criteria })}
            trailing={(i) => {
              const t = covering(i);
              return t ? <Badge tone={t.draft ? 'warn' : 'ok'} icon={FlaskConical} title={t.title}>{t.draft ? 'Draft test' : 'Test'}</Badge> : <Badge tone="neutral">No test</Badge>;
            }}
          />
        </Section>

        <Section title="Out of scope">
          <EditableList canEdit={canEdit} items={brief.outOfScope ?? []} label="exclusion" addLabel="Add an exclusion" onChange={(outOfScope) => patch({ outOfScope })} />
        </Section>

        <Section title="Comments" meta={<span className="text-2xs text-faint">on the card</span>}>
          <ul className="flex flex-col gap-3">
            {ticket.comments.map((c) => {
              const who = c.by.kind === 'person' ? personOf(project, c.by.id) : undefined;
              const name = authorLabel(project, c.by, me);
              return (
                <li key={c.id} className="flex gap-2.5">
                  <Avatar name={who?.name ?? name} color={who?.color} size="sm" />
                  <div className="min-w-0 flex-1">
                    <p className="text-xs text-muted"><span className="font-semibold text-ink">{name}</span> · {stamp(c.at)}</p>
                    <p className="whitespace-pre-line text-base leading-[21px] text-ink">{c.text}</p>
                  </div>
                </li>
              );
            })}
            {!ticket.comments.length && <li className="text-sm text-faint">No comments on the card yet.</li>}
          </ul>
          <div className="flex items-end gap-2 pt-1">
            <Textarea autoGrow minRows={1} maxRows={6} aria-label="Add a comment" placeholder="Add a comment to the card" value={comment} onValueChange={setComment} onKeyDown={(e) => { if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); addComment(); } }} />
            <Button icon={Send} disabled={!comment.trim()} onClick={addComment}>Comment</Button>
          </div>
        </Section>
      </div>
    </div>
  );
}
