import { useRef, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import { Button } from './Button';
import { Dialog } from './Dialog';

export interface ConfirmOptions {
  title: ReactNode;
  /** What will happen, in a sentence or two. */
  body?: ReactNode;
  /** The confirming button. Say what it does: "Discard changes", not "OK". Default "Confirm". */
  confirmLabel?: string;
  cancelLabel?: string;
  /** danger: a red confirm button, for things that cannot be undone. */
  tone?: 'default' | 'danger';
}

export interface ConfirmDialogProps extends ConfirmOptions {
  open: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}

/** The dialog behind `confirm()`, for when you want to hold the open state yourself. */
export function ConfirmDialog({ open, title, body, confirmLabel = 'Confirm', cancelLabel = 'Cancel', tone = 'default', onConfirm, onCancel }: ConfirmDialogProps) {
  const confirmRef = useRef<HTMLButtonElement | null>(null);
  return (
    <Dialog
      open={open}
      onClose={onCancel}
      title={title}
      size="sm"
      initialFocus={confirmRef}
      footer={
        <>
          <Button variant="ghost" onClick={onCancel}>
            {cancelLabel}
          </Button>
          <Button ref={confirmRef} variant={tone === 'danger' ? 'danger' : 'primary'} onClick={onConfirm}>
            {confirmLabel}
          </Button>
        </>
      }
    >
      {body != null ? <div className="text-sm text-muted">{body}</div> : undefined}
    </Dialog>
  );
}

/**
 * Ask before doing something. Resolves true when confirmed, false on Cancel, Escape or a click outside.
 * `if (await confirm({ title: 'Discard 3 unsaved changes?', confirmLabel: 'Discard', tone: 'danger' })) ...`
 * Needs no host component: it mounts itself.
 */
export function confirm(options: ConfirmOptions): Promise<boolean> {
  return new Promise((resolve) => {
    const host = document.createElement('div');
    host.setAttribute('data-ui-confirm', '');
    document.body.appendChild(host);
    const root = createRoot(host);
    const finish = (answer: boolean) => {
      root.render(<ConfirmDialog {...options} open={false} onConfirm={() => {}} onCancel={() => {}} />);
      window.setTimeout(() => {
        root.unmount();
        host.remove();
      }, 0);
      resolve(answer);
    };
    root.render(<ConfirmDialog {...options} open onConfirm={() => finish(true)} onCancel={() => finish(false)} />);
  });
}
