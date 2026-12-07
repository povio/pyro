import { useId, useRef, type ReactNode } from 'react';
import { X } from 'lucide-react';
import { cn } from './cn';
import { IconButton } from './IconButton';
import { useModal } from './modal';
import { Portal } from './Portal';

export interface DrawerProps {
  open: boolean;
  onClose: () => void;
  title: ReactNode;
  description?: ReactNode;
  children?: ReactNode;
  footer?: ReactNode;
  /** Width in px. Default 400. */
  width?: number;
  /** Dim the page behind and close on a click outside. Default true. */
  modal?: boolean;
  /** Distance from the top of the window, to leave a top bar visible. Default 0. */
  top?: number;
  flush?: boolean;
  className?: string;
}

/** A sheet on the right side of the window, for details that should not leave the page. */
export function Drawer({ open, onClose, title, description, children, footer, width = 400, modal = true, top = 0, flush, className }: DrawerProps) {
  const panel = useRef<HTMLDivElement | null>(null);
  const titleId = useId();
  const onKeyDown = useModal(open, onClose, panel);
  if (!open) return null;
  const sheet = (
    <div
      ref={panel}
      role="dialog"
      aria-modal={modal ? 'true' : undefined}
      aria-labelledby={titleId}
      tabIndex={-1}
      data-ui-layer={modal ? undefined : ''}
      onKeyDown={modal ? onKeyDown : undefined}
      style={{ width, top }}
      className={cn('fixed bottom-0 right-0 z-40 flex max-w-full flex-col border-l border-line bg-panel shadow-dialog outline-none', className)}
    >
      <header className="flex shrink-0 items-start gap-3 border-b border-line px-4 py-3">
        <div className="min-w-0 flex-1">
          <h2 id={titleId} className="text-base font-semibold text-ink">
            {title}
          </h2>
          {description && <p className="mt-0.5 text-sm text-muted">{description}</p>}
        </div>
        <IconButton label="Close" icon={X} size="sm" tooltip={false} onClick={onClose} data-dialog-close="" className="-mr-1.5 -mt-0.5" />
      </header>
      <div data-dialog-body="" className={cn('min-h-0 flex-1 overflow-auto scroll-thin', flush ? '' : 'p-4')}>
        {children}
      </div>
      {footer && <footer className="flex shrink-0 items-center justify-end gap-2 border-t border-line bg-panel-2 px-4 py-2.5">{footer}</footer>}
    </div>
  );
  return (
    <Portal>
      {modal ? (
        <div
          data-ui-layer=""
          className="fixed inset-0 z-40 bg-scrim"
          style={{ top }}
          onPointerDown={(event) => {
            if (event.target === event.currentTarget) onClose();
          }}
        >
          {sheet}
        </div>
      ) : (
        sheet
      )}
    </Portal>
  );
}
