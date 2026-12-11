import { useCallback, useEffect, useLayoutEffect, useRef, useState, type RefObject } from 'react';

/** True on macOS, where `mod` means Cmd. Elsewhere `mod` means Ctrl. */
export const isMac: boolean =
  typeof navigator !== 'undefined' && /mac|iphone|ipad/i.test(navigator.platform || navigator.userAgent || '');

/** The newest version of a callback, without making effects depend on it. */
export function useLatest<T>(value: T): RefObject<T> {
  const ref = useRef(value);
  useLayoutEffect(() => {
    ref.current = value;
  });
  return ref;
}

/**
 * State that can be owned by the parent (`value` given) or by the component (`defaultValue`).
 * Returns `[value, setValue]`; `setValue` always calls `onChange`.
 */
export function useControllable<T>(
  value: T | undefined,
  defaultValue: T,
  onChange?: (next: T) => void,
): [T, (next: T) => void] {
  const [inner, setInner] = useState<T>(defaultValue);
  const controlled = value !== undefined;
  const current = controlled ? (value as T) : inner;
  const onChangeRef = useLatest(onChange);
  const set = useCallback(
    (next: T) => {
      if (!controlled) setInner(next);
      onChangeRef.current?.(next);
    },
    [controlled, onChangeRef],
  );
  return [current, set];
}

/**
 * Call `handler` when a press lands outside every given element. Presses inside an overlay that was
 * opened later (a select inside a popover, a menu inside a dialog) do not count as outside.
 */
export function useOutsideClick(
  refs: RefObject<HTMLElement | null> | RefObject<HTMLElement | null>[],
  handler: (event: PointerEvent | MouseEvent) => void,
  enabled = true,
): void {
  const handlerRef = useLatest(handler);
  const refsRef = useLatest(refs);
  useEffect(() => {
    if (!enabled) return;
    const onDown = (event: PointerEvent | MouseEvent) => {
      const target = event.target as Node | null;
      if (!target || !target.isConnected) return;
      const list = Array.isArray(refsRef.current) ? refsRef.current : [refsRef.current];
      const els = list.map((r) => r.current).filter((el): el is HTMLElement => !!el);
      if (els.some((el) => el.contains(target))) return;
      // A layer that sits later in the document was opened from inside this one.
      const layer = target instanceof Element ? target.closest('[data-ui-layer]') : null;
      const own = els.find((el) => el.hasAttribute('data-ui-layer'));
      if (layer && own && own.compareDocumentPosition(layer) & Node.DOCUMENT_POSITION_FOLLOWING) return;
      handlerRef.current(event);
    };
    document.addEventListener('pointerdown', onDown, true);
    return () => document.removeEventListener('pointerdown', onDown, true);
  }, [enabled, handlerRef, refsRef]);
}

type Combo = { key: string; mod: boolean; shift: boolean; alt: boolean };

function parseCombo(combo: string): Combo {
  const parts = combo.toLowerCase().split('+').map((p) => p.trim());
  const out: Combo = { key: '', mod: false, shift: false, alt: false };
  for (const part of parts) {
    if (part === 'mod' || part === 'cmd' || part === 'ctrl') out.mod = true;
    else if (part === 'shift') out.shift = true;
    else if (part === 'alt' || part === 'option') out.alt = true;
    else out.key = part;
  }
  return out;
}

const KEY_ALIASES: Record<string, string> = {
  esc: 'escape',
  up: 'arrowup',
  down: 'arrowdown',
  left: 'arrowleft',
  right: 'arrowright',
  space: ' ',
  return: 'enter',
  del: 'delete',
};

function matches(event: KeyboardEvent, combo: Combo): boolean {
  const mod = isMac ? event.metaKey : event.ctrlKey;
  if (mod !== combo.mod || event.shiftKey !== combo.shift || event.altKey !== combo.alt) return false;
  const want = KEY_ALIASES[combo.key] ?? combo.key;
  return event.key.toLowerCase() === want;
}

function isTyping(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable;
}

/**
 * A window-level keyboard shortcut. `combo` is like `mod+k`, `shift+mod+z`, `escape`, `arrowleft`;
 * `mod` is Cmd on macOS and Ctrl elsewhere. Several combos: pass an array.
 * Plain keys (no mod) are ignored while the user types in a field, unless `allowInInputs` is set.
 */
export function useHotkey(
  combo: string | string[],
  handler: (event: KeyboardEvent) => void,
  options: { enabled?: boolean; allowInInputs?: boolean; preventDefault?: boolean } = {},
): void {
  const { enabled = true, allowInInputs, preventDefault = true } = options;
  const handlerRef = useLatest(handler);
  const key = Array.isArray(combo) ? combo.join(',') : combo;
  useEffect(() => {
    if (!enabled) return;
    const combos = key.split(',').map(parseCombo);
    const onKey = (event: KeyboardEvent) => {
      const hit = combos.find((c) => matches(event, c));
      if (!hit) return;
      const typing = isTyping(event.target);
      if (typing && !hit.mod && hit.key !== 'escape' && !allowInInputs) return;
      if (preventDefault) event.preventDefault();
      handlerRef.current(event);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [enabled, key, allowInInputs, preventDefault, handlerRef]);
}

/** How a combo reads on this machine: `mod+k` is `["Cmd", "K"]` on macOS, `["Ctrl", "K"]` elsewhere. */
export function hotkeyLabel(combo: string): string[] {
  const c = parseCombo(combo);
  const out: string[] = [];
  if (c.shift) out.push('Shift');
  if (c.alt) out.push(isMac ? 'Option' : 'Alt');
  if (c.mod) out.push(isMac ? 'Cmd' : 'Ctrl');
  const names: Record<string, string> = {
    escape: 'Esc',
    esc: 'Esc',
    enter: 'Enter',
    arrowup: 'Up',
    arrowdown: 'Down',
    arrowleft: 'Left',
    arrowright: 'Right',
    ' ': 'Space',
    space: 'Space',
    backspace: 'Backspace',
    delete: 'Delete',
    tab: 'Tab',
  };
  if (c.key) out.push(names[c.key] ?? (c.key.length === 1 ? c.key.toUpperCase() : c.key));
  return out;
}
