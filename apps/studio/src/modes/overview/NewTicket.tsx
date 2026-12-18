/** A new card on the board: title, type, priority, assignee. It lands in the first column and opens in the drawer. */
import { useState } from 'react';
import type { Priority, Project, ProjectId, TicketKey, TicketType } from '@/model/types';
import * as actions from '@/store/actions';
import { Button, Dialog, Field, Input, Select, toast } from '@/ui';
import { priorityIconOf, typeIconOf } from './bits';
import { PRIORITIES, PRIORITY_LABEL, TYPES, TYPE_LABEL } from './facts';

export function NewTicketDialog({ project, projectId, me, onClose, onCreated }: { project: Project; projectId: ProjectId; me: string; onClose: () => void; onCreated: (key: TicketKey) => void }) {
  const [title, setTitle] = useState('');
  const [type, setType] = useState<TicketType>('feature');
  const [priority, setPriority] = useState<Priority>('medium');
  const [who, setWho] = useState<string>(me);
  const first = project.board?.columns[0]?.title ?? 'the first column';

  const create = () => {
    if (!title.trim()) return;
    const res = actions.createTicket(projectId, { title: title.trim(), type, priority, assignees: who === 'none' ? [] : [who] });
    if (!res.ok) return void toast(res.text, { tone: 'warn' });
    onCreated(res.key);
  };

  return (
    <Dialog
      open
      onClose={onClose}
      size="sm"
      title="New ticket"
      description={`A card on ${project.board?.title ?? 'the board'}, in ${first}.`}
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>Cancel</Button>
          <Button variant="primary" disabled={!title.trim()} onClick={create}>Create ticket</Button>
        </>
      }
    >
      <div className="flex flex-col gap-3">
        <Field label="Title">
          <Input
            data-autofocus=""
            value={title}
            onValueChange={setTitle}
            placeholder="What should change?"
            onKeyDown={(event) => {
              if (event.key === 'Enter') {
                event.preventDefault();
                create();
              }
            }}
          />
        </Field>
        <div className="grid grid-cols-2 gap-3">
          <Field label="Type">
            <Select value={type} onChange={setType} options={TYPES.map((t) => ({ value: t, label: TYPE_LABEL[t], icon: typeIconOf(t) }))} />
          </Field>
          <Field label="Priority">
            <Select value={priority} onChange={setPriority} options={PRIORITIES.map((p) => ({ value: p, label: PRIORITY_LABEL[p], icon: priorityIconOf(p) }))} />
          </Field>
        </div>
        <Field label="Assignee">
          <Select
            value={who}
            onChange={setWho}
            options={[...project.people.map((p) => ({ value: p.id, label: p.id === me ? `${p.name} (you)` : p.name, hint: p.role })), { value: 'none', label: 'Nobody yet' }]}
          />
        </Field>
      </div>
    </Dialog>
  );
}
