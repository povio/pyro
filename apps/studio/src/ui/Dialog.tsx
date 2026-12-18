import { useId, useRef, type ReactNode, type RefObject } from 'react';
import { X } from 'lucide-react';
import { cn } from './cn';
import { IconButton } from './IconButton';
import { useModal } from './modal';
import { Portal } from './Portal';

export interface DialogProps {
  open: boolean;
  /** Called on Escape, on the close button and on a click outside. */
  onClose: () => void;
  title: ReactNode;
  /** A muted line under the title. */
  description?: ReactNode;
  /** The body. */
  children?: ReactNode;
  /** Footer actions, right-aligned: usually a ghost Cancel and a primary action. */
  footer?: ReactNode;
  /** Shown at the left of the footer: a hint or a secondary link. */
  footerStart?: ReactNode;
  size?: 'sm' | 'md' | 'lg';
  /** Set false for dialogs that must be answered (clicking outside does nothing). Default true. */
  dismissable?: boolean;
  /** Focus this first. Default: the first control in the body, or mark one with data-autofocus. */
  initialFocus?: RefObject<HTMLElement | null>;
  /** Remove the body padding (tables, lists that run edge to edge). */
  flush?: boolean;
  className?: string;
}

const widths = { sm: 'w-[400px]', md: 'w-[520px]', lg: 'w-[720px]' };

/** A modal dialog: title, body, footer actions. Traps focus; Escape closes. */
export function Dialog({ open, onClose, title, description, children, footer, footerStart, size = 'md', dismissable = true, initialFocus, flush, className }: DialogProps) {
  const panel = useRef<HTMLDivElement | null>(null);
  const titleId = useId();
  const descId = useId();
  const onKeyDown = useModal(open, onClose, panel, initialFocus);
  if (!open) return null;
  return (
    <Portal>
      <div
        data-ui-layer=""
        className="fixed inset-0 z-40 flex items-start justify-center overflow-auto bg-scrim px-4 pb-6 pt-[12vh]"
        onPointerDown={(event) => {
          if (dismissable && event.target === event.currentTarget) onClose();
        }}
      >
        <div
          ref={panel}
          role="dialog"
          aria-modal="true"
          aria-labelledby={titleId}
          aria-describedby={description ? descId : undefined}
          tabIndex={-1}
          onKeyDown={onKeyDown}
          className={cn('flex max-h-[calc(88vh-24px)] max-w-full flex-col rounded-lg border border-line bg-panel shadow-dialog outline-none', widths[size], className)}
        >
          <header className="flex shrink-0 items-start gap-3 px-4 pb-2 pt-3.5">
            <div className="min-w-0 flex-1">
              <h2 id={titleId} className="text-base font-semibold text-ink">
                {title}
              </h2>
              {description && (
                <p id={descId} className="mt-0.5 text-sm text-muted">
                  {description}
                </p>
              )}
            </div>
            <IconButton label="Close" icon={X} size="sm" tooltip={false} onClick={onClose} data-dialog-close="" className="-mr-1.5 -mt-0.5" />
          </header>
          {children != null && (
            <div data-dialog-body="" className={cn('min-h-0 flex-1 overflow-auto scroll-thin', flush ? '' : 'px-4 pb-4 pt-1')}>
              {children}
            </div>
          )}
          {(footer || footerStart) && (
            <footer className="flex shrink-0 items-center gap-2 rounded-b-lg border-t border-line bg-panel-2 px-4 py-2.5">
              <div className="min-w-0 flex-1 text-xs text-muted">{footerStart}</div>
              <div className="flex shrink-0 items-center gap-2">{footer}</div>
            </footer>
          )}
        </div>
      </div>
    </Portal>
  );
}
