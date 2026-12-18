import { useEffect, useRef, useState, type KeyboardEvent } from 'react';

/* Keyboard navigation shared by Menu, Select and Combobox: one active row, moved with the arrows. */

export interface ListNavOptions {
  open: boolean;
  count: number;
  /** Rows that cannot be reached (disabled items, separators, section labels). */
  skip?: (index: number) => boolean;
  onSelect: (index: number) => void;
  /** Row text, for type-ahead. Leave out to turn type-ahead off (a combobox types into its input). */
  labelOf?: (index: number) => string;
  /** Row that is active when the list opens (the selected option). -1 for none. */
  initial?: number;
  /** DOM id of a row, so the active one can be scrolled into view. */
  idOf: (index: number) => string;
}

export function useListNav({ open, count, skip, onSelect, labelOf, initial = -1, idOf }: ListNavOptions) {
  const [active, setActive] = useState(-1);
  const typed = useRef({ text: '', at: 0 });

  useEffect(() => {
    if (open) setActive(initial);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  useEffect(() => {
    if (!open || active < 0) return;
    document.getElementById(idOf(active))?.scrollIntoView({ block: 'nearest' });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, active]);

  const step = (from: number, direction: 1 | -1): number => {
    if (count === 0) return -1;
    let at = from;
    for (let i = 0; i < count; i++) {
      at = (at + direction + count) % count;
      if (!skip?.(at)) return at;
    }
    return -1;
  };
  const first = () => step(-1, 1);
  const last = () => step(count, -1);

  const onKeyDown = (event: KeyboardEvent) => {
    switch (event.key) {
      case 'ArrowDown':
        event.preventDefault();
        setActive(active < 0 ? first() : step(active, 1));
        return;
      case 'ArrowUp':
        event.preventDefault();
        setActive(active < 0 ? last() : step(active, -1));
        return;
      case 'Home':
        if (!labelOf) return;
        event.preventDefault();
        setActive(first());
        return;
      case 'End':
        if (!labelOf) return;
        event.preventDefault();
        setActive(last());
        return;
      case 'Enter':
        if (active >= 0) {
          event.preventDefault();
          onSelect(active);
        }
        return;
      case ' ':
        if (labelOf && active >= 0) {
          event.preventDefault();
          onSelect(active);
        }
        return;
    }
    if (labelOf && event.key.length === 1 && !event.metaKey && !event.ctrlKey && !event.altKey) {
      const now = Date.now();
      const buffer = (now - typed.current.at > 600 ? '' : typed.current.text) + event.key.toLowerCase();
      typed.current = { text: buffer, at: now };
      for (let i = 1; i <= count; i++) {
        const at = (Math.max(active, -1) + i) % count;
        if (!skip?.(at) && labelOf(at).toLowerCase().startsWith(buffer)) {
          setActive(at);
          return;
        }
      }
    }
  };

  return { active, setActive, onKeyDown, first, last };
}
