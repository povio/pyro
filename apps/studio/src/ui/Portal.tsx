import { useEffect, useRef, type ReactNode } from 'react';
import { createPortal } from 'react-dom';

/** Renders children at the end of document.body, outside any clipping or stacking parent. */
export function Portal({ children }: { children: ReactNode }) {
  if (typeof document === 'undefined') return null;
  return createPortal(children, document.body);
}

/*
  Open overlays, oldest first. Escape closes only the newest one, so a select inside a dialog closes
  before the dialog does.
*/
const layers: symbol[] = [];

/** Registers an open overlay. Returns a function that says whether it is the top one right now. */
export function useLayer(open: boolean): () => boolean {
  const id = useRef<symbol | null>(null);
  if (!id.current) id.current = Symbol('layer');
  useEffect(() => {
    if (!open) return;
    const me = id.current!;
    layers.push(me);
    return () => {
      const at = layers.indexOf(me);
      if (at >= 0) layers.splice(at, 1);
    };
  }, [open]);
  return () => layers[layers.length - 1] === id.current;
}
