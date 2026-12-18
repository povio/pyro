/** A small dialog that asks for one name: rename a project, add or rename a group. */
import { useState } from 'react';
import { Button, Dialog, Field, Input } from '@/ui';

export interface NameRequest {
  title: string;
  label: string;
  initial: string;
  confirmLabel: string;
  placeholder?: string;
  /** Returns why the name cannot be used, or nothing when it can. */
  check?: (name: string) => string | undefined;
  onSubmit: (name: string) => void;
}

function Body({ request, onClose }: { request: NameRequest; onClose: () => void }) {
  const [name, setName] = useState(request.initial);
  const [touched, setTouched] = useState(false);
  const trimmed = name.trim().replace(/\s+/g, ' ');
  const problem = trimmed ? request.check?.(trimmed) : undefined;
  const submit = () => {
    setTouched(true);
    if (!trimmed || problem) return;
    request.onSubmit(trimmed);
    onClose();
  };
  return (
    <Dialog
      open
      onClose={onClose}
      size="sm"
      title={request.title}
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>Cancel</Button>
          <Button variant="primary" disabled={!trimmed || !!problem || trimmed === request.initial} onClick={submit}>{request.confirmLabel}</Button>
        </>
      }
    >
      <Field label={request.label} error={problem ?? (touched && !trimmed ? 'Give it a name.' : undefined)}>
        <Input
          data-autofocus=""
          value={name}
          placeholder={request.placeholder}
          maxLength={48}
          onValueChange={setName}
          onFocus={(event) => event.currentTarget.select()}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && !event.nativeEvent.isComposing) {
              event.preventDefault();
              submit();
            }
          }}
        />
      </Field>
    </Dialog>
  );
}

export function NameDialog({ request, onClose }: { request: NameRequest | null; onClose: () => void }) {
  if (!request) return null;
  return <Body key={`${request.title}:${request.initial}`} request={request} onClose={onClose} />;
}
