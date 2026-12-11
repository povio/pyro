import { useEffect, type KeyboardEvent, type RefObject } from 'react';
import { focusables } from './focus';
import { useLayer } from './Portal';

/* Shared by Dialog and Drawer: Escape, focus trap, first focus, focus restore. */
export function useModal(open: boolean, onClose: () => void, panel: RefObject<HTMLDivElement | null>, initialFocus?: RefObject<HTMLElement | null>) {
  const isTop = useLayer(open);
  useEffect(() => {
    if (!open) return;
    const onKey = (event: globalThis.KeyboardEvent) => {
      if (event.key !== 'Escape' || !isTop()) return;
      event.preventDefault();
      event.stopPropagation();
      onClose();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, onClose]);

  useEffect(() => {
    if (!open) return;
    const previous = document.activeElement as HTMLElement | null;
    const el = panel.current;
    if (el) {
      const marked = el.querySelector<HTMLElement>('[data-autofocus]');
      const body = el.querySelector<HTMLElement>('[data-dialog-body]');
      const target = initialFocus?.current ?? marked ?? (body ? focusables(body)[0] : null) ?? focusables(el).find((f) => !f.hasAttribute('data-dialog-close')) ?? el;
      target.focus({ preventScroll: true });
    }
    return () => {
      if (previous && previous.isConnected) previous.focus({ preventScroll: true });
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key !== 'Tab' || !panel.current) return;
    // Controls of an overlay opened from here (a select's list) are outside the panel: leave them be.
    if (!panel.current.contains(event.target as Node)) return;
    const list = focusables(panel.current);
    if (list.length === 0) {
      event.preventDefault();
      return;
    }
    const first = list[0];
    const last = list[list.length - 1];
    const active = document.activeElement;
    if (event.shiftKey && (active === first || active === panel.current)) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && active === last) {
      event.preventDefault();
      first.focus();
    }
  };
  return onKeyDown;
}
